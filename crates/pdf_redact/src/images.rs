//! Image XObjects that meet a redaction target: dropped whole, or masked
//! through a copy (`image_mask.rs` rewrites the samples).

use std::collections::{BTreeMap, BTreeSet};

use crate::borrowed_names::{BorrowedNames, Named};
use crate::content::{matrix_from_operands, operand_name};
use crate::forms::{XObjectKind, load_xobjects, unused_name, with_xobjects};
use crate::image_mask::ImagePixelRect;
use crate::objects::{
    Displaced, DisplacedKind, DisplacedOriginal, XObjectNames, drawn_objects, drop_retellings,
    names_with, write_page_resources_inline,
};
use crate::redact::ApplyReport;
use crate::target_report::credit;
use pdf_content::{Operation, parse_page_contents};
use pdf_graphics::{Color, Matrix, Point, Rect, StateStack};
use pdf_objects::document::get_stream;
use pdf_objects::limits::{Limit, charge, dictionary_memory};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
use pdf_targets::{NormalizedPageTarget, NormalizedRedactionPlan, UnsupportedImageFallback};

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
        PdfObject::Stream(stream) => {
            charge(Limit::Steps, dictionary_memory(&stream.dict) / 32)?;
            stream.clone()
        }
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
/// any page is rewritten:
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
        Some(_) => Err(PdfError::Corrupt(
            "Image /Mask is neither a stencil reference nor a colour-key array".to_string(),
        )),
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
/// paint the pixels of `parts` (given on the base image's grid, rescaled
/// onto the alpha's own grid) with `fill`, and hand back the rewritten
/// stream.
///
/// Nothing is inserted and nothing is rewired here, so an alpha the
/// engine cannot decode fails while the document is still untouched and
/// the caller can fall back cleanly.
fn mask_alpha_stream(
    file: &PdfFile,
    alpha_ref: ObjectRef,
    base_dims: (u32, u32),
    parts: &[CoveredPart],
    fill: Color,
) -> PdfResult<PdfStream> {
    let (stream, spec) = resolve_supported_alpha(file, alpha_ref)?;
    let mut rects = parts
        .iter()
        .flat_map(CoveredPart::pixel_rects)
        .map(|rect| rescale_rect(rect, base_dims, (spec.width, spec.height)));
    let masked = crate::image_mask::mask_image_region_multi(&stream, &spec, &mut rects, fill)?;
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
        data: masked.new_data.into(),
    })
}

/// Writes a copy of the image at `original_ref` with `parts` painted over,
/// and returns it. Decodes and encodes once, however many parts there are. `names` is what the page calls the image, for the warnings.
///
/// Returns [`PdfError::Unsupported`] when the image's format is outside the
/// supported subset; the caller then drops the invocations or refuses.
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
#[allow(clippy::too_many_arguments)]
fn mask_image(
    file: &mut PdfFile,
    page: &PageInfo,
    page_index: usize,
    original_ref: ObjectRef,
    parts: &[CoveredPart],
    names: &str,
    fill_color: Color,
    warnings: &mut Vec<String>,
) -> PdfResult<ObjectRef> {
    let stream = match file.get_object(original_ref)? {
        PdfObject::Stream(stream) => {
            charge(Limit::Steps, dictionary_memory(&stream.dict) / 32)?;
            stream.clone()
        }
        _ => {
            return Err(PdfError::Corrupt(format!(
                "Image XObject {} {} did not resolve to a stream",
                original_ref.object_number, original_ref.generation
            )));
        }
    };
    let spec = crate::image_spec::resolve_image_spec(file, &page.resources, &stream.dict)?;
    let mut rects = parts.iter().flat_map(CoveredPart::pixel_rects);
    let mut masked =
        crate::image_mask::mask_image_region_multi(&stream, &spec, &mut rects, fill_color)?;
    let base_dims = (spec.width, spec.height);

    // Alpha rewrites, still computed against an untouched document.
    let smask_cow = spec
        .smask
        .map(|smask_ref| {
            mask_alpha_stream(file, smask_ref, base_dims, parts, OPAQUE_ALPHA)
                .map_err(unsupported_alpha)
        })
        .transpose()?;
    // A stencil sample of 0 means "paint" under the default `/Decode
    // [0 1]`, so a black fill makes the base's masked block visible over
    // the region and destroys the shape the stencil carried. The decode
    // inversion handles a `/Decode [1 0]` stencil.
    let stencil_cow = match stencil_mask_ref(&spec.mask)? {
        None => None,
        Some(stencil_ref) => Some(
            mask_alpha_stream(file, stencil_ref, base_dims, parts, Color::BLACK)
                .map_err(unsupported_alpha)?,
        ),
    };
    let drop_color_key = matches!(spec.mask, Some(PdfValue::Array(_)));

    // Everything below mutates.
    if let Some(note) = &masked.palette_note {
        warnings.push(format!("page {page_index}: image(s) {names}: {note}"));
    }
    if drop_color_key {
        masked.new_dict.remove("Mask");
        warnings.push(format!(
            "page {page_index}: image(s) {names}: colour-key /Mask dropped from the masked copy"
        ));
    }
    for (key, cow) in [("SMask", smask_cow), ("Mask", stencil_cow)] {
        let Some(mut alpha_stream) = cow else {
            continue;
        };
        drop_retellings(&mut alpha_stream.dict);
        let alpha_ref = file.allocate_object_ref();
        file.insert_object(alpha_ref, PdfObject::Stream(alpha_stream));
        masked
            .new_dict
            .insert(key.to_string(), PdfValue::Reference(alpha_ref));
    }
    drop_retellings(&mut masked.new_dict);
    let new_stream = PdfStream {
        dict: masked.new_dict,
        data: masked.new_data.into(),
    };
    let new_ref = file.allocate_object_ref();
    file.insert_object(new_ref, PdfObject::Stream(new_stream));
    Ok(new_ref)
}

/// What the image pass found on one content stream. The `Do` of an image
/// that goes entirely is already `n`; one that is covered in part is left
/// for the caller, which masks a copy of the image.
#[derive(Debug, Default)]
pub(crate) struct NeutralizationOutcome {
    /// Images a target covers entirely.
    removed: Vec<ImageUse>,
    /// Images that went because the covered part could not be computed.
    removed_unsupported: Vec<ImageUse>,
    partial_masks: Vec<(ImageUse, Vec<CoveredPart>)>,
}

impl NeutralizationOutcome {
    pub(crate) fn meets_an_image(&self) -> bool {
        !(self.removed.is_empty()
            && self.removed_unsupported.is_empty()
            && self.partial_masks.is_empty())
    }
}

/// One `Do` that draws an image.
#[derive(Debug, Clone)]
struct ImageUse {
    op_index: usize,
    name: String,
    object_ref: ObjectRef,
    /// The plan indices of the targets that meet it.
    met_by: Vec<usize>,
}

fn drop_operation(operations: &mut [Operation], index: usize) {
    operations[index].operator = "n".to_string();
    operations[index].operands.clear();
}

pub(crate) fn neutralize_image_operations(
    operations: &mut [Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    xobjects: &BTreeMap<String, XObjectKind>,
    base_ctm: Matrix,
) -> PdfResult<NeutralizationOutcome> {
    let mut outcome = NeutralizationOutcome::default();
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
                    met_by,
                    ..
                } => {
                    let image = ImageUse {
                        op_index,
                        name: name.to_string(),
                        object_ref,
                        met_by,
                    };
                    match overlap {
                        ImageOverlap::Full => outcome.removed.push(image),
                        ImageOverlap::Unsupported => outcome.removed_unsupported.push(image),
                        ImageOverlap::Partial(parts) => outcome.partial_masks.push((image, parts)),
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
            }
            Ok(())
        },
    )?;
    for image in outcome.removed.iter().chain(&outcome.removed_unsupported) {
        drop_operation(operations, image.op_index);
    }
    Ok(outcome)
}

/// One resolved `Do` invocation reported by [`walk_image_invocations`].
enum DoEvent<'a> {
    Image {
        op_index: usize,
        name: &'a str,
        object_ref: ObjectRef,
        overlap: ImageOverlap,
        met_by: Vec<usize>,
    },
    /// An inline image, which paints the unit square under the CTM just
    /// as an Image XObject does but keeps its samples inside the content
    /// stream. It answers to no resource name, so it is reported by the
    /// index of the operation carrying its captured bytes.
    InlineImage { op_index: usize, intersects: bool },
}

/// Walk `operations` tracking `q` / `Q` / `cm`, resolving every `Do`
/// against `xobjects` and computing target overlap for the images that
/// intersect a target. Shared by the mutating neutralizer and the
/// read-only pre-flight, so the two cannot disagree about which
/// invocations are in play or how much of each one a target covers.
///
/// Only an image whose placed quad intersects a target produces an
/// `Image` event: an image nothing targets is not the walk's business.
/// Neither are Forms, which `forms.rs` handles, nor names with no object
/// behind them, which draw nothing in any viewer.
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
                    Some(XObjectKind::Image { object_ref, size }) => {
                        let total_transform = ctm.multiply(page_transform);
                        let image_quad = Rect {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                        }
                        .to_quad()
                        .transform(total_transform);
                        let met_by: Vec<usize> = targets
                            .iter()
                            .filter(|target| target.intersects_quad(&image_quad))
                            .map(|target| target.plan_index)
                            .collect();
                        if met_by.is_empty() {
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
                            overlap: compute_image_pixel_rect(*size, total_transform, targets),
                            met_by,
                        })?;
                    }
                    Some(XObjectKind::Unusable(error)) => return Err(error.clone()),
                    Some(XObjectKind::Form { .. }) | None => {}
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

/// Read-only pass over every targeted page, run before the first is rewritten when
/// the plan's fallback policy is [`UnsupportedImageFallback::Error`].
/// Fails on the first partially overlapped image the mask path cannot
/// rewrite, whether the blocker is the image's own format or that of an
/// alpha channel hanging off it, so such a plan is refused without the work
/// on the pages before it.
///
/// Every question asked here is answered from dictionaries alone, which
/// is what lets it run ahead of the apply at all. That is also the limit
/// of what it can promise. These still fail inside the per-page loop:
///
/// - a blocker only a decode can reveal: a corrupt JPEG, a 16-bit one,
///   an alpha whose samples cannot be written exactly;
/// - a dictionary-level parameter refusal the gate does not mirror: a
///   fax stream whose `/DecodeParms` geometry contradicts the image's
///   own `/Width` or `/Height`, an unrecognised `/Predictor` value, and
///   the rarer fax parameter shapes the decoder itself refuses;
/// - an image intersecting a target inside a Form XObject, refused where
///   it is met by the Form step;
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
/// An inline image intersecting a target is refused here as well, but note
/// it is not a codec fallback: this pass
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
                    object_ref,
                    overlap: ImageOverlap::Partial(_),
                    ..
                } => {
                    let dict = &get_stream(file, object_ref)?.dict;
                    check_partial_mask_support(file, &page.resources, dict).map_err(|err| match err
                    {
                        PdfError::Unsupported(reason) => PdfError::Unsupported(format!(
                            "page {page_index}: image /{name}: {reason}"
                        )),
                        other => other,
                    })
                }
                // An intersecting inline image fails the neutralizer mid-loop
                // anyway, so failing here only makes the refusal
                // transactional. It is named by operation index because it
                // answers to no resource name.
                DoEvent::InlineImage {
                    op_index,
                    intersects: true,
                } => Err(PdfError::Unsupported(format!(
                    "page {page_index}: inline image at operation {op_index}: inline images \
                     intersecting a redaction target are not supported"
                ))),
                DoEvent::InlineImage { .. } => Ok(()),
                // A full cover reads no samples, so it is codec-blind.
                DoEvent::Image { .. } => Ok(()),
            },
        )?;
    }
    Ok(())
}

#[derive(Debug)]
enum ImageOverlap {
    Full,
    /// The covered parts, which can overlap each other.
    Partial(Vec<CoveredPart>),
    /// Geometry can't be computed (degenerate CTM, unreadable dict).
    /// Caller falls back to whole-invocation neutralization. An overlap
    /// too small to fill a pixel is not one of these: it is widened to a
    /// single pixel and masked.
    Unsupported,
}

fn compute_image_pixel_rect(
    size: Option<(i64, i64)>,
    total_transform: Matrix,
    targets: &[&NormalizedPageTarget],
) -> ImageOverlap {
    let Some((width, height)) = size else {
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

    let image_quad = Rect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    }
    .to_quad()
    .transform(total_transform);

    // Each quad covers pixels of its own: two boxes in opposite corners say
    // nothing about what lies between them.
    let mut parts: Vec<CoveredPart> = Vec::new();
    for quad in targets.iter().flat_map(|target| &target.quads) {
        if !quad.intersects_quad(&image_quad) {
            continue;
        }
        let corners = quad.points.map(|corner| inverse.transform_point(corner));
        if !corners.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
            return ImageOverlap::Unsupported;
        }
        parts.push(CoveredPart::of(&corners, width, height));
    }
    if parts.is_empty() {
        return ImageOverlap::Unsupported;
    }
    let covers: Vec<Rect> = parts.iter().filter_map(CoveredPart::rect).collect();
    if cover_unit_square(&covers) {
        return ImageOverlap::Full;
    }
    ImageOverlap::Partial(parts)
}

/// The part of an image that lies under one target quad.
///
/// It is kept as a shape and not as pixels, because `/Height` is only a
/// number until the samples were read: four bytes can declare four billion
/// rows.
#[derive(Debug, Clone)]
struct CoveredPart {
    /// A polygon in the unit square of image space.
    outline: Vec<Point>,
    /// Whether its sides run along the pixel grid.
    is_along_the_grid: bool,
    /// Size of the image in pixels.
    width: u32,
    height: u32,
}

impl CoveredPart {
    /// The part of the unit square inside `corners`, a quad in image space.
    fn of(corners: &[Point], width: u32, height: u32) -> Self {
        let mut outline = clip_to_band(corners, |p| p.x, 0.0, 1.0);
        outline = clip_to_band(&outline, |p| p.y, 0.0, 1.0);
        if outline.is_empty() {
            // The quads touch, but by less than the arithmetic can hold. The
            // nearest pixels are masked: masking nothing would be a silent
            // non-redaction.
            outline = corners
                .iter()
                .map(|p| Point::new(p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0)))
                .collect();
        }
        let (left, right) = extent(&outline, |p| p.x);
        let (bottom, top) = extent(&outline, |p| p.y);
        let on = |value: f64, a: f64, b: f64| (value - a).abs() < 1e-6 || (value - b).abs() < 1e-6;
        let is_along_the_grid = outline
            .iter()
            .all(|p| on(p.x, left, right) && on(p.y, bottom, top));
        Self {
            outline,
            is_along_the_grid,
            width,
            height,
        }
    }

    /// The part itself, before rounding, when it is a rectangle.
    fn rect(&self) -> Option<Rect> {
        let (left, right) = extent(&self.outline, |p| p.x);
        let (bottom, top) = extent(&self.outline, |p| p.y);
        self.is_along_the_grid.then_some(Rect {
            x: left,
            y: bottom,
            width: right - left,
            height: top - bottom,
        })
    }

    /// The pixels the part reaches into: one rectangle when its sides run
    /// along the grid, and otherwise one for each row.
    fn pixel_rects(&self) -> impl Iterator<Item = ImagePixelRect> + '_ {
        // PDF is Y-up and an image Y-down: row 0 is at y = 1.
        let (bottom, top) = extent(&self.outline, |p| p.y);
        let (first_row, rows) = pixel_span(1.0 - top, 1.0 - bottom, self.height);
        let step = if self.is_along_the_grid { rows } else { 1 };
        (0..rows / step).map(move |index| {
            let row = first_row + index;
            let (left, right) = if self.is_along_the_grid {
                extent(&self.outline, |p| p.x)
            } else {
                self.extent_in_row(row)
            };
            let (x, w) = pixel_span(left, right, self.width);
            ImagePixelRect {
                x,
                y: row,
                w,
                h: step,
            }
        })
    }

    fn extent_in_row(&self, row: u32) -> (f64, f64) {
        let edge = |row: u32| 1.0 - f64::from(row) / f64::from(self.height);
        // Rounding can leave a sliver just outside the row it was counted
        // to. It is looked for a hair further, and never dropped.
        for slack in [0.0, 1e-9] {
            let slice = clip_to_band(
                &self.outline,
                |p| p.y,
                edge(row + 1) - slack,
                edge(row) + slack,
            );
            if !slice.is_empty() {
                return extent(&slice, |p| p.x);
            }
        }
        extent(&self.outline, |p| p.x)
    }

    /// Adds to `key` what tells this part from others that cover different
    /// pixels.
    fn add_to_key(&self, key: &mut String) {
        if self.is_along_the_grid {
            for ImagePixelRect { x, y, w, h } in self.pixel_rects() {
                *key += &format!("{x} {y} {w} {h};");
            }
        } else {
            for point in &self.outline {
                *key += &format!("{:x},{:x} ", point.x.to_bits(), point.y.to_bits());
            }
            key.push(';');
        }
    }
}

/// The pixels of a line of `count` that the part `from..to` of the unit
/// interval reaches into, as start and length. At least one: a target that
/// grazes an image still masks what it touched, and never the whole image.
fn pixel_span(from: f64, to: f64, count: u32) -> (u32, u32) {
    let first = ((from * f64::from(count)).floor().max(0.0) as u32).min(count - 1);
    let end = ((to * f64::from(count)).ceil().max(0.0) as u32).clamp(first + 1, count);
    (first, end - first)
}

fn extent(points: &[Point], axis: impl Fn(&Point) -> f64) -> (f64, f64) {
    points
        .iter()
        .map(axis)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        })
}

/// The part of a polygon where `axis` lies between `low` and `high`
/// (Sutherland and Hodgman).
fn clip_to_band(
    polygon: &[Point],
    axis: impl Fn(&Point) -> f64,
    low: f64,
    high: f64,
) -> Vec<Point> {
    let mut output = polygon.to_vec();
    for (bound, sign) in [(low, 1.0), (high, -1.0)] {
        let input = std::mem::take(&mut output);
        for (index, point) in input.iter().enumerate() {
            let previous = &input[(index + input.len() - 1) % input.len()];
            let (here, before) = (
                sign * (axis(point) - bound),
                sign * (axis(previous) - bound),
            );
            if (here < 0.0) != (before < 0.0) {
                let t = before / (before - here);
                output.push(Point::new(
                    previous.x + t * (point.x - previous.x),
                    previous.y + t * (point.y - previous.y),
                ));
            }
            if here >= 0.0 {
                output.push(*point);
            }
        }
    }
    output
}

/// Whether the rectangles together leave nothing of the unit square out.
///
/// The lower left corner of a part left out lies at the left edge of the
/// square or the right edge of a rectangle, and at the lower edge of the
/// square or the upper edge of a rectangle. So it is enough to test the
/// points next to those corners.
fn cover_unit_square(rects: &[Rect]) -> bool {
    const NUDGE: f64 = 1e-6;
    let is_covered = |x: f64, y: f64| {
        x >= 1.0
            || y >= 1.0
            || rects
                .iter()
                .any(|rect| rect.x <= x && x <= rect.max_x() && rect.y <= y && y <= rect.max_y())
    };
    let corner = Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };
    let edges = || rects.iter().chain([&corner]);
    edges().all(|right| edges().all(|top| is_covered(right.max_x() + NUDGE, top.max_y() + NUDGE)))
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
    plan: &NormalizedRedactionPlan,
    borrowed: &BorrowedNames,
    report: &mut ApplyReport,
    displaced: &mut Displaced,
) -> PdfResult<()> {
    let outcome = neutralize_image_operations(
        operations,
        targets,
        page_transform,
        xobjects,
        Matrix::identity(),
    )?;
    let partly = outcome.partial_masks.iter().map(|(image, _)| image);
    let removed = outcome.removed.iter().chain(&outcome.removed_unsupported);
    for image in removed.chain(partly) {
        credit(
            &mut report.targets,
            image.met_by.iter().copied(),
            |report| &mut report.images_removed,
        );
    }
    report.image_draws_removed += outcome.removed.len();
    report.image_draws_removed_unsupported += outcome.removed_unsupported.len();
    if !outcome.removed.is_empty() {
        report.warnings.push(format!(
            "page {page_index}: intersecting images were removed at invocation level"
        ));
    }
    if !outcome.removed_unsupported.is_empty() {
        report.warnings.push(format!(
            "page {page_index}: image(s) {} removed entirely instead of partially masked \
             (geometry could not be computed)",
            names_of(&outcome.removed_unsupported)
        ));
    }
    let mut displaced_uses = outcome.removed;
    displaced_uses.extend(outcome.removed_unsupported);

    // One copy for each set of pixels: at two places the targets can cover
    // different parts of an image.
    let mut images: BTreeMap<ObjectRef, MaskedImageUses> = BTreeMap::new();
    for (image, parts) in outcome.partial_masks {
        images
            .entry(image.object_ref)
            .or_insert_with(|| MaskedImageUses::new(file, image.object_ref))
            .add(image, parts);
    }
    let mut copies: Vec<(Vec<ImageUse>, ObjectRef)> = Vec::new();
    for (original_ref, image) in images {
        let uses = || image.copies.iter().flat_map(|copy| &copy.uses);
        let names = names_of(uses());
        let mut notes = Vec::new();
        let masked: PdfResult<Vec<ObjectRef>> = image
            .copies
            .iter()
            .map(|copy| {
                mask_image(
                    file,
                    &pages[page_index],
                    page_index,
                    original_ref,
                    &copy.parts,
                    &names,
                    plan.fill_color,
                    &mut notes,
                )
            })
            .collect();
        match masked {
            Ok(masked) => {
                report.image_draws_masked += uses().count();
                for (copy, copy_ref) in image.copies.iter().zip(masked) {
                    copies.push((copy.uses.clone(), copy_ref));
                }
                // Each copy has the same to say.
                for note in notes {
                    if !report.warnings.contains(&note) {
                        report.warnings.push(note);
                    }
                }
                if image.is_shared_by_different_parts {
                    report.warnings.push(format!(
                        "page {page_index}: image(s) {names} are covered in part at too many \
                         places for a copy each; some share one, on which more is masked than \
                         the targets cover"
                    ));
                }
            }
            // Dropping an image the caller never asked to lose is a
            // decision, not a detail, so the default refuses. The pre-flight
            // has already answered this question for every dict-level
            // blocker; what reaches here is the residue only a decode can
            // see.
            Err(PdfError::Unsupported(reason))
                if plan.unsupported_image_fallback == UnsupportedImageFallback::Remove =>
            {
                for image in uses() {
                    drop_operation(operations, image.op_index);
                }
                report.image_draws_removed_unsupported += uses().count();
                report.warnings.push(format!(
                    "page {page_index}: image(s) {names} removed entirely instead of \
                     partially masked: {reason}"
                ));
            }
            Err(other) => return Err(other),
        }
        displaced_uses.extend(image.copies.into_iter().flat_map(|copy| copy.uses));
    }
    if !copies.is_empty() {
        let page = &mut pages[page_index];
        draw_copies(file, page, operations, xobjects, borrowed, &copies)?;
    }

    for image in displaced_uses {
        displaced.originals.push(DisplacedOriginal {
            page_index,
            names: image.name,
            original_ref: image.object_ref,
            kind: DisplacedKind::Image,
            copy_ref: None,
        });
    }
    Ok(())
}

/// The names of the images, each once.
fn names_of<'a>(uses: impl IntoIterator<Item = &'a ImageUse>) -> String {
    let mut names = BTreeSet::new();
    for image in uses {
        names.insert(image.name.clone());
    }
    names.into_iter().collect::<Vec<_>>().join(", ")
}

/// The places where a page draws one image that is covered in part there.
struct MaskedImageUses {
    copies: Vec<MaskedCopy>,
    /// The copy each set of covered pixels has.
    by_part: BTreeMap<String, usize>,
    max_copies: usize,
    is_shared_by_different_parts: bool,
}

/// One masked copy: what is painted over on it, and where it is drawn.
#[derive(Default)]
struct MaskedCopy {
    uses: Vec<ImageUse>,
    parts: Vec<CoveredPart>,
}

impl MaskedImageUses {
    fn new(file: &PdfFile, image: ObjectRef) -> Self {
        /// How much the copies of one image on one page may hold. A few
        /// bytes of page content must not cost a scan each.
        const MAX_COPIES: u64 = 256;
        const MAX_PIXELS: u64 = 1 << 27;
        let copies = MAX_PIXELS / declared_pixels(file, image).max(1);
        Self {
            copies: Vec::new(),
            by_part: BTreeMap::new(),
            max_copies: copies.clamp(1, MAX_COPIES) as usize,
            is_shared_by_different_parts: false,
        }
    }

    /// Past the limit the last copy takes everything that is covered at the
    /// places left: too much is masked there then, never too little.
    fn add(&mut self, image: ImageUse, parts: Vec<CoveredPart>) {
        let mut key = String::new();
        for part in &parts {
            part.add_to_key(&mut key);
        }
        if let Some(index) = self.by_part.get(&key) {
            self.copies[*index].uses.push(image);
            return;
        }
        if self.copies.len() < self.max_copies {
            self.copies.push(MaskedCopy::default());
        } else {
            self.is_shared_by_different_parts = true;
        }
        let index = self.copies.len() - 1;
        self.by_part.insert(key, index);
        self.copies[index].uses.push(image);
        self.copies[index].parts.extend(parts);
    }
}

/// How many pixels an image and its masks have by their dictionaries.
fn declared_pixels(file: &PdfFile, image: ObjectRef) -> u64 {
    let stream_dict = |object_ref: ObjectRef| match file.objects.get(&object_ref) {
        Some(PdfObject::Stream(stream)) => Some(&stream.dict),
        _ => None,
    };
    let pixels = |dict: &PdfDictionary| {
        ["Width", "Height"]
            .iter()
            .map(|key| {
                let value = dict.get(*key).and_then(|value| file.resolve(value).ok());
                let number = value.and_then(PdfValue::as_integer).unwrap_or(0);
                u64::try_from(number).unwrap_or(0)
            })
            .fold(1, u64::saturating_mul)
    };
    let Some(dict) = stream_dict(image) else {
        return 0;
    };
    let masks = ["SMask", "Mask"]
        .iter()
        .filter_map(|key| match dict.get(*key) {
            Some(PdfValue::Reference(mask)) => stream_dict(*mask),
            _ => None,
        });
    masks.map(pixels).fold(pixels(dict), u64::saturating_add)
}

/// Makes the `Do` operations draw the masked copies they are listed with.
///
/// A name keeps its place for one copy when what else the page draws has no
/// use for the original. Otherwise the copy gets a new name and that one
/// keeps the original: for a place without a target, or for a Form or a stamp,
/// which may look up a name that it does not define itself.
fn draw_copies(
    file: &mut PdfFile,
    page: &mut PageInfo,
    operations: &mut [Operation],
    xobjects: &BTreeMap<String, XObjectKind>,
    borrowed: &BorrowedNames,
    copies: &[(Vec<ImageUse>, ObjectRef)],
) -> PdfResult<()> {
    let names = names_with(file, &page.resources, &XObjectNames::new());
    let mut others = operations.to_vec();
    for image in copies.iter().flat_map(|(uses, _)| uses) {
        drop_operation(&mut others, image.op_index);
    }
    let drawn_besides = drawn_objects(file, &others, names.clone());
    let is_free = |name: &str| match (&drawn_besides, names.get(name)) {
        (Some(drawn), Some(original)) => {
            !drawn.contains(original) && !borrowed.has(file, Named::XObject, name)
        }
        _ => false,
    };
    let mut rebound: BTreeSet<String> = BTreeSet::new();
    let taken = crate::forms::xobject_entries(file, &page.resources)?;
    let mut entries: BTreeMap<String, ObjectRef> = BTreeMap::new();
    let mut numbers: BTreeMap<String, usize> = BTreeMap::new();
    for (uses, copy_ref) in copies {
        // What this copy is called for each name the image had.
        let mut known: BTreeMap<String, usize> = BTreeMap::new();
        let mut new_names: Vec<String> = Vec::new();
        for image in uses {
            let index = *known.entry(image.name.clone()).or_insert(new_names.len());
            if index == new_names.len() {
                let new_name = if is_free(&image.name) && rebound.insert(image.name.clone()) {
                    image.name.clone()
                } else {
                    let number = numbers.entry(image.name.clone()).or_default();
                    unused_name(&image.name, number, |name| {
                        xobjects.contains_key(name)
                            || taken.is_some_and(|taken| taken.contains_key(name))
                            || entries.contains_key(name)
                    })
                };
                entries.insert(new_name.clone(), *copy_ref);
                new_names.push(new_name);
            }
            operations[image.op_index].operands[0] = PdfValue::Name(new_names[index].clone());
        }
    }
    page.resources = with_xobjects(file, &page.resources, entries).into();
    write_page_resources_inline(file, page.page_ref, PdfDictionary::clone(&page.resources))
}

#[cfg(test)]
mod tests {
    use super::{
        CoveredPart, ImageOverlap, ImageUse, MaskedImageUses, compute_image_pixel_rect,
        rescale_rect,
    };
    use crate::image_mask::ImagePixelRect;
    use crate::test_targets::target;
    use pdf_graphics::{Matrix, Point, Quad, Rect};
    use pdf_objects::{
        ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfStream, PdfValue, XrefForm,
    };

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

    fn image_dimensions(width: i64, height: i64) -> Option<(i64, i64)> {
        Some((width, height))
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
                compute_image_pixel_rect(image_dimensions(32, 32), image_placement(), &targets),
                ImageOverlap::Partial(_)
            ),
            "the same placement is an ordinary partial overlap at a representable size"
        );

        for (width, height) in [(4_294_967_296, 32), (32, 4_294_967_296), (1 << 33, 1 << 33)] {
            let dict = image_dimensions(width, height);
            assert!(
                matches!(
                    compute_image_pixel_rect(dict, image_placement(), &targets),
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
            match compute_image_pixel_rect(dict, image_placement(), &[&hit]) {
                ImageOverlap::Partial(actual) => {
                    assert_eq!(pixel_rects(&actual), [expected], "graze {rect:?}")
                }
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

        match compute_image_pixel_rect(image_dimensions(32, 32), rotated, &[&hit]) {
            ImageOverlap::Partial(parts) => {
                let rects = pixel_rects(&parts);
                let [rect] = rects[..] else {
                    panic!("one row of pixels is one rectangle: {rects:?}")
                };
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

    fn pixel_rects(parts: &[CoveredPart]) -> Vec<ImagePixelRect> {
        parts.iter().flat_map(CoveredPart::pixel_rects).collect()
    }

    /// The pixels of a 32x32 image that `overlap` masks, row by row.
    fn masked_pixels(overlap: ImageOverlap) -> Vec<(u32, u32)> {
        let ImageOverlap::Partial(parts) = overlap else {
            panic!("expected a partial overlap, got {overlap:?}");
        };
        let rects = pixel_rects(&parts);
        (0..32)
            .flat_map(|y| (0..32).map(move |x| (x, y)))
            .filter(|(x, y)| {
                rects.iter().any(|rect| {
                    (rect.x..rect.x + rect.w).contains(x) && (rect.y..rect.y + rect.h).contains(y)
                })
            })
            .collect()
    }

    fn page_rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn two_targets_do_not_mask_what_lies_between_them() {
        // Just under two pixels square each, so that rounding cannot take a
        // third: lower left and upper right corner.
        let low = target(vec![page_rect(72.0, 600.0, 9.9, 9.9).to_quad()]);
        let high = target(vec![page_rect(222.1, 750.1, 9.9, 9.9).to_quad()]);
        let overlap =
            compute_image_pixel_rect(image_dimensions(32, 32), image_placement(), &[&low, &high]);
        let expected = [
            (30, 0),
            (31, 0),
            (30, 1),
            (31, 1),
            (0, 30),
            (1, 30),
            (0, 31),
            (1, 31),
        ];
        assert_eq!(masked_pixels(overlap), expected);
    }

    #[test]
    fn two_targets_that_cover_an_image_together_drop_it() {
        // The lower one ends at row 12, the upper one starts there.
        let low = target(vec![page_rect(70.0, 590.0, 170.0, 110.0).to_quad()]);
        let high = target(vec![page_rect(70.0, 700.0, 170.0, 70.0).to_quad()]);
        let dimensions = image_dimensions(32, 32);
        let both = compute_image_pixel_rect(dimensions, image_placement(), &[&low, &high]);
        assert!(matches!(both, ImageOverlap::Full), "{both:?}");
        let one = compute_image_pixel_rect(dimensions, image_placement(), &[&low]);
        assert_eq!(masked_pixels(one).len(), 32 * 20);
        // One sample is masked, not dropped, when a part of it is covered.
        let one = compute_image_pixel_rect(image_dimensions(1, 1), image_placement(), &[&low]);
        assert!(matches!(one, ImageOverlap::Partial(_)), "{one:?}");
    }

    #[test]
    fn a_slanted_target_masks_the_pixels_under_it() {
        // A square standing on its corner in the middle of the image, from
        // pixel 8 to pixel 24 both ways. In the row k steps from its corner
        // it is 2k + 2 pixels wide at the wider edge, less a hundredth of a
        // point, so that rounding cannot take one more.
        let (x, y, reach) = (152.0, 680.0, 39.99);
        let diamond = Quad {
            points: [
                Point::new(x, y - reach),
                Point::new(x + reach, y),
                Point::new(x, y + reach),
                Point::new(x - reach, y),
            ],
        };
        let hit = target(vec![diamond]);
        let overlap =
            compute_image_pixel_rect(image_dimensions(32, 32), image_placement(), &[&hit]);
        let expected: Vec<(u32, u32)> = (8..24)
            .flat_map(|row: u32| {
                let half = if row < 16 { row - 7 } else { 24 - row };
                (16 - half..16 + half).map(move |x| (x, row))
            })
            .collect();
        assert_eq!(masked_pixels(overlap), expected);
    }

    #[test]
    fn a_big_image_shares_its_last_copy_and_a_small_one_has_one_each() {
        // 2^26 pixels fit twice into what the copies of an image may hold.
        for (side, expected) in [(8192, vec![1, 3]), (8, vec![1, 1, 2])] {
            let size = image_dimensions(side, side);
            let image = ObjectRef::new(1, 0);
            let stream = PdfStream {
                dict: PdfDictionary::from([
                    ("Width".to_string(), PdfValue::Integer(side)),
                    ("Height".to_string(), PdfValue::Integer(side)),
                ]),
                data: Vec::new().into(),
            };
            let file = PdfFile {
                version: "1.7".to_string(),
                objects: [(image, PdfObject::Stream(stream))].into(),
                trailer: PdfDictionary::new(),
                max_object_number: 1,
                xref_form: XrefForm::Classic,
            };
            let mut uses = MaskedImageUses::new(&file, image);
            // A quarter, a half and three quarters of the width, and the
            // last once more.
            for (op_index, width) in [40.0, 80.0, 120.0, 120.0].into_iter().enumerate() {
                let hit = target(vec![page_rect(72.0, 590.0, width, 180.0).to_quad()]);
                let overlap = compute_image_pixel_rect(size, image_placement(), &[&hit]);
                let ImageOverlap::Partial(parts) = overlap else {
                    panic!("expected a partial overlap, got {overlap:?}");
                };
                let name = "Im1".to_string();
                let place = ImageUse {
                    op_index,
                    name,
                    object_ref: image,
                    met_by: Vec::new(),
                };
                uses.add(place, parts);
            }
            let places: Vec<usize> = uses.copies.iter().map(|copy| copy.uses.len()).collect();
            assert_eq!(places, expected);
            assert_eq!(uses.is_shared_by_different_parts, side == 8192);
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
