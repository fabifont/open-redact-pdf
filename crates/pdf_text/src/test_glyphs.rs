//! Hand-built glyphs and pages for the unit tests of this crate.

use crate::text::{ExtractedPageText, Glyph, GlyphLocation, InvocationPath};
use pdf_graphics::{Matrix, Point, Quad, Rect};

pub(crate) fn make_glyph(text: char, x: f64, y: f64) -> Glyph {
    make_glyph_with_height(text, x, y, 12.0)
}

pub(crate) fn make_glyph_with_height(text: char, x: f64, y: f64, height: f64) -> Glyph {
    let rect = Rect {
        x,
        y,
        width: 9.5,
        height,
    };
    Glyph {
        text,
        bbox: rect,
        quad: rect.to_quad(),
        selection: rect.to_quad(),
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
        has_text: true,
        source_form: None,
        invocation: InvocationPath::default(),
    }
}

/// Same 9.5 x 12.0 box as `make_glyph`, rotated a quarter turn
/// counter-clockwise: the advance runs up the page at a fixed column,
/// exactly like `Tm 0 1 -1 0`. Point order matches `Rect::to_quad`
/// after that transform, so `points[1] - points[0]` is the advance.
pub(crate) fn make_rotated_glyph(text: char, column: f64, along: f64) -> Glyph {
    let quad = Quad {
        points: [
            Point {
                x: column + 12.0,
                y: along,
            },
            Point {
                x: column + 12.0,
                y: along + 9.5,
            },
            Point {
                x: column,
                y: along + 9.5,
            },
            Point {
                x: column,
                y: along,
            },
        ],
    };
    let mut glyph = make_glyph(text, 0.0, 0.0);
    glyph.bbox = quad.bounding_rect();
    glyph.quad = quad;
    glyph.selection = quad;
    glyph
}

/// A glyph laid out the way the engine lays one out: the same
/// 9.5 x 12.0 text-space box as `make_glyph`, advanced along the text
/// baseline and pushed through `text_to_page`. Building the quad from
/// a matrix rather than by hand reproduces the floating-point residue
/// real page coordinates carry.
pub(crate) fn make_transformed_glyph(text: char, along: f64, text_to_page: Matrix) -> Glyph {
    let local = Rect {
        x: 0.0,
        y: 0.0,
        width: 9.5,
        height: 12.0,
    };
    let quad = local
        .to_quad()
        .transform(Matrix::translate(along, 0.0).multiply(text_to_page));
    let mut glyph = make_glyph(text, 0.0, 0.0);
    glyph.bbox = quad.bounding_rect();
    glyph.quad = quad;
    glyph.selection = quad;
    glyph
}

/// A page assembled the way the interpreter assembles one, so `text`
/// and the display artefacts are computed from the glyphs rather than
/// seeded. `content_text` is the content-stream order string, which is
/// what the interpreter would have accumulated while drawing: it is
/// deliberately allowed to differ from the visual display, because
/// telling those two apart is the whole point of this module.
pub(crate) fn page_of(content_text: &str, glyphs: Vec<Glyph>) -> ExtractedPageText {
    ExtractedPageText::assemble(0, content_text.to_string(), Vec::new(), glyphs)
}

/// A page of stacked lines, 20pt apart so the line grouper never
/// merges two of them, with each line's glyphs on a 10pt pitch so no
/// gap reaches the synthetic-space threshold. The display string is
/// therefore the lines joined by exactly one `'\n'`, which is the
/// input the joining rules are written against.
pub(crate) fn page_of_lines(lines: &[&str]) -> ExtractedPageText {
    let mut glyphs = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        for (column, character) in line.chars().enumerate() {
            glyphs.push(make_glyph(
                character,
                column as f64 * 10.0,
                100.0 - row as f64 * 20.0,
            ));
        }
    }
    page_of(&lines.join("\n"), glyphs)
}
