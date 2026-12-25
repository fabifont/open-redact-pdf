//! The apply pipeline: the report types and the order of the steps. The
//! work of each step lives in the module named after it.

use std::collections::{BTreeMap, BTreeSet};

use crate::annotations::remove_annotations;
use crate::content::{
    ContentScope, ensure_supported_operators, matrix_from_operands, operand_name,
    serialize_operations, write_page_contents_without_removal,
};
use crate::images::{
    MaskGroup, apply_partial_masks_for_image, fallback_image_to_drop, neutralize_image_operations,
    neutralize_image_operations_with_ctm, preflight_image_support,
};
use crate::objects::{
    DisplacedKind, DisplacedOriginal, prune_unreferenced_objects, remove_neutralized_xobjects,
    report_surviving_originals, write_page_resources_inline,
};
use crate::ocg::{reject_hidden_optional_content, sanitize_hidden_optional_content};
use crate::other_text::{strip_attachments, strip_metadata};
use crate::overlay::{
    OVERLAY_FONT_NAME, OverlayParams, ensure_overlay_font, overlay_stream_bytes,
    register_overlay_font_on_page, validate_overlay_labels,
};
use crate::signatures::{reject_signed_document, reject_signed_xfa_document, strip_signatures};
use crate::text_ops::{collect_glyph_removals, count_removed_glyphs, rewrite_text_operations};
use crate::vector::{neutralize_vector_operations, neutralize_vector_operations_with_ctm};
use pdf_content::{Operation, parse_page_contents};
use pdf_graphics::{Color, Matrix, Rect};
use pdf_objects::signatures::{SignatureKind, scan_signatures};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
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

pub(crate) fn load_xobjects(
    file: &PdfFile,
    resources: &PdfDictionary,
) -> PdfResult<BTreeMap<String, XObjectKind>> {
    let mut output = BTreeMap::new();
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(output);
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    for (name, value) in xobjects {
        let object_ref = match value {
            PdfValue::Reference(object_ref) => *object_ref,
            _ => {
                return Err(PdfError::Unsupported(
                    "direct XObjects are not supported".to_string(),
                ));
            }
        };
        let stream = match file.get_object(object_ref)? {
            PdfObject::Stream(stream) => stream,
            _ => {
                return Err(PdfError::Corrupt(
                    "XObject reference does not point to a stream".to_string(),
                ));
            }
        };
        let subtype = resolved_entry(file, &stream.dict, "Subtype")
            .and_then(PdfValue::as_name)
            .unwrap_or("");
        let kind = match subtype {
            "Image" => XObjectKind::Image {
                object_ref,
                dict: stream.dict.clone(),
            },
            "Form" => XObjectKind::Form {
                bbox: parse_form_bbox(file, &stream.dict),
                matrix: parse_form_matrix(file, &stream.dict),
            },
            other => {
                return Err(PdfError::Unsupported(format!(
                    "XObject subtype {other} is not supported"
                )));
            }
        };
        output.insert(name.clone(), kind);
    }
    Ok(output)
}

/// A dictionary entry, resolved through the file when it is an indirect
/// reference. A reference that does not resolve to a value reads as an
/// absent entry.
///
/// Extraction resolves the same Form stream dictionary entries
/// (`pdf_text`), and the two sides have to agree: a Form whose placement
/// only one of them can read is a Form the apply pass copies, counts as
/// rewritten, and leaves every glyph in.
fn resolved_entry<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

fn parse_form_bbox(file: &PdfFile, dict: &PdfDictionary) -> Rect {
    // Default to the unit square when the BBox is missing or malformed.
    // This is not a conservative fallback: for a Form whose content sits
    // away from the origin it is the permissive answer, because the
    // intersection test then misses every target that does not cover the
    // origin and the Form is left alone. It stands only because a BBox
    // the reader cannot read at all is a corrupt file rather than a
    // spelling choice, and resolving indirection removes the one spelling
    // that used to land here legitimately.
    let Some(PdfValue::Array(values)) = resolved_entry(file, dict, "BBox") else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
    };
    if values.len() != 4 {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
    }
    let numbers: Option<[f64; 4]> = {
        let mut nums = [0.0; 4];
        for (slot, value) in nums.iter_mut().zip(values.iter()) {
            match value.as_number() {
                Some(n) => *slot = n,
                None => {
                    return Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                    };
                }
            }
        }
        Some(nums)
    };
    let [x1, y1, x2, y2] = numbers.unwrap();
    Rect {
        x: x1.min(x2),
        y: y1.min(y2),
        width: (x2 - x1).abs(),
        height: (y2 - y1).abs(),
    }
}

fn parse_form_matrix(file: &PdfFile, dict: &PdfDictionary) -> Matrix {
    let Some(PdfValue::Array(values)) = resolved_entry(file, dict, "Matrix") else {
        return Matrix::identity();
    };
    if values.len() != 6 {
        return Matrix::identity();
    }
    let mut nums = [0.0; 6];
    for (slot, value) in nums.iter_mut().zip(values.iter()) {
        match value.as_number() {
            Some(n) => *slot = n,
            None => return Matrix::identity(),
        }
    }
    Matrix {
        a: nums[0],
        b: nums[1],
        c: nums[2],
        d: nums[3],
        e: nums[4],
        f: nums[5],
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum XObjectKind {
    Image {
        object_ref: ObjectRef,
        dict: PdfDictionary,
    },
    Form {
        bbox: Rect,
        matrix: Matrix,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct FormRedaction {
    pub(crate) name: String,
    /// The Form this copy replaced. Its content stream still carries the
    /// unredacted text and paint, so the caller both proposes it to the
    /// sweep and reports it if the sweep could not collect it.
    pub(crate) original_ref: ObjectRef,
    /// The originals of every Form nested inside this one that the same
    /// rewrite replaced. They carry the same unredacted content and are
    /// retained by the same shapes, but they answer to no page resource
    /// name, so they are reported by object number instead. Kept
    /// separately because an outer original can be collected while an
    /// inner one another page draws directly is not, which would
    /// otherwise leave a retained original with nothing reporting it.
    pub(crate) nested_originals: Vec<ObjectRef>,
    pub(crate) new_ref: ObjectRef,
    pub(crate) glyphs_removed: usize,
}

#[allow(clippy::too_many_arguments)]
fn redact_intersecting_forms(
    file: &mut PdfFile,
    page: &PageInfo,
    operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    form_glyph_groups: &BTreeMap<ObjectRef, Vec<Glyph>>,
    mode: RedactionMode,
    warnings: &mut Vec<String>,
    displaced: &mut BTreeSet<ObjectRef>,
) -> PdfResult<Vec<FormRedaction>> {
    // Walk the page content stream once to find each Do of a Form XObject
    // whose bounding quad in page space intersects a redaction target. We
    // track each (name, invocation CTM) because a nested Do inside a Form
    // is handled the same way one level down: redact_form_xobject
    // recurses on any inner Form whose quad also intersects, up to
    // MAX_FORM_REDACTION_DEPTH.
    let mut intersecting: Vec<(String, ObjectRef)> = Vec::new();
    let mut ctm = Matrix::identity();
    let mut ctm_stack: Vec<Matrix> = Vec::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => ctm_stack.push(ctm),
            "Q" => ctm = ctm_stack.pop().unwrap_or(Matrix::identity()),
            "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
            "Do" => {
                let name = operand_name(operation, 0)?;
                if let Some(XObjectKind::Form { bbox, matrix }) = xobjects.get(name) {
                    let quad = bbox
                        .to_quad()
                        .transform(matrix.multiply(ctm).multiply(page_transform));
                    if targets.iter().any(|target| target.intersects_quad(&quad)) {
                        if let Some(form_ref) = lookup_form_ref(file, &page.resources, name)? {
                            intersecting.push((name.to_string(), form_ref));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // The page's own content stream starts with CTM = identity and the
    // page-space mapping is applied after the Form's own Matrix, so the
    // base invocation CTM passed down to a top-level Form's redactor is
    // effectively the CTM active at the Do (captured during the walk above).
    // We do the walk again because the mutable recursive calls below require
    // exclusive &mut to file.
    let mut walk_ctm = Matrix::identity();
    let mut walk_stack: Vec<Matrix> = Vec::new();
    let mut invocation_ctms: BTreeMap<ObjectRef, Matrix> = BTreeMap::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" => walk_stack.push(walk_ctm),
            "Q" => walk_ctm = walk_stack.pop().unwrap_or(Matrix::identity()),
            "cm" => walk_ctm = matrix_from_operands(&operation.operands)?.multiply(walk_ctm),
            "Do" => {
                let name = operand_name(operation, 0)?;
                if let Some(form_ref) = lookup_form_ref(file, &page.resources, name)? {
                    invocation_ctms.entry(form_ref).or_insert(walk_ctm);
                }
            }
            _ => {}
        }
    }

    let mut redactions = Vec::with_capacity(intersecting.len());
    for (name, form_ref) in intersecting {
        let base_ctm = invocation_ctms
            .get(&form_ref)
            .copied()
            .unwrap_or(Matrix::identity());
        let mut nested_originals = Vec::new();
        let (new_ref, removed) = redact_form_xobject(
            file,
            form_ref,
            form_glyph_groups,
            targets,
            page_transform,
            base_ctm,
            mode,
            warnings,
            displaced,
            &mut nested_originals,
            0,
        )?;
        redactions.push(FormRedaction {
            name,
            original_ref: form_ref,
            nested_originals,
            new_ref,
            glyphs_removed: removed,
        });
    }
    Ok(redactions)
}

fn lookup_form_ref(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Option<ObjectRef>> {
    let xobject_dict = match resources.get("XObject") {
        Some(value) => file.resolve_dict(value)?,
        None => return Ok(None),
    };
    match xobject_dict.get(name) {
        Some(PdfValue::Reference(object_ref)) => Ok(Some(*object_ref)),
        _ => Ok(None),
    }
}

const MAX_FORM_REDACTION_DEPTH: usize = 8;

#[allow(clippy::too_many_arguments)]
fn redact_form_xobject(
    file: &mut PdfFile,
    form_ref: ObjectRef,
    form_glyphs_by_ref: &BTreeMap<ObjectRef, Vec<Glyph>>,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    base_ctm: Matrix,
    mode: RedactionMode,
    warnings: &mut Vec<String>,
    displaced: &mut BTreeSet<ObjectRef>,
    nested_originals: &mut Vec<ObjectRef>,
    depth: usize,
) -> PdfResult<(ObjectRef, usize)> {
    if depth >= MAX_FORM_REDACTION_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "Form XObject redaction exceeds the supported recursion depth of \
             {MAX_FORM_REDACTION_DEPTH}"
        )));
    }
    let original = match file.get_object(form_ref)? {
        PdfObject::Stream(stream) => stream.clone(),
        _ => {
            return Err(PdfError::Corrupt(format!(
                "Form XObject {} {} is not a stream",
                form_ref.object_number, form_ref.generation
            )));
        }
    };

    let form_matrix = parse_form_matrix(file, &original.dict);
    // CTM active while interpreting this Form's content stream.
    let form_invocation_ctm = form_matrix.multiply(base_ctm);

    let form_resources: PdfDictionary = match original.dict.get("Resources") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };

    let decoded = pdf_objects::decode_stream(&original)?;
    let parsed = pdf_content::parse_content_stream(&decoded)?;
    ensure_supported_operators(&parsed.operations, ContentScope::Form)?;

    // Walk the Form's content to find nested Do of Form XObjects whose
    // bounding quad in page space intersects any target. For each, recurse
    // so the inner Form's content is rewritten too; record the override so
    // we can repoint this Form's own Resources.XObject at the copy.
    let inner_xobjects = load_xobjects(file, &form_resources)?;
    let mut inner_targets: Vec<(String, ObjectRef)> = Vec::new();
    let mut inner_invocation_ctms: BTreeMap<ObjectRef, Matrix> = BTreeMap::new();
    {
        let mut ctm = form_invocation_ctm;
        let mut stack: Vec<Matrix> = Vec::new();
        for operation in &parsed.operations {
            match operation.operator.as_str() {
                "q" => stack.push(ctm),
                "Q" => ctm = stack.pop().unwrap_or(form_invocation_ctm),
                "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
                "Do" => {
                    let name = operand_name(operation, 0)?;
                    if let Some(XObjectKind::Form { bbox, matrix }) = inner_xobjects.get(name) {
                        let quad = bbox
                            .to_quad()
                            .transform(matrix.multiply(ctm).multiply(page_transform));
                        if targets.iter().any(|target| target.intersects_quad(&quad)) {
                            if let Some(inner_ref) = lookup_form_ref(file, &form_resources, name)? {
                                inner_invocation_ctms.entry(inner_ref).or_insert(ctm);
                                inner_targets.push((name.to_string(), inner_ref));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut glyphs_removed_total = 0usize;
    let mut inner_overrides: BTreeMap<String, ObjectRef> = BTreeMap::new();
    for (name, inner_ref) in inner_targets {
        let invocation_ctm = inner_invocation_ctms
            .get(&inner_ref)
            .copied()
            .unwrap_or(form_invocation_ctm);
        let (new_ref, removed) = redact_form_xobject(
            file,
            inner_ref,
            form_glyphs_by_ref,
            targets,
            page_transform,
            invocation_ctm,
            mode,
            warnings,
            displaced,
            nested_originals,
            depth + 1,
        )?;
        inner_overrides.insert(name, new_ref);
        glyphs_removed_total += removed;
    }

    let empty = Vec::new();
    let own_glyphs = form_glyphs_by_ref.get(&form_ref).unwrap_or(&empty);
    let removals = collect_glyph_removals(own_glyphs, targets);
    glyphs_removed_total += count_removed_glyphs(&removals);
    let mut new_ops = parsed.operations.clone();
    rewrite_text_operations(&mut new_ops, &removals, mode, warnings);

    // Neutralize vector paint and Image XObject invocations inside the Form
    // the same way we do on the page, but starting the CTM at this Form's
    // invocation CTM so the resulting quads are in page space.
    neutralize_vector_operations_with_ctm(
        &mut new_ops,
        targets,
        page_transform,
        form_invocation_ctm,
    )?;
    let redacted_inner_form_names: BTreeSet<String> = inner_overrides.keys().cloned().collect();
    // Image streams inside Forms cannot yet be copy-on-write masked or
    // removed from the copied Form's nested Resources safely. Refuse any
    // intersecting image here instead of rewriting its Do to a visual no-op
    // while leaving the sensitive raster bytes recoverable in the output.
    let inner_outcome = neutralize_image_operations_with_ctm(
        &mut new_ops,
        targets,
        page_transform,
        &inner_xobjects,
        &redacted_inner_form_names,
        form_invocation_ctm,
        Color::BLACK,
    )?;
    if inner_outcome.removed_count > 0
        || inner_outcome.removed_unsupported_count > 0
        || inner_outcome.masked_count > 0
    {
        return Err(PdfError::Unsupported(
            "Image XObjects intersecting redaction targets inside Form XObjects are not \
             supported safely"
                .to_string(),
        ));
    }

    let serialized = serialize_operations(&new_ops);
    let (data, use_flate) = match pdf_objects::flate_encode(&serialized) {
        Ok(compressed) => (compressed, true),
        Err(_) => (serialized, false),
    };

    let mut new_dict = original.dict.clone();
    new_dict.remove("Length");
    new_dict.remove("Filter");
    new_dict.remove("DecodeParms");
    if use_flate {
        new_dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
    }

    // If any inner Form was redacted, rewrite this Form's Resources.XObject
    // entries so the saved PDF references the redacted copies. Other Forms
    // (and other pages) that still use the original refs are unaffected.
    if !inner_overrides.is_empty() {
        let existing_xobject: PdfDictionary = match form_resources.get("XObject") {
            Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
            None => PdfDictionary::new(),
        };
        // Inlining this Form's resources strands whatever indirect
        // objects they came from, and a stranded `/XObject` map still
        // names the ORIGINAL inner Forms. Proposing them to the sweep is
        // what lets the cascade below reach those inner originals.
        if let Some(PdfValue::Reference(resources_ref)) = original.dict.get("Resources") {
            displaced.insert(*resources_ref);
        }
        if let Some(PdfValue::Reference(xobjects_ref)) = form_resources.get("XObject") {
            displaced.insert(*xobjects_ref);
        }
        let mut new_xobject = existing_xobject;
        for (name, new_ref) in &inner_overrides {
            new_xobject.insert(name.clone(), PdfValue::Reference(*new_ref));
        }
        let mut new_resources = form_resources.clone();
        new_resources.insert("XObject".to_string(), PdfValue::Dictionary(new_xobject));
        new_dict.insert("Resources".to_string(), PdfValue::Dictionary(new_resources));
    }

    let new_ref = file.allocate_object_ref();
    file.insert_object(
        new_ref,
        PdfObject::Stream(PdfStream {
            dict: new_dict,
            data,
        }),
    );
    // The Form this copy replaces still holds the unredacted operations,
    // and the writer emits every object whether or not anything reaches
    // it, so an original nothing points at any more ships the text the
    // redaction just removed. Propose it to the sweep, which drops only
    // what nothing references: a Form another page still draws survives.
    //
    // Nested Forms cascade on their own. Every recursion above records
    // its own `form_ref` here, so an inner original is a candidate too;
    // once the outer original is proven dead the sweep stops counting
    // references out of it, which is what frees the inner one on the
    // next pass. The chain of resource dictionaries between them is
    // recorded above for the same reason: an indirect `/XObject` map
    // left behind would keep the inner original alive on its own.
    displaced.insert(form_ref);
    // Inner originals are also listed on their own, because the cascade
    // is not the only outcome: a page that was not redacted can draw an
    // inner Form directly, which retains it while the outer original
    // around it is collected. Reporting only the outer one would then
    // report nothing at all about a retained original.
    if depth > 0 {
        nested_originals.push(form_ref);
    }
    Ok((new_ref, glyphs_removed_total))
}

/// Repoint the page's `/XObject` names at the per-page Form copies.
///
/// This inlines both the `/XObject` map and the page's `/Resources`, so
/// like [`rewire_page_xobject`] it strands whatever indirect objects
/// those replaced, and a stranded `/XObject` map still names the
/// ORIGINAL images. It runs before the partial-mask loop on the same
/// page, so without this registration a page carrying both a redacted
/// Form and a partially masked image would leave the mask loop nothing
/// indirect left to record, and the unmasked original would ship.
fn override_page_xobject_refs(
    file: &mut PdfFile,
    page: &mut PageInfo,
    redactions: &[FormRedaction],
    stale: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let existing_xobject: PdfDictionary = match page.resources.get("XObject") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };
    if let Some(PdfValue::Reference(xobjects_ref)) = page.resources.get("XObject") {
        stale.insert(*xobjects_ref);
    }
    let mut new_xobject = existing_xobject;
    for redaction in redactions {
        new_xobject.insert(
            redaction.name.clone(),
            PdfValue::Reference(redaction.new_ref),
        );
    }
    let mut new_resources = page.resources.clone();
    new_resources.insert(
        "XObject".to_string(),
        PdfValue::Dictionary(new_xobject.clone()),
    );

    // Keep the in-memory PageInfo.resources cache in sync with what we
    // write to the page object so any later rewrite (e.g. partial image
    // mask) reads the post-override state instead of a stale snapshot.
    page.resources = new_resources.clone();

    let page_ref = page.page_ref;
    write_page_resources_inline(file, page_ref, new_resources, stale)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{MAX_FORM_REDACTION_DEPTH, redact_form_xobject};
    use pdf_graphics::Matrix;
    use pdf_objects::{ObjectRef, PdfFile, XrefForm};
    use pdf_targets::RedactionMode;

    #[test]
    fn form_redaction_depth_limit_fails_instead_of_leaving_content_untouched() {
        let mut file = PdfFile {
            version: "1.7".to_string(),
            objects: BTreeMap::new(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let mut warnings = Vec::new();
        let mut displaced = BTreeSet::new();
        let mut nested = Vec::new();
        let error = redact_form_xobject(
            &mut file,
            ObjectRef::new(1, 0),
            &BTreeMap::new(),
            &[],
            Matrix::identity(),
            Matrix::identity(),
            RedactionMode::Redact,
            &mut warnings,
            &mut displaced,
            &mut nested,
            MAX_FORM_REDACTION_DEPTH,
        )
        .expect_err("over-depth Form content must never pass through");

        assert!(error.to_string().contains("supported recursion depth"));
        // The depth limit returns before this frame copies anything, so
        // it displaced nothing and proposes nothing. Later failure paths
        // can leave entries behind from recursions that already finished,
        // which is harmless: the apply returns Err and the set is dropped
        // without a sweep, so nothing is ever removed.
        assert!(
            displaced.is_empty() && nested.is_empty(),
            "a Form refused at the depth limit displaced nothing"
        );
        assert!(
            warnings.is_empty(),
            "a hard failure should not be a warning"
        );
    }
}
