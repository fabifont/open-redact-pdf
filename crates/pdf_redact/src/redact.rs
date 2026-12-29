//! The apply pipeline: the report types and the order of the steps. The
//! work of each step lives in the module named after it.

use std::collections::BTreeMap;

use crate::annotations::remove_annotations;
use crate::borrowed_names::BorrowedNames;
use crate::content::{
    ContentScope, ensure_supported_operators, write_page_contents_without_removal,
};
use crate::forms::{load_xobjects, partition_glyphs, redact_page_forms};
use crate::images::{preflight_image_support, redact_page_images};
use crate::objects::Displaced;
use crate::ocg::{Stripped, reject_hidden_optional_content, sanitize_hidden_optional_content};
use crate::other_text::{
    clean_navigation, clean_page, reread_resources, settle_paint_sources, strip_attachments,
    strip_metadata, warn_of_dropped_lists,
};
use crate::overlay::{compose_page_content, validate_overlay_labels};
use crate::removed::{PageRemovals, RemovedContent};
use crate::signatures::{reject_signed_document, reject_signed_xfa_document, strip_signatures};
use crate::target_report::report_text;
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::{PaintState, neutralize_vector_operations};
use crate::verify::{Document, verify_output};
use crate::visible_area::warn_outside_visible_area;
use pdf_content::{operations_memory, parse_page_contents};
use pdf_objects::limits::{
    GLYPH_BYTES, Limit, ResourceLimits, allow_pages, charge, for_page, for_step, page_scope, within,
};
use pdf_objects::signatures::{SignatureKind, scan_signatures};
use pdf_objects::{ObjectRef, PageInfo, PdfError, PdfFile, PdfResult, charge_for_saving};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, UnsupportedImageFallback};
use pdf_text::analyze_page_text;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApplyReport {
    pub pages_touched: usize,
    pub text_glyphs_removed: usize,
    pub path_paints_removed: usize,
    pub image_draws_removed: usize,
    /// Count of Image XObject `Do` invocations whose underlying stream
    /// was rewritten in place to mask only the targeted pixel region
    /// (partial overlap), instead of being replaced with `n` (full
    /// drop). Each masked image produces one fresh indirect object via
    /// copy-on-write so multi-page-shared images are not affected.
    #[serde(default)]
    pub image_draws_masked: usize,
    /// Count of Image XObject `Do` invocations that were removed entirely
    /// because a partial overlap could not be masked: the image format is
    /// outside the supported masking subset or its geometry could not be
    /// computed. Always accompanied by a warning naming the XObject.
    #[serde(default)]
    pub image_draws_removed_unsupported: usize,
    pub annotations_removed: usize,
    /// Count of redacted copies of Form XObjects: one for each place on a
    /// page where a target removed something from a Form. Forms inside a
    /// Form are not counted on their own.
    #[serde(default)]
    pub form_xobjects_rewritten: usize,
    /// Number of overlay labels painted (per-target labels plus the plan
    /// level overlayText fallback).
    #[serde(default)]
    pub overlay_labels_applied: usize,
    /// Targets whose label did not fit inside its selected concrete quad
    /// even at the 4pt floor. The label is painted clipped to that quad;
    /// the full text still lands in the text layer.
    #[serde(default)]
    pub overlay_labels_clipped: Vec<OverlayLabelClip>,
    /// Signature structures removed under `allow_invalidating_signatures`.
    /// Disjoint from `annotations_removed`: signature widgets are
    /// unlinked before the per-page annotation sweep runs, so it never
    /// sees them.
    #[serde(default)]
    pub signatures_removed: Vec<RemovedSignature>,
    /// What each target removed: one entry for every target of the plan, in
    /// the order of the plan. What two targets cover counts for both, so the
    /// sums can exceed the totals above.
    #[serde(default)]
    pub targets: Vec<TargetReport>,
    pub warnings: Vec<String>,
}

/// What one target of the plan removed, so a caller can compare it with
/// what its own viewer shows under the box. The engine cannot tell when a
/// font lies about its widths, and then a target removes other text than
/// the text a viewer draws there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetReport {
    /// Position of the target in the plan's `targets` vector.
    pub plan_index: usize,
    /// Codes of text, like `ApplyReport::text_glyphs_removed`.
    pub glyphs_removed: usize,
    /// The removed text itself, in reading order. This is the sensitive
    /// content the caller asked to be rid of: it must not be logged or
    /// stored.
    pub removed_text: String,
    /// Painted paths that lost all or part of their paint to this target.
    pub paths_removed: usize,
    /// Images removed, and images masked, at the places they are drawn.
    pub images_removed: usize,
    /// Annotations it touches, with those that went along: the pop-up of a
    /// note, or the note of an open pop-up. Attachments and annotations
    /// without a place go whatever the targets are and count for none.
    pub annotations_removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayLabelClip {
    pub page_index: usize,
    pub target_index: usize,
}

/// One signature structure the strip pass destroyed, named the way the
/// document named it rather than by object number.
///
/// A bare string could not tell an unnamed field from a `/Perms`
/// signature that has no field at all, nor a destroyed certification
/// from an approval, which is the difference a caller auditing what the
/// opt-in cost them needs to see.
///
/// Every entry here is a structure that is unlinked and then swept from
/// the saved bytes, not left in place. The signature's own field, value
/// dictionary, and widget objects are checked absent afterwards rather
/// than assumed: if anything still reaches one of them the apply fails
/// instead of producing this record. The appearance streams, `/Perms`,
/// and `/DSS` are swept by the same pass but not each re-verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedSignature {
    /// The fully-qualified `/T` chain, `None` for a field with no `/T`
    /// and for a signature reached only through the catalog's `/Perms`.
    pub field_name: Option<String>,
    pub kind: SignatureKind,
    pub sub_filter: Option<String>,
    /// Widget annotations unlinked with it, zero for an invisible
    /// signature and for one that never had a widget.
    pub widgets_removed: usize,
}

#[derive(Debug, Clone)]
pub struct PageRedactionPlan {
    pub page_index: usize,
    pub target_count: usize,
}

/// Applies `plan` to the document `file` and `pages` describe.
///
/// The work is done on a copy that takes the document's place at the end, so
/// after an error both are exactly what they were. The copy shares every
/// object that the apply does not change.
///
/// The result is checked before it is handed over. If it is wrong the error
/// is [`PdfError::VerificationFailed`].
pub fn apply_redactions(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
) -> PdfResult<ApplyReport> {
    apply_and_check(file, pages, plan, plan, |_, _| {})
}

/// [`apply_redactions`] with a fault between the rewrite and the check of it.
/// The document is rewritten for `rewritten_for`, `fault` changes the result,
/// and that is checked against `plan`. Only for tests that a check notices
/// what it is there for: one that has never failed proves nothing.
#[cfg(feature = "fault-injection")]
pub fn apply_with_fault(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
    rewritten_for: &NormalizedRedactionPlan,
    fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
) -> PdfResult<ApplyReport> {
    apply_and_check(file, pages, plan, rewritten_for, fault)
}

fn apply_and_check(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
    rewritten_for: &NormalizedRedactionPlan,
    fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
) -> PdfResult<ApplyReport> {
    within(&ResourceLimits::default(), || {
        apply_within(file, pages, plan, rewritten_for, fault)
    })
}

fn apply_within(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
    rewritten_for: &NormalizedRedactionPlan,
    fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
) -> PdfResult<ApplyReport> {
    let mut new_file = file.clone();
    let mut new_pages = pages.to_vec();
    let (mut report, removed, stripped) =
        rewrite_document(&mut new_file, &mut new_pages, rewritten_for)?;
    fault(&mut new_file, &mut new_pages);
    let before = Document { file, pages };
    let after = Document {
        file: &new_file,
        pages: &new_pages,
    };
    verify_output(before, after, plan, &removed, &stripped, &mut report)?;
    // A result that cannot be saved is not worth having.
    for_step(|| charge_for_saving(&new_file))?;
    // Some steps cannot return an error when a limit is passed, and `within`
    // tells the caller only at its end. The document must not have changed then.
    charge(Limit::Steps, 0)?;
    *file = new_file;
    for (page, new_page) in pages.iter_mut().zip(new_pages) {
        *page = new_page;
    }
    Ok(report)
}

fn rewrite_document(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
) -> PdfResult<(ApplyReport, RemovedContent, Stripped)> {
    // The cheap questions first: labels that cannot be encoded.
    validate_overlay_labels(plan)?;

    let mut report = ApplyReport {
        targets: (0..plan.targets.len())
            .map(|plan_index| TargetReport {
                plan_index,
                ..TargetReport::default()
            })
            .collect(),
        ..ApplyReport::default()
    };
    let page_targets = group_targets(plan);
    allow_pages(page_targets.len());

    // Scanned once, before anything is decided, and reused by both the
    // refusal and the strip. The walk is a catalog lookup plus a field
    // tree, far cheaper than the image pre-flight below.
    let signature_scan = scan_signatures(file, pages)?;
    if !plan.allow_invalidating_signatures {
        reject_signed_document(&signature_scan)?;
    }
    // Fires even under the opt-in: stripping the field tree of an XFA
    // document would still leave it presenting as signed at a layer this
    // engine cannot rewrite.
    reject_signed_xfa_document(&signature_scan)?;

    // Under the default policy an image the mask path cannot rewrite
    // fails the apply. The loop over the pages can take long to get to it,
    // so the question is asked first as far as dictionaries can answer it.
    if plan.unsupported_image_fallback == UnsupportedImageFallback::Error {
        preflight_image_support(file, pages, &page_targets)?;
    }

    let mut displaced = Displaced::default();
    let borrowed = BorrowedNames::default();
    let mut stripped = Stripped::default();
    if plan.sanitize_hidden_ocgs {
        stripped = sanitize_hidden_optional_content(
            file,
            pages,
            &borrowed,
            &mut displaced,
            &mut report.warnings,
        )?;
    } else {
        reject_hidden_optional_content(file)?;
    }

    // Before the per-page loop, so `remove_annotations` never sees a
    // signature widget. That makes `signatures_removed` and
    // `annotations_removed` disjoint by construction.
    if plan.allow_invalidating_signatures && signature_scan.is_signed() {
        report.signatures_removed = strip_signatures(file, pages, &signature_scan)?;
    }

    if plan.strip_metadata {
        strip_metadata(file)?;
    }
    if plan.strip_attachments {
        strip_attachments(file)?;
    }
    if plan.strip_metadata || plan.strip_attachments {
        reread_resources(file, pages)?;
    }

    let mut removed = RemovedContent::new();

    // Allocated lazily on the first page that actually needs to stamp an
    // overlay label. Shared across pages so the saved PDF contains a single
    // Helvetica font dictionary for the label rather than one copy per page.
    let mut overlay_font_ref: Option<ObjectRef> = None;

    for (page_index, targets) in page_targets {
        // What this page needs is let go of at its end.
        let scope = page_scope();
        let mut page = pages
            .get(page_index)
            .cloned()
            .ok_or(PdfError::InvalidPageIndex(page_index))?;
        let page_before = page.clone();
        let page_transform = page.page_box.normalized_transform();
        let extracted = analyze_page_text(file, page_index, &page)?;
        let parsed = parse_page_contents(file, &page)?;
        // They stay for the whole of this page, and so does a copy of the
        // operations.
        charge(
            Limit::Memory,
            extracted.glyphs.len() * GLYPH_BYTES + 2 * operations_memory(&parsed.operations),
        )?;
        ensure_supported_operators(&parsed.operations, ContentScope::Page)?;
        let xobjects = load_xobjects(file, &page.resources)?;

        warn_outside_visible_area(
            page_index,
            &page,
            &extracted.glyphs,
            &targets,
            plan.min_glyph_overlap,
            &mut report.warnings,
        );
        let needles = report_text(
            &extracted,
            &targets,
            plan.min_glyph_overlap,
            &mut report.targets,
        );
        let (page_glyphs, form_glyph_groups) = partition_glyphs(extracted.glyphs);

        let mut operations = parsed.operations.clone();
        let mut page_removals = PageRemovals {
            needles,
            ..PageRemovals::default()
        };
        for_page(|| {
            redact_page_forms(
                file,
                pages,
                page_index,
                &mut operations,
                &targets,
                page_transform,
                &xobjects,
                &form_glyph_groups,
                plan,
                &mut report,
                &mut displaced,
                &mut page_removals.forms,
            )
        })?;

        page_removals.page = collect_glyph_removals(&page_glyphs, &targets, plan.min_glyph_overlap);
        let glyph_removals = &page_removals.page.removals;
        let text_removed = count_removed_glyphs(glyph_removals);
        rewrite_text_operations(&mut operations, glyph_removals, plan.mode)?;
        if page_removals.have_unknown_characters() {
            report.warnings.push(format!(
                "page {page_index}: some removed characters have no Unicode value, so comments, \
                 form fields, titles and other text could not be searched for them"
            ));
        }
        report.text_glyphs_removed += text_removed;

        let vector_removed = neutralize_vector_operations(
            file,
            &[&page.resources],
            &mut operations,
            &targets,
            page_transform,
            PaintState::on_page(&page),
            plan.unsupported_image_fallback,
            &mut report.warnings,
            &mut report.targets,
        )?;
        report.path_paints_removed += vector_removed;

        redact_page_images(
            file,
            pages,
            page_index,
            &mut operations,
            &targets,
            page_transform,
            &xobjects,
            plan,
            &borrowed,
            &mut report,
            &mut displaced,
        )?;

        // Partial image masking rewires the authoritative PageInfo resource
        // dictionary in `pages`. Refresh the local snapshot before any later
        // resource rewrite (notably overlay-font registration), otherwise a
        // stale snapshot can restore the original unmasked Image XObject.
        page = pages[page_index].clone();

        if plan.remove_intersecting_annotations {
            let (count, took_hidden) = remove_annotations(
                file,
                &page,
                &targets,
                page_transform,
                &page_removals.needles,
                &mut displaced,
                &mut report.targets,
            )?;
            report.annotations_removed += count;
            if took_hidden {
                report.warnings.push(format!(
                    "page {page_index}: an annotation that no viewer shows said removed text \
                     and was removed"
                ));
            }
        }

        let content_bytes = compose_page_content(
            file,
            pages,
            page_index,
            &operations,
            &targets,
            plan,
            &mut overlay_font_ref,
            &mut report,
        )?;
        // The cleaning reads the page once more. A page can be large enough
        // that a third copy of it matters.
        drop(operations);

        // Defer old content stream removal; write new content immediately
        let old_content_refs = std::mem::take(&mut pages[page_index].content_refs);
        displaced.content_removals.extend(old_content_refs);
        write_page_contents_without_removal(file, pages, page_index, content_bytes)?;
        for_page(|| {
            settle_paint_sources(
                file,
                &page_before,
                &mut pages[page_index],
                page_index,
                &parsed.operations,
                &targets,
                plan.unsupported_image_fallback,
                &page_removals.forms,
                &borrowed,
                &mut displaced,
                &mut report.warnings,
            )
        })?;
        for_page(|| {
            clean_page(
                file,
                &mut pages[page_index],
                &parsed.operations,
                &targets,
                &page_removals,
                &borrowed,
            )
        })?;
        drop(scope);
        page_removals.forget_glyphs()?;
        removed.insert(page_index, page_removals);
        report.pages_touched += 1;
    }

    for target in &report.targets {
        let TargetReport {
            glyphs_removed,
            paths_removed,
            images_removed,
            annotations_removed,
            ..
        } = target;
        if glyphs_removed + paths_removed + images_removed + annotations_removed == 0 {
            report.warnings.push(format!(
                "page {}: target {} removed nothing",
                plan.targets[target.plan_index].page_index, target.plan_index
            ));
        }
    }

    clean_navigation(file, plan.strip_navigation, &removed, &mut report.warnings)?;
    if plan.strip_navigation {
        reread_resources(file, pages)?;
    }
    displaced.sweep(file, pages, &borrowed, &mut report.warnings)?;
    warn_of_dropped_lists(file, &removed, &mut report.warnings);
    Ok((report, removed, stripped))
}

pub(crate) fn group_targets(
    plan: &NormalizedRedactionPlan,
) -> BTreeMap<usize, Vec<&NormalizedPageTarget>> {
    let mut pages = BTreeMap::new();
    for target in &plan.targets {
        pages
            .entry(target.page_index)
            .or_insert_with(Vec::new)
            .push(target);
    }
    pages
}
