//! Image XObjects that meet a redaction target: dropped whole, or masked
//! through a copy (`image_mask.rs` rewrites the samples).

use std::collections::{BTreeMap, BTreeSet};

use crate::content::{matrix_from_operands, operand_name};
use crate::forms::{XObjectKind, load_xobjects};
use crate::objects::{Displaced, DisplacedKind, DisplacedOriginal, write_page_resources_inline};
use crate::redact::ApplyReport;
use pdf_content::{Operation, parse_page_contents};
use pdf_graphics::{Color, Matrix, Rect, StateStack};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, UnsupportedImageFallback};

/// One image stream and everything a single page asks of it: the pixel
/// rectangles to mask, the resource names that reach it, and the sweep
/// candidate set every original the masker replaces is recorded into.
pub(crate) struct MaskGroup<'a> {
    pub(crate) original_ref: ObjectRef,
    pub(crate) pixel_rects: &'a [crate::image_mask::ImagePixelRect],
    pub(crate) xobject_names: &'a BTreeSet<String>,
    /// Refs the later [`prune_unreferenced_objects`] sweep should
    /// consider: the base image, every alpha stream hanging off it, and
    /// the resource dictionaries the rewire cloned past. The alpha refs
    /// are recorded even when the group fails, because the sweep only
    /// drops what nothing references, and an alpha whose base was
    /// removed entirely is an orphan that still carries the redacted
    /// shape.
    pub(crate) cowed_originals: &'a mut BTreeSet<ObjectRef>,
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
pub(crate) fn apply_partial_masks_for_image(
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
    let updated_resources = PdfDictionary::clone(&pages[page_index].resources);
    write_page_resources_inline(file, page_ref, updated_resources, stale)
}

/// Rewrite the `Do` invocation that targets `name` to a no-op `n`.
/// Used when a partial-mask attempt fails (unsupported format) and the
/// caller falls back to whole-invocation neutralization.
pub(crate) fn fallback_image_to_drop(operations: &mut [Operation], name: &str) {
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

/// Outcome of the image-XObject neutralization pass on a single
/// content stream. Whole-image drops use `n` rewriting and the
/// underlying stream is removed by the caller; partial overlaps are
/// recorded as [`PendingImageMask`] entries to be applied via
/// copy-on-write so multi-page-shared images don't leak across pages.
#[derive(Debug, Default)]
pub(crate) struct NeutralizationOutcome {
    /// Names of XObjects whose `Do` was replaced with `n` (full drop).
    pub(crate) neutralized_names: Vec<String>,
    /// Image XObjects whose underlying stream needs to be rewritten in
    /// place with a masked copy (partial overlap).
    pub(crate) partial_masks: Vec<PendingImageMask>,
    /// Count of full-drop replacements.
    pub(crate) removed_count: usize,
    /// Count of full-drop replacements forced by an overlap that could
    /// not be masked (format or geometry outside the supported subset).
    pub(crate) removed_unsupported_count: usize,
    /// Names of the XObjects counted in `removed_unsupported_count`.
    pub(crate) unsupported_names: Vec<String>,
    /// Count of partial-mask rewrites.
    pub(crate) masked_count: usize,
}

#[derive(Debug)]
pub(crate) struct PendingImageMask {
    pub(crate) xobject_name: String,
    pub(crate) original_ref: ObjectRef,
    pub(crate) pixel_rect: crate::image_mask::ImagePixelRect,
}

pub(crate) fn neutralize_image_operations(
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
pub(crate) fn neutralize_image_operations_with_ctm(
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
    let mut ctm_stack = StateStack::new();
    for (op_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push(ctm),
            "Q" => {
                if let Some(saved) = ctm_stack.pop() {
                    ctm = saved;
                }
            }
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
pub(crate) fn preflight_image_support(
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

/// The image step of one page: drops the images a target covers and masks
/// the ones it covers in part.
#[allow(clippy::too_many_arguments)]
pub(crate) fn redact_page_images(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    page_index: usize,
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    redacted_form_names: &BTreeSet<String>,
    plan: &NormalizedRedactionPlan,
    report: &mut ApplyReport,
    displaced: &mut Displaced,
) -> PdfResult<()> {
    let outcome = neutralize_image_operations(
        operations,
        targets,
        page_transform,
        xobjects,
        redacted_form_names,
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
                cowed_originals: &mut displaced.cowed_originals,
            },
            plan.fill_color,
            &mut report.warnings,
        ) {
            Ok(()) => {
                displaced.originals.push(DisplacedOriginal {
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
                        fallback_image_to_drop(operations, name);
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

    // Defer XObject removal so shared objects stay available for other pages
    let mut neutralized_names = outcome.neutralized_names;
    neutralized_names.extend(partial_mask_fallback_names);
    if !neutralized_names.is_empty() {
        displaced.xobject_removals.push((
            PdfDictionary::clone(&pages[page_index].resources),
            neutralized_names,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ImageOverlap, compute_image_pixel_rect, rescale_rect};
    use crate::image_mask::ImagePixelRect;
    use crate::test_targets::target;
    use pdf_graphics::{Matrix, Rect};
    use pdf_objects::{PdfDictionary, PdfValue};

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
    fn an_overlap_at_the_edge_of_a_rotated_quad_masks_the_nearest_line() {
        // The image is placed at 45 degrees, so its page-space bounding
        // box is much larger than the quad it bounds. The target sits in
        // the corner of that box and reaches into the quad with its upper
        // left corner alone, 1 pt above the v = 0 edge (the line
        // y = x + 300): v = 1 / 226.3, a seventh of a sample. The other
        // corners map below v = 0 and are clamped. That edge is the bottom
        // row of the samples.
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
                height: 101.0,
            }
            .to_quad(),
        ]);

        match compute_image_pixel_rect(&image_dimensions(32, 32), rotated, &[&hit]) {
            ImageOverlap::Partial(rect) => {
                assert_eq!(rect.h, 1, "a sliver of a span masks one pixel line");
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
