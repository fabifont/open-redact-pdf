//! The apply pipeline: the report types and the order of the steps. The
//! work of each step lives in the module named after it.

use std::collections::BTreeMap;

use crate::annotations::remove_annotations;
use crate::content::{
    ContentScope, ensure_supported_operators, write_page_contents_without_removal,
};
use crate::forms::{load_xobjects, partition_glyphs, redact_page_forms};
use crate::images::{preflight_image_support, redact_page_images};
use crate::objects::Displaced;
use crate::ocg::{reject_hidden_optional_content, sanitize_hidden_optional_content};
use crate::other_text::{
    clean_marked_content, clean_navigation, clean_page, strip_attachments, strip_metadata,
};
use crate::overlay::{compose_page_content, validate_overlay_labels};
use crate::removed::{PageRemovals, RemovedContent};
use crate::signatures::{reject_signed_document, reject_signed_xfa_document, strip_signatures};
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::{PaintState, neutralize_vector_operations};
use crate::verify::verify_output;
use crate::visible_area::warn_outside_visible_area;
use pdf_content::parse_page_contents;
use pdf_graphics::Matrix;
use pdf_objects::signatures::{SignatureKind, scan_signatures};
use pdf_objects::{ObjectRef, PageInfo, PdfError, PdfFile, PdfResult};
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
    /// What each target removed, one entry per plan target. Not filled in
    /// yet: always empty, which says nothing about what was removed. It is
    /// left out of the serialized report while it is empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<TargetReport>,
    pub warnings: Vec<String>,
}

/// What one target of the plan removed, so a caller can compare it with
/// what its own viewer shows under the box.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetReport {
    /// Position of the target in the plan's `targets` vector.
    pub plan_index: usize,
    pub glyphs_removed: usize,
    /// The removed text itself. This is the sensitive content the caller
    /// asked to be rid of: it must not be logged or stored.
    pub removed_text: String,
    pub paths_removed: usize,
    pub images_removed: usize,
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

pub fn apply_redactions(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    plan: &NormalizedRedactionPlan,
) -> PdfResult<ApplyReport> {
    // Reject unencodable overlay labels before touching the document, so a
    // rejected plan leaves the file exactly as it was.
    validate_overlay_labels(plan)?;

    let mut report = ApplyReport::default();
    let page_targets = group_targets(plan);

    // Scanned once, before anything is decided, and reused by both the
    // refusal and the strip. The walk is a catalog lookup plus a field
    // tree, far cheaper than the image pre-flight below, so asking the
    // signature question first costs nothing and buys a refusal that
    // leaves the document byte-identical.
    let signature_scan = scan_signatures(file, pages)?;
    if !plan.allow_invalidating_signatures {
        reject_signed_document(&signature_scan)?;
    }
    // Fires even under the opt-in: stripping the field tree of an XFA
    // document would still leave it presenting as signed at a layer this
    // engine cannot rewrite.
    reject_signed_xfa_document(&signature_scan)?;

    // Under the default policy an image the mask path cannot rewrite
    // fails the apply, and `apply_redactions` mutates in place: by the
    // time the mask loop reaches such an image, earlier pages, earlier
    // groups, the Form rewrites and the metadata strip have all already
    // run. Asking the read-only question first is what keeps a refusal
    // from handing the caller a half-redacted document.
    if plan.unsupported_image_fallback == UnsupportedImageFallback::Error {
        preflight_image_support(file, pages, &page_targets)?;
    }

    if plan.sanitize_hidden_ocgs {
        sanitize_hidden_optional_content(file, pages, &mut report.warnings)?;
    } else {
        reject_hidden_optional_content(file)?;
    }

    // Every read-only gate has passed; mutation begins here. The strip
    // runs before the per-page loop so `remove_annotations` never sees a
    // signature widget, which is what makes `signatures_removed` and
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

    let mut displaced = Displaced::default();
    let mut removed = RemovedContent::new();

    // Allocated lazily on the first page that actually needs to stamp an
    // overlay label. Shared across pages so the saved PDF contains a single
    // Helvetica font dictionary for the label rather than one copy per page.
    let mut overlay_font_ref: Option<ObjectRef> = None;

    for (page_index, targets) in page_targets {
        let mut page = pages
            .get(page_index)
            .cloned()
            .ok_or(PdfError::InvalidPageIndex(page_index))?;
        let page_transform = page.page_box.normalized_transform();
        let extracted = analyze_page_text(file, page_index, &page)?;
        let parsed = parse_page_contents(file, &page)?;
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
        let (page_glyphs, form_glyph_groups) = partition_glyphs(extracted.glyphs);

        let mut operations = parsed.operations.clone();
        let mut page_removals = PageRemovals::default();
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
        )?;

        page_removals.page = collect_glyph_removals(&page_glyphs, &targets, plan.min_glyph_overlap);
        let glyph_removals = &page_removals.page.removals;
        let text_removed = count_removed_glyphs(glyph_removals);
        clean_marked_content(
            file,
            &page.resources,
            &mut operations,
            glyph_removals,
            &mut report.warnings,
        )?;
        rewrite_text_operations(
            &mut operations,
            glyph_removals,
            plan.mode,
            &mut report.warnings,
        )?;
        report.text_glyphs_removed += text_removed;

        let vector_removed = neutralize_vector_operations(
            file,
            &[&page.resources],
            &mut operations,
            &targets,
            page_transform,
            PaintState::new(Matrix::identity()),
            &mut report.warnings,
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
            &mut report,
            &mut displaced,
        )?;

        // Partial image masking rewires the authoritative PageInfo resource
        // dictionary in `pages`. Refresh the local snapshot before any later
        // resource rewrite (notably overlay-font registration), otherwise a
        // stale snapshot can restore the original unmasked Image XObject.
        page = pages[page_index].clone();

        let annotation_removed = if plan.remove_intersecting_annotations {
            remove_annotations(file, &page, &targets, page_transform, &mut displaced)?
        } else {
            0
        };
        report.annotations_removed += annotation_removed;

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
        clean_page(
            file,
            &pages[page_index],
            &parsed.operations,
            &page_removals,
            &mut report.warnings,
        )?;
        removed.insert(page_index, page_removals);
        report.pages_touched += 1;
    }

    clean_navigation(file, plan.strip_navigation, &removed, &mut report.warnings)?;
    displaced.sweep(file, pages, &mut report.warnings)?;
    verify_output(file, pages, plan)?;

    Ok(report)
}

fn group_targets(plan: &NormalizedRedactionPlan) -> BTreeMap<usize, Vec<&NormalizedPageTarget>> {
    let mut pages = BTreeMap::new();
    for target in &plan.targets {
        pages
            .entry(target.page_index)
            .or_insert_with(Vec::new)
            .push(target);
    }
    pages
}
