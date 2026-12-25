//! Types shared by the interpreter, the visual display and search, and by
//! the crates that consume extraction.

use std::collections::{BTreeMap, BTreeSet};

use crate::display::PendingTextItem;
use crate::font::scope::{ExtGStateFontMap, load_fonts};
use crate::font::{LoadedFont, decode_font_glyphs, resolved_entry};
use pdf_content::{Operation, ParsedPageContent, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Quad, Rect};
use pdf_objects::document::get_stream;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue, decode_stream,
};
use serde::{Deserialize, Serialize};

pub use crate::search::{
    PageSearchIndex, search_page_regex, search_page_text, search_page_text_with_options,
};

/// Maximum Form XObject recursion depth. Prevents pathological or adversarial
/// PDFs from driving the interpreter into unbounded recursion.
const MAX_FORM_XOBJECT_DEPTH: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextItem {
    pub text: String,
    pub bbox: Rect,
    pub quad: Option<Quad>,
    /// Byte offset of the item's first character in the visual-order
    /// [`ExtractedPageText::text`]. Always a char boundary of that string,
    /// never an offset into `content_order_text` and never a character
    /// count.
    pub byte_start: usize,
    /// Byte offset one past the item's last character in the visual-order
    /// [`ExtractedPageText::text`], so `text.get(byte_start..byte_end)` is
    /// always `Some`.
    ///
    /// For an item whose glyphs stayed adjacent in visual order, the
    /// common case, that slice is exactly [`TextItem::text`]. When visual
    /// ordering moved another item's glyphs, or a word break, in between,
    /// the slice widens to the smallest span holding all of this item's
    /// characters. It then holds every character of `text`, in order, but
    /// with the spliced characters between them, so it is not a substring
    /// equal to `text` and two items' spans can overlap.
    pub byte_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextMatch {
    pub text: String,
    pub page_index: usize,
    pub quads: Vec<Quad>,
}

#[derive(Debug, Clone)]
pub enum GlyphLocation {
    Direct {
        operand_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
}

#[derive(Debug, Clone)]
pub struct Glyph {
    pub text: char,
    pub bbox: Rect,
    pub quad: Quad,
    pub operation_index: usize,
    pub location: GlyphLocation,
    /// False when the glyph was rendered with Tr=3 (invisible mode).
    /// Invisible glyphs are still included for redaction but excluded from
    /// search results and extracted text items.
    pub visible: bool,
    /// Raw advance width in 1/1000 em font units. Used by kern-compensating
    /// redaction modes to preserve text positioning after byte removal.
    pub width_units: f64,
    /// When `Some`, the glyph originated inside a Form XObject invoked by
    /// `Do` on the page's content stream. `operation_index` and `location`
    /// then refer to positions inside that Form's content stream, not the
    /// page's — callers that want to rewrite the bytes must look up the
    /// corresponding Form object, decode its stream, and mutate the
    /// operations of the *Form*, not the page.
    pub source_form: Option<ObjectRef>,
}

/// Which of the two orders an extraction call reports.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextOrder {
    /// Visual reading order: glyphs clustered into lines along their own
    /// baseline, lines ordered down the page, word breaks inferred from
    /// inter-glyph gaps. This is what a human reads and what search
    /// indexes, so it is the default.
    #[default]
    Visual,
    /// The order the content stream draws in, which for many producers is
    /// neither reading order nor spaced into words. Kept reachable for
    /// debugging producer quirks; never a substitute for `Visual`.
    ContentStream,
}

/// Caller-facing knobs for a single extraction call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtractOptions {
    pub order: TextOrder,
}

/// Caller-facing knobs for a single search call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchOptions {
    /// When set, a match is kept only where it is not glued to a
    /// surrounding word: the character immediately before the match, and
    /// the one immediately after it, must not be alphanumeric. Searching
    /// `eta` on a page reading `Beta Gamma` then finds nothing, while
    /// `beta` still finds the word.
    ///
    /// Each side is tested only when the query's own edge character on
    /// that side is alphanumeric. A query ending in `)` already carries
    /// its own separator, so it does not additionally demand a
    /// non-alphanumeric character after the paren, and `(secret)` matches
    /// inside `a(secret)b`. A query that is entirely punctuation is
    /// therefore unaffected by this option.
    ///
    /// The test runs on the same normalized text the match itself was
    /// found in, so a line break, a hyphenation join, and a run of spaces
    /// all read as the single space they normalize to, and the query is
    /// compared after its own normalization: leading and trailing
    /// whitespace is trimmed off a query before its edge characters are
    /// read.
    pub word_boundary: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractedPageText {
    pub page_index: usize,
    /// Visual reading order: lines clustered along the baseline, with
    /// inferred word breaks. This is what callers should search and index.
    pub text: String,
    /// Raw content-stream order, kept for debugging producer quirks.
    pub content_order_text: String,
    pub items: Vec<TextItem>,
    pub glyphs: Vec<Glyph>,
    /// `text` as characters, one entry per char, including the synthetic
    /// spaces and line breaks. Parallel to `display_to_glyph`.
    pub display_chars: Vec<char>,
    /// For each entry of `display_chars`, the index into `glyphs` the
    /// character came from, or `None` for a synthetic space or line break.
    pub display_to_glyph: Vec<Option<usize>>,
    /// For each entry of `glyphs`, the visual line it joined, numbered in
    /// the order the lines are emitted into `display_chars`, or `None` for
    /// a glyph the visual pass left out (invisible glyphs). Indexes
    /// `line_dirs`. Kept crate-private: it is the shared line grouping the
    /// display and the search geometry are both derived from, not a
    /// published view of the page.
    ///
    /// The narrow index type keeps the entry at eight bytes; a page would
    /// need four billion lines to overflow it, which needs more glyphs than
    /// a 32-bit address space can hold.
    pub(crate) glyph_lines: Vec<Option<u32>>,
    /// Writing direction of each visual line, parallel to the line index
    /// stored in `glyph_lines`. A line's own baseline direction, not the
    /// page's dominant one, so a quarter-turn run reports the axis it
    /// actually advances along.
    pub(crate) line_dirs: Vec<(f64, f64)>,
}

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
    let mut ctm_stack: Vec<(Matrix, RuntimeTextState)> = Vec::new();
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
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    for (operation_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push((*ctm, text_state.clone())),
            "Q" => {
                let (saved_ctm, saved_text_state) = ctm_stack
                    .pop()
                    .unwrap_or((Matrix::identity(), RuntimeTextState::default()));
                *ctm = saved_ctm;
                *text_state = saved_text_state;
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
    outer_fonts: &BTreeMap<String, LoadedFont>,
    outer_extgstate: &ExtGStateFontMap,
    outer_resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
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
        }
    }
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
        let advance = ((decoded.width_units / 1000.0) * text_state.font_size
            + text_state.character_spacing
            + if decoded.applies_word_spacing {
                text_state.word_spacing
            } else {
                0.0
            })
            * scaling;
        let text_to_page = text_state
            .text_matrix
            .multiply(ctm)
            .multiply(page_transform);
        // Use heuristic ascent/descent (80%/12% of em-square) instead of the
        // full font_size to avoid bboxes that span into adjacent text lines.
        let font_size = text_state.font_size.max(0.0);
        let local_rect = Rect {
            x: 0.0,
            y: text_state.text_rise - font_size * 0.12,
            width: advance.max(0.0),
            height: font_size * 0.8,
        };
        let quad = local_rect.to_quad().transform(text_to_page);
        let bbox = quad.bounding_rect();
        item_quad = Some(match item_quad {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        for character in decoded.text.chars() {
            let visible = text_state.text_render_mode != 3;
            context.glyphs.push(Glyph {
                text: character,
                bbox,
                quad,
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
            });
            if visible {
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

#[cfg(test)]
mod tests {
    use super::{ExtractOptions, SearchOptions, TextOrder};

    #[test]
    fn extract_options_round_trip_through_their_wire_names() {
        // Nothing in the engine consumes these wire names yet: the wasm
        // boundary still calls the default-options wrapper. Pinning them
        // here is what stops the published spelling from drifting before
        // the first caller arrives.
        assert_eq!(
            serde_json::to_string(&ExtractOptions::default()).expect("serialize"),
            r#"{"order":"visual"}"#
        );
        assert_eq!(
            serde_json::to_string(&ExtractOptions {
                order: TextOrder::ContentStream,
            })
            .expect("serialize"),
            r#"{"order":"contentStream"}"#
        );
        // `default` on the container means an absent field is the visual
        // order rather than a deserialization error.
        let empty: ExtractOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(matches!(empty.order, TextOrder::Visual));
        let explicit: ExtractOptions =
            serde_json::from_str(r#"{"order":"contentStream"}"#).expect("deserialize");
        assert!(matches!(explicit.order, TextOrder::ContentStream));
    }

    #[test]
    fn search_options_round_trip_through_their_wire_names() {
        // Unlike `ExtractOptions`, these cross the wasm boundary, so the
        // spelling here is the spelling a browser caller types. Pinning it
        // is what stops `wordBoundary` from silently becoming
        // `word_boundary` and being read as a default.
        assert_eq!(
            serde_json::to_string(&SearchOptions::default()).expect("serialize"),
            r#"{"wordBoundary":false}"#
        );
        assert_eq!(
            serde_json::to_string(&SearchOptions {
                word_boundary: true,
            })
            .expect("serialize"),
            r#"{"wordBoundary":true}"#
        );
        // `default` on the container means an absent field is plain
        // substring search rather than a deserialization error, which is
        // what lets a caller pass `{}`.
        let empty: SearchOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(!empty.word_boundary);
        let explicit: SearchOptions =
            serde_json::from_str(r#"{"wordBoundary":true}"#).expect("deserialize");
        assert!(explicit.word_boundary);
    }
}
