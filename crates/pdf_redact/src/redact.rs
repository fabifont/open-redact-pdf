use std::collections::{BTreeMap, BTreeSet};

use pdf_content::{
    Operation, PaintOperator, PathSegment, parse_content_stream, parse_page_contents,
};
use pdf_graphics::{Color, Matrix, Point, Quad, Rect};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfString, PdfValue, decode_stream, flate_encode, serialize_value,
    signatures::{SignatureEntry, SignatureKind, SignatureScan, scan_signatures},
};
use pdf_targets::{
    NormalizedPageTarget, NormalizedRedactionPlan, RedactionMode, UnsupportedImageFallback,
};
use pdf_text::{Glyph, GlyphLocation, analyze_page_text};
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

/// One copy-on-write replacement this apply made, recorded so the
/// sweep's outcome can be reported against the names the caller knows.
struct DisplacedOriginal {
    page_index: usize,
    /// The page resource names that reached the original.
    names: String,
    original_ref: ObjectRef,
    kind: DisplacedKind,
}

/// What kind of object was displaced, which decides what a surviving one
/// still discloses: unmasked pixels for an image, unredacted operations
/// for a Form.
enum DisplacedKind {
    Image,
    Form,
    /// A Form nested inside the one the page named. It answers to no
    /// page resource name of its own, so it is reported by object
    /// number, under the name of the outer Form that reached it.
    NestedForm,
}

/// Report every copy-on-write replacement whose ORIGINAL object survived
/// the sweep, because something the apply did not rewrite still names
/// it: another page that draws the same object, or a `/Resources`
/// dictionary shared with, or inherited from, an ancestor `/Pages` node.
///
/// The sweep is deliberately conservative here. Rewriting or dropping an
/// ancestor's resources would need proof that no other page still reads
/// them, which needs cross-page content analysis this engine does not
/// do, and getting it wrong breaks a page that never asked to be
/// redacted. So the original stays in the file, and the caller is told
/// rather than left to assume it went away: a redaction consumer who
/// does not know the original content is still there cannot decide what
/// to do about it.
fn report_surviving_originals(
    file: &PdfFile,
    displaced: &[DisplacedOriginal],
    warnings: &mut Vec<String>,
) {
    let mut reported: BTreeSet<ObjectRef> = BTreeSet::new();
    for entry in displaced {
        if !file.objects.contains_key(&entry.original_ref) {
            continue;
        }
        if !reported.insert(entry.original_ref) {
            continue;
        }
        let DisplacedOriginal {
            page_index, names, ..
        } = entry;
        warnings.push(match entry.kind {
            DisplacedKind::Image => format!(
                "page {page_index}: image(s) {names}: original image object remains \
                 referenced by shared or inherited resources and is not removed from the file"
            ),
            DisplacedKind::Form => format!(
                "page {page_index}: Form XObject(s) {names}: original Form object remains \
                 referenced by shared or inherited resources and is not removed from the file"
            ),
            DisplacedKind::NestedForm => format!(
                "page {page_index}: Form XObject(s) {names}: a nested Form original \
                 ({} {} R) remains referenced by shared or inherited resources and is not \
                 removed from the file",
                entry.original_ref.object_number, entry.original_ref.generation
            ),
        });
    }
}

/// Check every overlay label and its concrete text frame, so unsupported text
/// or geometry fails the whole apply before any page is mutated.
fn validate_overlay_labels(plan: &NormalizedRedactionPlan) -> PdfResult<()> {
    if let Some(text) = plan.overlay_text.as_deref() {
        crate::overlay_label::encode_overlay_label(text)?;
    }
    for target in &plan.targets {
        if let Some(label) = target.label.as_deref() {
            crate::overlay_label::encode_overlay_label(label)?;
        }
        if target.label.is_some() || plan.overlay_text.is_some() {
            label_frame(target)?;
        }
    }
    Ok(())
}

/// Remove every entry of `candidates` from `file.objects` that no
/// remaining live indirect object references. Reachability is computed
/// over sweeps of `file.objects` plus the trailer.
///
/// Run to a fixpoint rather than in one pass, because one candidate can
/// be reachable only through another: an image's alpha is reached
/// through the image's own dictionary. Whether that reference is live
/// depends on whether the referring image itself survives, and a single
/// pass cannot answer both questions at once. Counting a reference from
/// a dead image would keep a replaced alpha alive; ignoring a reference
/// from a live one would drop the alpha of an image another page still
/// draws.
fn prune_unreferenced_objects(file: &mut PdfFile, candidates: &BTreeSet<ObjectRef>) {
    let mut dead: BTreeSet<ObjectRef> = BTreeSet::new();
    loop {
        let mut still_referenced: BTreeSet<ObjectRef> = BTreeSet::new();
        for (object_ref, object) in &file.objects {
            if dead.contains(object_ref) {
                continue;
            }
            // Collected per object so a self-reference can be discarded:
            // an object pointing at itself is not something else
            // pointing at it.
            let mut from_this: BTreeSet<ObjectRef> = BTreeSet::new();
            match object {
                PdfObject::Value(value) => {
                    collect_referenced_into(value, candidates, &mut from_this)
                }
                PdfObject::Stream(stream) => {
                    for value in stream.dict.values() {
                        collect_referenced_into(value, candidates, &mut from_this);
                    }
                }
            }
            from_this.remove(object_ref);
            still_referenced.append(&mut from_this);
        }
        for value in file.trailer.values() {
            collect_referenced_into(value, candidates, &mut still_referenced);
        }
        let newly_dead: Vec<ObjectRef> = candidates
            .iter()
            .filter(|candidate| !dead.contains(candidate) && !still_referenced.contains(candidate))
            .copied()
            .collect();
        if newly_dead.is_empty() {
            break;
        }
        dead.extend(newly_dead);
    }
    for candidate in &dead {
        file.objects.remove(candidate);
    }
}

fn collect_referenced_into(
    value: &PdfValue,
    candidates: &BTreeSet<ObjectRef>,
    out: &mut BTreeSet<ObjectRef>,
) {
    match value {
        PdfValue::Reference(target) => {
            if candidates.contains(target) {
                out.insert(*target);
            }
        }
        PdfValue::Array(items) => {
            for item in items {
                collect_referenced_into(item, candidates, out);
            }
        }
        PdfValue::Dictionary(dict) => {
            for v in dict.values() {
                collect_referenced_into(v, candidates, out);
            }
        }
        _ => {}
    }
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

fn strip_metadata(file: &mut PdfFile) -> PdfResult<()> {
    // Resolve the Info reference before removing it so we can delete the object
    let info_ref = match file.trailer.get("Info") {
        Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
        _ => None,
    };
    file.trailer.remove("Info");
    if let Some(info_ref) = info_ref {
        file.objects.remove(&info_ref);
    }

    let root_ref = match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        _ => return Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    };

    // Resolve the Metadata stream reference before removing it
    let metadata_ref = file
        .get_dictionary(root_ref)?
        .get("Metadata")
        .and_then(|v| match v {
            PdfValue::Reference(r) => Some(*r),
            _ => None,
        });

    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) = file.get_object_mut(root_ref)? {
        dictionary.remove("Metadata");
    }
    if let Some(metadata_ref) = metadata_ref {
        file.objects.remove(&metadata_ref);
    }
    Ok(())
}

fn strip_attachments(file: &mut PdfFile) -> PdfResult<()> {
    let root_ref = match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => *object_ref,
        _ => return Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    };
    let names_ref = match file.get_dictionary(root_ref)?.get("Names") {
        Some(PdfValue::Reference(names_ref)) => Some(*names_ref),
        _ => None,
    };

    // Collect all object refs reachable from EmbeddedFiles so we can remove them
    let mut refs_to_remove = Vec::new();
    if let Some(names_ref) = names_ref {
        if let Ok(names_dict) = file.get_dictionary(names_ref) {
            if let Some(ef_value) = names_dict.get("EmbeddedFiles").cloned() {
                collect_reachable_refs(
                    file,
                    &ef_value,
                    &mut refs_to_remove,
                    &mut BTreeSet::new(),
                    &[],
                );
            }
        }
    }

    // Remove Names key from the root catalog
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) = file.get_object_mut(root_ref)? {
        dictionary.remove("Names");
    }

    // Also remove EmbeddedFiles from the Names dictionary itself
    if let Some(names_ref) = names_ref {
        if let Ok(PdfObject::Value(PdfValue::Dictionary(names))) = file.get_object_mut(names_ref) {
            names.remove("EmbeddedFiles");
        }
    }

    // Remove all collected attachment objects from the file
    for obj_ref in refs_to_remove {
        file.objects.remove(&obj_ref);
    }
    Ok(())
}

/// Recursively collects all ObjectRefs reachable from a PdfValue tree.
///
/// `skip` names dictionary keys the walk does not descend through, which
/// is how a caller collecting one structure's own objects stops at the
/// entries that point back out at the document (see
/// [`SIGNATURE_OUTWARD_KEYS`]). An empty list walks everything.
fn collect_reachable_refs(
    file: &PdfFile,
    value: &PdfValue,
    refs: &mut Vec<ObjectRef>,
    visited: &mut BTreeSet<ObjectRef>,
    skip: &[&str],
) {
    match value {
        PdfValue::Reference(object_ref) => {
            if visited.insert(*object_ref) {
                refs.push(*object_ref);
                if let Ok(object) = file.get_object(*object_ref) {
                    match object.clone() {
                        PdfObject::Value(v) => {
                            collect_reachable_refs(file, &v, refs, visited, skip);
                        }
                        PdfObject::Stream(s) => {
                            collect_dictionary_refs(file, &s.dict, refs, visited, skip);
                        }
                    }
                }
            }
        }
        PdfValue::Array(items) => {
            for item in items {
                collect_reachable_refs(file, item, refs, visited, skip);
            }
        }
        PdfValue::Dictionary(dict) => collect_dictionary_refs(file, dict, refs, visited, skip),
        _ => {}
    }
}

fn collect_dictionary_refs(
    file: &PdfFile,
    dictionary: &PdfDictionary,
    refs: &mut Vec<ObjectRef>,
    visited: &mut BTreeSet<ObjectRef>,
    skip: &[&str],
) {
    for (key, value) in dictionary {
        if skip.contains(&key.as_str()) {
            continue;
        }
        collect_reachable_refs(file, value, refs, visited, skip);
    }
}

/// Keys that point away from a signature structure rather than into it.
/// A widget's `/P` names the page it sits on and a field's `/Parent` the
/// field above it; a signature reference dictionary's `/Data` names the
/// object the signature was computed over, normally the catalog itself
/// (ISO 32000-1 § 12.8.1). Following any of them would put the
/// document's own structure into the deletion candidate set. The
/// reachability sweep would still refuse to delete anything the trailer
/// reaches, so this is not what keeps the file intact; it is what keeps
/// the candidate set the size of the signature instead of the size of
/// the document.
///
/// The three keys are matched at every dictionary depth of the walk, not
/// only on the widget, field and `/SigRef` dictionaries they were chosen
/// for, so an unrelated `/P` or `/Data` deeper in the structure is also
/// not descended through. That errs toward collecting fewer candidates,
/// which is the safe direction: a candidate that is never collected is
/// simply never deleted.
const SIGNATURE_OUTWARD_KEYS: [&str; 3] = ["P", "Parent", "Data"];

/// Adds everything a signature structure owns, reached from `value`, to
/// the sweep candidate set.
fn collect_signature_candidates(
    file: &PdfFile,
    value: &PdfValue,
    candidates: &mut BTreeSet<ObjectRef>,
) {
    let mut refs = Vec::new();
    collect_reachable_refs(
        file,
        value,
        &mut refs,
        &mut BTreeSet::new(),
        &SIGNATURE_OUTWARD_KEYS,
    );
    candidates.extend(refs);
}

/// Read-only refusal. Fires on the presence of a signature anywhere in
/// the document, never on whether a target overlaps its appearance: an
/// invisible widget and a fieldless `/Perms` signature are no less
/// signed for being ungeometrable.
fn reject_signed_document(scan: &SignatureScan) -> PdfResult<()> {
    let signed_count = scan.signed_count();
    if signed_count == 0 {
        return Ok(());
    }
    Err(PdfError::Unsupported(format!(
        "document carries {signed_count} signed signature field(s) ({}): redaction rewrites \
         every object in the file, so their /ByteRange digests cannot survive; set \
         allowInvalidatingSignatures to strip the signature fields and proceed",
        signed_entry_list(scan)
    )))
}

/// The XFA half of the gate, which the opt-in does not get past. An
/// `/AcroForm /XFA` document keeps its form and signature state in XML
/// this engine does not rewrite, so removing the field tree would leave
/// a document that still presents as signed. Keyed on a *signed* entry,
/// not on any signature field: an XFA form carrying an unsigned
/// placeholder protects nothing, and refusing it would be the same false
/// positive the unsigned-field rule exists to avoid.
fn reject_signed_xfa_document(scan: &SignatureScan) -> PdfResult<()> {
    if !scan.has_xfa || !scan.is_signed() {
        return Ok(());
    }
    Err(PdfError::Unsupported(format!(
        "document carries an /AcroForm /XFA and {} signed signature field(s): XFA form state \
         is XML this engine cannot rewrite, so stripping the field tree would still emit a \
         document that presents as signed",
        scan.signed_count()
    )))
}

/// Names the signed structures for the refusal message. A structure with
/// no `/T` (legal for a field, and unavoidable for a `/Perms` signature
/// that has no field at all) is listed by what it is, so the list never
/// shows an empty slot.
fn signed_entry_list(scan: &SignatureScan) -> String {
    scan.entries
        .iter()
        .filter(|entry| entry.signed)
        .map(describe_signature)
        .collect::<Vec<_>>()
        .join(", ")
}

/// One signature structure, named the way a reader can act on: its
/// fully-qualified field name when it has one, and what it *is* when it
/// has none, which happens for a field carrying no `/T` and always for a
/// `/Perms` signature that has no field at all.
fn describe_signature(entry: &SignatureEntry) -> String {
    match &entry.name {
        Some(name) => name.clone(),
        None => format!("<unnamed {} signature>", kind_label(entry.kind)),
    }
}

/// How a refusal message spells a signature kind. Deliberately a match
/// rather than the derived `Debug`, so the wording of a sentence a user
/// reads is a decision rather than a side effect of a derive.
fn kind_label(kind: SignatureKind) -> &'static str {
    match kind {
        SignatureKind::Approval => "approval",
        SignatureKind::Certification => "certification",
        SignatureKind::DocTimeStamp => "document timestamp",
        SignatureKind::UsageRights => "usage rights",
        SignatureKind::Placeholder => "placeholder",
        SignatureKind::Unsigned => "unsigned",
    }
}

/// Where a dictionary this pass rewrites actually lives: an object of
/// its own, or inline under a key of one. `/AcroForm` and `/Perms` are
/// both legal either way, and a rewrite that handled only one of the two
/// would silently do nothing on the other.
#[derive(Clone, Copy)]
enum DictLocation {
    Object(ObjectRef),
    Inline(ObjectRef, &'static str),
}

fn dict_at(file: &PdfFile, at: DictLocation) -> Option<&PdfDictionary> {
    match at {
        DictLocation::Object(object_ref) => file.get_dictionary(object_ref).ok(),
        DictLocation::Inline(object_ref, key) => file
            .get_dictionary(object_ref)
            .ok()?
            .get(key)?
            .as_dictionary(),
    }
}

fn dict_at_mut(file: &mut PdfFile, at: DictLocation) -> Option<&mut PdfDictionary> {
    let (object_ref, key) = match at {
        DictLocation::Object(object_ref) => (object_ref, None),
        DictLocation::Inline(object_ref, key) => (object_ref, Some(key)),
    };
    let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(object_ref).ok()?
    else {
        return None;
    };
    match key {
        None => Some(dictionary),
        Some(key) => match dictionary.get_mut(key)? {
            PdfValue::Dictionary(inner) => Some(inner),
            _ => None,
        },
    }
}

/// Drops every reference to `target` from the array at `key`, following
/// one level of indirection so a list that is an object of its own is
/// rewritten in place rather than left pointing at a deleted object.
/// A direct array that empties has its key removed; an indirect one is
/// left as an empty array, because the object may be shared and the
/// dictionaries that name it must keep naming something.
///
/// Returns how many entries remain, or `None` when there was no array
/// there to rewrite.
fn remove_ref_from_array(
    file: &mut PdfFile,
    at: DictLocation,
    key: &str,
    target: ObjectRef,
) -> PdfResult<Option<usize>> {
    let (array_ref, entries) = {
        let Some(dictionary) = dict_at(file, at) else {
            return Ok(None);
        };
        match dictionary.get(key) {
            Some(PdfValue::Array(entries)) => (None, entries.clone()),
            Some(PdfValue::Reference(array_ref)) => {
                let array_ref = *array_ref;
                match file.get_value(array_ref) {
                    Ok(PdfValue::Array(entries)) => (Some(array_ref), entries.clone()),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }
    };
    let kept: Vec<PdfValue> = entries
        .into_iter()
        .filter(|entry| !matches!(entry, PdfValue::Reference(entry_ref) if *entry_ref == target))
        .collect();
    let remaining = kept.len();
    match array_ref {
        Some(array_ref) => {
            if let PdfObject::Value(value) = file.get_object_mut(array_ref)? {
                *value = PdfValue::Array(kept);
            }
        }
        None => {
            if let Some(dictionary) = dict_at_mut(file, at) {
                if remaining == 0 {
                    dictionary.remove(key);
                } else {
                    dictionary.insert(key.to_string(), PdfValue::Array(kept));
                }
            }
        }
    }
    Ok(Some(remaining))
}

/// Deletes every candidate the document can no longer reach, by walking
/// forward from the trailer.
///
/// [`prune_unreferenced_objects`] asks the opposite question (does
/// anything still point at this candidate) and that question has one
/// blind spot this pass walks straight into: a signature field's `/Kids`
/// and its widget's `/Parent` point at each other, so once both are
/// unlinked from the form and from the page they keep each other alive
/// and no fixpoint over "is anyone pointing at it" ever includes either.
/// The saved file would then still carry the PKCS#7 blob hanging off the
/// pair, which is the one outcome the strip exists to prevent.
///
/// Reachability from the trailer has no such blind spot, and it keeps
/// the same promise about shared objects: a `/DR` resource dictionary,
/// a `/DA` font, or an `/AP` stream that another annotation still names
/// is still reachable, so it survives. It also correctly ignores an
/// object that is itself already unreachable, which the reverse question
/// would have counted as a live referrer.
fn prune_unreachable_objects(file: &mut PdfFile, candidates: &BTreeSet<ObjectRef>) {
    let mut reachable: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut queue: Vec<ObjectRef> = Vec::new();
    for value in file.trailer.values() {
        push_direct_refs(value, &mut queue);
    }
    while let Some(object_ref) = queue.pop() {
        if !reachable.insert(object_ref) {
            continue;
        }
        match file.objects.get(&object_ref) {
            Some(PdfObject::Value(value)) => push_direct_refs(value, &mut queue),
            Some(PdfObject::Stream(stream)) => {
                for value in stream.dict.values() {
                    push_direct_refs(value, &mut queue);
                }
            }
            None => {}
        }
    }
    for candidate in candidates {
        if !reachable.contains(candidate) {
            file.objects.remove(candidate);
        }
    }
}

fn push_direct_refs(value: &PdfValue, queue: &mut Vec<ObjectRef>) {
    match value {
        PdfValue::Reference(object_ref) => queue.push(*object_ref),
        PdfValue::Array(items) => {
            for item in items {
                push_direct_refs(item, queue);
            }
        }
        PdfValue::Dictionary(dictionary) => {
            for value in dictionary.values() {
                push_direct_refs(value, queue);
            }
        }
        _ => {}
    }
}

fn catalog_ref(file: &PdfFile) -> PdfResult<ObjectRef> {
    match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => Ok(*object_ref),
        _ => Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    }
}

/// Removes every signed structure the scan found: the field subtree, its
/// `/V` dictionary and PKCS#7 blob, its widgets and `/AP` streams,
/// catalog `/Perms /DocMDP` and `/UR3`, catalog `/DSS`, and
/// `/AcroForm /SigFlags`. Unlinks first, then sweeps by reachability so
/// a shared `/DR` resource or `/DA` font is not dragged out with it.
/// Runs before the per-page loop so `remove_annotations` never sees a
/// signature widget.
///
/// Only *signed* entries are stripped. A `/FT /Sig` field that was never
/// signed, and a signing-in-progress reservation, protect nothing, so
/// there is nothing about them to invalidate and the option that names
/// invalidation does not reach them.
///
/// The result is verified before it is returned, and a signature that
/// survived fails the whole apply rather than being reported as removed
/// (see [`verify_signatures_removed`]). That check is the only part of
/// this pass that can fail, and it fails after mutation has begun, so a
/// document refused here may already be partly rewritten.
fn strip_signatures(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    scan: &SignatureScan,
) -> PdfResult<Vec<RemovedSignature>> {
    let catalog_ref = catalog_ref(file)?;
    let acroform_at = scan.acroform_ref.map_or(
        DictLocation::Inline(catalog_ref, "AcroForm"),
        DictLocation::Object,
    );

    let mut removed = Vec::new();
    let mut candidates: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut widgets: BTreeSet<ObjectRef> = BTreeSet::new();

    for entry in scan.entries.iter().filter(|entry| entry.signed) {
        if let Some(value_ref) = entry.value_ref {
            collect_signature_candidates(file, &PdfValue::Reference(value_ref), &mut candidates);
        }
        for widget_ref in &entry.widget_refs {
            widgets.insert(*widget_ref);
            collect_signature_candidates(file, &PdfValue::Reference(*widget_ref), &mut candidates);
        }
        if let Some(field_ref) = entry.field_ref {
            collect_signature_candidates(file, &PdfValue::Reference(field_ref), &mut candidates);
            unlink_field(file, acroform_at, entry, field_ref, &mut candidates)?;
        }
        removed.push(RemovedSignature {
            field_name: entry.name.clone(),
            kind: entry.kind,
            sub_filter: entry.sub_filter.clone(),
            widgets_removed: entry.widget_refs.len(),
        });
    }

    unlink_widgets(file, pages, &widgets)?;
    clear_catalog_signature_entries(file, catalog_ref, &mut candidates)?;
    clear_form_signature_state(
        file,
        catalog_ref,
        scan.acroform_ref,
        acroform_at,
        &mut candidates,
    )?;
    prune_unreachable_objects(file, &candidates);
    verify_signatures_removed(file, scan)?;
    Ok(removed)
}

/// Proves the strip actually happened, and fails the apply when it did
/// not.
///
/// Unlinking and sweeping remove a signature only when nothing the
/// trailer can still reach names it, and this engine does not rewrite
/// every structure a PDF is allowed to point from. A tagged document is
/// the ordinary case: a `/StructTreeRoot` element carrying
/// `/K << /Type /OBJR /Obj <widget> >>` is what an accessibility-aware
/// producer emits for a signature widget, nothing here touches struct
/// trees, so the reference survives, keeps the widget alive, the widget
/// keeps its `/V` alive, and the PKCS#7 blob with the signer's
/// certificate chain ships inside a file whose report says it was
/// removed. Reporting a removal that did not happen is worse than
/// refusing, because a caller who is told the certificate is gone stops
/// looking for it.
///
/// Only each structure's own core references are checked, never the
/// whole candidate set: a `/DR` resource dictionary or an `/AP` stream
/// another field still names is *supposed* to survive, which is what
/// `stripping_a_signature_leaves_the_rest_of_the_form_alone` pins.
///
/// Unlike the phase 1 gates this runs after mutation has begun, so the
/// document can be partly rewritten when it fires. That is the same
/// residual class as an image that only fails once decoded, and the
/// alternative is a report that lies.
fn verify_signatures_removed(file: &PdfFile, scan: &SignatureScan) -> PdfResult<()> {
    for entry in scan.entries.iter().filter(|entry| entry.signed) {
        let survivor = entry
            .field_ref
            .into_iter()
            .chain(entry.value_ref)
            .chain(entry.widget_refs.iter().copied())
            .find(|object_ref| file.objects.contains_key(object_ref));
        if let Some(survivor) = survivor {
            return Err(PdfError::Unsupported(format!(
                "signature {} could not be removed: object {} {} is still reachable from a \
                 part of the document this engine does not rewrite, a structure tree for \
                 example, so stripping it would leave the signature in the saved file while \
                 the report claimed it was gone",
                describe_signature(entry),
                survivor.object_number,
                survivor.generation
            )));
        }
    }
    Ok(())
}

/// Unlinks a field from whatever lists it, and keeps going upward: a
/// parent whose `/Kids` empties is an inheritance carrier with nothing
/// left to inherit to, so it is unlinked in turn. A parent that still
/// has other kids stops the walk, which is what keeps a signed field's
/// unsigned siblings in the form.
fn unlink_field(
    file: &mut PdfFile,
    acroform_at: DictLocation,
    entry: &SignatureEntry,
    field_ref: ObjectRef,
    candidates: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    candidates.insert(field_ref);
    // Unconditionally, before the `/Kids` walk. A field listed in both
    // `/AcroForm /Fields` and a parent's `/Kids` is malformed (ISO
    // 32000-1 § 12.7.3.1) and producers emit it anyway, and unlinking it
    // from only one of the two lists would leave it reachable and so
    // leave its `/V` and its blob in the file. Removing a reference that
    // is not there is a no-op, so this costs the ordinary shape nothing.
    // The scan refuses that document earlier, as a field reachable
    // twice, which is why no test drives this line: it is depth, so a
    // later loosening of the scan cannot silently open the hole.
    remove_ref_from_array(file, acroform_at, "Fields", field_ref)?;
    // The scan's parent is authoritative for the first hop: it is the
    // field that actually listed this one in its `/Kids`, which a
    // `/Parent` back-reference is only supposed to agree with.
    let Some(mut parent) = entry.parent_ref else {
        return Ok(());
    };
    let mut child = field_ref;
    let mut seen: BTreeSet<ObjectRef> = BTreeSet::new();
    loop {
        // A `/Parent` chain that loops is not something to walk forever;
        // the field is already unlinked from the node below, so stopping
        // here leaves no dangling reference.
        if !seen.insert(parent) {
            return Ok(());
        }
        match remove_ref_from_array(file, DictLocation::Object(parent), "Kids", child)? {
            // Other kids remain, so the parent is a live field that has
            // simply lost a signed child, and the walk stops here.
            Some(remaining) if remaining > 0 => return Ok(()),
            // Its `/Kids` just emptied: an inheritance carrier with
            // nothing left to inherit to, so it goes up with the field.
            Some(_) => {}
            // No `/Kids` array at the parent at all. The scan sets
            // `parent_ref` only for a field it reached *through* a
            // parent's `/Kids`, so this cannot happen; if it ever did,
            // the parent never listed the child and unlinking it would
            // destroy a node this signature does not own.
            None => return Ok(()),
        }
        candidates.insert(parent);
        child = parent;
        match field_parent(file, parent) {
            Some(grandparent) => parent = grandparent,
            None => {
                remove_ref_from_array(file, acroform_at, "Fields", child)?;
                return Ok(());
            }
        }
    }
}

fn field_parent(file: &PdfFile, field_ref: ObjectRef) -> Option<ObjectRef> {
    match file.get_dictionary(field_ref).ok()?.get("Parent") {
        Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
        _ => None,
    }
}

/// Drops every signature widget from the page dictionaries that list it
/// and from the matching [`PageInfo::annotation_refs`]. Both halves
/// matter: the page dictionary is what the writer emits, and
/// `annotation_refs` is what `remove_annotations` reads, so a widget
/// removed from both is one the annotation sweep can no longer see and
/// therefore cannot count a second time.
fn unlink_widgets(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    widgets: &BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    if widgets.is_empty() {
        return Ok(());
    }
    for page in pages.iter_mut() {
        let doomed: Vec<ObjectRef> = page
            .annotation_refs
            .iter()
            .copied()
            .filter(|annotation_ref| widgets.contains(annotation_ref))
            .collect();
        if doomed.is_empty() {
            continue;
        }
        page.annotation_refs
            .retain(|annotation_ref| !widgets.contains(annotation_ref));
        for widget_ref in doomed {
            remove_ref_from_array(
                file,
                DictLocation::Object(page.page_ref),
                "Annots",
                widget_ref,
            )?;
        }
    }
    Ok(())
}

/// Clears the two signature structures that hang off the catalog rather
/// than off the form: `/Perms`, whose `/DocMDP` and `/UR3` are signature
/// dictionaries by definition, and `/DSS`, the validation store holding
/// the signers' certificates and revocation data (ISO 32000-2 § 12.8.4.3).
/// Neither is reachable from `/AcroForm`, so a strip that walked only the
/// field tree would leave both in the file.
fn clear_catalog_signature_entries(
    file: &mut PdfFile,
    catalog_ref: ObjectRef,
    candidates: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let (perms_ref, has_perms, dss_value) = {
        let catalog = file.get_dictionary(catalog_ref)?;
        (
            match catalog.get("Perms") {
                Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
                _ => None,
            },
            catalog.contains_key("Perms"),
            catalog.get("DSS").cloned(),
        )
    };

    if let Some(dss_value) = dss_value {
        collect_signature_candidates(file, &dss_value, candidates);
        remove_catalog_key(file, catalog_ref, "DSS")?;
    }

    if !has_perms {
        return Ok(());
    }
    let perms_at = perms_ref.map_or(
        DictLocation::Inline(catalog_ref, "Perms"),
        DictLocation::Object,
    );
    let named: Vec<PdfValue> = dict_at(file, perms_at)
        .map(|perms| {
            ["DocMDP", "UR3"]
                .iter()
                .filter_map(|key| perms.get(*key).cloned())
                .collect()
        })
        .unwrap_or_default();
    for value in &named {
        collect_signature_candidates(file, value, candidates);
    }
    let emptied = match dict_at_mut(file, perms_at) {
        Some(perms) => {
            perms.remove("DocMDP");
            perms.remove("UR3");
            perms.is_empty()
        }
        None => false,
    };
    if emptied {
        remove_catalog_key(file, catalog_ref, "Perms")?;
        candidates.extend(perms_ref);
    }
    Ok(())
}

/// Clears the form's signature state: `/SigFlags` always, and the whole
/// `/AcroForm` when stripping the signed fields left `/Fields` empty. A
/// form with no fields is a shell whose only remaining content was the
/// flag saying the document had been signed.
fn clear_form_signature_state(
    file: &mut PdfFile,
    catalog_ref: ObjectRef,
    acroform_ref: Option<ObjectRef>,
    acroform_at: DictLocation,
    candidates: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let (fields_empty, fields_ref) = {
        let Some(acroform) = dict_at(file, acroform_at) else {
            return Ok(());
        };
        let fields = acroform.get("Fields");
        (
            fields.is_none_or(|value| {
                file.resolve(value)
                    .ok()
                    .and_then(PdfValue::as_array)
                    .is_none_or(<[PdfValue]>::is_empty)
            }),
            match fields {
                Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
                _ => None,
            },
        )
    };

    if fields_empty {
        remove_catalog_key(file, catalog_ref, "AcroForm")?;
        candidates.extend(acroform_ref);
        candidates.extend(fields_ref);
    } else if let Some(acroform) = dict_at_mut(file, acroform_at) {
        acroform.remove("SigFlags");
    }
    Ok(())
}

fn remove_catalog_key(file: &mut PdfFile, catalog_ref: ObjectRef, key: &str) -> PdfResult<()> {
    if let PdfObject::Value(PdfValue::Dictionary(catalog)) = file.get_object_mut(catalog_ref)? {
        catalog.remove(key);
    }
    Ok(())
}

/// One image stream and everything a single page asks of it: the pixel
/// rectangles to mask, the resource names that reach it, and the sweep
/// candidate set every original the masker replaces is recorded into.
struct MaskGroup<'a> {
    original_ref: ObjectRef,
    pixel_rects: &'a [crate::image_mask::ImagePixelRect],
    xobject_names: &'a BTreeSet<String>,
    /// Refs the later [`prune_unreferenced_objects`] sweep should
    /// consider: the base image, every alpha stream hanging off it, and
    /// the resource dictionaries the rewire cloned past. The alpha refs
    /// are recorded even when the group fails, because the sweep only
    /// drops what nothing references, and an alpha whose base was
    /// removed entirely is an orphan that still carries the redacted
    /// shape.
    cowed_originals: &'a mut BTreeSet<ObjectRef>,
}

/// Fully opaque alpha is the alpha image's own maximum sample, inverse
/// mapped through its own `/Decode`, which is exactly what a white fill
/// produces through the same pipeline the base image masks with. Under
/// `/Decode [1 0]` that stored sample is 0, and a naive max would make
/// the region fully transparent instead.
const OPAQUE_ALPHA: Color = Color {
    r: 255,
    g: 255,
    b: 255,
};

/// Route every alpha failure to the caller's fallback. Masking the base
/// while leaving the alpha untouched is the disclosure this path exists
/// to prevent, so the whole image group is dropped instead: an alpha the
/// engine cannot read is a reason to remove the image, never a reason to
/// abandon the rest of the apply.
fn unsupported_alpha(err: PdfError) -> PdfError {
    PdfError::Unsupported(format!("image alpha channel: {err}"))
}

/// Rescale a base-image pixel rect onto another grid, rounding OUTWARD
/// (floor the min corner, ceil the max corner) so no translucent fringe
/// survives around the redaction. Clamped to the target grid, minimum
/// one pixel.
fn rescale_rect(
    rect: crate::image_mask::ImagePixelRect,
    from: (u32, u32),
    to: (u32, u32),
) -> crate::image_mask::ImagePixelRect {
    let (x, w) = rescale_span(rect.x, rect.w, from.0, to.0);
    let (y, h) = rescale_span(rect.y, rect.h, from.1, to.1);
    crate::image_mask::ImagePixelRect { x, y, w, h }
}

/// One axis of [`rescale_rect`], as a (start, length) pair.
fn rescale_span(start: u32, length: u32, from: u32, to: u32) -> (u32, u32) {
    if to == 0 {
        return (0, 0);
    }
    if from == 0 {
        // A zero-extent source says nothing about which part of the
        // target the redaction covers, so cover all of it rather than
        // guess a sub-range. Unreachable through the resolver, which
        // rejects a zero /Width or /Height.
        return (0, to);
    }
    let ratio = f64::from(to) / f64::from(from);
    let lo = (f64::from(start) * ratio).floor().clamp(0.0, f64::from(to)) as u32;
    let hi = (f64::from(start.saturating_add(length)) * ratio)
        .ceil()
        .clamp(0.0, f64::from(to)) as u32;
    // Keep the span inside the grid and never let the floor / ceil pair
    // collapse: a redaction that maps to no pixels at all would leave
    // the alpha of the covered region exactly as it was.
    let lo = lo.min(to - 1);
    (lo, hi.max(lo + 1) - lo)
}

/// Resolve the alpha stream at `alpha_ref` and take every support
/// decision its rewrite depends on that dictionaries alone can answer.
/// Nothing is decoded and nothing is written, so this is the piece the
/// pre-flight can run ahead of the apply, and sharing it is what keeps
/// the two from disagreeing about which alphas are maskable.
fn resolve_supported_alpha(
    file: &PdfFile,
    alpha_ref: ObjectRef,
) -> PdfResult<(PdfStream, crate::image_spec::ImageSpec)> {
    let stream = match file.get_object(alpha_ref)? {
        PdfObject::Stream(stream) => stream.clone(),
        _ => {
            return Err(PdfError::Corrupt(format!(
                "image alpha {} {} did not resolve to a stream",
                alpha_ref.object_number, alpha_ref.generation
            )));
        }
    };
    let spec = crate::image_spec::resolve_alpha_spec(file, &stream.dict)?;
    // An alpha stream may not carry an alpha of its own (PDF 32000-1
    // 8.9.5.4). One that does would ride into the copy-on-write copy
    // untouched, which is the leak this whole path exists to close, so
    // the image falls back rather than being masked around it.
    if spec.smask.is_some() || spec.mask.is_some() {
        return Err(PdfError::Unsupported(
            "alpha stream carries an alpha channel of its own".to_string(),
        ));
    }
    crate::image_spec::check_mask_support(&spec)?;
    check_decode_parms_support(&stream.dict, &spec)?;
    Ok((stream, spec))
}

/// The two `/DecodeParms` shapes `decode_stream` refuses, asked of the
/// dictionary instead of the decoded bytes. Both are answerable before
/// anything moves, so leaving them to the decode is what turns a
/// refusal into a half-redacted document:
///
/// - the per-filter array spelling, which the decoder does not thread
///   through a chain (`pdf_objects::stream`);
/// - a TIFF predictor at any depth but 8, which is exactly the pairing a
///   1, 2 or 4 bpc image invites now that the packed path masks those.
///
/// Only the packed path is asked: the `DCTDecode` path reads the raw
/// stream bytes rather than decoding through the filter chain, so the
/// same entries never reach a predictor there and refusing them would
/// cost an image the apply can in fact mask.
///
/// Every read here is deliberately unresolved, because `decode_stream`
/// reads them the same way. A shape neither branch recognises is left
/// alone: on the Flate and LZW paths those are `Corrupt` and abort under
/// both policies, while the CCITT decoder reports its own parameter
/// refusals as `Unsupported` mid-apply. Mirroring every one of those
/// refusals here would mean duplicating the decoder's parameter logic
/// line for line; this gate carries only the two shapes a scan is
/// likely to hit, and the rustdoc on `preflight_image_support` names
/// the remainder.
fn check_decode_parms_support(
    dict: &PdfDictionary,
    spec: &crate::image_spec::ImageSpec,
) -> PdfResult<()> {
    if !matches!(
        crate::image_spec::classify_mask_path(spec),
        Some(crate::image_spec::MaskPath::Packed)
    ) {
        return Ok(());
    }
    match dict.get("DecodeParms") {
        Some(PdfValue::Array(_)) => Err(PdfError::Unsupported(
            "Image XObject per-filter /DecodeParms arrays are not supported".to_string(),
        )),
        Some(PdfValue::Dictionary(parms)) => {
            let predictor = parms
                .get("Predictor")
                .and_then(PdfValue::as_integer)
                .unwrap_or(1);
            let bpc = parms
                .get("BitsPerComponent")
                .and_then(PdfValue::as_integer)
                .unwrap_or(8);
            if predictor == 2 && bpc != 8 {
                return Err(PdfError::Unsupported(format!(
                    "Image XObject TIFF predictor with /DecodeParms /BitsPerComponent {bpc} is \
                     not supported (only 8)"
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The stencil stream an image's `/Mask` names, if it names one. A
/// colour-key array is not one: it is dropped from the masked copy
/// rather than rewritten, so it reads as absent here. Anything else is a
/// `/Mask` the spec does not describe.
fn stencil_mask_ref(mask: &Option<PdfValue>) -> PdfResult<Option<ObjectRef>> {
    match mask {
        None | Some(PdfValue::Array(_)) => Ok(None),
        Some(PdfValue::Reference(stencil_ref)) => Ok(Some(*stencil_ref)),
        Some(other) => Err(PdfError::Corrupt(format!(
            "Image /Mask is neither a stencil reference nor a colour-key array: {other:?}"
        ))),
    }
}

/// Every support decision the partial-mask path takes from dictionaries
/// alone: the base image's own spec, the `/DecodeParms` shapes the
/// decoder refuses, and the same pair of questions for each alpha stream
/// hanging off it, in the order the rewrite would meet them. Nothing is
/// decoded, so the pre-flight can ask this question of a page before a
/// single byte of the document has moved.
fn check_partial_mask_support(
    file: &PdfFile,
    resources: &PdfDictionary,
    dict: &PdfDictionary,
) -> PdfResult<()> {
    let spec = crate::image_spec::resolve_image_spec(file, resources, dict)?;
    crate::image_spec::check_mask_support(&spec)?;
    check_decode_parms_support(dict, &spec)?;
    if let Some(smask_ref) = spec.smask {
        resolve_supported_alpha(file, smask_ref).map_err(unsupported_alpha)?;
    }
    if let Some(stencil_ref) = stencil_mask_ref(&spec.mask)? {
        resolve_supported_alpha(file, stencil_ref).map_err(unsupported_alpha)?;
    }
    Ok(())
}

/// Copy-on-write body for the alpha image at `alpha_ref`: decode it,
/// paint `pixel_rects` (given on the base image's grid, rescaled onto
/// the alpha's own grid) with `fill`, and hand back the rewritten
/// stream.
///
/// Nothing is inserted and nothing is rewired here, so an alpha the
/// engine cannot decode fails while the document is still untouched and
/// the caller can fall back cleanly.
fn mask_alpha_stream(
    file: &PdfFile,
    alpha_ref: ObjectRef,
    base_dims: (u32, u32),
    pixel_rects: &[crate::image_mask::ImagePixelRect],
    fill: Color,
) -> PdfResult<PdfStream> {
    let (stream, spec) = resolve_supported_alpha(file, alpha_ref)?;
    let rects: Vec<crate::image_mask::ImagePixelRect> = pixel_rects
        .iter()
        .map(|rect| rescale_rect(*rect, base_dims, (spec.width, spec.height)))
        .collect();
    let masked = crate::image_mask::mask_image_region_multi(&stream, &spec, &rects, fill)?;
    if masked.palette_note.is_some() {
        // Only an Indexed alpha can land here, which is malformed to
        // begin with. An alpha written to the nearest palette entry
        // instead of the value asked for is not the value asked for, and
        // "nearly opaque" over a redaction is a translucent fringe.
        return Err(PdfError::Unsupported(
            "alpha samples could not be written exactly".to_string(),
        ));
    }
    Ok(PdfStream {
        dict: masked.new_dict,
        data: masked.new_data,
    })
}

/// Removes the underlying stream objects for neutralized XObjects.
/// Apply a group of partial-mask requests that all target the same
/// underlying image stream. Decodes the original once, paints every
/// pixel rectangle, re-encodes once, allocates one COW image, and
/// repoints every involved XObject name on this page at the new ref.
/// Returns [`PdfError::Unsupported`] when the image's format is
/// outside the supported subset; the caller falls back to
/// whole-invocation drop for every name in the group.
///
/// A mask that could not write the fill colour exactly (an Indexed image
/// whose palette was already full) still succeeds, but says so through
/// `warnings`: the covered pixels are gone either way, and the shade
/// they were replaced with is the caller's to know.
///
/// An image's alpha is masked alongside its colour. `/SMask` and a
/// stencil `/Mask` are copy-on-written the same way the base image is
/// and rewritten over the same region, because an image whose
/// information lives in its alpha (a signature composited as a flat
/// colour plus a shape-carrying `/SMask`) is not redacted at all by a
/// colour-only mask. A colour-key `/Mask` array is dropped instead:
/// it hides pixels by sample value, so a range that happens to cover the
/// fill would turn the painted block itself invisible.
///
/// Every fallible step runs before the first insertion, so an alpha the
/// engine cannot read leaves the document exactly as it found it and the
/// caller falls back to dropping the whole group.
///
/// Any support decision added here that a dictionary alone can answer
/// belongs in [`check_partial_mask_support`] as well: the pre-flight
/// promises the same verdict this path reaches, and a check only one
/// side knows about is the drift that promise cannot survive.
fn apply_partial_masks_for_image(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    group: MaskGroup<'_>,
    fill_color: Color,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    let MaskGroup {
        original_ref,
        pixel_rects,
        xobject_names,
        cowed_originals,
    } = group;
    let stream = match file.get_object(original_ref)? {
        PdfObject::Stream(stream) => stream.clone(),
        _ => {
            return Err(PdfError::Corrupt(format!(
                "Image XObject {} {} did not resolve to a stream",
                original_ref.object_number, original_ref.generation
            )));
        }
    };
    // Cloned because the spec is resolved against `file` while `pages`
    // is still borrowed mutably for the rewiring below.
    let resources = pages[page_index].resources.clone();
    let spec = crate::image_spec::resolve_image_spec(file, &resources, &stream.dict)?;

    // Offer the alpha streams to the sweep before anything can fail. The
    // sweep drops only what nothing references, so on the failure path
    // this is what keeps a dropped image from leaving its alpha behind.
    if let Some(smask_ref) = spec.smask {
        cowed_originals.insert(smask_ref);
    }
    if let Some(PdfValue::Reference(stencil_ref)) = spec.mask {
        cowed_originals.insert(stencil_ref);
    }

    let mut masked =
        crate::image_mask::mask_image_region_multi(&stream, &spec, pixel_rects, fill_color)?;
    let base_dims = (spec.width, spec.height);
    let name_list = xobject_names.iter().cloned().collect::<Vec<_>>().join(", ");

    // Alpha rewrites, still computed against an untouched document.
    let smask_cow = spec
        .smask
        .map(|smask_ref| {
            mask_alpha_stream(file, smask_ref, base_dims, pixel_rects, OPAQUE_ALPHA)
                .map(|stream| (smask_ref, stream))
                .map_err(unsupported_alpha)
        })
        .transpose()?;
    // A stencil sample of 0 means "paint" under the default `/Decode
    // [0 1]`, so a black fill makes the base's masked block visible over
    // the region and destroys the shape the stencil carried. The decode
    // inversion handles a `/Decode [1 0]` stencil.
    let stencil_cow = match stencil_mask_ref(&spec.mask)? {
        None => None,
        Some(stencil_ref) => Some((
            stencil_ref,
            mask_alpha_stream(file, stencil_ref, base_dims, pixel_rects, Color::BLACK)
                .map_err(unsupported_alpha)?,
        )),
    };
    let drop_color_key = matches!(spec.mask, Some(PdfValue::Array(_)));

    // Everything below mutates.
    if let Some(note) = &masked.palette_note {
        warnings.push(format!("page {page_index}: image(s) {name_list}: {note}"));
    }
    if drop_color_key {
        masked.new_dict.remove("Mask");
        warnings.push(format!(
            "page {page_index}: image(s) {name_list}: colour-key /Mask dropped from the masked copy"
        ));
    }
    for (key, cow) in [("SMask", smask_cow), ("Mask", stencil_cow)] {
        let Some((old_ref, alpha_stream)) = cow else {
            continue;
        };
        let alpha_ref = file.allocate_object_ref();
        file.objects
            .insert(alpha_ref, PdfObject::Stream(alpha_stream));
        masked
            .new_dict
            .insert(key.to_string(), PdfValue::Reference(alpha_ref));
        cowed_originals.insert(old_ref);
    }
    let new_stream = PdfStream {
        dict: masked.new_dict,
        data: masked.new_data,
    };
    let new_ref = file.allocate_object_ref();
    file.objects.insert(new_ref, PdfObject::Stream(new_stream));

    // Repoint every page-resource name that mapped to this original
    // image at the single COW copy.
    for name in xobject_names {
        rewire_page_xobject(file, pages, page_index, name, new_ref, cowed_originals)?;
    }
    cowed_originals.insert(original_ref);
    Ok(())
}

/// Replace the page's `Resources.XObject[name]` with a fresh reference,
/// cloning intermediate dictionaries so other pages that share the same
/// resources stay pointing at the original image. Updates both the
/// in-memory `PageInfo.resources` cache AND the page object in
/// `file.objects` so the writer picks up the new reference.
///
/// Cloning leaves the dictionaries it replaced behind, and the writer
/// emits every object the file holds whether or not anything still
/// reaches it. A stale `/XObject` dictionary still names the ORIGINAL
/// image, so leaving it in place both keeps the sweep from collecting
/// that image and ships its unmasked pixels in the saved bytes. Every
/// ref this call replaced therefore goes into `stale`, which is the same
/// candidate set the images use: the sweep drops only what nothing
/// references, so a dictionary another page genuinely shares survives
/// and correctly keeps its image alive with it.
fn rewire_page_xobject(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    name: &str,
    new_ref: ObjectRef,
    stale: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    let resources_value = pages[page_index]
        .resources
        .get("XObject")
        .cloned()
        .ok_or_else(|| {
            PdfError::Corrupt(
                "page resources missing /XObject when applying partial image mask".to_string(),
            )
        })?;
    let xobjects_ref = match resources_value {
        PdfValue::Reference(reference) => Some(reference),
        PdfValue::Dictionary(_) => None,
        _ => {
            return Err(PdfError::Corrupt(
                "page Resources.XObject is not a dict or reference".to_string(),
            ));
        }
    };

    if let Some(xobjects_ref) = xobjects_ref {
        // Indirect XObject dict: clone and update.
        let mut dict = match file.get_object(xobjects_ref)? {
            PdfObject::Value(PdfValue::Dictionary(dict)) => dict.clone(),
            _ => {
                return Err(PdfError::Corrupt(
                    "page Resources.XObject reference does not point at a dictionary".to_string(),
                ));
            }
        };
        dict.insert(name.to_string(), PdfValue::Reference(new_ref));
        let new_xobjects_ref = file.allocate_object_ref();
        file.objects.insert(
            new_xobjects_ref,
            PdfObject::Value(PdfValue::Dictionary(dict)),
        );
        pages[page_index]
            .resources
            .insert("XObject".to_string(), PdfValue::Reference(new_xobjects_ref));
        stale.insert(xobjects_ref);
    } else if let Some(PdfValue::Dictionary(dict)) = pages[page_index].resources.get_mut("XObject")
    {
        dict.insert(name.to_string(), PdfValue::Reference(new_ref));
    }

    // Mirror the change into the page object's /Resources so the
    // writer emits the updated XObject pointer.
    let page_ref = pages[page_index].page_ref;
    let updated_resources = pages[page_index].resources.clone();
    write_page_resources_inline(file, page_ref, updated_resources, stale)
}

/// Write `resources` into the page object as a direct dictionary,
/// recording an indirect `/Resources` object the write displaces.
///
/// The page now carries its own copy, so the object it used to point at
/// is stranded, and a stranded `/Resources` still names every resource
/// dictionary it held. Left in the file that keeps an original image
/// reachable, and the writer emits every object it holds whether or not
/// anything reads it. Recording the ref only proposes it to the sweep,
/// which drops what nothing references, so a `/Resources` object another
/// page or an ancestor `/Pages` node still names survives untouched.
fn write_page_resources_inline(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    resources: PdfDictionary,
    stale: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    match file.get_object_mut(page_ref)? {
        PdfObject::Value(PdfValue::Dictionary(page_dict)) => {
            if let Some(PdfValue::Reference(resources_ref)) = page_dict.get("Resources") {
                stale.insert(*resources_ref);
            }
            page_dict.insert("Resources".to_string(), PdfValue::Dictionary(resources));
            Ok(())
        }
        _ => Err(PdfError::Corrupt(format!(
            "page {} {} is not a dictionary",
            page_ref.object_number, page_ref.generation
        ))),
    }
}

/// Rewrite the `Do` invocation that targets `name` to a no-op `n`.
/// Used when a partial-mask attempt fails (unsupported format) and the
/// caller falls back to whole-invocation neutralization.
fn fallback_image_to_drop(operations: &mut [Operation], name: &str) {
    for op in operations.iter_mut() {
        if op.operator == "Do" {
            if let Some(PdfValue::Name(operand_name)) = op.operands.first() {
                if operand_name == name {
                    op.operator = "n".to_string();
                    op.operands.clear();
                }
            }
        }
    }
}

fn remove_neutralized_xobjects(
    file: &mut PdfFile,
    resources: &PdfDictionary,
    neutralized_names: &[String],
) -> PdfResult<()> {
    if neutralized_names.is_empty() {
        return Ok(());
    }
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(());
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    let refs_to_remove: Vec<ObjectRef> = neutralized_names
        .iter()
        .filter_map(|name| match xobjects.get(name) {
            Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
            _ => None,
        })
        .collect();
    for obj_ref in refs_to_remove {
        file.objects.remove(&obj_ref);
    }
    Ok(())
}

/// Which content stream [`ensure_supported_operators`] is judging. The
/// two differ over exactly one operator, `BI`.
///
/// A page stream round-trips an inline image: the parser captures the
/// whole `BI ... ID ... EI` run verbatim, [`serialize_operations`] emits
/// those bytes back unchanged, and an inline image under a target is
/// refused by name during the image walk.
///
/// A Form stream gets no such promise. A Form is only re-serialized when
/// it has to be rewritten, and that rewrite already refuses every
/// intersecting Image XObject it meets rather than trust the nested
/// resource handling. An inline image inside a Form would round-trip
/// through the same serializer the page path uses, but no test pins
/// that combination and no geometry check guards it there, so it stays
/// out of the Form allowlist: a coverage decision, not a mechanical
/// necessity, and one a future task can lift by pinning the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentScope {
    Page,
    Form,
}

fn ensure_supported_operators(operations: &[Operation], scope: ContentScope) -> PdfResult<()> {
    // PDF § 7.8.2 lets a BX/EX compatibility section enclose operators that
    // a conforming reader may ignore. Within such a section we still require
    // every operator we recognize to be one we can redact safely, but any
    // unrecognized operator is passed through — matching what a viewer does
    // — so a page that is otherwise supported isn't rejected outright.
    let mut compat_depth: u32 = 0;
    for operation in operations {
        let op = operation.operator.as_str();
        if op == "BX" {
            compat_depth = compat_depth.saturating_add(1);
            continue;
        }
        if op == "EX" {
            compat_depth = compat_depth.saturating_sub(1);
            continue;
        }
        let supported = matches!(
            op,
            // Graphics state
            "q" | "Q" | "cm" | "gs" | "w" | "J" | "j" | "M" | "d" | "ri" | "i"
            // Text state & operators
            | "BT" | "ET" | "Tf" | "Tm" | "Td" | "TD" | "T*"
            | "Tc" | "Tw" | "TL" | "Ts" | "Tz" | "Tr"
            | "Tj" | "TJ" | "'" | "\""
            // Path construction
            | "m" | "l" | "c" | "v" | "y" | "h" | "re"
            // Path painting
            | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n"
            // Clipping
            | "W" | "W*"
            // Color (device + general)
            | "rg" | "RG" | "g" | "G" | "k" | "K"
            | "cs" | "CS" | "sc" | "SC" | "scn" | "SCN"
            // XObjects
            | "Do"
            // Marked content (safe passthrough)
            | "BMC" | "BDC" | "EMC" | "MP" | "DP"
        ) || (op == "BI" && scope == ContentScope::Page);
        if !supported && compat_depth == 0 {
            return Err(PdfError::Unsupported(format!(
                "operator {} is not supported on redacted pages",
                operation.operator
            )));
        }
    }
    Ok(())
}

fn load_xobjects(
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
enum XObjectKind {
    Image {
        object_ref: ObjectRef,
        dict: PdfDictionary,
    },
    Form {
        bbox: Rect,
        matrix: Matrix,
    },
}

type GlyphRemovalMap = BTreeMap<usize, Vec<GlyphByteRef>>;

#[derive(Debug, Clone, Copy)]
struct GlyphByteRef {
    operand_index: usize,
    element_index: Option<usize>,
    byte_start: usize,
    byte_end: usize,
    width_units: f64,
}

fn collect_glyph_removals(glyphs: &[Glyph], targets: &[&NormalizedPageTarget]) -> GlyphRemovalMap {
    let mut output: GlyphRemovalMap = BTreeMap::new();
    for glyph in glyphs {
        if targets
            .iter()
            .any(|target| target.intersects_quad(&glyph.quad))
        {
            let entry = output.entry(glyph.operation_index).or_default();
            match glyph.location {
                GlyphLocation::Direct {
                    operand_index,
                    byte_start,
                    byte_end,
                } => entry.push(GlyphByteRef {
                    operand_index,
                    element_index: None,
                    byte_start,
                    byte_end,
                    width_units: glyph.width_units,
                }),
                GlyphLocation::Array {
                    operand_index,
                    element_index,
                    byte_start,
                    byte_end,
                } => entry.push(GlyphByteRef {
                    operand_index,
                    element_index: Some(element_index),
                    byte_start,
                    byte_end,
                    width_units: glyph.width_units,
                }),
            }
        }
    }
    output
}

fn rewrite_text_operations(
    operations: &mut [Operation],
    removals: &GlyphRemovalMap,
    mode: RedactionMode,
    warnings: &mut Vec<String>,
) -> usize {
    let compensate = matches!(mode, RedactionMode::Redact | RedactionMode::Erase);
    let mut removed = 0usize;

    for (operation_index, refs) in removals {
        let Some(operation) = operations.get_mut(*operation_index) else {
            continue;
        };

        // For ' and " operators, kern compensation is not possible (they carry
        // implicit newline / spacing side effects). Fall back to strip.
        let use_compensation = compensate && matches!(operation.operator.as_str(), "Tj" | "TJ");
        if compensate && !use_compensation {
            warnings.push(format!(
                "operator '{}' fell back to strip mode (kern compensation not supported)",
                operation.operator
            ));
        }

        // --- Direct string operators (Tj, ', ") ---
        let direct_refs: Vec<&GlyphByteRef> =
            refs.iter().filter(|e| e.element_index.is_none()).collect();

        if !direct_refs.is_empty() {
            // Group byte indices by operand
            let mut byte_sets = BTreeMap::<usize, BTreeSet<usize>>::new();
            let mut glyph_starts = BTreeMap::<usize, BTreeMap<usize, f64>>::new();
            let mut seen_ranges = BTreeSet::<(usize, usize)>::new();
            for entry in &direct_refs {
                let bytes = byte_sets.entry(entry.operand_index).or_default();
                for i in entry.byte_start..entry.byte_end {
                    bytes.insert(i);
                }
                if use_compensation && seen_ranges.insert((entry.byte_start, entry.byte_end)) {
                    glyph_starts
                        .entry(entry.operand_index)
                        .or_default()
                        .insert(entry.byte_start, entry.width_units);
                }
            }

            for (operand_index, bytes) in &byte_sets {
                if use_compensation {
                    // Build TJ array with kern compensation, convert Tj → TJ
                    if let Some(PdfValue::String(string)) = operation.operands.get(*operand_index) {
                        let starts = glyph_starts.get(operand_index).cloned().unwrap_or_default();
                        let array = build_compensated_array(string, bytes, &starts);
                        removed += bytes.len();
                        operation.operands[*operand_index] = PdfValue::Array(array);
                        operation.operator = "TJ".to_string();
                    }
                } else if let Some(PdfValue::String(string)) =
                    operation.operands.get_mut(*operand_index)
                {
                    removed += remove_bytes_from_string(string, bytes);
                }
            }
        }

        // --- TJ array operators ---
        let array_refs: Vec<&GlyphByteRef> =
            refs.iter().filter(|e| e.element_index.is_some()).collect();

        if !array_refs.is_empty() {
            // Group by (operand_index, element_index)
            let mut element_bytes = BTreeMap::<(usize, usize), BTreeSet<usize>>::new();
            let mut element_glyph_starts = BTreeMap::<(usize, usize), BTreeMap<usize, f64>>::new();
            let mut seen_ranges = BTreeSet::<(usize, usize, usize, usize)>::new();
            for entry in &array_refs {
                let el = entry.element_index.unwrap();
                let bytes = element_bytes.entry((entry.operand_index, el)).or_default();
                for i in entry.byte_start..entry.byte_end {
                    bytes.insert(i);
                }
                if use_compensation
                    && seen_ranges.insert((
                        entry.operand_index,
                        el,
                        entry.byte_start,
                        entry.byte_end,
                    ))
                {
                    element_glyph_starts
                        .entry((entry.operand_index, el))
                        .or_default()
                        .insert(entry.byte_start, entry.width_units);
                }
            }

            if use_compensation {
                // Rebuild the entire TJ array, expanding modified string elements
                // into sub-arrays with kern compensation.
                let affected_operands: BTreeSet<usize> =
                    element_bytes.keys().map(|(op, _)| *op).collect();
                for operand_index in affected_operands {
                    if let Some(PdfValue::Array(items)) =
                        operation.operands.get(operand_index).cloned()
                    {
                        let mut new_array = Vec::new();
                        for (el_index, item) in items.iter().enumerate() {
                            let key = (operand_index, el_index);
                            if let (Some(bytes), PdfValue::String(string)) =
                                (element_bytes.get(&key), item)
                            {
                                let starts =
                                    element_glyph_starts.get(&key).cloned().unwrap_or_default();
                                let sub = build_compensated_array(string, bytes, &starts);
                                removed += bytes.len();
                                new_array.extend(sub);
                            } else {
                                new_array.push(item.clone());
                            }
                        }
                        operation.operands[operand_index] = PdfValue::Array(new_array);
                    }
                }
            } else {
                for ((operand_index, element_index), bytes) in &element_bytes {
                    if let Some(PdfValue::Array(items)) = operation.operands.get_mut(*operand_index)
                    {
                        if let Some(PdfValue::String(string)) = items.get_mut(*element_index) {
                            removed += remove_bytes_from_string(string, bytes);
                        }
                    }
                }
            }
        }
    }
    removed
}

fn count_removed_glyphs(removals: &GlyphRemovalMap) -> usize {
    removals
        .values()
        .map(|entries| {
            entries
                .iter()
                .map(|r| (r.operand_index, r.element_index, r.byte_start, r.byte_end))
                .collect::<BTreeSet<_>>()
                .len()
        })
        .sum()
}

fn remove_bytes_from_string(string: &mut PdfString, bytes: &BTreeSet<usize>) -> usize {
    let original = string.0.len();
    string.0 = string
        .0
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, byte)| (!bytes.contains(&index)).then_some(byte))
        .collect();
    original.saturating_sub(string.0.len())
}

/// Builds a TJ-style array from a string with some bytes removed and kern
/// compensation inserted. `glyph_starts` maps each removed glyph's
/// `byte_start` to its `width_units` (deduped so multi-char glyphs count once).
fn build_compensated_array(
    string: &PdfString,
    removed_indices: &BTreeSet<usize>,
    glyph_starts: &BTreeMap<usize, f64>,
) -> Vec<PdfValue> {
    let mut result: Vec<PdfValue> = Vec::new();
    let mut kept_buf: Vec<u8> = Vec::new();
    let mut kern_accum: f64 = 0.0;
    let mut in_removed = false;

    for (i, &byte) in string.0.iter().enumerate() {
        let is_removed = removed_indices.contains(&i);
        if is_removed {
            if let Some(&width) = glyph_starts.get(&i) {
                kern_accum += width;
            }
        }
        match (in_removed, is_removed) {
            (false, false) => kept_buf.push(byte),
            (false, true) => {
                if !kept_buf.is_empty() {
                    result.push(PdfValue::String(PdfString(std::mem::take(&mut kept_buf))));
                }
                in_removed = true;
            }
            (true, false) => {
                if kern_accum.abs() > 0.01 {
                    result.push(PdfValue::Number(-kern_accum));
                    kern_accum = 0.0;
                }
                in_removed = false;
                kept_buf.push(byte);
            }
            (true, true) => {}
        }
    }

    // Flush trailing state
    if kern_accum.abs() > 0.01 {
        result.push(PdfValue::Number(-kern_accum));
    }
    if !kept_buf.is_empty() {
        result.push(PdfValue::String(PdfString(kept_buf)));
    }

    result
}

fn neutralize_vector_operations(
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
) -> PdfResult<usize> {
    neutralize_vector_operations_with_ctm(operations, targets, page_transform, Matrix::identity())
}

fn neutralize_vector_operations_with_ctm(
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    base_ctm: Matrix,
) -> PdfResult<usize> {
    let mut removed = 0usize;
    let mut ctm = base_ctm;
    let mut ctm_stack = Vec::new();
    let mut stroke_width = 1.0f64;
    let mut path_segments = Vec::<PathSegment>::new();

    for operation in operations.iter_mut() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push((ctm, stroke_width)),
            "Q" => {
                if let Some((saved_ctm, saved_width)) = ctm_stack.pop() {
                    ctm = saved_ctm;
                    stroke_width = saved_width;
                }
            }
            "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
            "w" => stroke_width = operand_number(operation, 0)?,
            "m" => path_segments.push(PathSegment::MoveTo(transform_point_pair(
                &operation.operands,
                0,
                ctm,
                page_transform,
            )?)),
            "l" => path_segments.push(PathSegment::LineTo(transform_point_pair(
                &operation.operands,
                0,
                ctm,
                page_transform,
            )?)),
            "c" => {
                let first = transform_point_pair(&operation.operands, 0, ctm, page_transform)?;
                let second = transform_point_pair(&operation.operands, 2, ctm, page_transform)?;
                let third = transform_point_pair(&operation.operands, 4, ctm, page_transform)?;
                path_segments.push(PathSegment::CurveTo(first, second, third));
            }
            "v" => {
                // v x2 y2 x3 y3: the first control point is the current point;
                // the second control point and endpoint come from the operands.
                let current =
                    current_path_point(&path_segments).unwrap_or(Point { x: 0.0, y: 0.0 });
                let second = transform_point_pair(&operation.operands, 0, ctm, page_transform)?;
                let third = transform_point_pair(&operation.operands, 2, ctm, page_transform)?;
                path_segments.push(PathSegment::CurveTo(current, second, third));
            }
            "y" => {
                // y x1 y1 x3 y3: the second control point is the endpoint.
                let first = transform_point_pair(&operation.operands, 0, ctm, page_transform)?;
                let third = transform_point_pair(&operation.operands, 2, ctm, page_transform)?;
                path_segments.push(PathSegment::CurveTo(first, third, third));
            }
            "h" => path_segments.push(PathSegment::ClosePath),
            "re" => {
                let rect = Rect {
                    x: operand_number(operation, 0)?,
                    y: operand_number(operation, 1)?,
                    width: operand_number(operation, 2)?,
                    height: operand_number(operation, 3)?,
                }
                .normalize();
                let transformed = ctm.transform_rect(rect);
                path_segments.push(PathSegment::Rect(
                    page_transform.transform_rect(transformed),
                ));
            }
            operator if PaintOperator::from_operator(operator).is_some() => {
                if PaintOperator::from_operator(operator) != Some(PaintOperator::NoPaint) {
                    if let Some(bounds) = path_bounds(&path_segments, stroke_width) {
                        if targets.iter().any(|target| target.intersects_rect(&bounds)) {
                            operation.operator = "n".to_string();
                            operation.operands.clear();
                            removed += 1;
                        }
                    }
                }
                path_segments.clear();
            }
            _ => {}
        }
    }

    Ok(removed)
}

/// Outcome of the image-XObject neutralization pass on a single
/// content stream. Whole-image drops use `n` rewriting and the
/// underlying stream is removed by the caller; partial overlaps are
/// recorded as [`PendingImageMask`] entries to be applied via
/// copy-on-write so multi-page-shared images don't leak across pages.
#[derive(Debug, Default)]
struct NeutralizationOutcome {
    /// Names of XObjects whose `Do` was replaced with `n` (full drop).
    neutralized_names: Vec<String>,
    /// Image XObjects whose underlying stream needs to be rewritten in
    /// place with a masked copy (partial overlap).
    partial_masks: Vec<PendingImageMask>,
    /// Count of full-drop replacements.
    removed_count: usize,
    /// Count of full-drop replacements forced by an overlap that could
    /// not be masked (format or geometry outside the supported subset).
    removed_unsupported_count: usize,
    /// Names of the XObjects counted in `removed_unsupported_count`.
    unsupported_names: Vec<String>,
    /// Count of partial-mask rewrites.
    masked_count: usize,
}

#[derive(Debug)]
struct PendingImageMask {
    xobject_name: String,
    original_ref: ObjectRef,
    pixel_rect: crate::image_mask::ImagePixelRect,
}

fn neutralize_image_operations(
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    redacted_form_names: &BTreeSet<String>,
    fill_color: Color,
) -> PdfResult<NeutralizationOutcome> {
    neutralize_image_operations_with_ctm(
        operations,
        targets,
        page_transform,
        xobjects,
        redacted_form_names,
        Matrix::identity(),
        fill_color,
    )
}

#[allow(clippy::too_many_arguments)]
fn neutralize_image_operations_with_ctm(
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    redacted_form_names: &BTreeSet<String>,
    base_ctm: Matrix,
    fill_color: Color,
) -> PdfResult<NeutralizationOutcome> {
    let _ = fill_color; // mask colour is consumed when the partial mask is applied
    let mut outcome = NeutralizationOutcome::default();
    // Recorded during the walk, applied after it: the walk reads the
    // operations it reports on, so it cannot hand them out mutably.
    let mut dropped_ops: Vec<usize> = Vec::new();
    walk_image_invocations(
        operations,
        targets,
        page_transform,
        xobjects,
        base_ctm,
        &mut |event| {
            match event {
                DoEvent::Image {
                    op_index,
                    name,
                    object_ref,
                    overlap,
                    ..
                } => match overlap {
                    ImageOverlap::Full => {
                        outcome.neutralized_names.push(name.to_string());
                        dropped_ops.push(op_index);
                        outcome.removed_count += 1;
                    }
                    ImageOverlap::Unsupported => {
                        outcome.neutralized_names.push(name.to_string());
                        outcome.unsupported_names.push(name.to_string());
                        dropped_ops.push(op_index);
                        outcome.removed_unsupported_count += 1;
                    }
                    ImageOverlap::Partial(pixel_rect) => {
                        outcome.partial_masks.push(PendingImageMask {
                            xobject_name: name.to_string(),
                            original_ref: object_ref,
                            pixel_rect,
                        });
                        outcome.masked_count += 1;
                    }
                },
                // Forms whose content was rewritten by the pre-pass have
                // already been redacted in place, so their Do still points
                // (through the page's updated Resources) at the per-page
                // copy and must be left alone here.
                DoEvent::Form { name, intersects } => {
                    if intersects && !redacted_form_names.contains(name) {
                        return Err(PdfError::Unsupported(
                            "Form XObjects intersecting a redaction target are not supported"
                                .to_string(),
                        ));
                    }
                }
                // An inline image's samples live in the content stream
                // itself, so neither the copy-on-write mask path nor the
                // invocation-level removal reaches them. Dropping the
                // captured operation would remove the image entirely,
                // which over-destroys for a partial overlap, and masking
                // in place would mean re-encoding a payload only the
                // image's own dictionary can describe. Refuse instead.
                DoEvent::InlineImage { intersects, .. } => {
                    if intersects {
                        return Err(PdfError::Unsupported(
                            "inline images intersecting a redaction target are not supported"
                                .to_string(),
                        ));
                    }
                }
                DoEvent::Unknown { name } => return Err(unknown_xobject(name)),
            }
            Ok(())
        },
    )?;
    for op_index in dropped_ops {
        let operation = &mut operations[op_index];
        operation.operator = "n".to_string();
        operation.operands.clear();
    }
    Ok(outcome)
}

/// One resolved `Do` invocation reported by [`walk_image_invocations`].
enum DoEvent<'a> {
    Image {
        op_index: usize,
        name: &'a str,
        object_ref: ObjectRef,
        dict: &'a PdfDictionary,
        overlap: ImageOverlap,
    },
    Form {
        name: &'a str,
        intersects: bool,
    },
    /// An inline image, which paints the unit square under the CTM just
    /// as an Image XObject does but keeps its samples inside the content
    /// stream. It answers to no resource name, so it is reported by the
    /// index of the operation carrying its captured bytes.
    InlineImage {
        op_index: usize,
        intersects: bool,
    },
    Unknown {
        name: &'a str,
    },
}

/// The error a `Do` naming an XObject the resources do not carry earns,
/// wherever it is met.
fn unknown_xobject(name: &str) -> PdfError {
    PdfError::Unsupported(format!("Do operator references unknown XObject /{name}"))
}

/// Walk `operations` tracking `q` / `Q` / `cm`, resolving every `Do`
/// against `xobjects` and computing target overlap for the images that
/// intersect a target. Shared by the mutating neutralizer and the
/// read-only pre-flight, so the two cannot disagree about which
/// invocations are in play or how much of each one a target covers.
///
/// Only an image whose placed quad intersects a target produces an
/// `Image` event: an image nothing targets is not the walk's business.
/// Every Form and every unresolved name is reported as it is met and
/// judged by the visitor, which is where the two callers legitimately
/// differ.
fn walk_image_invocations<'a>(
    operations: &'a [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &'a BTreeMap<String, XObjectKind>,
    base_ctm: Matrix,
    visit: &mut dyn FnMut(DoEvent<'a>) -> PdfResult<()>,
) -> PdfResult<()> {
    let mut ctm = base_ctm;
    let mut ctm_stack = Vec::new();
    for (op_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push(ctm),
            "Q" => ctm = ctm_stack.pop().unwrap_or(Matrix::identity()),
            "cm" => ctm = matrix_from_operands(&operation.operands)?.multiply(ctm),
            "Do" => {
                let name = operand_name(operation, 0)?;
                match xobjects.get(name) {
                    Some(XObjectKind::Image { object_ref, dict }) => {
                        let total_transform = ctm.multiply(page_transform);
                        let image_quad = Rect {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                        }
                        .to_quad()
                        .transform(total_transform);
                        if !targets
                            .iter()
                            .any(|target| target.intersects_quad(&image_quad))
                        {
                            // No overlap — leave the Do intact.
                            continue;
                        }
                        // Whether the overlap is partial or full is
                        // decided by mapping the union of intersecting
                        // target quads back into image-space coordinates.
                        visit(DoEvent::Image {
                            op_index,
                            name,
                            object_ref: *object_ref,
                            dict,
                            overlap: compute_image_pixel_rect(dict, total_transform, targets),
                        })?;
                    }
                    Some(XObjectKind::Form { bbox, matrix }) => {
                        let quad = bbox
                            .to_quad()
                            .transform(matrix.multiply(ctm).multiply(page_transform));
                        visit(DoEvent::Form {
                            name,
                            intersects: targets.iter().any(|target| target.intersects_quad(&quad)),
                        })?;
                    }
                    None => visit(DoEvent::Unknown { name })?,
                }
            }
            // An inline image paints the unit square under the CTM, the
            // same geometry an Image XObject gets, so the intersection
            // test is the same one.
            "BI" => {
                let quad = Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                }
                .to_quad()
                .transform(ctm.multiply(page_transform));
                visit(DoEvent::InlineImage {
                    op_index,
                    intersects: targets.iter().any(|target| target.intersects_quad(&quad)),
                })?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Read-only pass over every targeted page, run before any mutation when
/// the plan's fallback policy is [`UnsupportedImageFallback::Error`].
/// Fails on the first partially overlapped image the mask path cannot
/// rewrite, whether the blocker is the image's own format or that of an
/// alpha channel hanging off it, so a rejected plan leaves the document
/// exactly as it was instead of half redacted.
///
/// Every question asked here is answered from dictionaries alone, which
/// is what lets it run ahead of the apply at all. That is also the limit
/// of what it can promise. These still fail inside the per-page loop,
/// after earlier pages have been written:
///
/// - a blocker only a decode can reveal: a corrupt JPEG, a 16-bit one,
///   an alpha whose samples cannot be written exactly;
/// - a dictionary-level parameter refusal the gate does not mirror: a
///   fax stream whose `/DecodeParms` geometry contradicts the image's
///   own `/Width` or `/Height`, an unrecognised `/Predictor` value, and
///   the rarer fax parameter shapes the decoder itself refuses;
/// - an image intersecting a target inside a Form XObject, refused where
///   it is met by `redact_form_xobject`;
/// - [`ensure_supported_operators`], for an operator outside the
///   supported set and outside a `BX` / `EX` section;
/// - [`analyze_page_text`], for a font or encoding extraction cannot
///   read.
///
/// The last two are not about images at all and are left where they are.
/// The operator check could reuse the contents this pass already parses
/// and is left out only to keep the pass image-scoped; the font check
/// would genuinely mean running text extraction a second time.
///
/// Geometry failures are NOT errors here: an overlap whose pixel rect
/// cannot be computed stays on the removal path whatever the policy says,
/// because there is no image format to opt into or out of.
///
/// An inline image intersecting a target is refused here for the same
/// transactional reason, but note it is not a codec fallback: this pass
/// only runs under [`UnsupportedImageFallback::Error`], and under
/// `Remove` the neutralizer still refuses the same inline image
/// mid-loop. There is no policy under which an intersecting inline image
/// is anything but an error.
fn preflight_image_support(
    file: &PdfFile,
    pages: &[PageInfo],
    page_targets: &BTreeMap<usize, Vec<&NormalizedPageTarget>>,
) -> PdfResult<()> {
    for (page_index, targets) in page_targets {
        let page = pages
            .get(*page_index)
            .ok_or(PdfError::InvalidPageIndex(*page_index))?;
        let parsed = parse_page_contents(file, page)?;
        let xobjects = load_xobjects(file, &page.resources)?;
        walk_image_invocations(
            &parsed.operations,
            targets,
            page.page_box.normalized_transform(),
            &xobjects,
            Matrix::identity(),
            &mut |event| match event {
                DoEvent::Image {
                    name,
                    dict,
                    overlap: ImageOverlap::Partial(_),
                    ..
                } => {
                    check_partial_mask_support(file, &page.resources, dict).map_err(|err| match err
                    {
                        PdfError::Unsupported(reason) => PdfError::Unsupported(format!(
                            "page {page_index}: image /{name}: {reason}"
                        )),
                        other => other,
                    })
                }
                // An unknown XObject fails the neutralizer mid-loop
                // anyway, so failing here only makes the refusal
                // transactional. Same for an intersecting inline image,
                // named by operation index because it answers to no
                // resource name.
                DoEvent::Unknown { name } => Err(unknown_xobject(name)),
                DoEvent::InlineImage {
                    op_index,
                    intersects: true,
                } => Err(PdfError::Unsupported(format!(
                    "page {page_index}: inline image at operation {op_index}: inline images \
                     intersecting a redaction target are not supported"
                ))),
                DoEvent::InlineImage { .. } => Ok(()),
                // A full cover reads no samples, so it is codec-blind. An
                // intersecting Form is redacted on its own path later.
                DoEvent::Image { .. } | DoEvent::Form { .. } => Ok(()),
            },
        )?;
    }
    Ok(())
}

#[derive(Debug)]
enum ImageOverlap {
    Full,
    Partial(crate::image_mask::ImagePixelRect),
    /// Geometry can't be computed (degenerate CTM, unreadable dict).
    /// Caller falls back to whole-invocation neutralization. An overlap
    /// too small to fill a pixel is not one of these: it is widened to a
    /// single pixel and masked.
    Unsupported,
}

fn compute_image_pixel_rect(
    dict: &PdfDictionary,
    total_transform: Matrix,
    targets: &[&NormalizedPageTarget],
) -> ImageOverlap {
    let Some(width) = dict.get("Width").and_then(PdfValue::as_integer) else {
        return ImageOverlap::Unsupported;
    };
    let Some(height) = dict.get("Height").and_then(PdfValue::as_integer) else {
        return ImageOverlap::Unsupported;
    };
    if width <= 0 || height <= 0 {
        return ImageOverlap::Unsupported;
    }
    // The pixel grid is indexed in `u32` and `/Width` is an unbounded
    // `i64` from the parser, so the conversion is checked rather than
    // cast: a positive multiple of 2^32 would truncate to zero, and the
    // one-pixel floor below would then underflow on it. A dimension this
    // pass cannot represent is geometry it cannot compute, which is the
    // same answer the missing and non-positive cases get.
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return ImageOverlap::Unsupported;
    };

    let Some(inverse) = total_transform.inverse() else {
        return ImageOverlap::Unsupported;
    };

    // Aggregate the union of all target hits in unit-square (u, v) space.
    // Targets that don't overlap the image quad are skipped.
    let mut u_min = f64::INFINITY;
    let mut u_max = f64::NEG_INFINITY;
    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;

    let image_quad = Rect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    }
    .to_quad()
    .transform(total_transform);
    let image_rect = image_quad.bounding_rect();

    for target in targets {
        if !target.intersects_quad(&image_quad) {
            continue;
        }
        for quad in &target.quads {
            // Clip target quad to the image bounding rect (page-space
            // AABB), then map all four corners back to (u, v).
            let target_rect = quad.bounding_rect();
            let clipped = match clip_rect(image_rect, target_rect) {
                Some(rect) => rect,
                None => continue,
            };
            for corner in clipped.to_quad().points {
                let p = inverse.transform_point(corner);
                u_min = u_min.min(p.x);
                u_max = u_max.max(p.x);
                v_min = v_min.min(p.y);
                v_max = v_max.max(p.y);
            }
        }
    }

    // Both axes are checked: a mapping that overflows one of them and
    // not the other is still geometry nobody computed, and the widening
    // below would otherwise turn an unset or NaN span into a mask.
    if !u_min.is_finite() || !u_max.is_finite() || !v_min.is_finite() || !v_max.is_finite() {
        return ImageOverlap::Unsupported;
    }

    let u_lo = u_min.clamp(0.0, 1.0);
    let u_hi = u_max.clamp(0.0, 1.0);
    let v_lo = v_min.clamp(0.0, 1.0);
    let v_hi = v_max.clamp(0.0, 1.0);

    // Full cover: target AABB contains the entire unit square. Asked
    // before the span is widened below, so a cover is still recognised
    // as one and reads no samples.
    let full_cover = u_lo <= 1e-6 && u_hi >= 1.0 - 1e-6 && v_lo <= 1e-6 && v_hi >= 1.0 - 1e-6;
    if full_cover {
        return ImageOverlap::Full;
    }

    // A target that intersected the image quad but collapses to a
    // zero-width or zero-height span in unit space still masks a minimal
    // region rather than costing the image its samples. Over-redacting
    // by under a pixel is safe; dropping a whole scan because a target
    // grazed its edge is not, and masking nothing would be a silent
    // non-redaction.
    let u_hi = if u_hi <= u_lo + 1e-9 {
        (u_lo + 1e-9).min(1.0)
    } else {
        u_hi
    };
    let v_hi = if v_hi <= v_lo + 1e-9 {
        (v_lo + 1e-9).min(1.0)
    } else {
        v_hi
    };

    // PDF Y-up → image Y-down: top of image = v=1, bottom = v=0.
    let x_min = (u_lo * width as f64).floor().clamp(0.0, width as f64) as u32;
    let x_max = (u_hi * width as f64).ceil().clamp(0.0, width as f64) as u32;
    let y_min = ((1.0 - v_hi) * height as f64)
        .floor()
        .clamp(0.0, height as f64) as u32;
    let y_max = ((1.0 - v_lo) * height as f64)
        .ceil()
        .clamp(0.0, height as f64) as u32;

    // The same floor is applied to the integer span: a rect that rounds
    // to nothing, including one pinned against the far edge, still
    // covers one pixel. The checked conversion above is what makes
    // `width` and `height` at least 1 here, so the subtraction cannot
    // underflow and every bound stays inside the sample buffer.
    let x_min = x_min.min(width - 1);
    let x_max = x_max.max(x_min + 1).min(width);
    let y_min = y_min.min(height - 1);
    let y_max = y_max.max(y_min + 1).min(height);

    ImageOverlap::Partial(crate::image_mask::ImagePixelRect {
        x: x_min,
        y: y_min,
        w: x_max - x_min,
        h: y_max - y_min,
    })
}

fn clip_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let max_x = a.max_x().min(b.max_x());
    let max_y = a.max_y().min(b.max_y());
    if max_x <= x || max_y <= y {
        return None;
    }
    Some(Rect {
        x,
        y,
        width: max_x - x,
        height: max_y - y,
    })
}

fn remove_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
) -> PdfResult<usize> {
    let mut removed = 0usize;
    let mut retained = Vec::new();
    for annotation_ref in &page.annotation_refs {
        let dict = match file.get_dictionary(*annotation_ref) {
            Ok(dict) => dict,
            Err(PdfError::MissingObject(_)) => {
                // Annotation object missing (shared and already removed, or absent)
                removed += 1;
                continue;
            }
            Err(other) => return Err(other),
        };
        let rect = dict
            .get("Rect")
            .map(parse_rect)
            .transpose()?
            .map(|rect| page_transform.transform_rect(rect));
        let subtype = dict
            .get("Subtype")
            .and_then(PdfValue::as_name)
            .unwrap_or("");
        let intersects = rect
            .map(|rect| targets.iter().any(|target| target.intersects_rect(&rect)))
            // Annotations without a Rect are conservatively treated as intersecting
            // unless they are known-harmless subtypes (Link navigation only).
            .unwrap_or(subtype != "Link");
        let is_attachment = subtype == "FileAttachment";
        if intersects || is_attachment {
            removed += 1;
        } else {
            retained.push(PdfValue::Reference(*annotation_ref));
        }
    }

    if removed > 0 {
        if let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
            file.get_object_mut(page.page_ref)?
        {
            if retained.is_empty() {
                dictionary.remove("Annots");
            } else {
                dictionary.insert("Annots".to_string(), PdfValue::Array(retained));
            }
        }
    }

    Ok(removed)
}

fn write_page_contents_without_removal(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    bytes: Vec<u8>,
) -> PdfResult<()> {
    let page = pages
        .get_mut(page_index)
        .ok_or(PdfError::InvalidPageIndex(page_index))?;

    let content_ref = file.allocate_object_ref();
    let mut dict = PdfDictionary::new();
    // FlateDecode-compress the rewritten content stream so the saved PDF does
    // not bloat with plaintext bytes. If compression fails for any reason,
    // fall back to writing the raw bytes.
    let (data, filter) = match flate_encode(&bytes) {
        Ok(compressed) => (compressed, true),
        Err(_) => (bytes, false),
    };
    if filter {
        dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
    }
    file.insert_object(content_ref, PdfObject::Stream(PdfStream { dict, data }));
    if let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(page.page_ref)?
    {
        dictionary.insert("Contents".to_string(), PdfValue::Reference(content_ref));
    }
    page.content_refs = vec![content_ref];
    Ok(())
}

/// Label painting inputs for one page: the resource name of the overlay
/// font and the plan level text used for targets that carry no label of
/// their own.
struct OverlayParams<'a> {
    font_name: &'a str,
    fallback_text: Option<&'a str>,
}

/// Overlay content stream plus the per-target label outcomes the caller
/// folds into the `ApplyReport`.
struct OverlayStream {
    bytes: Vec<u8>,
    labels_applied: usize,
    clipped_plan_indices: Vec<usize>,
}

/// A local text coordinate frame contained by one concrete target quad.
/// Quad groups choose their largest usable quad so one label never spans a
/// gap between disjoint redaction regions.
#[derive(Debug, Clone, Copy)]
struct LabelFrame {
    quad: Quad,
    origin: Point,
    x_axis: Point,
    y_axis: Point,
    width: f64,
    height: f64,
    area: f64,
}

fn label_frame(target: &NormalizedPageTarget) -> PdfResult<LabelFrame> {
    let mut best: Option<LabelFrame> = None;
    for &quad in &target.quads {
        let [a, b, c, d] = quad.points;
        let ux = b.x - a.x;
        let uy = b.y - a.y;
        let vx = d.x - a.x;
        let vy = d.y - a.y;
        let width = ux.hypot(uy);
        let height = vx.hypot(vy);
        let cross = ux * vy - uy * vx;
        if !width.is_finite()
            || !height.is_finite()
            || width <= 1e-9
            || height <= 1e-9
            || cross <= 1e-9 * width * height
        {
            continue;
        }

        // A PDF text matrix is affine, so a label can be guaranteed to stay
        // inside the target only when the chosen quad is a parallelogram.
        let expected_c = Point {
            x: b.x + d.x - a.x,
            y: b.y + d.y - a.y,
        };
        let tolerance = 1e-6 * width.max(height).max(1.0);
        if (c.x - expected_c.x).hypot(c.y - expected_c.y) > tolerance {
            continue;
        }

        let frame = LabelFrame {
            quad,
            origin: a,
            x_axis: Point {
                x: ux / width,
                y: uy / width,
            },
            y_axis: Point {
                x: vx / height,
                y: vy / height,
            },
            width,
            height,
            area: cross,
        };
        if best.is_none_or(|current| frame.area > current.area) {
            best = Some(frame);
        }
    }

    best.ok_or_else(|| {
        PdfError::UnsupportedOption(
            "overlay labels require at least one non-degenerate parallelogram quad per target"
                .to_string(),
        )
    })
}

fn push_quad_path(output: &mut String, quad: Quad) {
    let [a, b, c, d] = quad.points;
    output.push_str(&format!(
        "{} {} m\n{} {} l\n{} {} l\n{} {} l\nh\n",
        format_number(a.x),
        format_number(a.y),
        format_number(b.x),
        format_number(b.y),
        format_number(c.x),
        format_number(c.y),
        format_number(d.x),
        format_number(d.y)
    ));
}

fn overlay_stream_bytes(
    targets: &[&NormalizedPageTarget],
    color: Color,
    page_transform: Matrix,
    final_ctm: Matrix,
    overlay: Option<OverlayParams>,
) -> PdfResult<OverlayStream> {
    let inverse_page_transform = page_transform.inverse().ok_or_else(|| {
        PdfError::Unsupported(
            "page transform is singular and cannot be used for overlay painting".to_string(),
        )
    })?;
    let inverse_final_ctm = final_ctm.inverse().ok_or_else(|| {
        PdfError::Unsupported(
            "page content leaves a singular CTM, so redaction overlays cannot be painted safely"
                .to_string(),
        )
    })?;
    // Keep all geometry and text in normalized page space, then map that
    // coordinate system back into PDF user space once. Transforming only
    // positions would leave text sideways on pages with /Rotate.
    let overlay_transform = inverse_page_transform.multiply(inverse_final_ctm);
    let red = f64::from(color.r) / 255.0;
    let green = f64::from(color.g) / 255.0;
    let blue = f64::from(color.b) / 255.0;
    let mut output = String::new();
    output.push_str("q\n");
    output.push_str(&format!(
        "{} {} {} {} {} {} cm\n",
        format_number(overlay_transform.a),
        format_number(overlay_transform.b),
        format_number(overlay_transform.c),
        format_number(overlay_transform.d),
        format_number(overlay_transform.e),
        format_number(overlay_transform.f)
    ));
    output.push_str(&format!("{red:.3} {green:.3} {blue:.3} rg\n"));
    for target in targets {
        for quad in &target.quads {
            push_quad_path(&mut output, *quad);
            output.push_str("f\n");
        }
    }

    let mut labels_applied = 0usize;
    let mut clipped_plan_indices = Vec::new();
    if let Some(params) = overlay {
        // Pick a text color that contrasts with the fill: white on dark fills,
        // black on light fills, by comparing perceived brightness.
        let brightness = 0.299 * red + 0.587 * green + 0.114 * blue;
        let (tr, tg, tb) = if brightness < 0.5 {
            (1.0, 1.0, 1.0)
        } else {
            (0.0, 0.0, 0.0)
        };
        output.push_str(&format!("{tr:.3} {tg:.3} {tb:.3} rg\n"));
        for target in targets {
            let Some(label) = target.label.as_deref().or(params.fallback_text) else {
                continue;
            };
            let encoded = crate::overlay_label::encode_overlay_label(label)?;
            let frame = label_frame(target)?;
            let fit =
                crate::overlay_metrics::fit_label_size(&encoded.bytes, frame.width, frame.height);
            if fit.clipped {
                clipped_plan_indices.push(target.plan_index);
            }
            let baseline = Point {
                x: frame.origin.x
                    + frame.x_axis.x * fit.size * 0.25
                    + frame.y_axis.x * fit.baseline_offset,
                y: frame.origin.y
                    + frame.x_axis.y * fit.size * 0.25
                    + frame.y_axis.y * fit.baseline_offset,
            };
            // Clip to the same concrete quad that owns the label. A group
            // never uses its union bounds, so label ink cannot cross a gap
            // and obscure unrelated content.
            output.push_str("q\n");
            push_quad_path(&mut output, frame.quad);
            output.push_str("W n\n");
            output.push_str("BT\n");
            output.push_str(&format!(
                "/{} {} Tf\n",
                params.font_name,
                format_number(fit.size)
            ));
            output.push_str(&format!(
                "{} {} {} {} {} {} Tm\n",
                format_number(frame.x_axis.x),
                format_number(frame.x_axis.y),
                format_number(frame.y_axis.x),
                format_number(frame.y_axis.y),
                format_number(baseline.x),
                format_number(baseline.y)
            ));
            output.push('(');
            output.push_str(&encoded.escaped);
            output.push_str(") Tj\nET\nQ\n");
            labels_applied += 1;
        }
    }

    output.push_str("Q\n");
    Ok(OverlayStream {
        bytes: output.into_bytes(),
        labels_applied,
        clipped_plan_indices,
    })
}

/// Synthetic resource name used for the shared Helvetica font that stamps
/// overlay labels. The leading underscore keeps the name out of the range
/// any real PDF producer is likely to pick for its own fonts.
const OVERLAY_FONT_NAME: &str = "_ORP_Overlay";

fn ensure_overlay_font(file: &mut PdfFile, current: Option<ObjectRef>) -> PdfResult<ObjectRef> {
    if let Some(existing) = current {
        return Ok(existing);
    }
    let mut font_dict = PdfDictionary::new();
    font_dict.insert("Type".to_string(), PdfValue::Name("Font".into()));
    font_dict.insert("Subtype".to_string(), PdfValue::Name("Type1".into()));
    font_dict.insert("BaseFont".to_string(), PdfValue::Name("Helvetica".into()));
    font_dict.insert(
        "Encoding".to_string(),
        PdfValue::Name("WinAnsiEncoding".into()),
    );
    let font_ref = file.allocate_object_ref();
    file.insert_object(font_ref, PdfObject::Value(PdfValue::Dictionary(font_dict)));
    Ok(font_ref)
}

fn register_overlay_font_on_page(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    effective_resources: &PdfDictionary,
    font_ref: ObjectRef,
) -> PdfResult<PdfDictionary> {
    // Start from whatever /Font dict the page already has (direct or
    // inherited), extend it with our synthetic overlay font, and write the
    // result back to the page's Resources as a direct dict. The merged
    // dictionary is returned so the caller can refresh its `PageInfo`
    // snapshot; a stale snapshot would leave later in-memory extraction or
    // re-apply unable to resolve the overlay font name.
    let existing_fonts: PdfDictionary = match effective_resources.get("Font") {
        Some(value) => file.resolve_dict(value).cloned().unwrap_or_default(),
        None => PdfDictionary::new(),
    };
    let mut new_fonts = existing_fonts;
    new_fonts.insert(OVERLAY_FONT_NAME.to_string(), PdfValue::Reference(font_ref));
    let mut new_resources = effective_resources.clone();
    new_resources.insert("Font".to_string(), PdfValue::Dictionary(new_fonts));
    match file.get_object_mut(page_ref)? {
        PdfObject::Value(PdfValue::Dictionary(page_dict)) => {
            page_dict.insert(
                "Resources".to_string(),
                PdfValue::Dictionary(new_resources.clone()),
            );
            Ok(new_resources)
        }
        _ => Err(PdfError::Corrupt(format!(
            "page {} {} is not a dictionary",
            page_ref.object_number, page_ref.generation
        ))),
    }
}

fn serialize_operations(operations: &[Operation]) -> Vec<u8> {
    let mut output: Vec<u8> = Vec::new();
    for operation in operations {
        // An inline image is carried verbatim. `parse_content_stream`
        // captures the whole `BI ... ID ... EI` run as a single opaque
        // operand precisely because its payload is not a PDF string:
        // handing it to `serialize_value` would emit it as a string
        // literal and destroy the image.
        if operation.operator == "BI" {
            if let [PdfValue::String(raw)] = &operation.operands[..] {
                output.extend_from_slice(&raw.0);
                output.push(b'\n');
                continue;
            }
        }
        for operand in &operation.operands {
            output.extend_from_slice(serialize_value(operand).as_bytes());
            output.push(b' ');
        }
        output.extend_from_slice(operation.operator.as_bytes());
        output.push(b'\n');
    }
    output
}

#[derive(Debug, Clone)]
struct FormRedaction {
    name: String,
    /// The Form this copy replaced. Its content stream still carries the
    /// unredacted text and paint, so the caller both proposes it to the
    /// sweep and reports it if the sweep could not collect it.
    original_ref: ObjectRef,
    /// The originals of every Form nested inside this one that the same
    /// rewrite replaced. They carry the same unredacted content and are
    /// retained by the same shapes, but they answer to no page resource
    /// name, so they are reported by object number instead. Kept
    /// separately because an outer original can be collected while an
    /// inner one another page draws directly is not, which would
    /// otherwise leave a retained original with nothing reporting it.
    nested_originals: Vec<ObjectRef>,
    new_ref: ObjectRef,
    glyphs_removed: usize,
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

/// Rejects documents whose default Optional Content configuration marks any
/// OCG as off, which is the path taken unless the caller opts in via
/// `sanitizeHiddenOcgs`. Content inside an off-by-default OCG is not shown to
/// the reader but still lives in the content stream; a user who sees only the
/// visible page cannot select that text as a redaction target, so the engine
/// would silently leave the hidden content in the saved PDF. Erroring up
/// front is the same posture the engine takes for the other silent-leak
/// vectors it refuses: encrypted documents outside the supported handler set,
/// unsupported stream filters and predictors, composite font encodings
/// outside `Identity-H` and the four Unicode-keyed CJK CMaps, Type3 fonts,
/// and unknown operators on a redacted page. Form XObjects that intersect
/// targets are not on that list; they are redacted through a per-page copy.
fn reject_hidden_optional_content(file: &PdfFile) -> PdfResult<()> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(());
    };
    let catalog = match file.get_dictionary(*root_ref) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    let Some(oc_properties_value) = catalog.get("OCProperties") else {
        return Ok(());
    };
    let oc_properties = match file.resolve_dict(oc_properties_value) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    let Some(default_value) = oc_properties.get("D") else {
        return Ok(());
    };
    let default_config = match file.resolve_dict(default_value) {
        Ok(dict) => dict,
        Err(_) => return Ok(()),
    };
    if let Some(off_value) = default_config.get("OFF") {
        let resolved = file.resolve(off_value).unwrap_or(off_value);
        if let Some(entries) = resolved.as_array() {
            if !entries.is_empty() {
                return Err(PdfError::Unsupported(
                    "documents with Optional Content Groups that are off by default are not \
                     supported for redaction: hidden layers may carry sensitive content that is \
                     not visible to the user and therefore cannot be safely targeted"
                        .to_string(),
                ));
            }
        }
    }
    // Also refuse documents that declare a non-default BaseState of "OFF",
    // which hides every OCG unless explicitly turned on.
    if let Some(base_state) = default_config.get("BaseState").and_then(PdfValue::as_name) {
        if base_state == "OFF" || base_state == "Unchanged" {
            return Err(PdfError::Unsupported(format!(
                "documents with /OCProperties /D /BaseState /{base_state} are not supported for \
                 redaction because hidden layers cannot be safely targeted"
            )));
        }
    }
    Ok(())
}

/// Opt-in version of [`reject_hidden_optional_content`]. Rather than
/// refusing the document, collect every OCG that is off in the default
/// configuration, strip matching `BDC /OC /<name> ... EMC` runs from
/// every page's content stream, and clear the hidden state in the
/// catalog so the saved output no longer advertises a partially
/// disabled layer. Form XObject content is currently only scanned at
/// the top-level — OCG markers inside nested Form bodies are not
/// rewritten and are flagged via a warning so callers can audit.
fn sanitize_hidden_optional_content(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    let hidden_refs = collect_hidden_ocg_refs(file)?;
    if hidden_refs.is_empty() {
        return Ok(());
    }

    for page in pages.iter_mut() {
        let hidden_names = collect_hidden_ocg_names_for_page(file, &page.resources, &hidden_refs)?;
        if hidden_names.is_empty() {
            continue;
        }
        for content_ref in page.content_refs.clone() {
            rewrite_content_stream_stripping_hidden_ocgs(file, content_ref, &hidden_names)?;
        }
        if page.resources.contains_key("XObject") {
            // Nested Form XObjects may themselves contain BDC /OC blocks.
            // Surface a warning so callers know the current implementation
            // does not walk into them.
            warnings.push(format!(
                "sanitize_hidden_ocgs: Form XObject content on page {} was not rewritten; \
                 nested OCG markers inside Forms are not yet stripped",
                page.page_ref.object_number
            ));
        }
    }

    clear_hidden_optional_content_config(file)?;
    Ok(())
}

fn collect_hidden_ocg_refs(file: &PdfFile) -> PdfResult<BTreeSet<ObjectRef>> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(BTreeSet::new());
    };
    let Ok(catalog) = file.get_dictionary(*root_ref) else {
        return Ok(BTreeSet::new());
    };
    let Some(oc_properties_value) = catalog.get("OCProperties") else {
        return Ok(BTreeSet::new());
    };
    let Ok(oc_properties) = file.resolve_dict(oc_properties_value) else {
        return Ok(BTreeSet::new());
    };
    let Some(default_value) = oc_properties.get("D") else {
        return Ok(BTreeSet::new());
    };
    let Ok(default_config) = file.resolve_dict(default_value) else {
        return Ok(BTreeSet::new());
    };

    let base_state = default_config
        .get("BaseState")
        .and_then(PdfValue::as_name)
        .unwrap_or("ON");

    let mut hidden = BTreeSet::new();
    if matches!(base_state, "OFF" | "Unchanged") {
        // All OCGs are hidden (except those in the /ON list).
        if let Some(all_ocgs_value) = oc_properties.get("OCGs") {
            if let Some(entries) = file
                .resolve(all_ocgs_value)
                .unwrap_or(all_ocgs_value)
                .as_array()
            {
                for entry in entries {
                    if let PdfValue::Reference(object_ref) = entry {
                        hidden.insert(*object_ref);
                    }
                }
            }
        }
        if let Some(on_value) = default_config.get("ON") {
            if let Some(entries) = file.resolve(on_value).unwrap_or(on_value).as_array() {
                for entry in entries {
                    if let PdfValue::Reference(object_ref) = entry {
                        hidden.remove(object_ref);
                    }
                }
            }
        }
    } else if let Some(off_value) = default_config.get("OFF") {
        if let Some(entries) = file.resolve(off_value).unwrap_or(off_value).as_array() {
            for entry in entries {
                if let PdfValue::Reference(object_ref) = entry {
                    hidden.insert(*object_ref);
                }
            }
        }
    }
    Ok(hidden)
}

fn collect_hidden_ocg_names_for_page(
    file: &PdfFile,
    page_resources: &PdfDictionary,
    hidden_refs: &BTreeSet<ObjectRef>,
) -> PdfResult<BTreeSet<String>> {
    let Some(properties_value) = page_resources.get("Properties") else {
        return Ok(BTreeSet::new());
    };
    let Ok(properties) = file.resolve_dict(properties_value) else {
        return Ok(BTreeSet::new());
    };
    let mut hidden_names: BTreeSet<String> = BTreeSet::new();
    for (name, value) in properties.iter() {
        let resolved_ref = if let PdfValue::Reference(object_ref) = value {
            *object_ref
        } else {
            // Direct OCG dicts do not carry a stable object ref, so we
            // can only match by reference here. That matches how real
            // writers emit OCG properties in practice.
            continue;
        };
        if hidden_refs.contains(&resolved_ref) {
            hidden_names.insert(name.clone());
        }
    }
    Ok(hidden_names)
}

fn rewrite_content_stream_stripping_hidden_ocgs(
    file: &mut PdfFile,
    content_ref: ObjectRef,
    hidden_names: &BTreeSet<String>,
) -> PdfResult<()> {
    let stream = match file.objects.get(&content_ref) {
        Some(PdfObject::Stream(stream)) => stream.clone(),
        _ => return Ok(()),
    };
    let decoded = decode_stream(&stream)?;
    let parsed = parse_content_stream(&decoded)?;
    let (filtered, stripped) = strip_hidden_ocg_operations(parsed.operations, hidden_names);
    if stripped == 0 {
        return Ok(());
    }
    let new_bytes = serialize_operations(&filtered);
    let mut new_dict = stream.dict.clone();
    // The sanitized bytes replace the original encoded payload; drop
    // the filter pipeline so the saved output re-encodes from plain
    // bytes (the writer compresses content streams on save).
    new_dict.remove("Filter");
    new_dict.remove("DecodeParms");
    new_dict.insert(
        "Length".to_string(),
        PdfValue::Integer(new_bytes.len() as i64),
    );
    file.objects.insert(
        content_ref,
        PdfObject::Stream(PdfStream {
            dict: new_dict,
            data: new_bytes,
        }),
    );
    Ok(())
}

/// Walk `operations` and drop every marked-content section whose
/// opening `BDC` carries a tag of `OC` and a name operand that appears
/// in `hidden_names`. Nested marked-content sections inside a
/// suppressed block are also stripped; unrelated marked-content
/// sections (Span, Artifact, etc.) are preserved verbatim. Returns the
/// surviving operations plus a count of removed operations (nonzero
/// iff anything was stripped).
fn strip_hidden_ocg_operations(
    operations: Vec<Operation>,
    hidden_names: &BTreeSet<String>,
) -> (Vec<Operation>, usize) {
    // `suppress_stack[i]` is true when the marked-content section at
    // depth `i` (1-based) should be dropped. Track nesting so that a
    // `BDC /OC /hidden` inside a `BMC /Span` still terminates at the
    // correct `EMC`.
    let mut suppress_stack: Vec<bool> = Vec::new();
    let mut output = Vec::with_capacity(operations.len());
    let mut stripped = 0usize;

    for op in operations {
        let currently_suppressed = suppress_stack.iter().any(|flag| *flag);
        match op.operator.as_str() {
            "BMC" => {
                suppress_stack.push(false);
                if !currently_suppressed {
                    output.push(op);
                } else {
                    stripped += 1;
                }
            }
            "BDC" => {
                let opens_hidden = !currently_suppressed && is_hidden_oc_bdc(&op, hidden_names);
                suppress_stack.push(opens_hidden);
                if currently_suppressed || opens_hidden {
                    stripped += 1;
                } else {
                    output.push(op);
                }
            }
            "EMC" => {
                let was_suppressed = suppress_stack.pop().unwrap_or(false);
                if currently_suppressed || was_suppressed {
                    stripped += 1;
                } else {
                    output.push(op);
                }
            }
            _ => {
                if currently_suppressed {
                    stripped += 1;
                } else {
                    output.push(op);
                }
            }
        }
    }

    (output, stripped)
}

fn is_hidden_oc_bdc(op: &Operation, hidden_names: &BTreeSet<String>) -> bool {
    if op.operands.len() != 2 {
        return false;
    }
    let tag = match op.operands[0].as_name() {
        Some(name) => name,
        None => return false,
    };
    if tag != "OC" {
        return false;
    }
    match &op.operands[1] {
        PdfValue::Name(name) => hidden_names.contains(name),
        _ => false,
    }
}

fn clear_hidden_optional_content_config(file: &mut PdfFile) -> PdfResult<()> {
    let Some(PdfValue::Reference(root_ref)) = file.trailer.get("Root") else {
        return Ok(());
    };
    let root_ref = *root_ref;
    let mut catalog = match file.get_dictionary(root_ref) {
        Ok(dict) => dict.clone(),
        Err(_) => return Ok(()),
    };
    let Some(oc_properties_ref_or_dict) = catalog.get("OCProperties").cloned() else {
        return Ok(());
    };

    let mut oc_properties = file
        .resolve_dict(&oc_properties_ref_or_dict)
        .cloned()
        .unwrap_or_default();
    let oc_properties_ref = match &oc_properties_ref_or_dict {
        PdfValue::Reference(reference) => Some(*reference),
        _ => None,
    };

    if let Some(default_value) = oc_properties.get("D").cloned() {
        let default_ref = match &default_value {
            PdfValue::Reference(reference) => Some(*reference),
            _ => None,
        };
        let mut default_config = file
            .resolve_dict(&default_value)
            .cloned()
            .unwrap_or_default();
        default_config.remove("OFF");
        default_config.insert("BaseState".to_string(), PdfValue::Name("ON".to_string()));

        if let Some(reference) = default_ref {
            file.objects.insert(
                reference,
                PdfObject::Value(PdfValue::Dictionary(default_config)),
            );
        } else {
            oc_properties.insert("D".to_string(), PdfValue::Dictionary(default_config));
        }
    }

    if let Some(reference) = oc_properties_ref {
        file.objects.insert(
            reference,
            PdfObject::Value(PdfValue::Dictionary(oc_properties)),
        );
    } else {
        catalog.insert(
            "OCProperties".to_string(),
            PdfValue::Dictionary(oc_properties),
        );
        file.objects
            .insert(root_ref, PdfObject::Value(PdfValue::Dictionary(catalog)));
    }

    Ok(())
}

fn current_path_point(path_segments: &[PathSegment]) -> Option<Point> {
    for segment in path_segments.iter().rev() {
        match segment {
            PathSegment::MoveTo(point) | PathSegment::LineTo(point) => return Some(*point),
            PathSegment::CurveTo(_, _, endpoint) => return Some(*endpoint),
            PathSegment::Rect(rect) => {
                return Some(Point {
                    x: rect.x,
                    y: rect.y,
                });
            }
            PathSegment::ClosePath => continue,
        }
    }
    None
}

fn path_bounds(path_segments: &[PathSegment], stroke_width: f64) -> Option<Rect> {
    let mut bounds: Option<Rect> = None;
    for segment in path_segments {
        let rect = match segment {
            PathSegment::MoveTo(point) | PathSegment::LineTo(point) => Rect {
                x: point.x,
                y: point.y,
                width: 0.0,
                height: 0.0,
            },
            PathSegment::CurveTo(first, second, third) => {
                let min_x = first.x.min(second.x).min(third.x);
                let min_y = first.y.min(second.y).min(third.y);
                let max_x = first.x.max(second.x).max(third.x);
                let max_y = first.y.max(second.y).max(third.y);
                Rect {
                    x: min_x,
                    y: min_y,
                    width: max_x - min_x,
                    height: max_y - min_y,
                }
            }
            PathSegment::Rect(rect) => *rect,
            PathSegment::ClosePath => continue,
        };
        bounds = Some(match bounds {
            Some(existing) => existing.union(&rect),
            None => rect,
        });
    }
    bounds.map(|rect| Rect {
        x: rect.x - stroke_width / 2.0,
        y: rect.y - stroke_width / 2.0,
        width: rect.width + stroke_width,
        height: rect.height + stroke_width,
    })
}

fn transform_point_pair(
    operands: &[PdfValue],
    start: usize,
    ctm: Matrix,
    page_transform: Matrix,
) -> PdfResult<Point> {
    let x = operands
        .get(start)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt("path operand is not numeric".to_string()))?;
    let y = operands
        .get(start + 1)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt("path operand is not numeric".to_string()))?;
    Ok(page_transform.transform_point(ctm.transform_point(Point { x, y })))
}

fn matrix_from_operands(operands: &[PdfValue]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(PdfError::Corrupt("cm expects six operands".to_string()));
    }
    Ok(Matrix {
        a: operands[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        b: operands[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        c: operands[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        d: operands[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        e: operands[4]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
        f: operands[5]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("cm operand is not numeric".to_string()))?,
    })
}

fn operand_number(operation: &Operation, index: usize) -> PdfResult<f64> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not numeric")))
}

fn operand_name(operation: &Operation, index: usize) -> PdfResult<&str> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_name)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not a name")))
}

fn parse_rect(value: &PdfValue) -> PdfResult<Rect> {
    let array = value
        .as_array()
        .ok_or_else(|| PdfError::Corrupt("annotation Rect is not an array".to_string()))?;
    if array.len() != 4 {
        return Err(PdfError::Corrupt(
            "annotation Rect must contain four numbers".to_string(),
        ));
    }
    Ok(Rect {
        x: array[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?,
        y: array[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?,
        width: array[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?
            - array[0]
                .as_number()
                .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?,
        height: array[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?
            - array[1]
                .as_number()
                .ok_or_else(|| PdfError::Corrupt("annotation rect is invalid".to_string()))?,
    }
    .normalize())
}

fn format_number(value: f64) -> String {
    if value.fract().abs() < 1e-6 {
        format!("{:.0}", value)
    } else {
        let mut string = format!("{value:.4}");
        while string.ends_with('0') {
            string.pop();
        }
        if string.ends_with('.') {
            string.pop();
        }
        string
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{
        ContentScope, ImageOverlap, MAX_FORM_REDACTION_DEPTH, OverlayParams,
        compute_image_pixel_rect, ensure_supported_operators, label_frame, overlay_stream_bytes,
        redact_form_xobject, rescale_rect,
    };
    use crate::image_mask::ImagePixelRect;
    use pdf_content::Operation;
    use pdf_graphics::{Color, Matrix, Point, Quad, Rect};
    use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfString, PdfValue, XrefForm};
    use pdf_targets::{NormalizedPageTarget, RedactionMode};

    fn target(quads: Vec<Quad>) -> NormalizedPageTarget {
        let mut bounds = quads[0].bounding_rect();
        for quad in &quads[1..] {
            bounds = bounds.union(&quad.bounding_rect());
        }
        NormalizedPageTarget {
            page_index: 0,
            quads,
            bounds,
            label: Some("[SECRET]".to_string()),
            plan_index: 0,
        }
    }

    /// The placement of the shared partial-image fixture: a 32x32 image
    /// over page-space (72, 600)..(232, 760), so one pixel is 5pt.
    fn image_placement() -> Matrix {
        Matrix {
            a: 160.0,
            b: 0.0,
            c: 0.0,
            d: 160.0,
            e: 72.0,
            f: 600.0,
        }
    }

    fn image_dimensions(width: i64, height: i64) -> PdfDictionary {
        let mut dict = PdfDictionary::default();
        dict.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        dict.insert("Width".to_string(), PdfValue::Integer(width));
        dict.insert("Height".to_string(), PdfValue::Integer(height));
        dict
    }

    #[test]
    fn image_dimensions_outside_the_pixel_grid_are_unsupported() {
        // `/Width` reaches this pass as an unbounded i64. A positive
        // multiple of 2^32 truncates to zero under an `as u32` cast, and
        // the one-pixel floor would then underflow on it. A dimension the
        // pixel grid cannot hold takes the geometry fallback instead.
        let hit = target(vec![
            Rect {
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
            }
            .to_quad(),
        ]);
        let targets = [&hit];

        assert!(
            matches!(
                compute_image_pixel_rect(&image_dimensions(32, 32), image_placement(), &targets),
                ImageOverlap::Partial(_)
            ),
            "the same placement is an ordinary partial overlap at a representable size"
        );

        for (width, height) in [(4_294_967_296, 32), (32, 4_294_967_296), (1 << 33, 1 << 33)] {
            let dict = image_dimensions(width, height);
            assert!(
                matches!(
                    compute_image_pixel_rect(&dict, image_placement(), &targets),
                    ImageOverlap::Unsupported
                ),
                "{width}x{height} must not reach the pixel grid"
            );
        }
    }

    #[test]
    fn a_graze_on_any_edge_masks_exactly_one_pixel() {
        // 1e-9pt of overlap on each edge of the placed quad: two
        // ten-billionths of a pixel, which collapses to a zero-width or
        // zero-height span in unit space. Each one masks the single
        // pixel line it touched instead of costing the image its
        // samples, and none of them runs off the far edge of the grid.
        let graze = 1e-9;
        let cases = [
            // (target rect, expected pixel rect), image y=0 is the top.
            (
                Rect {
                    x: 60.0,
                    y: 540.0,
                    width: 190.0,
                    height: 60.0 + graze,
                },
                ImagePixelRect {
                    x: 0,
                    y: 31,
                    w: 32,
                    h: 1,
                },
            ),
            (
                Rect {
                    x: 60.0,
                    y: 760.0 - graze,
                    width: 190.0,
                    height: 60.0,
                },
                ImagePixelRect {
                    x: 0,
                    y: 0,
                    w: 32,
                    h: 1,
                },
            ),
            (
                Rect {
                    x: 60.0,
                    y: 560.0,
                    width: 12.0 + graze,
                    height: 240.0,
                },
                ImagePixelRect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 32,
                },
            ),
            (
                Rect {
                    x: 232.0 - graze,
                    y: 560.0,
                    width: 20.0,
                    height: 240.0,
                },
                ImagePixelRect {
                    x: 31,
                    y: 0,
                    w: 1,
                    h: 32,
                },
            ),
        ];

        for (rect, expected) in cases {
            let hit = target(vec![rect.to_quad()]);
            let dict = image_dimensions(32, 32);
            match compute_image_pixel_rect(&dict, image_placement(), &[&hit]) {
                ImageOverlap::Partial(actual) => assert_eq!(
                    (actual.x, actual.y, actual.w, actual.h),
                    (expected.x, expected.y, expected.w, expected.h),
                    "graze {rect:?}"
                ),
                other => panic!("graze {rect:?} should mask one pixel, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_overlap_off_the_edge_of_a_rotated_quad_masks_the_nearest_line() {
        // The image is placed at 45 degrees, so its page-space bounding
        // box is much larger than the quad it bounds. A target in the
        // corner of that box sits outside the quad itself: every corner
        // maps below v = 0, and clamping collapses the span to exactly
        // zero rather than merely a sliver. The nearest image content is
        // the v = 0 edge, which is the bottom row of the samples.
        let scale = 160.0 / std::f64::consts::SQRT_2;
        let rotated = Matrix {
            a: scale,
            b: scale,
            c: -scale,
            d: scale,
            e: 100.0,
            f: 400.0,
        };
        let hit = target(vec![
            Rect {
                x: 200.0,
                y: 400.0,
                width: 13.0,
                height: 10.0,
            }
            .to_quad(),
        ]);

        match compute_image_pixel_rect(&image_dimensions(32, 32), rotated, &[&hit]) {
            ImageOverlap::Partial(rect) => {
                assert_eq!(rect.h, 1, "a collapsed span masks one pixel line");
                assert_eq!(rect.y, 31, "v = 0 is the bottom row of the image");
                assert!(
                    rect.w >= 1 && rect.x + rect.w <= 32,
                    "the column range stays inside the grid: {rect:?}"
                );
            }
            other => panic!("a rotated corner overlap should mask, got {other:?}"),
        }
    }

    #[test]
    fn accepts_common_graphics_state_operators() {
        let operations = vec![
            Operation {
                operator: "j".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "J".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "M".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "d".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "ri".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "i".to_string(),
                operands: vec![],
            },
        ];

        ensure_supported_operators(&operations, ContentScope::Page)
            .expect("operators should be supported");
    }

    #[test]
    fn bx_ex_compat_section_masks_unknown_operator() {
        // Unknown operator `sh` outside a BX/EX section is rejected so the
        // engine never silently drops a paint call that would leave visible
        // content behind.
        let outside = vec![Operation {
            operator: "sh".to_string(),
            operands: vec![],
        }];
        assert!(ensure_supported_operators(&outside, ContentScope::Page).is_err());

        // Inside a BX/EX compatibility section the same operator is allowed
        // through, matching the PDF § 7.8.2 rule that conforming readers
        // may ignore unrecognized operators in that context.
        let inside = vec![
            Operation {
                operator: "BX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "sh".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "EX".to_string(),
                operands: vec![],
            },
        ];
        ensure_supported_operators(&inside, ContentScope::Page)
            .expect("unknown operator inside BX/EX should be accepted");

        // Once the BX/EX section closes, the same unknown operator is again
        // rejected.
        let after = vec![
            Operation {
                operator: "BX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "EX".to_string(),
                operands: vec![],
            },
            Operation {
                operator: "sh".to_string(),
                operands: vec![],
            },
        ];
        assert!(ensure_supported_operators(&after, ContentScope::Page).is_err());
    }

    #[test]
    fn inline_images_are_supported_on_pages_but_not_inside_forms() {
        let operations = vec![Operation {
            operator: "BI".to_string(),
            operands: vec![PdfValue::String(PdfString(b"BI /W 1 ID \xff EI".to_vec()))],
        }];
        // A page re-serializes the captured run verbatim, so the image
        // survives a redaction that does not touch it.
        ensure_supported_operators(&operations, ContentScope::Page)
            .expect("a page round-trips an inline image");
        // A Form rewrite has no such pinned path, so it refuses rather
        // than emit bytes nothing checks.
        assert!(
            ensure_supported_operators(&operations, ContentScope::Form).is_err(),
            "a Form that has to be rewritten must refuse an inline image"
        );
    }

    #[test]
    fn overlay_maps_the_whole_page_space_for_rotated_pages() {
        let normalized = target(vec![
            Rect {
                x: 10.0,
                y: 20.0,
                width: 60.0,
                height: 15.0,
            }
            .to_quad(),
        ]);
        let overlay = overlay_stream_bytes(
            &[&normalized],
            Color::BLACK,
            Matrix::rotate_degrees(90),
            Matrix::identity(),
            Some(OverlayParams {
                font_name: "ORPLabel",
                fallback_text: None,
            }),
        )
        .expect("rotated overlay should serialize");
        let text = String::from_utf8(overlay.bytes).expect("overlay is ASCII");

        assert!(
            text.contains("0 -1 1 0 0 0 cm"),
            "the inverse page rotation must apply to paths and text: {text}"
        );
        assert!(
            text.contains("1 0 0 1 "),
            "the label's local text frame should remain upright in normalized page space: {text}"
        );
    }

    #[test]
    fn overlay_label_uses_the_rotated_quad_frame_and_clip() {
        let quad = Quad {
            points: [
                Point::new(100.0, 100.0),
                Point::new(140.0, 120.0),
                Point::new(130.0, 140.0),
                Point::new(90.0, 120.0),
            ],
        };
        let normalized = target(vec![quad]);
        let overlay = overlay_stream_bytes(
            &[&normalized],
            Color::BLACK,
            Matrix::identity(),
            Matrix::identity(),
            Some(OverlayParams {
                font_name: "ORPLabel",
                fallback_text: None,
            }),
        )
        .expect("rotated-quad overlay should serialize");
        let text = String::from_utf8(overlay.bytes).expect("overlay is ASCII");

        assert!(
            text.contains("100 100 m\n140 120 l\n130 140 l\n90 120 l\nh\nW n"),
            "the label clip must be the concrete rotated quad: {text}"
        );
        assert!(
            text.contains("0.8944 0.4472 -0.4472 0.8944 "),
            "the text matrix must follow the quad axes: {text}"
        );
    }

    #[test]
    fn quad_group_label_chooses_one_concrete_quad_instead_of_the_union() {
        let small = Rect {
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 5.0,
        }
        .to_quad();
        let large = Rect {
            x: 100.0,
            y: 100.0,
            width: 50.0,
            height: 12.0,
        }
        .to_quad();
        let normalized = target(vec![small, large]);

        let frame = label_frame(&normalized).expect("group has usable label quads");
        assert_eq!(frame.quad, large);
        assert_eq!(frame.width, 50.0);
        assert_eq!(frame.height, 12.0);
    }

    #[test]
    fn non_parallelogram_label_geometry_fails_explicitly() {
        let normalized = target(vec![Quad {
            points: [
                Point::new(10.0, 10.0),
                Point::new(50.0, 10.0),
                Point::new(45.0, 30.0),
                Point::new(10.0, 30.0),
            ],
        }]);

        let error = label_frame(&normalized).expect_err("unsafe label geometry must be rejected");
        assert!(error.to_string().contains("parallelogram quad"));
    }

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

    #[test]
    fn rescale_rect_rounds_outward() {
        // Base 32x32 -> alpha 16x16: rect x=3 w=5 (3..8) maps to 1..4,
        // i.e. floor(3/2)=1 to ceil(8/2)=4.
        let r = rescale_rect(
            ImagePixelRect {
                x: 3,
                y: 9,
                w: 5,
                h: 6,
            },
            (32, 32),
            (16, 16),
        );
        assert_eq!(
            r,
            ImagePixelRect {
                x: 1,
                y: 4,
                w: 3,
                h: 4
            }
        );
    }

    #[test]
    fn rescale_rect_never_degenerates() {
        // A 1x1 rect on a 64x64 base maps to at least 1x1 on an 8x8 alpha.
        let r = rescale_rect(
            ImagePixelRect {
                x: 63,
                y: 63,
                w: 1,
                h: 1,
            },
            (64, 64),
            (8, 8),
        );
        assert_eq!(
            r,
            ImagePixelRect {
                x: 7,
                y: 7,
                w: 1,
                h: 1
            }
        );
    }

    #[test]
    fn rescale_rect_upscales_without_leaving_a_fringe() {
        // The alpha may also be finer than the base. Rounding still goes
        // outward, so the mapped region covers every alpha pixel the base
        // rect touches even partially.
        let r = rescale_rect(
            ImagePixelRect {
                x: 1,
                y: 0,
                w: 2,
                h: 1,
            },
            (8, 8),
            (20, 20),
        );
        assert_eq!(
            r,
            ImagePixelRect {
                x: 2,
                y: 0,
                w: 6,
                h: 3
            }
        );
    }
}
