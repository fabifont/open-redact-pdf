//! The content-stream interpreter: walks operators, tracks graphics and
//! text state, and places every glyph a page shows.

use std::collections::BTreeSet;

use crate::display::PendingTextItem;
use crate::font::scope::{ResourceScopes, ScopedFont, SelectedFont};
use crate::font::{decode_font_glyphs, resolved_entry};
use crate::form::{form_matrix, form_resources};
use crate::text::{ExtractedPageText, Glyph, GlyphLocation, InvocationPath};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Point, Quad, Rect, StateStack};
use pdf_objects::document::get_stream;
use pdf_objects::limits::{Limit, ResourceLimits, charge, for_page, grow, within};
use pdf_objects::{ObjectRef, PageInfo, PdfError, PdfFile, PdfResult, PdfValue, decode_stream};

/// Maximum Form XObject recursion depth. Prevents pathological or adversarial
/// PDFs from driving the interpreter into unbounded recursion.
const MAX_FORM_XOBJECT_DEPTH: usize = 16;

/// What drawing a Form costs before its first operator, in steps: finding,
/// decoding and entering it.
const FORM_DRAW_STEPS: usize = 32;

pub fn analyze_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
) -> PdfResult<ExtractedPageText> {
    within(&ResourceLimits::default(), || {
        for_page(|| interpret_page(file, page_index, page))
    })
}

fn interpret_page(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
) -> PdfResult<ExtractedPageText> {
    let parsed = parse_page_contents(file, page)?;
    let mut context = TextContext::new(page_index);
    run_operations(
        file,
        &parsed.operations,
        &mut ResourceScopes::new(file, &page.resources),
        page.page_box.normalized_transform(),
        Matrix::identity(),
        RuntimeTextState::default(),
        &mut context,
        &mut BTreeSet::new(),
        0,
    )?;

    Ok(ExtractedPageText::assemble(
        page_index,
        context.text,
        context.items,
        context.glyphs,
    ))
}

/// Walks one content stream. The graphics state comes in by value and the
/// save stack is made here, so nothing a Form does to either, an unbalanced
/// `q` or `Q` included, reaches the stream that draws it
/// (ISO 32000-1 8.10.1).
#[allow(clippy::too_many_arguments)]
fn run_operations<'a>(
    file: &'a PdfFile,
    operations: &[Operation],
    resources: &mut ResourceScopes<'a>,
    page_transform: Matrix,
    mut ctm: Matrix,
    mut text_state: RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    let mut saved_states: StateStack<(Matrix, RuntimeTextState)> = StateStack::new();
    for (operation_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => saved_states.push((ctm, text_state.clone())),
            "Q" => {
                if let Some((saved_ctm, saved_text_state)) = saved_states.pop() {
                    ctm = saved_ctm;
                    let kept = text_state.kept_position;
                    text_state = saved_text_state;
                    text_state.kept_position.keep_pen_of(&kept);
                }
            }
            "gs" => {
                let gs_name = operand_name(operation, 0)?;
                if let Some((font, font_size)) = resources.graphics_state_font(gs_name) {
                    text_state.font = Some(font);
                    text_state.font_size = font_size;
                }
            }
            "cm" => {
                let matrix = matrix_from_operands(&operation.operands)?;
                ctm = matrix.multiply(ctm);
            }
            "BT" => text_state.set_text_matrix(Matrix::identity()),
            "ET" => {}
            "Tf" => {
                let resource_name = operand_name(operation, 0)?;
                text_state.font = Some(resources.font(resource_name));
                text_state.font_size = operand_number(operation, 1)?;
            }
            "Tm" => {
                text_state.set_text_matrix(matrix_from_operands(&operation.operands)?);
            }
            "Td" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                text_state.move_line(tx, ty);
                if ty.abs() > f64::EPSILON {
                    context.pending_line_break = true;
                }
            }
            "TD" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                text_state.leading = -ty;
                text_state.move_line(tx, ty);
                context.pending_line_break = true;
            }
            "T*" => {
                text_state.move_line(0.0, -text_state.leading);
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
                    &mut text_state,
                    ctm,
                    page_transform,
                )?;
            }
            "'" => {
                text_state.move_line(0.0, -text_state.leading);
                context.pending_line_break = true;
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    &mut text_state,
                    ctm,
                    page_transform,
                )?;
            }
            "\"" => {
                text_state.word_spacing = operand_number(operation, 0)?;
                text_state.character_spacing = operand_number(operation, 1)?;
                text_state.move_line(0.0, -text_state.leading);
                context.pending_line_break = true;
                let string = operand_string(operation, 2)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 2 },
                    string,
                    &mut text_state,
                    ctm,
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
                            &mut text_state,
                            ctm,
                            page_transform,
                        )?,
                        value => {
                            let adjustment = value.as_number().ok_or_else(|| {
                                PdfError::Corrupt("TJ array contains unsupported value".to_string())
                            })?;
                            let scaled = -(adjustment / 1000.0)
                                * text_state.font_size
                                * (text_state.horizontal_scaling / 100.0);
                            text_state.advance_pen(scaled);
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
                    resources,
                    page_transform,
                    ctm,
                    &text_state,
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
fn enter_form_xobject<'a>(
    file: &'a PdfFile,
    name: &str,
    operation_index: usize,
    resources: &mut ResourceScopes<'a>,
    page_transform: Matrix,
    ctm: Matrix,
    text_state: &RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    // An XObject is a stream, and a stream is only ever an indirect object
    // (ISO 32000-1 7.3.8).
    let Some(PdfValue::Reference(xobject_ref)) = resources.entry("XObject", name)? else {
        return Ok(());
    };
    let xobject_ref = *xobject_ref;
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
        if depth >= MAX_FORM_XOBJECT_DEPTH {
            return Err(PdfError::Unsupported(format!(
                "Form XObjects nested more than {MAX_FORM_XOBJECT_DEPTH} deep"
            )));
        }

        charge(Limit::FormDraws, 1)?;
        charge(Limit::Steps, FORM_DRAW_STEPS)?;
        let form_matrix = form_matrix(file, &stream.dict)?;
        let decoded = decode_stream(stream)?;
        let form_operations = parse_content_stream(&decoded)?.operations;

        // The Form starts from the caller's graphics state with its /Matrix
        // in front of the CTM. A Form without /Resources uses the caller's.
        // The current_form marker on the context lets callers (redact) tell
        // the difference between glyphs produced by the page's own content
        // stream and glyphs produced inside this Form — their
        // operation_index and location refer to different byte streams.
        let form_resources = form_resources(file, &stream.dict)?;
        let form_invocation: InvocationPath = context
            .invocation
            .iter()
            .copied()
            .chain([operation_index])
            .collect();
        let saved_invocation = std::mem::replace(&mut context.invocation, form_invocation);
        let saved_form = context.current_form.replace(xobject_ref);
        if let Some(form_resources) = form_resources {
            resources.enter(form_resources);
        }
        let outcome = run_operations(
            file,
            &form_operations,
            resources,
            page_transform,
            form_matrix.multiply(ctm),
            text_state.clone(),
            context,
            xobject_stack,
            depth + 1,
        );
        if form_resources.is_some() {
            resources.leave();
        }
        context.current_form = saved_form;
        context.invocation = saved_invocation;
        outcome
    })();

    xobject_stack.remove(&xobject_ref);
    result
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
    kept_position: KeptPosition,
    font_size: f64,
    character_spacing: f64,
    word_spacing: f64,
    text_rise: f64,
    horizontal_scaling: f64,
    leading: f64,
    font: Option<SelectedFont>,
    /// PDF text rendering mode. Mode 3 = invisible (used in OCR/PDF-A).
    text_render_mode: i64,
}

impl Default for RuntimeTextState {
    fn default() -> Self {
        Self {
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
            kept_position: KeptPosition::at(Matrix::identity()),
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

impl RuntimeTextState {
    fn set_text_matrix(&mut self, matrix: Matrix) {
        self.text_matrix = matrix;
        self.line_matrix = matrix;
        self.kept_position = KeptPosition::at(matrix);
    }

    /// Starts a line `(tx, ty)` away from the start of the current one.
    ///
    /// The translation goes BEFORE the current matrix (row vectors:
    /// `translate * Tm`), so it is in text space and a scaled text matrix
    /// (`9.5 0 0 9.5 x y Tm`) scales it.
    fn move_line(&mut self, tx: f64, ty: f64) {
        self.line_matrix = Matrix::translate(tx, ty).multiply(self.line_matrix);
        self.text_matrix = self.line_matrix;
        let kept = &mut self.kept_position;
        kept.line = Point::new(kept.line.x + tx, kept.line.y + ty);
        kept.pen = kept.matrix.transform_point(kept.line);
    }

    fn advance_pen(&mut self, tx: f64) {
        self.text_matrix = Matrix::translate(tx, 0.0).multiply(self.text_matrix);
        let kept = &mut self.kept_position;
        kept.pen.x += tx * kept.matrix.a;
        kept.pen.y += tx * kept.matrix.b;
    }

    /// The text matrix at [`KeptPosition`], when that is another place.
    fn other_text_matrix(&self) -> Option<Matrix> {
        let KeptPosition { matrix, pen, .. } = self.kept_position;
        let differs = |a: f64, b: f64| (a - b).abs() > 1e-6 * b.abs().max(1.0);
        let elsewhere = self.kept_position.diverged
            && (differs(pen.x, self.text_matrix.e) || differs(pen.y, self.text_matrix.f));
        elsewhere.then_some(Matrix {
            e: pen.x,
            f: pen.y,
            ..matrix
        })
    }
}

/// The text position for a renderer whose `Q` restores the text matrix but
/// not the pen and the start of the line, as in poppler.
///
/// It differs from the text matrix only after a `q ... Q` that moved the
/// pen inside `BT ... ET`, which is not legal (ISO 32000-1 8.4.2).
/// Ghostscript and pdf.js restore everything there, and so does the text
/// matrix here.
#[derive(Debug, Clone, Copy)]
struct KeptPosition {
    /// The operand of the last `Tm`.
    matrix: Matrix,
    /// The start of the line, before `matrix`.
    line: Point,
    /// The pen, after `matrix`.
    pen: Point,
    /// A `Q` moved this position away from the text matrix.
    diverged: bool,
}

impl KeptPosition {
    fn at(matrix: Matrix) -> Self {
        Self {
            matrix,
            line: Point::new(0.0, 0.0),
            pen: Point::new(matrix.e, matrix.f),
            diverged: false,
        }
    }

    /// `Q`: `self` is the saved position, `current` the one it replaces.
    fn keep_pen_of(&mut self, current: &Self) {
        self.diverged |= self.line != current.line || self.pen != current.pen;
        self.line = current.line;
        self.pen = current.pen;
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

/// Ink of a character this module knows nothing about: other scripts,
/// symbols, and codes without a character.
const UNKNOWN_BAND: (f64, f64) = (-0.3, 1.0);

/// The vertical extent a glyph's ink can have, in em from the baseline. It
/// always contains [`LAYOUT_BAND`].
///
/// It is told by the character, because one band for the whole font would
/// have to hold the tallest accent and the lowest tail, and a target would
/// then remove letters of the rows above and below that it does not touch.
pub(crate) fn ink_band(text: &str, font: &ScopedFont) -> (f64, f64) {
    let mut band = LAYOUT_BAND;
    let mut cover = |(bottom, top): (f64, f64)| {
        band = (band.0.min(bottom), band.1.max(top));
    };
    let mut unknown = text.is_empty();
    for character in text.chars() {
        match character_band(character) {
            Some(known) => cover(known),
            None => unknown = true,
        }
        if is_large_operator(character) {
            if let Some(bbox) = font.extent.bbox {
                cover(bbox);
            }
        }
    }
    if unknown {
        cover(UNKNOWN_BAND);
        if let Some(metrics) = font.extent.metrics {
            cover(metrics);
        }
    }
    if let Some(tall) = font.extent.tall_ink() {
        cover(tall);
    }
    band
}

/// Accented and special letters from U+00A1 to U+017F that go below the
/// baseline.
const LOW_LETTERS: &str = "¡¦§µ¶¸¿ÇßçýþÿĄąĘęĜĝĞğĠġĢģĮį\u{132}\u{133}ĴĵĶķĻļŅņŊŋŖŗŞşŢţŲųŶŷſ";

/// Sums, integrals, radicals and pieces of tall brackets, which a
/// mathematics font draws several lines high next to letters of usual size.
fn is_large_operator(character: char) -> bool {
    matches!(
        character,
        '\u{220F}'..='\u{2211}'
            | '\u{221A}'..='\u{221C}'
            | '\u{222B}'..='\u{2233}'
            | '\u{22C0}'..='\u{22C3}'
            | '\u{239B}'..='\u{23B3}'
            | '\u{27E6}'..='\u{27EF}'
            | '\u{2A00}'..='\u{2A1C}'
    )
}

/// `None` for a character outside the Latin text repertoire. The figures
/// come from the outlines of 98 Latin text fonts (Helvetica, Times and
/// Courier clones, DejaVu, Noto, Palatino, programming fonts and others).
/// Ink that still sticks out does so by less than 0.1 em, swashes aside.
fn character_band(character: char) -> Option<(f64, f64)> {
    const TAIL: f64 = -0.24;
    const TALL: f64 = 0.76;
    let (low, high) = LAYOUT_BAND;
    Some(match character {
        ' ' | '\u{A0}' | '\u{AD}' | '\u{2000}'..='\u{200B}' | '\u{2010}'..='\u{2015}' => {
            LAYOUT_BAND
        }
        'a' | 'c' | 'e' | 'm' | 'n' | 'o' | 'r' | 's' | 'u' | 'v' | 'w' | 'x' | 'z' | '.' | ':'
        | '+' | '-' | '<' | '=' | '>' | '~' => LAYOUT_BAND,
        'g' | 'p' | 'q' | 'y' => (TAIL, high),
        // An italic f has a tail.
        'f' => (-0.28, TALL),
        ',' | ';' => (-0.18, high),
        'j' | 'J' | 'Q' | '(' | ')' | '[' | ']' | '{' | '}' | '@' => (TAIL, TALL),
        '|' => (-0.28, 0.96),
        '$' => (-0.15, 0.88),
        '/' => (-0.15, TALL),
        // Underlines are drawn at very different depths.
        '_' | '\u{2017}' => (-0.35, high),
        '!'..='~' => (low, TALL),
        // An accent on top of an ascender.
        'ĥ' | 'ĺ' => (low, 1.02),
        '\u{A1}'..='\u{17F}' => (
            // Cedillas and commas below reach 0.34 em.
            if LOW_LETTERS.contains(character) {
                -0.34
            } else {
                low
            },
            if character.is_uppercase() { 1.0 } else { 0.86 },
        ),
        '\u{1E00}'..='\u{1EFF}' => (-0.34, 1.1),
        '\u{2018}'..='\u{201F}' | '\u{2020}'..='\u{2026}' | '\u{20AC}' => (TAIL, TALL),
        // Combining marks go above a capital or below a tail.
        '\u{300}'..='\u{36F}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' => (-0.5, 1.2),
        _ => return None,
    })
}

/// The tallest selection box, in em, that a letter without a
/// [`character_band`] still fills: one of [`UNKNOWN_BAND`] and a usual
/// descent and ascent.
const TALLEST_LETTER_BAND: f64 = 1.48;

impl Glyph {
    /// Whether the ink reaches through so much of `selection` from bottom to
    /// top that a target over all of it covers more than a fifth of the
    /// box, whether it comes from above or below.
    ///
    /// True for Latin, Greek and Cyrillic letters and for digits, in a box
    /// that is made for the character. Their ink is at least as high as an
    /// "x", or that of a superscript or subscript, which fonts often give
    /// the same character. Also true for a space, which has no ink to cover.
    /// False for punctuation, accents and signs, which can be a sliver at
    /// the edge of their box, for scripts with letters like that, for codes
    /// without a character, and when the font states an extent that makes
    /// the box higher than the character needs, as fonts of large
    /// delimiters do.
    pub fn ink_fills_selection(&self) -> bool {
        let height = |quad: &Quad| {
            let [bottom, _, _, top] = quad.points;
            (top.x - bottom.x).hypot(top.y - bottom.y)
        };
        let em = height(&self.quad) / (LAYOUT_BAND.1 - LAYOUT_BAND.0);
        self.has_text && ink_fills(self.text, height(&self.selection) / em)
    }
}

/// The rule of [`Glyph::ink_fills_selection`], for a box `height` em high.
pub(crate) fn ink_fills(character: char, height: f64) -> bool {
    // Without the signs and combining marks between the letters.
    let is_letter_or_space = matches!(
        character,
        ' ' | '\u{A0}'
            | '0'..='9'
            | 'A'..='Z'
            | 'a'..='z'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{24F}'
            | '\u{386}'
            | '\u{388}'..='\u{3F5}'
            | '\u{3F7}'..='\u{481}'
            | '\u{48A}'..='\u{52F}'
            | '\u{1E00}'..='\u{1EFF}'
            | '\u{FB00}'..='\u{FB06}'
    );
    let tallest =
        character_band(character).map_or(TALLEST_LETTER_BAND, |(bottom, top)| top - bottom + 0.001);
    is_letter_or_space && height <= tallest
}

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

/// From where to where the selection box of a glyph reaches along the line,
/// in em from its origin.
pub(crate) fn selection_extent(width_units: f64) -> (f64, f64) {
    let width = width_units / 1000.0;
    if width_units >= MIN_INK_WIDTH_UNITS {
        (0.0, width)
    } else {
        let reach = width.abs().max(UNKNOWN_INK_REACH);
        (-reach, reach)
    }
}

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
    ink_band: (f64, f64),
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

    let gap = (advance - layout_extent.1 * em_width) * if em_width < 0.0 { -1.0 } else { 1.0 };
    GlyphBoxes {
        quad: page_quad(layout_extent, LAYOUT_BAND),
        selection: with_min_extent(page_quad(selection_extent(width_units), ink_band)),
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
    ctm: Matrix,
    page_transform: Matrix,
) -> PdfResult<()> {
    if context.pending_line_break && !context.text.is_empty() {
        context.text.push('\n');
        context.pending_line_break = false;
    }

    if string.0.is_empty() {
        return Ok(());
    }
    let font = text_state.font.clone();
    let font = match font.as_deref() {
        Some(Ok(font)) => font,
        Some(Err(error)) => return Err(error.clone()),
        None => {
            return Err(PdfError::Unsupported(
                "text-showing operator used without selected font".to_string(),
            ));
        }
    };
    let scaling = text_state.horizontal_scaling / 100.0;
    let visible = text_state.text_render_mode != 3;
    let item_glyph_start = context.glyphs.len();
    let mut item_quad: Option<Rect> = None;
    let mut item_text = String::new();
    let decoded_glyphs = decode_font_glyphs(&font.font, &string.0)?;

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
        let ink_band = ink_band(&decoded.text, font);
        let boxes_at = |text_matrix: Matrix| {
            place_glyph(
                text_state,
                decoded.width_units,
                advance,
                ink_band,
                text_matrix.multiply(ctm).multiply(page_transform),
            )
        };
        let boxes = boxes_at(text_state.text_matrix);
        let elsewhere = text_state.other_text_matrix().map(boxes_at);
        let bbox = boxes.quad.bounding_rect();
        item_quad = Some(match item_quad {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        // A code that decodes to nothing still draws, so it still gets a
        // glyph; its character is a placeholder nobody reads.
        let has_text = !decoded.text.is_empty();
        let glyph = |text: char, boxes: &GlyphBoxes, has_text: bool| Glyph {
            text,
            bbox: boxes.quad.bounding_rect(),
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
        };
        // The same bytes at the place another renderer draws them. Without
        // text it stays out of display and search, and a target on either
        // place removes the bytes.
        if let Some(elsewhere) = &elsewhere {
            grow(&mut context.glyphs, 1);
            context
                .glyphs
                .push(glyph(char::REPLACEMENT_CHARACTER, elsewhere, false));
        }
        let characters = decoded
            .text
            .chars()
            .chain((!has_text).then_some(char::REPLACEMENT_CHARACTER));
        for character in characters {
            grow(&mut context.glyphs, 1);
            context.glyphs.push(glyph(character, &boxes, has_text));
            if visible && has_text {
                context.text.push(character);
                item_text.push(character);
            }
        }
        text_state.advance_pen(advance);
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
    use std::sync::Arc;

    use pdf_graphics::Rect;

    use super::{Glyph, GlyphLocation, LAYOUT_BAND, character_band};

    /// A glyph of 10 pt type on a baseline at 0, its selection as high as
    /// `band`.
    fn glyph(text: char, has_text: bool, band: (f64, f64)) -> Glyph {
        let quad = |(bottom, top): (f64, f64)| {
            Rect {
                x: 0.0,
                y: bottom * 10.0,
                width: 6.0,
                height: (top - bottom) * 10.0,
            }
            .to_quad()
        };
        Glyph {
            text,
            bbox: quad(LAYOUT_BAND).bounding_rect(),
            quad: quad(LAYOUT_BAND),
            selection: quad(band),
            operation_index: 0,
            location: GlyphLocation::Direct {
                operand_index: 0,
                byte_start: 0,
                byte_end: 1,
            },
            visible: true,
            width_units: 600.0,
            advance_units: 600.0,
            trailing_gap: 0.0,
            has_text,
            source_form: None,
            invocation: Arc::from([]),
        }
    }

    #[test]
    fn letters_and_digits_fill_their_selection_and_signs_do_not() {
        let fills = |character: char| {
            let band = character_band(character).unwrap_or(LAYOUT_BAND);
            glyph(character, true, band).ink_fills_selection()
        };
        for character in "aglQ07éÅģſỆжЩλΩ \u{FB03}".chars() {
            assert!(fills(character), "{character:?}");
        }
        for character in "_-.,;:'\"*~^·¨´¸ªº²¯×÷–—’…€ͺ·϶יー一\u{301}\u{483}".chars()
        {
            assert!(!fills(character), "{character:?}");
        }
    }

    /// More than a fifth of the band, the most `minGlyphOverlap` can ask
    /// for, lies under a target that covers all of a letter or digit,
    /// whichever way it comes in. That has to hold for raised and lowered
    /// forms too. In 1,469 font files the ink of the highest superscripts
    /// starts at 0.51 em, or at 0.47 em with a tail, and that of the lowest
    /// subscripts ends at 0.07 em, or at 0.14 em with an accent.
    #[test]
    fn a_target_over_a_whole_letter_covers_more_than_a_fifth_of_its_band() {
        for code in 0x30..=0x1EFF {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let Some((bottom, top)) = character_band(character) else {
                continue;
            };
            if character == '\u{A0}' || !glyph(character, true, (bottom, top)).ink_fills_selection()
            {
                continue;
            }
            let fifth = 0.2 * (top - bottom);
            let highest = if "gpqy".contains(character) {
                0.47
            } else {
                0.51
            };
            assert!(top - highest > fifth, "{character:?} from above");
            let lowest = if top > 0.76 { 0.14 } else { 0.07 };
            assert!(lowest - bottom > fifth, "{character:?} from below");
        }
    }

    #[test]
    fn a_letter_whose_font_makes_its_selection_higher_does_not_fill_it() {
        // Font lines that reach up to 1.25 em, and down to -0.6 em.
        assert!(!glyph('a', true, (-0.12, 1.25)).ink_fills_selection());
        assert!(!glyph('4', true, (-0.6, 0.76)).ink_fills_selection());
        assert!(glyph('a', true, LAYOUT_BAND).ink_fills_selection());
        // Without a band of its own, as high as an ordinary line may be.
        assert!(glyph('ж', true, (-0.3, 1.1)).ink_fills_selection());
        assert!(!glyph('ж', true, (-0.4, 1.19)).ink_fills_selection());
    }

    #[test]
    fn a_letter_of_a_font_of_large_delimiters_does_not_fill_its_selection() {
        assert!(!glyph('P', true, (-2.96, 0.76)).ink_fills_selection());
        assert!(!glyph('P', false, LAYOUT_BAND).ink_fills_selection());
    }
}
