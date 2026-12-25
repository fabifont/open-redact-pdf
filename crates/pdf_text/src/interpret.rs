//! The content-stream interpreter: walks operators, tracks graphics and
//! text state, and places every glyph a page shows.

use std::collections::{BTreeMap, BTreeSet};

use crate::display::PendingTextItem;
use crate::font::scope::{ExtGStateFontMap, load_fonts};
use crate::font::{LoadedFont, decode_font_glyphs, resolved_entry};
use crate::text::{ExtractedPageText, Glyph, GlyphLocation, InvocationPath};
use pdf_content::{Operation, ParsedPageContent, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Point, Quad, Rect, StateStack};
use pdf_objects::document::get_stream;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue, decode_stream,
};

/// Maximum Form XObject recursion depth. Prevents pathological or adversarial
/// PDFs from driving the interpreter into unbounded recursion.
const MAX_FORM_XOBJECT_DEPTH: usize = 16;

pub fn analyze_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
) -> PdfResult<ExtractedPageText> {
    let parsed = parse_page_contents(file, page)?;
    let (fonts, extgstate_fonts) = load_fonts(file, &page.resources)?;
    interpret_page_text(file, page_index, page, &parsed, &fonts, &extgstate_fonts)
}

fn interpret_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
    parsed: &ParsedPageContent,
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
) -> PdfResult<ExtractedPageText> {
    let page_transform = page.page_box.normalized_transform();
    let mut context = TextContext::new(page_index);
    let mut ctm = Matrix::identity();
    let mut ctm_stack = StateStack::resetting_to((Matrix::identity(), RuntimeTextState::default()));
    let mut text_state = RuntimeTextState::default();
    let mut xobject_stack: BTreeSet<ObjectRef> = BTreeSet::new();

    run_operations(
        file,
        &parsed.operations,
        fonts,
        extgstate_fonts,
        &page.resources,
        page_transform,
        &mut ctm,
        &mut ctm_stack,
        &mut text_state,
        &mut context,
        &mut xobject_stack,
        0,
    )?;

    Ok(ExtractedPageText::assemble(
        page_index,
        context.text,
        context.items,
        context.glyphs,
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_operations(
    file: &PdfFile,
    operations: &[Operation],
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
    resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut StateStack<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    for (operation_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push((*ctm, text_state.clone())),
            "Q" => {
                if let Some((saved_ctm, saved_text_state)) = ctm_stack.pop() {
                    *ctm = saved_ctm;
                    *text_state = saved_text_state;
                }
            }
            "gs" => {
                let gs_name = operand_name(operation, 0)?;
                if let Some((font_key, font_size)) = extgstate_fonts.get(gs_name) {
                    text_state.font = Some(font_key.clone());
                    text_state.font_size = *font_size;
                }
            }
            "cm" => {
                let matrix = matrix_from_operands(&operation.operands)?;
                *ctm = matrix.multiply(*ctm);
            }
            "BT" => {
                text_state.text_matrix = Matrix::identity();
                text_state.line_matrix = Matrix::identity();
            }
            "ET" => {}
            "Tf" => {
                let resource_name = operand_name(operation, 0)?;
                text_state.font = Some(resource_name.to_string());
                text_state.font_size = operand_number(operation, 1)?;
            }
            "Tm" => {
                text_state.text_matrix = matrix_from_operands(&operation.operands)?;
                text_state.line_matrix = text_state.text_matrix;
            }
            "Td" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                // Text/line matrix updates compose a text-space translation
                // BEFORE the current matrix (row-vector: `translate * Tm`),
                // not after. With scaled text matrices (Tm like 9.5 0 0 9.5 x y)
                // the previous `Tm * translate` form added tx/ty directly to
                // page coordinates instead of applying them in text space.
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                if ty.abs() > f64::EPSILON {
                    context.pending_line_break = true;
                }
            }
            "TD" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                text_state.leading = -ty;
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "T*" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "Tc" => text_state.character_spacing = operand_number(operation, 0)?,
            "Tw" => text_state.word_spacing = operand_number(operation, 0)?,
            "TL" => text_state.leading = operand_number(operation, 0)?,
            "Tr" => {
                text_state.text_render_mode = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_integer)
                    .unwrap_or(0);
            }
            "Ts" => text_state.text_rise = operand_number(operation, 0)?,
            "Tz" => text_state.horizontal_scaling = operand_number(operation, 0)?,
            "Tj" => {
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "'" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "\"" => {
                text_state.word_spacing = operand_number(operation, 0)?;
                text_state.character_spacing = operand_number(operation, 1)?;
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 2)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 2 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "TJ" => {
                let segments = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_array)
                    .ok_or_else(|| PdfError::Corrupt("TJ expects an array operand".to_string()))?;
                for (element_index, segment) in segments.iter().enumerate() {
                    match segment {
                        PdfValue::String(string) => show_text(
                            context,
                            operation_index,
                            ShowOperand::Array {
                                operand_index: 0,
                                element_index,
                            },
                            string,
                            text_state,
                            fonts,
                            *ctm,
                            page_transform,
                        )?,
                        value => {
                            let adjustment = value.as_number().ok_or_else(|| {
                                PdfError::Corrupt("TJ array contains unsupported value".to_string())
                            })?;
                            let scaled = -(adjustment / 1000.0)
                                * text_state.font_size
                                * (text_state.horizontal_scaling / 100.0);
                            text_state.text_matrix =
                                Matrix::translate(scaled, 0.0).multiply(text_state.text_matrix);
                        }
                    }
                }
            }
            "Do" => {
                let name = operand_name(operation, 0)?;
                enter_form_xobject(
                    file,
                    name,
                    operation_index,
                    fonts,
                    extgstate_fonts,
                    resources,
                    page_transform,
                    ctm,
                    ctm_stack,
                    text_state,
                    context,
                    xobject_stack,
                    depth,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn enter_form_xobject(
    file: &PdfFile,
    name: &str,
    operation_index: usize,
    outer_fonts: &BTreeMap<String, LoadedFont>,
    outer_extgstate: &ExtGStateFontMap,
    outer_resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut StateStack<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    if depth + 1 > MAX_FORM_XOBJECT_DEPTH {
        return Ok(());
    }
    let Some(xobject_ref) = lookup_xobject_ref(file, outer_resources, name)? else {
        return Ok(());
    };
    if !xobject_stack.insert(xobject_ref) {
        // Cycle detected — bail out of this branch without an error.
        return Ok(());
    }

    let result = (|| -> PdfResult<()> {
        let stream = get_stream(file, xobject_ref)?;
        if resolved_entry(file, &stream.dict, "Subtype").and_then(PdfValue::as_name) != Some("Form")
        {
            // Image XObjects (or unknown subtypes) carry no text — skip silently.
            return Ok(());
        }

        let form_matrix = resolved_entry(file, &stream.dict, "Matrix")
            .and_then(PdfValue::as_array)
            .map(matrix_from_pdf_values)
            .transpose()?
            .unwrap_or_else(Matrix::identity);

        let form_resources_owned: PdfDictionary = stream
            .dict
            .get("Resources")
            .map(|value| file.resolve_dict(value).cloned())
            .transpose()?
            .unwrap_or_else(|| outer_resources.clone());

        let (form_fonts, form_extgstate) = load_fonts(file, &form_resources_owned)?;
        // Inherit from the caller's maps when the Form's own Resources did not
        // declare a given resource name. This matches PDF 32000-1 § 7.8.3: the
        // Form's Resources are preferred, but the parent scope is a fall-back
        // when the Form omits an entry.
        let mut effective_fonts: BTreeMap<String, LoadedFont> = outer_fonts.clone();
        for (key, value) in form_fonts {
            effective_fonts.insert(key, value);
        }
        let mut effective_extgstate: ExtGStateFontMap = outer_extgstate.clone();
        for (key, value) in form_extgstate {
            effective_extgstate.insert(key, value);
        }

        let decoded = decode_stream(stream)?;
        let form_operations = parse_content_stream(&decoded)?.operations;

        // Form invocation is bracketed by an implicit q/Q. Save CTM and
        // text_state, pre-multiply the Form's /Matrix into the CTM, and
        // restore both on exit. The current_form marker on the context lets
        // callers (redact) tell the difference between glyphs produced by
        // the page's own content stream and glyphs produced inside this
        // Form — their operation_index and location refer to different
        // byte streams.
        let saved_ctm = *ctm;
        let saved_text_state = text_state.clone();
        let saved_form = context.current_form;
        let form_invocation: InvocationPath = context
            .invocation
            .iter()
            .copied()
            .chain([operation_index])
            .collect();
        let saved_invocation = std::mem::replace(&mut context.invocation, form_invocation);
        *ctm = form_matrix.multiply(saved_ctm);
        context.current_form = Some(xobject_ref);

        run_operations(
            file,
            &form_operations,
            &effective_fonts,
            &effective_extgstate,
            &form_resources_owned,
            page_transform,
            ctm,
            ctm_stack,
            text_state,
            context,
            xobject_stack,
            depth + 1,
        )?;

        *ctm = saved_ctm;
        *text_state = saved_text_state;
        context.current_form = saved_form;
        context.invocation = saved_invocation;
        Ok(())
    })();

    xobject_stack.remove(&xobject_ref);
    result
}

/// The object a `Do` operand names, or `None` when this scope's
/// resources do not name it.
///
/// A `/XObject` map that is present but unreadable is an error rather
/// than an empty map: answering "this scope has no XObjects" would drop
/// every Form behind it out of extraction and search silently. This
/// mirrors the redact-side twin, `pdf_redact`'s `lookup_form_ref`.
fn lookup_xobject_ref(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Option<ObjectRef>> {
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(None);
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    // The entry itself is always a reference: an XObject is a stream, and
    // a stream is only ever an indirect object (PDF 32000-1 § 7.3.8).
    match xobjects.get(name) {
        Some(PdfValue::Reference(object_ref)) => Ok(Some(*object_ref)),
        _ => Ok(None),
    }
}

fn matrix_from_pdf_values(values: &[PdfValue]) -> PdfResult<Matrix> {
    if values.len() != 6 {
        return Err(PdfError::Corrupt(
            "Matrix array must have six numeric entries".to_string(),
        ));
    }
    let mut numbers = [0.0; 6];
    for (slot, value) in numbers.iter_mut().zip(values.iter()) {
        *slot = value
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("Matrix entry is not a number".to_string()))?;
    }
    Ok(Matrix {
        a: numbers[0],
        b: numbers[1],
        c: numbers[2],
        d: numbers[3],
        e: numbers[4],
        f: numbers[5],
    })
}

#[derive(Debug, Clone, Copy)]
enum ShowOperand {
    Direct {
        operand_index: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
    },
}

#[derive(Debug, Clone)]
struct RuntimeTextState {
    text_matrix: Matrix,
    line_matrix: Matrix,
    font_size: f64,
    character_spacing: f64,
    word_spacing: f64,
    text_rise: f64,
    horizontal_scaling: f64,
    leading: f64,
    font: Option<String>,
    /// PDF text rendering mode. Mode 3 = invisible (used in OCR/PDF-A).
    text_render_mode: i64,
}

impl Default for RuntimeTextState {
    fn default() -> Self {
        Self {
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
            font_size: 12.0,
            character_spacing: 0.0,
            word_spacing: 0.0,
            text_rise: 0.0,
            horizontal_scaling: 100.0,
            leading: 0.0,
            font: None,
            text_render_mode: 0,
        }
    }
}

struct TextContext {
    text: String,
    items: Vec<PendingTextItem>,
    glyphs: Vec<Glyph>,
    pending_line_break: bool,
    /// The Form XObject reference whose content is currently being
    /// interpreted. `None` while the page's own content stream is active.
    /// Glyphs pushed while this is `Some(_)` carry the same reference in
    /// their `source_form` field so downstream consumers (redact, in
    /// particular) can identify which stream holds the glyph's bytes.
    current_form: Option<ObjectRef>,
    /// The `Do` path every glyph pushed now carries.
    invocation: InvocationPath,
}

impl TextContext {
    fn new(page_index: usize) -> Self {
        let _ = page_index;
        Self {
            text: String::new(),
            items: Vec::new(),
            glyphs: Vec::new(),
            pending_line_break: false,
            current_form: None,
            invocation: InvocationPath::default(),
        }
    }
}

/// The layout band every glyph gets, in em from the baseline. Search
/// highlights and line clustering are measured on it. It is lower than the
/// tallest letters so that the boxes of adjacent rows stay apart.
const LAYOUT_BAND: (f64, f64) = (-0.12, 0.68);

/// Width, in em, of the layout box of a glyph whose advance width is zero
/// or negative. Enough for the box to have a direction and to be hit by a
/// target made from it, and far too little to be seen.
const HAIRLINE_WIDTH: f64 = 0.001;

/// Below this advance width, in 1/1000 em, the width says nothing about
/// where the ink is: a combining accent, or a font that leaves all movement
/// to `TJ`.
const MIN_INK_WIDTH_UNITS: f64 = 100.0;

/// How far such a glyph's selection box reaches to each side of its
/// origin, in em.
const UNKNOWN_INK_REACH: f64 = 0.5;

/// The least extent of a selection box in page space, in points. A font
/// size or a scale of zero draws nothing, but the text is still there to be
/// copied, so a target has to be able to hit it.
const MIN_SELECTION_EXTENT: f64 = 0.1;

/// The three things a glyph's place is used for, apart from moving the pen.
struct GlyphBoxes {
    quad: Quad,
    selection: Quad,
    trailing_gap: f64,
}

/// `advance` is the whole pen movement in text space, spacing included
/// (ISO 32000-1 9.4.4). Font size and horizontal scaling keep their signs:
/// with a negative one the glyph really extends the other way.
fn place_glyph(
    text_state: &RuntimeTextState,
    width_units: f64,
    advance: f64,
    text_to_page: Matrix,
) -> GlyphBoxes {
    let em_height = text_state.font_size;
    let em_width = em_height * text_state.horizontal_scaling / 100.0;
    // Not normalised: the first edge runs in the writing direction, which
    // is what line clustering reads from it.
    let page_quad = |(left, right): (f64, f64), (bottom, top): (f64, f64)| {
        let (left, right) = (left * em_width, right * em_width);
        let bottom = text_state.text_rise + bottom * em_height;
        let top = text_state.text_rise + top * em_height;
        Quad {
            points: [
                Point::new(left, bottom),
                Point::new(right, bottom),
                Point::new(right, top),
                Point::new(left, top),
            ],
        }
        .transform(text_to_page)
    };

    let width = width_units / 1000.0;
    let layout_extent = if width >= HAIRLINE_WIDTH {
        (0.0, width)
    } else {
        (-HAIRLINE_WIDTH, 0.0)
    };
    let selection_extent = if width_units >= MIN_INK_WIDTH_UNITS {
        (0.0, width)
    } else {
        let reach = width.abs().max(UNKNOWN_INK_REACH);
        (-reach, reach)
    };

    let gap = (advance - layout_extent.1 * em_width) * if em_width < 0.0 { -1.0 } else { 1.0 };
    GlyphBoxes {
        quad: page_quad(layout_extent, LAYOUT_BAND),
        selection: with_min_extent(page_quad(selection_extent, LAYOUT_BAND)),
        trailing_gap: gap.max(0.0) * text_to_page.a.hypot(text_to_page.b),
    }
}

/// `quad`, or its bounding rect grown to [`MIN_SELECTION_EXTENT`] when it
/// is too flat for any target to intersect.
fn with_min_extent(quad: Quad) -> Quad {
    let mut bounds = quad.bounding_rect();
    if bounds.width >= MIN_SELECTION_EXTENT && bounds.height >= MIN_SELECTION_EXTENT {
        return quad;
    }
    let pad_x = (MIN_SELECTION_EXTENT - bounds.width).max(0.0) / 2.0;
    let pad_y = (MIN_SELECTION_EXTENT - bounds.height).max(0.0) / 2.0;
    bounds.x -= pad_x;
    bounds.y -= pad_y;
    bounds.width += 2.0 * pad_x;
    bounds.height += 2.0 * pad_y;
    bounds.to_quad()
}

#[allow(clippy::too_many_arguments)]
fn show_text(
    context: &mut TextContext,
    operation_index: usize,
    show_operand: ShowOperand,
    string: &pdf_objects::PdfString,
    text_state: &mut RuntimeTextState,
    fonts: &BTreeMap<String, LoadedFont>,
    ctm: Matrix,
    page_transform: Matrix,
) -> PdfResult<()> {
    if context.pending_line_break && !context.text.is_empty() {
        context.text.push('\n');
        context.pending_line_break = false;
    }

    let font_name = text_state.font.clone().ok_or_else(|| {
        PdfError::Unsupported("text-showing operator used without selected font".to_string())
    })?;
    let font = fonts.get(&font_name).ok_or_else(|| {
        PdfError::Unsupported(format!("font resource /{font_name} could not be resolved"))
    })?;
    let scaling = text_state.horizontal_scaling / 100.0;
    let item_glyph_start = context.glyphs.len();
    let mut item_quad: Option<Rect> = None;
    let mut item_text = String::new();
    let decoded_glyphs = decode_font_glyphs(font, &string.0)?;

    for decoded in decoded_glyphs {
        let spacing = text_state.character_spacing
            + if decoded.applies_word_spacing {
                text_state.word_spacing
            } else {
                0.0
            };
        let advance = ((decoded.width_units / 1000.0) * text_state.font_size + spacing) * scaling;
        let advance_units = if spacing == 0.0 {
            decoded.width_units
        } else {
            decoded.width_units + 1000.0 * spacing / text_state.font_size
        };
        let text_to_page = text_state
            .text_matrix
            .multiply(ctm)
            .multiply(page_transform);
        let boxes = place_glyph(text_state, decoded.width_units, advance, text_to_page);
        let bbox = boxes.quad.bounding_rect();
        item_quad = Some(match item_quad {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        // A code that decodes to nothing still draws, so it still gets a
        // glyph; its character is a placeholder nobody reads.
        let has_text = !decoded.text.is_empty();
        let characters = decoded
            .text
            .chars()
            .chain((!has_text).then_some(char::REPLACEMENT_CHARACTER));
        for character in characters {
            let visible = text_state.text_render_mode != 3;
            context.glyphs.push(Glyph {
                text: character,
                bbox,
                quad: boxes.quad,
                selection: boxes.selection,
                operation_index,
                source_form: context.current_form,
                location: match show_operand {
                    ShowOperand::Direct { operand_index } => GlyphLocation::Direct {
                        operand_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                    ShowOperand::Array {
                        operand_index,
                        element_index,
                    } => GlyphLocation::Array {
                        operand_index,
                        element_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                },
                visible,
                width_units: decoded.width_units,
                advance_units,
                trailing_gap: boxes.trailing_gap,
                has_text,
                invocation: context.invocation.clone(),
            });
            if visible && has_text {
                context.text.push(character);
                item_text.push(character);
            }
        }
        text_state.text_matrix = Matrix::translate(advance, 0.0).multiply(text_state.text_matrix);
    }

    if !item_text.is_empty() {
        context.items.push(PendingTextItem {
            text: item_text,
            bbox: item_quad.unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            }),
            quad: item_quad.map(Rect::to_quad),
            glyph_start: item_glyph_start,
            glyph_end: context.glyphs.len(),
        });
    }
    Ok(())
}

fn matrix_from_operands(operands: &[PdfValue]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(PdfError::Corrupt(
            "matrix operator expects six operands".to_string(),
        ));
    }
    Ok(Matrix {
        a: operands[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        b: operands[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        c: operands[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        d: operands[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        e: operands[4]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        f: operands[5]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
    })
}

fn operand_name(operation: &Operation, index: usize) -> PdfResult<&str> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_name)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not a name")))
}

fn operand_number(operation: &Operation, index: usize) -> PdfResult<f64> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not numeric")))
}

fn operand_string(operation: &Operation, index: usize) -> PdfResult<&pdf_objects::PdfString> {
    match operation.operands.get(index) {
        Some(PdfValue::String(string)) => Ok(string),
        _ => Err(PdfError::Corrupt(format!(
            "operand {index} is not a string"
        ))),
    }
}
