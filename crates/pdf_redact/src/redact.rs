//! The apply pipeline: the report types and the order of the steps. The
//! work of each step lives in the module named after it.

use std::collections::{BTreeMap, BTreeSet};

use crate::annotations::remove_annotations;
use crate::content::{
    ContentScope, ensure_supported_operators, serialize_operations,
    write_page_contents_without_removal,
};
use crate::forms::{load_xobjects, override_page_xobject_refs, redact_intersecting_forms};
use crate::images::{
    MaskGroup, apply_partial_masks_for_image, fallback_image_to_drop, neutralize_image_operations,
    preflight_image_support,
};
use crate::objects::{
    DisplacedKind, DisplacedOriginal, prune_unreferenced_objects, remove_neutralized_xobjects,
    report_surviving_originals,
};
use crate::ocg::{reject_hidden_optional_content, sanitize_hidden_optional_content};
use crate::other_text::{strip_attachments, strip_metadata};
use crate::overlay::{
    OVERLAY_FONT_NAME, OverlayParams, ensure_overlay_font, overlay_stream_bytes,
    register_overlay_font_on_page, validate_overlay_labels,
};
use crate::signatures::{reject_signed_document, reject_signed_xfa_document, strip_signatures};
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::neutralize_vector_operations;
use pdf_content::parse_page_contents;
use pdf_graphics::Matrix;
use pdf_objects::signatures::{SignatureKind, scan_signatures};
use pdf_objects::{ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfResult};
use pdf_targets::{
    NormalizedPageTarget, NormalizedRedactionPlan, RedactionMode, UnsupportedImageFallback,
};
use pdf_text::{Glyph, analyze_page_text};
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
    /// Count of Form XObject copies produced by copy-on-write redaction, each
    /// of which carries the rewrite of a Form whose `BBox × Matrix × CTM`
    /// intersected at least one redaction target.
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
    pub warnings: Vec<String>,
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

    // Collect object refs to remove AFTER the loop so shared objects (e.g. a
    // logo XObject used on every page) remain available while processing all
    // pages.
    let mut deferred_xobject_removals: Vec<(PdfDictionary, Vec<String>)> = Vec::new();
    let mut deferred_content_removals: Vec<ObjectRef> = Vec::new();
    // Everything a copy-on-write rewrite displaced on at least one page,
    // whatever kind it is: original Image XObjects, the alpha streams
    // they pointed at, original Form XObjects (outer and nested), and
    // every resource dictionary a rewrite cloned past, on a page or
    // inside a Form. After all per-page work finishes we re-check
    // whether any live reference still reaches each of them and drop the
    // unreachable ones from `file.objects`. This prevents the writer
    // from emitting an original as a dangling indirect object, whether
    // it dangles on its own or behind a resource dictionary nothing
    // reads any more: unmasked pixels for an image, unredacted
    // operations for a Form.
    let mut cowed_image_originals: BTreeSet<ObjectRef> = BTreeSet::new();
    // Every original a copy-on-write rewrite replaced, with the page and
    // names that reached it, so the sweep's outcome can be reported per
    // object.
    let mut displaced_originals: Vec<DisplacedOriginal> = Vec::new();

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

        // Partition glyphs by their origin: page content stream vs. Form
        // XObject. Form-origin glyphs carry operation indices and byte
        // locations relative to the Form's stream, so they cannot be mixed
        // with the page's operations when rewriting.
        let mut page_glyphs = Vec::with_capacity(extracted.glyphs.len());
        let mut form_glyph_groups: BTreeMap<ObjectRef, Vec<Glyph>> = BTreeMap::new();
        for glyph in extracted.glyphs.into_iter() {
            match glyph.source_form {
                None => page_glyphs.push(glyph),
                Some(form_ref) => form_glyph_groups.entry(form_ref).or_default().push(glyph),
            }
        }

        // Identify Forms invoked on this page whose bounding quad overlaps a
        // target, and redact each of them by allocating a per-page copy and
        // rewriting its content stream.
        let form_redactions = redact_intersecting_forms(
            file,
            &page,
            &parsed.operations,
            &targets,
            page_transform,
            &xobjects,
            &form_glyph_groups,
            plan.mode,
            &mut report.warnings,
            &mut cowed_image_originals,
        )?;
        let redacted_form_names: BTreeSet<String> =
            form_redactions.iter().map(|r| r.name.clone()).collect();
        for redaction in &form_redactions {
            report.text_glyphs_removed += redaction.glyphs_removed;
            displaced_originals.push(DisplacedOriginal {
                page_index,
                names: redaction.name.clone(),
                original_ref: redaction.original_ref,
                kind: DisplacedKind::Form,
            });
            for nested_ref in &redaction.nested_originals {
                displaced_originals.push(DisplacedOriginal {
                    page_index,
                    names: redaction.name.clone(),
                    original_ref: *nested_ref,
                    kind: DisplacedKind::NestedForm,
                });
            }
        }
        report.form_xobjects_rewritten += form_redactions.len();
        if !form_redactions.is_empty() {
            override_page_xobject_refs(
                file,
                &mut pages[page_index],
                &form_redactions,
                &mut cowed_image_originals,
            )?;
        }

        let glyph_removals = collect_glyph_removals(&page_glyphs, &targets);
        let mut operations = parsed.operations.clone();
        let text_removed = count_removed_glyphs(&glyph_removals);
        rewrite_text_operations(
            &mut operations,
            &glyph_removals,
            plan.mode,
            &mut report.warnings,
        );
        report.text_glyphs_removed += text_removed;

        let vector_removed =
            neutralize_vector_operations(&mut operations, &targets, page_transform)?;
        report.path_paints_removed += vector_removed;

        let outcome = neutralize_image_operations(
            &mut operations,
            &targets,
            page_transform,
            &xobjects,
            &redacted_form_names,
            plan.fill_color,
        )?;
        report.image_draws_removed += outcome.removed_count;
        report.image_draws_removed_unsupported += outcome.removed_unsupported_count;
        report.image_draws_masked += outcome.masked_count;
        if outcome.removed_count > 0 {
            report.warnings.push(format!(
                "page {page_index}: intersecting images were removed at invocation level"
            ));
        }
        if outcome.removed_unsupported_count > 0 {
            report.warnings.push(format!(
                "page {page_index}: image(s) {} removed entirely instead of partially masked \
                 (geometry could not be computed)",
                outcome.unsupported_names.join(", ")
            ));
        }

        // Apply pending partial-mask rewrites via copy-on-write so any
        // other page that shares the same image stream is unaffected.
        // Multiple `Do` invocations of the same Image XObject on a
        // single page are grouped by `original_ref` so all of their
        // pixel rectangles land in one masked COW copy — without
        // grouping, the last `rewire_page_xobject` would clobber
        // earlier masks. On Unsupported (image format outside the
        // supported subset) every name in the group falls back to
        // whole-invocation neutralization.
        let mut partial_mask_fallback_names: Vec<String> = Vec::new();
        let mut grouped_masks: BTreeMap<
            ObjectRef,
            (Vec<crate::image_mask::ImagePixelRect>, BTreeSet<String>),
        > = BTreeMap::new();
        for mask in &outcome.partial_masks {
            let entry = grouped_masks.entry(mask.original_ref).or_default();
            entry.0.push(mask.pixel_rect);
            entry.1.insert(mask.xobject_name.clone());
        }
        for (original_ref, (pixel_rects, names)) in &grouped_masks {
            match apply_partial_masks_for_image(
                file,
                pages,
                page_index,
                MaskGroup {
                    original_ref: *original_ref,
                    pixel_rects,
                    xobject_names: names,
                    cowed_originals: &mut cowed_image_originals,
                },
                plan.fill_color,
                &mut report.warnings,
            ) {
                Ok(()) => {
                    displaced_originals.push(DisplacedOriginal {
                        page_index,
                        names: names.iter().cloned().collect::<Vec<_>>().join(", "),
                        original_ref: *original_ref,
                        kind: DisplacedKind::Image,
                    });
                }
                Err(PdfError::Unsupported(reason)) => match plan.unsupported_image_fallback {
                    // Dropping an image the caller never asked to lose is
                    // a decision, not a detail, so the default refuses.
                    // The pre-flight has already answered this question
                    // for every dict-level blocker; what reaches here is
                    // the residue only a decode can see.
                    UnsupportedImageFallback::Error => {
                        return Err(PdfError::Unsupported(reason));
                    }
                    UnsupportedImageFallback::Remove => {
                        for name in names {
                            fallback_image_to_drop(&mut operations, name);
                            partial_mask_fallback_names.push(name.clone());
                        }
                        let group_count = pixel_rects.len();
                        report.image_draws_masked =
                            report.image_draws_masked.saturating_sub(group_count);
                        report.image_draws_removed_unsupported += group_count;
                        let name_list = names.iter().cloned().collect::<Vec<_>>().join(", ");
                        report.warnings.push(format!(
                            "page {page_index}: image(s) {name_list} removed entirely instead of \
                             partially masked: {reason}"
                        ));
                    }
                },
                Err(other) => return Err(other),
            }
        }

        // Partial image masking rewires the authoritative PageInfo resource
        // dictionary in `pages`. Refresh the local snapshot before any later
        // resource rewrite (notably overlay-font registration), otherwise a
        // stale snapshot can restore the original unmasked Image XObject.
        page = pages[page_index].clone();

        // Defer XObject removal so shared objects stay available for other pages
        let mut neutralized_names = outcome.neutralized_names;
        neutralized_names.extend(partial_mask_fallback_names);
        if !neutralized_names.is_empty() {
            deferred_xobject_removals.push((page.resources.clone(), neutralized_names));
        }

        let annotation_removed = if plan.remove_intersecting_annotations {
            remove_annotations(file, &page, &targets, page_transform)?
        } else {
            0
        };
        report.annotations_removed += annotation_removed;

        let serialized_ops = serialize_operations(&operations);
        let mut content_bytes: Vec<u8> = Vec::with_capacity(serialized_ops.len() + 16);
        if plan.mode == RedactionMode::Redact {
            let any_label =
                plan.overlay_text.is_some() || targets.iter().any(|target| target.label.is_some());
            if any_label {
                overlay_font_ref = Some(ensure_overlay_font(file, overlay_font_ref)?);
                let new_resources = register_overlay_font_on_page(
                    file,
                    page.page_ref,
                    &page.resources,
                    overlay_font_ref
                        .expect("overlay font must be allocated when labels are present"),
                )?;
                pages[page_index].resources = new_resources;
                page = pages[page_index].clone();
            }
            // Wrap the rewritten page content in `q` / `Q` so any state
            // it leaves behind — clipping path, CTM, colour — is
            // discarded before the overlay paints. Without this wrap a
            // rounded clipping path active at the end of the content
            // (common when an Image XObject was placed inside a
            // `... W n /Im1 Do ...` block whose `Q` was malformed or
            // missing) silently re-clips every overlay rectangle to the
            // image's shape, defeating the redaction visual.
            content_bytes.extend_from_slice(b"q\n");
            content_bytes.extend_from_slice(&serialized_ops);
            content_bytes.extend_from_slice(b"\nQ\n");
            // The wrap restores the initial graphics state (identity
            // CTM, no clip), so the overlay can draw in mediabox space
            // directly — no need to compensate for whatever CTM the
            // original content left active.
            let overlay = overlay_stream_bytes(
                &targets,
                plan.fill_color,
                page.page_box.normalized_transform(),
                Matrix::identity(),
                any_label.then_some(OverlayParams {
                    font_name: OVERLAY_FONT_NAME,
                    fallback_text: plan.overlay_text.as_deref(),
                }),
            )?;
            report.overlay_labels_applied += overlay.labels_applied;
            report
                .overlay_labels_clipped
                .extend(
                    overlay
                        .clipped_plan_indices
                        .into_iter()
                        .map(|target_index| OverlayLabelClip {
                            page_index,
                            target_index,
                        }),
                );
            content_bytes.extend_from_slice(&overlay.bytes);
        } else {
            content_bytes.extend_from_slice(&serialized_ops);
        }

        // Defer old content stream removal; write new content immediately
        let old_content_refs = std::mem::take(&mut pages[page_index].content_refs);
        deferred_content_removals.extend(old_content_refs);
        write_page_contents_without_removal(file, pages, page_index, content_bytes)?;
        report.pages_touched += 1;
    }

    // Now remove deferred objects — no page will need them again
    for (resources, names) in &deferred_xobject_removals {
        remove_neutralized_xobjects(file, resources, names)?;
    }
    let mut removed_refs = BTreeSet::new();
    for old_ref in deferred_content_removals {
        if removed_refs.insert(old_ref) {
            file.objects.remove(&old_ref);
        }
    }

    // Drop every original a copy-on-write rewrite replaced, image or
    // Form, that no live page, Form or resource dictionary reaches any
    // more. Without this the writer would emit each original alongside
    // its copy, leaving the redacted pixels or the redacted operations
    // recoverable from the saved bytes.
    if !cowed_image_originals.is_empty() {
        prune_unreferenced_objects(file, &cowed_image_originals);
    }
    report_surviving_originals(file, &displaced_originals, &mut report.warnings);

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
