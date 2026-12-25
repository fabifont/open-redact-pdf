//! Text that reaches the page through a paint and not through a
//! text-showing operator of a stream the engine rewrites: in the cell of a
//! tiling pattern (ISO 32000-1 8.7.3) or in the group of a soft mask
//! (11.6.5.3). Such text cannot be edited here, so it is refused.

use std::collections::BTreeSet;

use crate::content::matrix_from_operands;
use pdf_content::{Operation, parse_content_stream};
use pdf_graphics::{Matrix, PageBox, Point, Rect, StateStack};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, decode_stream,
};
use pdf_targets::{NormalizedPageTarget, targets_select_glyph};
use pdf_text::analyze_page_text;

const MAX_DEPTH: usize = 16;

/// A paint whose appearance comes from a content stream of its own.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PaintSource<'a> {
    /// A tiling pattern, by its name in `/Resources /Pattern`.
    TilingPattern(&'a str),
    /// The soft mask of a graphics state, by its name in
    /// `/Resources /ExtGState`.
    #[allow(dead_code)] // For the vector step.
    SoftMask(&'a str),
}

/// Whether the content stream behind `source` shows text, following nested
/// Forms, patterns and soft masks. `Ok(true)` and any error both mean the
/// caller must refuse; only `Ok(false)` allows it to cut or drop the paint.
///
/// A shading pattern, a graphics state without a soft mask and a reference
/// to nothing show no text. A name that `resources` does not define is an
/// error, because some renderers find it in the resources of a caller.
pub(crate) fn paint_source_contains_text(
    file: &PdfFile,
    resources: &PdfDictionary,
    source: PaintSource<'_>,
) -> PdfResult<bool> {
    let scopes = [resources];
    let (what, category, name) = match source {
        PaintSource::TilingPattern(name) => ("tiling pattern", "Pattern", name),
        PaintSource::SoftMask(name) => ("soft mask of graphics state", "ExtGState", name),
    };
    let answer = (|| {
        let Some(value) = entry(file, &scopes, category, name)? else {
            return Err(PdfError::Unsupported("no such resource".to_string()));
        };
        let stream = match source {
            PaintSource::TilingPattern(_) => stream_at(file, value),
            PaintSource::SoftMask(_) => soft_mask_group(file, value),
        };
        match stream {
            Some(stream) => shows_text(file, stream, &scopes, &mut BTreeSet::new(), 0),
            None => Ok(false),
        }
    })();
    answer.map_err(|error| {
        PdfError::Unsupported(format!(
            "{what} /{name} intersects a redaction target and cannot be checked for text: {error}"
        ))
    })
}

/// Refuses the content stream `operations` when a target meets text it
/// cannot take out: a path, or a Form that inherits the colour, painted with
/// a pattern whose cell shows text, or text in a soft mask. The text of a
/// mask is placed where the mask puts it, whether or not anything is painted
/// through it there: poppler extracts it either way.
///
/// `base_ctm` is the matrix the stream starts with.
pub(crate) fn refuse_text_behind_paint(
    file: &PdfFile,
    resources: &PdfDictionary,
    operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    base_ctm: Matrix,
) -> PdfResult<()> {
    #[derive(Clone, Copy)]
    struct State<'a> {
        ctm: Matrix,
        fill: Option<&'a str>,
        stroke: Option<&'a str>,
    }
    let mut state = State {
        ctm: base_ctm,
        fill: None,
        stroke: None,
    };
    let mut saved = StateStack::new();
    let mut path: Option<Rect> = None;
    // What is known of the masks met so far; a page can set one very often.
    let mut masks: Vec<(ObjectRef, bool)> = Vec::new();

    for operation in operations {
        let operands = &operation.operands;
        let last_name = operands.last().and_then(PdfValue::as_name);
        match operation.operator.as_str() {
            "q" => saved.push(state),
            "Q" => state = saved.pop().unwrap_or(state),
            "cm" => state.ctm = matrix_from_operands(operands)?.multiply(state.ctm),
            "scn" => state.fill = last_name,
            "SCN" => state.stroke = last_name,
            "cs" | "sc" | "g" | "rg" | "k" => state.fill = None,
            "CS" | "SC" | "G" | "RG" | "K" => state.stroke = None,
            "gs" => {
                let name = last_name.unwrap_or_default();
                let Some(group) = entry(file, &[resources], "ExtGState", name)?
                    .and_then(|value| soft_mask_group(file, value))
                else {
                    continue;
                };
                let has_text = match masks.iter().find(|(mask, _)| *mask == group.0) {
                    Some((_, known)) => *known,
                    None => {
                        let found = shows_text(file, group, &[resources], &mut BTreeSet::new(), 0)
                            .map_err(|error| {
                                refusal("the soft mask of graphics state", name, &error)
                            })?;
                        masks.push((group.0, found));
                        found
                    }
                };
                if has_text {
                    let placement = state.ctm.multiply(page_transform);
                    match mask_text_meets(file, group, resources, targets, placement) {
                        Ok(false) => {}
                        Ok(true) => {
                            return Err(PdfError::Unsupported(format!(
                                "text in the soft mask of graphics state /{name} lies under a \
                                 redaction target and cannot be removed"
                            )));
                        }
                        Err(error) => {
                            return Err(refusal("the soft mask of graphics state", name, &error));
                        }
                    }
                }
            }
            "m" | "l" | "c" | "v" | "y" | "re" => {
                let numbers: Vec<f64> = operands.iter().filter_map(PdfValue::as_number).collect();
                let corners = match (operation.operator.as_str(), numbers.as_slice()) {
                    ("re", [x, y, width, height]) => Rect {
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                    }
                    .to_quad()
                    .points
                    .to_vec(),
                    _ => numbers
                        .chunks_exact(2)
                        .map(|pair| Point::new(pair[0], pair[1]))
                        .collect(),
                };
                for corner in corners {
                    let at = page_transform.transform_point(state.ctm.transform_point(corner));
                    let spot = Rect {
                        x: at.x,
                        y: at.y,
                        width: 0.0,
                        height: 0.0,
                    };
                    path = Some(path.map_or(spot, |bounds| bounds.union(&spot)));
                }
            }
            operator @ ("f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "n") => {
                let Some(bounds) = path.take() else { continue };
                let fill = state.fill.filter(|_| !matches!(operator, "S" | "s" | "n"));
                let stroke = state
                    .stroke
                    .filter(|_| !matches!(operator, "f" | "F" | "f*" | "n"));
                if fill.is_none() && stroke.is_none()
                    || !targets.iter().any(|target| target.intersects_rect(&bounds))
                {
                    continue;
                }
                refuse_pattern_text(file, resources, fill.into_iter().chain(stroke))?;
            }
            // A Form starts with the colours current here (8.10.1), and its
            // own stream does not say which they are.
            "Do" if state.fill.or(state.stroke).is_some() => {
                let name = last_name.unwrap_or_default();
                let placement = state.ctm.multiply(page_transform);
                if form_meets(file, resources, name, targets, placement)? {
                    let inherited = state.fill.into_iter().chain(state.stroke);
                    refuse_pattern_text(file, resources, inherited)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn refuse_pattern_text<'a>(
    file: &PdfFile,
    resources: &PdfDictionary,
    names: impl Iterator<Item = &'a str>,
) -> PdfResult<()> {
    for name in names {
        if paint_source_contains_text(file, resources, PaintSource::TilingPattern(name))? {
            return Err(PdfError::Unsupported(format!(
                "text in tiling pattern /{name} is painted under a redaction target and cannot \
                 be removed"
            )));
        }
    }
    Ok(())
}

/// Whether the XObject `name` is a Form with a target on its box. An
/// unreadable box counts as met, and so does a name that is not in
/// `resources`: the Form step has renamed the copies of the Forms it rewrote.
fn form_meets(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
    targets: &[&NormalizedPageTarget],
    placement: Matrix,
) -> PdfResult<bool> {
    let Some(value) = entry(file, &[resources], "XObject", name)? else {
        return Ok(true);
    };
    let Some((_, stream)) = stream_at(file, value).filter(|(_, stream)| is_form(file, stream))
    else {
        return Ok(false);
    };
    let numbers = |key| -> Option<Vec<PdfValue>> {
        let values = file.resolve(stream.dict.get(key)?).ok()?.as_array()?;
        let values = values.iter().map(|value| file.resolve(value).ok().cloned());
        values.collect()
    };
    let matrix = match numbers("Matrix") {
        Some(values) => matrix_from_operands(&values)?,
        None => Matrix::identity(),
    };
    let corners = numbers("BBox").unwrap_or_default();
    let corners: Vec<f64> = corners.iter().filter_map(PdfValue::as_number).collect();
    let [x, y, right, top] = corners[..] else {
        return Ok(true);
    };
    let area = Rect {
        x,
        y,
        width: right - x,
        height: top - y,
    };
    let quad = area.to_quad().transform(matrix.multiply(placement));
    Ok(targets.iter().any(|target| target.intersects_quad(&quad)))
}

fn is_form(file: &PdfFile, stream: &PdfStream) -> bool {
    let subtype = stream.dict.get("Subtype").map(|value| file.resolve(value));
    matches!(subtype, Some(Ok(PdfValue::Name(name))) if name == "Form")
}

fn refusal(what: &str, name: &str, error: &PdfError) -> PdfError {
    PdfError::Unsupported(format!(
        "{what} /{name} cannot be checked for text under a redaction target: {error}"
    ))
}

type StreamAt<'a> = (ObjectRef, &'a PdfStream);

/// Whether a target meets a glyph of the mask `group`. `placement` maps the
/// space the graphics state was set in to page space.
fn mask_text_meets(
    file: &PdfFile,
    (group_ref, group): StreamAt<'_>,
    callers: &PdfDictionary,
    targets: &[&NormalizedPageTarget],
    placement: Matrix,
) -> PdfResult<bool> {
    let resources = match group.dict.get("Resources") {
        Some(own) => file.resolve_dict(own)?,
        None => callers,
    };
    let matrix = match group.dict.get("Matrix").map(|value| file.resolve(value)) {
        Some(Ok(PdfValue::Array(values))) => matrix_from_operands(values)?,
        _ => Matrix::identity(),
    };
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
    // Read as a page whose space is the group's own.
    let page = PageInfo {
        page_ref: group_ref,
        resources: resources.clone(),
        page_box: PageBox {
            media_box: area,
            crop_box: area,
            rotate: 0,
            user_unit: 1.0,
        },
        content_refs: vec![group_ref],
        annotation_refs: Vec::new(),
    };
    let glyphs = analyze_page_text(file, 0, &page)?.glyphs;
    let placement = matrix.multiply(placement);
    // No glyph of its own: the text is in a pattern or a mask inside it.
    Ok(glyphs.is_empty()
        || glyphs
            .iter()
            .any(|glyph| targets_select_glyph(targets, &glyph.selection.transform(placement), 0.0)))
}

/// The resource `name`, innermost scope first. Null and a reference to
/// nothing are returned: they are a definition, of nothing.
fn entry<'a>(
    file: &'a PdfFile,
    scopes: &[&'a PdfDictionary],
    category: &str,
    name: &str,
) -> PdfResult<Option<&'a PdfValue>> {
    for scope in scopes.iter().rev() {
        if let Some(entries) = scope.get(category) {
            if let Some(value) = file.resolve_dict(entries)?.get(name) {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

fn stream_at<'a>(file: &'a PdfFile, value: &PdfValue) -> Option<StreamAt<'a>> {
    match value {
        PdfValue::Reference(object_ref) => match file.objects.get(object_ref) {
            Some(PdfObject::Stream(stream)) => Some((*object_ref, stream)),
            _ => None,
        },
        _ => None,
    }
}

/// The group of the soft mask the graphics state `value` sets, if any.
fn soft_mask_group<'a>(file: &'a PdfFile, value: &'a PdfValue) -> Option<StreamAt<'a>> {
    let mask = file.resolve_dict(value).ok()?.get("SMask")?;
    stream_at(file, file.resolve_dict(mask).ok()?.get("G")?)
}

fn shows_text<'a>(
    file: &'a PdfFile,
    (stream_ref, stream): StreamAt<'a>,
    callers: &[&'a PdfDictionary],
    seen: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<bool> {
    if !seen.insert(stream_ref) {
        return Ok(false);
    }
    if depth > MAX_DEPTH {
        return Err(PdfError::Unsupported(format!(
            "content nested more than {MAX_DEPTH} deep"
        )));
    }
    let mut scopes = callers.to_vec();
    if let Some(own) = stream.dict.get("Resources") {
        scopes.push(file.resolve_dict(own)?);
    }
    for operation in parse_content_stream(&decode_stream(stream)?)?.operations {
        let resource = |category| match operation.operands.last() {
            Some(PdfValue::Name(name)) => entry(file, &scopes, category, name),
            _ => Ok(None),
        };
        let inner = match operation.operator.as_str() {
            "Tj" | "TJ" | "'" | "\"" if operation.operands.iter().any(holds_codes) => {
                return Ok(true);
            }
            "Do" => resource("XObject")?
                .and_then(|value| stream_at(file, value))
                .filter(|(_, stream)| is_form(file, stream)),
            "scn" | "SCN" => resource("Pattern")?.and_then(|value| stream_at(file, value)),
            "gs" => resource("ExtGState")?.and_then(|value| soft_mask_group(file, value)),
            _ => None,
        };
        if let Some(inner) = inner {
            if shows_text(file, inner, &scopes, seen, depth + 1)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn holds_codes(operand: &PdfValue) -> bool {
    match operand {
        PdfValue::String(string) => !string.0.is_empty(),
        PdfValue::Array(items) => items.iter().any(holds_codes),
        _ => false,
    }
}
