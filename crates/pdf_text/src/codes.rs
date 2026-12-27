//! What a font says about the codes of a string, for a reader that keeps the
//! text state itself and places them. The apply pass checks its own output
//! with such a reader, so that a fault in `interpret.rs` does not hide
//! itself.

use crate::font::decode_font_glyphs;
use crate::font::scope::ScopedFont;
use crate::interpret::{ink_band, ink_fills, selection_extent};
use pdf_objects::{PdfDictionary, PdfFile, PdfResult};

/// The widths, characters and heights of one font.
pub struct CodeTable(ScopedFont);

/// One code of a string that is shown.
#[derive(Debug, Clone)]
pub struct ShownCode {
    /// Where its bytes begin and end in the string.
    pub byte_start: usize,
    pub byte_end: usize,
    /// What it stands for. Empty when the font says it has no text.
    pub text: String,
    /// The advance in 1/1000 em, without any spacing.
    pub width_units: f64,
    /// Whether `Tw` applies to it.
    pub applies_word_spacing: bool,
    /// The box a target has to touch to remove it, in em from the origin of
    /// the glyph: left, bottom, right, top.
    pub selection: [f64; 4],
    /// Whether the ink of each of its characters fills that box from bottom
    /// to top, see [`crate::Glyph::ink_fills_selection`].
    pub ink_fills_selection: bool,
}

impl CodeTable {
    /// Reads the font dictionary `dict`. Fails for a font that cannot be laid
    /// out.
    pub fn load(file: &PdfFile, dict: &PdfDictionary) -> PdfResult<Self> {
        ScopedFont::load(file, dict).map(Self)
    }

    /// The codes of `bytes`. Fails when the advance of one is not known.
    pub fn read(&self, bytes: &[u8]) -> PdfResult<Vec<ShownCode>> {
        let decoded = decode_font_glyphs(&self.0.font, bytes)?;
        let codes = decoded.into_iter().map(|code| {
            let (left, right) = selection_extent(code.width_units);
            let (bottom, top) = ink_band(&code.text, &self.0);
            let fills = |character| ink_fills(character, top - bottom);
            ShownCode {
                byte_start: code.byte_start,
                byte_end: code.byte_end,
                width_units: code.width_units,
                applies_word_spacing: code.applies_word_spacing,
                selection: [left, bottom, right, top],
                ink_fills_selection: !code.text.is_empty() && code.text.chars().all(fills),
                text: code.text,
            }
        });
        Ok(codes.collect())
    }
}
