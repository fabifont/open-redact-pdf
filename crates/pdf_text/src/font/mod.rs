//! Font loading and the decoding of shown strings into glyphs.

pub(crate) mod cmap;
pub(crate) mod encoding;
pub(crate) mod scope;
pub(crate) mod std14;

use std::collections::BTreeMap;

use crate::font::cmap::{CodeMap, CompositeEncoding, load_composite_encoding, load_to_unicode_map};
use crate::font::encoding::{
    GlyphSet, SimpleEncoding, SimpleEncodingBase, decode_simple_byte, parse_simple_encoding,
};
use crate::font::std14::StandardFont;
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue};

/// A dictionary entry, resolved through the file when it is an indirect
/// reference.
///
/// Every entry read this way is legal as a direct object or as a
/// reference, and the reader only ever wants the object behind it. A
/// reference that cannot be resolved to a value (missing object, or a
/// stream where a value was due) reads as absent, which is exactly the
/// answer these call sites already gave an indirect entry.
pub(crate) fn resolved_entry<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

#[derive(Debug, Clone)]
pub(crate) struct SimpleFont {
    /// `/BaseFont`, for error messages.
    pub(crate) name: String,
    /// The advance of each of the 256 codes, in 1/1000 em. `None` means it
    /// is not known, and then showing the code is an error: there is no
    /// number that would not move the rest of the line away from its ink.
    pub(crate) widths: Vec<Option<f64>>,
    /// Why a `None` in `widths` is one, for error messages.
    pub(crate) unknown_width: &'static str,
    pub(crate) unicode_map: BTreeMap<u16, String>,
    pub(crate) encoding: SimpleEncoding,
    /// Which glyph names and built-in encoding `/BaseFont` promises.
    pub(crate) glyph_set: GlyphSet,
    /// `/BaseFont` is a Latin standard font and no font program says
    /// otherwise.
    pub(crate) standard_latin: bool,
    /// The file carries the font program.
    pub(crate) embedded: bool,
}

impl SimpleFont {
    /// A symbolic font shows its own glyphs when no encoding is named, and
    /// the standard one also under a Latin encoding: PyMuPDF writes
    /// `/WinAnsiEncoding` on Symbol, and Ghostscript, pdf.js and MuPDF draw
    /// Greek all the same.
    pub(crate) fn keeps_builtin_encoding(&self) -> bool {
        self.glyph_set != GlyphSet::Latin
            && (!self.embedded || self.encoding.base == SimpleEncodingBase::Identity)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CompositeFont {
    /// `/BaseFont`, for error messages.
    pub(crate) name: String,
    pub(crate) encoding: CompositeEncoding,
    pub(crate) default_width: f64,
    pub(crate) widths: BTreeMap<u16, f64>,
    pub(crate) unicode_map: BTreeMap<u16, String>,
}

#[derive(Debug, Clone)]
pub(crate) enum LoadedFont {
    Simple(SimpleFont),
    Composite(CompositeFont),
}

#[derive(Debug, Clone)]
pub(crate) struct DecodedGlyph {
    pub(crate) text: String,
    pub(crate) width_units: f64,
    pub(crate) byte_start: usize,
    pub(crate) byte_end: usize,
    /// True only when this glyph came from the single-byte character code
    /// 32. PDF 32000-1 9.3.3 applies the `Tw` word-spacing parameter to
    /// that code alone: never to a multi-byte code, and never because the
    /// decoded text happens to be U+0020.
    pub(crate) applies_word_spacing: bool,
}

/// Loads one font dictionary. The caller keeps the error of a font that
/// cannot be laid out until text is shown with it.
pub(crate) fn load_single_font(file: &PdfFile, font_dict: &PdfDictionary) -> PdfResult<LoadedFont> {
    let name = resolved_entry(file, font_dict, "BaseFont")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    charge(Limit::FontEntries, name.len() / 32)?;
    read_font(file, font_dict, name).map_err(|error| name_the_font(name, error))
}

fn name_the_font(name: &str, error: PdfError) -> PdfError {
    match error {
        PdfError::Unsupported(message) if !name.is_empty() => {
            PdfError::Unsupported(format!("font {name}: {message}"))
        }
        PdfError::Corrupt(message) if !name.is_empty() => {
            PdfError::Corrupt(format!("font {name}: {message}"))
        }
        other => other,
    }
}

fn read_font(file: &PdfFile, font_dict: &PdfDictionary, name: &str) -> PdfResult<LoadedFont> {
    let subtype = resolved_entry(file, font_dict, "Subtype")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    match subtype {
        // A multiple master instance is a Type1 font in everything read
        // here (9.6.2.3).
        "Type1" | "MMType1" | "TrueType" => {
            // Its table of widths, whatever `/Widths` holds.
            charge(Limit::FontEntries, 256)?;
            let encoding = parse_simple_encoding(file, font_dict);
            let descriptor = font_descriptor(file, font_dict);
            let (widths, unknown_width) =
                simple_widths(file, font_dict, descriptor, name, &encoding);
            let embedded = descriptor.is_some_and(|descriptor| has_font_program(file, descriptor));
            let standard = StandardFont::from_base_font(name);
            Ok(LoadedFont::Simple(SimpleFont {
                glyph_set: GlyphSet::from_base_font(name),
                standard_latin: !embedded
                    && matches!(
                        standard,
                        Some(StandardFont::Latin(_) | StandardFont::Courier)
                    ),
                embedded,
                name: name.to_string(),
                widths,
                unknown_width,
                unicode_map: load_to_unicode_map(file, font_dict)?,
                encoding,
            }))
        }
        "Type0" => Ok(LoadedFont::Composite(load_composite_font(
            file, font_dict, name,
        )?)),
        other => Err(PdfError::Unsupported(format!(
            "font subtype {other} is not supported"
        ))),
    }
}

fn font_descriptor<'a>(
    file: &'a PdfFile,
    font_dict: &'a PdfDictionary,
) -> Option<&'a PdfDictionary> {
    resolved_entry(file, font_dict, "FontDescriptor").and_then(PdfValue::as_dictionary)
}

/// The advance of each code of a simple font, and the reason to give when a
/// code without one is shown.
///
/// There are three sources and no fallback: the `/Widths` array, the
/// descriptor's `/MissingWidth` for a code outside it (9.8.1, 0 when
/// absent), and the AFM widths of a standard font that leaves `/Widths` out
/// (9.6.2.2).
fn simple_widths(
    file: &PdfFile,
    font_dict: &PdfDictionary,
    descriptor: Option<&PdfDictionary>,
    name: &str,
    encoding: &SimpleEncoding,
) -> (Vec<Option<f64>>, &'static str) {
    // Something that is not an array is no `/Widths` to Ghostscript,
    // poppler and pdf.js alike.
    let Some(elements) = resolved_entry(file, font_dict, "Widths").and_then(PdfValue::as_array)
    else {
        if descriptor.is_some_and(|descriptor| has_font_program(file, descriptor)) {
            return (
                vec![None; 256],
                "it embeds a font program but has no /Widths",
            );
        }
        return match StandardFont::from_base_font(name) {
            Some(standard) => (
                standard.widths(encoding),
                "it has no /Widths, and under its /Encoding the code has no known glyph of the \
                 standard font",
            ),
            None => (
                vec![None; 256],
                "it has no /Widths and is not one of the standard 14 fonts",
            ),
        };
    };

    let number = |value: &PdfValue| file.resolve(value).ok().and_then(PdfValue::as_number);
    let missing_width = match descriptor.and_then(|own| resolved_entry(file, own, "MissingWidth")) {
        None | Some(PdfValue::Null) => Some(0.0),
        Some(value) => value.as_number(),
    };
    let bound = |key, default| match resolved_entry(file, font_dict, key) {
        None | Some(PdfValue::Null) => Some(default),
        Some(value) => value.as_integer(),
    };
    let unreadable = "its /Widths gives the code no usable number";
    let (Some(first_char), Some(last_char)) = (bound("FirstChar", 0), bound("LastChar", i64::MAX))
    else {
        return (vec![None; 256], unreadable);
    };
    let widths = (0..256i64)
        .map(|code| {
            let element = usize::try_from(code.saturating_sub(first_char))
                .ok()
                .and_then(|index| elements.get(index));
            match element {
                Some(element) if code <= last_char => number(element),
                // The array runs past `/LastChar`. Ghostscript and poppler
                // go by `/LastChar`, pdf.js by the array, so the two have to
                // agree.
                Some(element) => missing_width.filter(|width| number(element) == Some(*width)),
                // pdf.js and poppler lay an empty array out at zero,
                // Ghostscript by the font.
                None if elements.is_empty() => None,
                None => missing_width,
            }
        })
        .collect();
    (widths, unreadable)
}

fn has_font_program(file: &PdfFile, descriptor: &PdfDictionary) -> bool {
    ["FontFile", "FontFile2", "FontFile3"]
        .iter()
        .any(|key| match descriptor.get(*key) {
            // A reference to a missing object is null (7.3.10).
            Some(PdfValue::Reference(reference)) => file.get_object(*reference).is_ok(),
            Some(value) => *value != PdfValue::Null,
            None => false,
        })
}

pub(crate) fn decode_font_glyphs(font: &LoadedFont, bytes: &[u8]) -> PdfResult<Vec<DecodedGlyph>> {
    match font {
        LoadedFont::Simple(font) => bytes
            .iter()
            .copied()
            .enumerate()
            .map(|(byte_index, byte)| {
                pay_for_text(font.unicode_map.get(&u16::from(byte)))?;
                let width_units = font.widths[usize::from(byte)].ok_or_else(|| {
                    let message = format!(
                        "text is shown whose advance width is not known: {}",
                        font.unknown_width
                    );
                    name_the_font(&font.name, PdfError::Unsupported(message))
                })?;
                Ok(DecodedGlyph {
                    text: decode_simple_byte(font, byte),
                    width_units,
                    byte_start: byte_index,
                    byte_end: byte_index + 1,
                    // Simple-font codes are always single-byte, so the raw
                    // code alone decides whether `Tw` applies (9.3.3).
                    applies_word_spacing: byte == 0x20,
                })
            })
            .collect(),
        LoadedFont::Composite(font) => decode_composite_glyphs(font, bytes),
    }
}

/// Reject Type 0 fonts whose descendant `/W` array would silently change
/// glyph geometry that we cannot resolve. For `Identity-H` and an embedded
/// CMap decode_composite_glyphs knows the CID, so any `/W` is supported. For
/// the predefined Unicode-keyed CMaps (`Ucs2H` / `Utf16H`) the engine decodes
/// bytes directly to Unicode without computing real CIDs, so `/W` cannot be
/// looked up during glyph decoding. Rejecting any non-empty `/W` is honest about this
/// limitation and avoids silent geometry drift (AGENTS.md fail-explicit rule).
fn reject_unsupported_widths(
    encoding: &CompositeEncoding,
    widths: &BTreeMap<u16, f64>,
) -> PdfResult<()> {
    if matches!(
        encoding,
        CompositeEncoding::IdentityH | CompositeEncoding::Embedded(_)
    ) {
        return Ok(());
    }
    if !widths.is_empty() {
        return Err(PdfError::Unsupported(
            "Type0 font with a predefined Unicode CMap and a /W width array is not supported \
             (per-CID widths cannot be resolved without real CID computation)"
                .to_string(),
        ));
    }
    Ok(())
}

fn load_composite_font(
    file: &PdfFile,
    font_dict: &PdfDictionary,
    name: &str,
) -> PdfResult<CompositeFont> {
    let encoding = load_composite_encoding(file, font_dict)?;

    let descendant = resolved_entry(file, font_dict, "DescendantFonts")
        .and_then(PdfValue::as_array)
        .and_then(|fonts| fonts.first())
        .ok_or_else(|| PdfError::Corrupt("Type0 font is missing DescendantFonts".to_string()))?;
    let descendant_dict = file.resolve_dict(descendant)?;
    let descendant_subtype = resolved_entry(file, descendant_dict, "Subtype")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    if !matches!(descendant_subtype, "CIDFontType0" | "CIDFontType2") {
        return Err(PdfError::Unsupported(format!(
            "descendant font subtype {descendant_subtype} is not supported"
        )));
    }

    let default_width = match resolved_entry(file, descendant_dict, "DW") {
        None | Some(PdfValue::Null) => 1000.0,
        Some(value) => value
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("CID font DW entry is not a number".to_string()))?,
    };
    // `/W` keeps the explicit-failure path it already had: a present entry
    // the reader cannot turn into a width array is an error, not silently
    // uniform default widths, and a reference that does not resolve is
    // exactly such an entry.
    let widths = descendant_dict
        .get("W")
        .map(|value| parse_cid_widths(file, file.resolve(value)?))
        .transpose()?
        .unwrap_or_default();
    reject_unsupported_widths(&encoding, &widths)?;
    let unicode_map = load_to_unicode_map(file, font_dict)?;

    Ok(CompositeFont {
        name: name.to_string(),
        encoding,
        default_width,
        widths,
        unicode_map,
    })
}

/// Reads `/W` (ISO 32000-1 9.7.4.3): `c [w1 w2 ...]` and `first last w`. Each
/// element may be an indirect reference (7.3.10), the inner array and its
/// elements too. An element that cannot be read is an error, never a default
/// width.
///
/// A CID is at most 65535 (Annex C). What `/W` says of others concerns no
/// glyph and is passed over.
fn parse_cid_widths(file: &PdfFile, value: &PdfValue) -> PdfResult<BTreeMap<u16, f64>> {
    let corrupt = |message: &str| PdfError::Corrupt(message.to_string());
    let array = value
        .as_array()
        .ok_or_else(|| corrupt("CID font W entry must be an array"))?;
    let element = |index: usize| {
        array
            .get(index)
            .map(|value| file.resolve(value))
            .transpose()
    };

    let mut widths = BTreeMap::new();
    // `0 65535 500` sets all the widths there are, and can be repeated.
    let mut set = |cid: i64, width: f64| {
        charge(Limit::FontEntries, 1)?;
        if let Ok(cid) = u16::try_from(cid) {
            widths.insert(cid, width);
        }
        Ok::<(), PdfError>(())
    };

    let mut index = 0usize;
    while let Some(first) = element(index)? {
        let first = first
            .as_integer()
            .ok_or_else(|| corrupt("CID width entry is invalid"))?;
        let next = element(index + 1)?.ok_or_else(|| corrupt("CID width entry is truncated"))?;
        if let Some(width_array) = next.as_array() {
            for (offset, width) in (0..).zip(width_array) {
                let width = file
                    .resolve(width)?
                    .as_number()
                    .ok_or_else(|| corrupt("CID width array contains a non-number"))?;
                set(first.saturating_add(offset), width)?;
            }
            index += 2;
        } else {
            let last = next
                .as_integer()
                .ok_or_else(|| corrupt("CID width range is invalid"))?;
            let width = element(index + 2)?
                .and_then(PdfValue::as_number)
                .ok_or_else(|| corrupt("CID width range is truncated"))?;
            for cid in first.max(0)..=last.min(i64::from(u16::MAX)) {
                set(cid, width)?;
            }
            index += 3;
        }
    }
    Ok(widths)
}

/// Decodes a string under a font's embedded CMap.
///
/// A code the CMap does not map is refused: Ghostscript and poppler advance
/// it by CID 0, pdf.js by the default width.
fn decode_embedded_glyphs(
    font: &CompositeFont,
    code_map: &CodeMap,
    bytes: &[u8],
) -> PdfResult<Vec<DecodedGlyph>> {
    let mut glyphs = Vec::new();
    let mut byte_start = 0usize;
    while byte_start < bytes.len() {
        charge(Limit::Steps, code_map.lookup_steps())?;
        let (length, code, cid) = code_map.next_code(&bytes[byte_start..]).ok_or_else(|| {
            let message = "text is shown with a code its /Encoding CMap does not map";
            name_the_font(&font.name, PdfError::Unsupported(message.to_string()))
        })?;
        let mapped = u16::try_from(code)
            .ok()
            .filter(|_| length <= 2)
            .and_then(|code| font.unicode_map.get(&code));
        pay_for_text(mapped)?;
        let text = mapped.cloned().unwrap_or_else(|| {
            if u32::from(cid) == code {
                decode_fallback_cid(cid)
            } else {
                '\u{FFFD}'.to_string()
            }
        });
        glyphs.push(DecodedGlyph {
            text,
            width_units: font.widths.get(&cid).copied().unwrap_or(font.default_width),
            byte_start,
            byte_end: byte_start + length,
            // 9.3.3: a single-byte code 32, in a composite font too.
            applies_word_spacing: length == 1 && code == 32,
        });
        byte_start += length;
    }
    Ok(glyphs)
}

/// Apart from an embedded CMap, every encoding supported here
/// (`Identity-H`, `*-UCS2-H`, `*-UTF16-H`) is a two-byte CMap, so no glyph
/// of theirs comes from a single-byte code and none may receive word spacing
/// (PDF 32000-1 9.3.3).
fn decode_composite_glyphs(font: &CompositeFont, bytes: &[u8]) -> PdfResult<Vec<DecodedGlyph>> {
    if let CompositeEncoding::Embedded(code_map) = &font.encoding {
        return decode_embedded_glyphs(font, code_map, bytes);
    }
    if bytes.len() % 2 != 0 {
        return Err(PdfError::Corrupt(
            "composite font string must contain an even number of bytes".to_string(),
        ));
    }
    let mut glyphs = Vec::new();
    let mut byte_index = 0usize;
    while byte_index < bytes.len() {
        match font.encoding {
            CompositeEncoding::IdentityH | CompositeEncoding::Embedded(_) => {
                let cid = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                pay_for_text(font.unicode_map.get(&cid))?;
                let text = font
                    .unicode_map
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| decode_fallback_cid(cid));
                let width_units = font.widths.get(&cid).copied().unwrap_or(font.default_width);
                glyphs.push(DecodedGlyph {
                    text,
                    width_units,
                    byte_start: byte_index,
                    byte_end: byte_index + 2,
                    applies_word_spacing: false,
                });
                byte_index += 2;
            }
            CompositeEncoding::Ucs2H => {
                let code = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                pay_for_text(font.unicode_map.get(&code))?;
                // ToUnicode override (PDF 9.10.2) takes precedence when present.
                let text = font.unicode_map.get(&code).cloned().unwrap_or_else(|| {
                    if (0xD800..=0xDFFF).contains(&code) {
                        // Surrogate halves are not valid UCS-2 scalars.
                        '\u{FFFD}'.to_string()
                    } else {
                        char::from_u32(u32::from(code))
                            .unwrap_or('\u{FFFD}')
                            .to_string()
                    }
                });
                glyphs.push(DecodedGlyph {
                    text,
                    width_units: font.default_width,
                    byte_start: byte_index,
                    byte_end: byte_index + 2,
                    applies_word_spacing: false,
                });
                byte_index += 2;
            }
            CompositeEncoding::Utf16H => {
                let code = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                pay_for_text(font.unicode_map.get(&code))?;
                if (0xD800..=0xDBFF).contains(&code) {
                    // High surrogate: must be followed by a low surrogate.
                    if byte_index + 4 > bytes.len() {
                        return Err(PdfError::Corrupt(
                            "truncated UTF-16 surrogate pair in composite font string".to_string(),
                        ));
                    }
                    let low = u16::from_be_bytes([bytes[byte_index + 2], bytes[byte_index + 3]]);
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(PdfError::Corrupt(
                            "invalid UTF-16 surrogate pair in composite font string".to_string(),
                        ));
                    }
                    let scalar =
                        0x10000u32 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    let text = char::from_u32(scalar).unwrap_or('\u{FFFD}').to_string();
                    glyphs.push(DecodedGlyph {
                        text,
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 4,
                        applies_word_spacing: false,
                    });
                    byte_index += 4;
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    // Orphan low surrogate.
                    glyphs.push(DecodedGlyph {
                        text: '\u{FFFD}'.to_string(),
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 2,
                        applies_word_spacing: false,
                    });
                    byte_index += 2;
                } else {
                    let text = font.unicode_map.get(&code).cloned().unwrap_or_else(|| {
                        char::from_u32(u32::from(code))
                            .unwrap_or('\u{FFFD}')
                            .to_string()
                    });
                    glyphs.push(DecodedGlyph {
                        text,
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 2,
                        applies_word_spacing: false,
                    });
                    byte_index += 2;
                }
            }
        }
    }
    Ok(glyphs)
}

/// Pays for the glyphs of one code before they are made: one for each
/// character it stands for. A `/ToUnicode` can map a code to a text of any
/// length, and each code shown repeats it.
fn pay_for_text(mapped: Option<&String>) -> PdfResult<()> {
    let characters = mapped.map_or(1, |text| text.chars().count().max(1));
    charge(Limit::Glyphs, characters)?;
    charge(Limit::Steps, characters)
}

fn decode_fallback_cid(cid: u16) -> String {
    if cid <= 0x7f {
        char::from_u32(u32::from(cid))
            .unwrap_or('\u{FFFD}')
            .to_string()
    } else {
        '\u{FFFD}'.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        CompositeFont, DecodedGlyph, LoadedFont, SimpleFont, decode_composite_glyphs,
        decode_font_glyphs, load_single_font,
    };
    use crate::font::cmap::CompositeEncoding;
    use crate::font::encoding::{GlyphSet, SimpleEncoding, SimpleEncodingBase, decode_simple_byte};
    use pdf_objects::{PdfDictionary, PdfFile, PdfValue, XrefForm};

    fn empty_composite(encoding: CompositeEncoding) -> CompositeFont {
        CompositeFont {
            name: String::new(),
            encoding,
            default_width: 1000.0,
            widths: BTreeMap::new(),
            unicode_map: BTreeMap::new(),
        }
    }

    fn simple_font(differences: BTreeMap<u8, String>) -> SimpleFont {
        SimpleFont {
            name: String::new(),
            widths: vec![Some(278.0); 256],
            unknown_width: "",
            unicode_map: BTreeMap::new(),
            encoding: SimpleEncoding {
                base: SimpleEncodingBase::WinAnsi,
                differences,
                ..SimpleEncoding::default()
            },
            glyph_set: GlyphSet::Latin,
            standard_latin: false,
            embedded: false,
        }
    }

    #[test]
    fn a_code_reads_as_the_glyph_the_font_draws() {
        let read = |name: &str, base: SimpleEncodingBase, embedded: bool, bytes: &[u8]| {
            let mut font = simple_font(BTreeMap::new());
            font.encoding.base = base;
            font.glyph_set = GlyphSet::from_base_font(name);
            font.standard_latin = name == "Helvetica" && !embedded;
            font.embedded = embedded;
            bytes
                .iter()
                .map(|byte| decode_simple_byte(&font, *byte))
                .collect::<String>()
        };
        use SimpleEncodingBase::{Identity, MacExpert, Standard, WinAnsi};
        for (name, base, embedded, bytes, expected) in [
            ("Symbol", Identity, false, &b"abW \xB3"[..], "αβΩ ≥"),
            // As PyMuPDF writes it.
            ("Symbol", WinAnsi, false, b"ab", "αβ"),
            // A program of its own under a Latin encoding is Latin.
            ("Symbol", WinAnsi, true, b"ab", "ab"),
            ("ABCDEF+SymbolMT", Identity, true, b"ab", "αβ"),
            ("Symbol", Identity, false, b"\x80", "\u{FFFD}"),
            ("ZapfDingbats", Identity, false, b"!4%\xAC\xFE", "✁✔☎①➾"),
            // Annex D.5: small capitals, old-style figures, a superior a.
            ("Expert", MacExpert, true, b"a0\x81G", "A0a¼"),
            // Annex D.1: without /Encoding a standard font has curly quotes
            // at the codes of the straight ones, and ligatures above 127.
            ("Helvetica", Identity, false, b"n't\xAE", "n’t\u{FB01}"),
            ("Helvetica", Identity, true, b"n't", "n't"),
            ("Helvetica", WinAnsi, false, b"a\tb\r\x01", "a b \u{FFFD}"),
            ("Other", Standard, false, b"a\tb", "a b"),
            ("Other", WinAnsi, true, b"\x81", "\u{2022}"),
        ] {
            assert_eq!(
                read(name, base, embedded, bytes),
                expected,
                "{name} {base:?} embedded: {embedded}"
            );
        }
    }

    #[test]
    fn a_glyph_name_reads_by_the_rules_of_the_glyph_list() {
        let read = |glyph_set: GlyphSet, name: &str| {
            let mut font = simple_font(BTreeMap::from([(1u8, name.to_string())]));
            font.glyph_set = glyph_set;
            decode_simple_byte(&font, 1)
        };
        for (name, expected) in [
            ("eacute", "é"),
            ("alpha", "α"),
            ("uni0414", "Д"),
            ("u1F600", "😀"),
            ("f_f_i", "ffi"),
            ("a.sc", "a"),
            ("Eacutesmall", "É"),
            ("sevenoldstyle", "7"),
            ("onesuperior", "¹"),
            ("a4", "\u{FFFD}"),
            ("uni12", "\u{FFFD}"),
            ("uniD800", "\u{FFFD}"),
            (".notdef", "\u{FFFD}"),
            ("", "\u{FFFD}"),
            ("_", "\u{FFFD}"),
            ("g_unknown", "\u{FFFD}"),
        ] {
            assert_eq!(read(GlyphSet::Latin, name), expected, "{name:?}");
        }
        assert_eq!(read(GlyphSet::ZapfDingbats, "a20"), "✔");
        // A name can be as long as its file.
        let endless = "small".repeat(1_000_000);
        assert_eq!(read(GlyphSet::Latin, &endless), "\u{FFFD}");
        // Each code shown spells its name, so a name has few parts.
        assert_eq!(read(GlyphSet::Latin, &["f"; 8].join("_")), "ffffffff");
        assert_eq!(read(GlyphSet::Latin, &["f"; 9].join("_")), "\u{FFFD}");
    }

    fn glyph_text(g: &DecodedGlyph) -> &str {
        g.text.as_str()
    }

    #[test]
    fn word_spacing_applies_only_to_single_byte_code_32() {
        // PDF 32000-1 9.3.3: Tw applies to every occurrence of the
        // single-byte character code 32, and to nothing else. Neither the
        // decoded text nor the glyph the code maps to is part of the test.
        let glyphs = decode_font_glyphs(&LoadedFont::Simple(simple_font(BTreeMap::new())), b"A B")
            .expect("simple decode");
        assert_eq!(glyphs.len(), 3);
        assert!(!glyphs[0].applies_word_spacing, "'A' is not code 32");
        assert!(glyphs[1].applies_word_spacing, "single-byte code 32");
        assert!(!glyphs[2].applies_word_spacing, "'B' is not code 32");

        // A /Differences entry that maps some other code to the space glyph
        // must not pull word spacing along with it.
        let mut differences = BTreeMap::new();
        differences.insert(0x41u8, "space".to_string());
        let mapped = decode_font_glyphs(&LoadedFont::Simple(simple_font(differences)), b"A")
            .expect("simple decode");
        assert_eq!(glyph_text(&mapped[0]), " ", "code 0x41 renders as a space");
        assert!(
            !mapped[0].applies_word_spacing,
            "a space glyph at a code other than 32 must not receive Tw"
        );

        // Identity-H code 0x0020 decodes to U+0020 through the ASCII CID
        // fallback, but it is a two-byte code, so Tw must not apply.
        let composite = empty_composite(CompositeEncoding::IdentityH);
        let wide = decode_composite_glyphs(&composite, &[0x00, 0x20]).expect("composite decode");
        assert_eq!(wide.len(), 1);
        assert_eq!(glyph_text(&wide[0]), " ");
        assert_eq!(wide[0].byte_end - wide[0].byte_start, 2);
        assert!(
            !wide[0].applies_word_spacing,
            "a two-byte composite space must not receive Tw"
        );
    }

    #[test]
    fn word_spacing_survives_a_differences_remap_of_code_32() {
        // The converse of the /Differences case above: 9.3.3 keys word
        // spacing on the code, not on the glyph, so code 32 keeps its Tw
        // even when an /Encoding remaps it to something that is not a space.
        let mut differences = BTreeMap::new();
        differences.insert(0x20u8, "bullet".to_string());
        let glyphs = decode_font_glyphs(&LoadedFont::Simple(simple_font(differences)), b" ")
            .expect("simple decode");
        assert_eq!(
            glyph_text(&glyphs[0]),
            "\u{2022}",
            "code 32 renders a bullet"
        );
        assert!(
            glyphs[0].applies_word_spacing,
            "code 32 must receive Tw whatever glyph it maps to"
        );
    }

    #[test]
    fn ucs2_h_decodes_bmp_codes_directly_to_unicode() {
        // "中文" as UCS-2 BE = [0x4E,0x2D, 0x65,0x87]. No ToUnicode map.
        let font = empty_composite(CompositeEncoding::Ucs2H);
        let bytes = [0x4E, 0x2D, 0x65, 0x87];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 2, "two glyphs");
        assert_eq!(glyph_text(&glyphs[0]), "中");
        assert_eq!(glyph_text(&glyphs[1]), "文");
        assert_eq!(glyphs[0].byte_start, 0);
        assert_eq!(glyphs[0].byte_end, 2);
        assert_eq!(glyphs[1].byte_start, 2);
        assert_eq!(glyphs[1].byte_end, 4);
        assert_eq!(glyphs[0].width_units, 1000.0);
        assert_eq!(glyphs[1].width_units, 1000.0);
    }

    #[test]
    fn ucs2_h_emits_replacement_for_surrogate_halves() {
        // 0xD800 is a high-surrogate code unit; invalid in UCS-2.
        let font = empty_composite(CompositeEncoding::Ucs2H);
        let bytes = [0xD8, 0x00];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyph_text(&glyphs[0]), "\u{FFFD}");
    }

    #[test]
    fn ucs2_h_to_unicode_overrides_direct_decode() {
        let mut font = empty_composite(CompositeEncoding::Ucs2H);
        // Override the BMP code for U+4E2D ("中") with a Latin string from
        // a ToUnicode CMap; this is rare but legal per PDF 9.10.2.
        font.unicode_map.insert(0x4E2D, "Z".to_string());
        let bytes = [0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyph_text(&glyphs[0]), "Z");
    }

    #[test]
    fn utf16_h_decodes_surrogate_pair_then_bmp() {
        // [0xD840 0xDC00] = U+20000 ("𠀀"); [0x4E 0x2D] = "中".
        let font = empty_composite(CompositeEncoding::Utf16H);
        let bytes = [0xD8, 0x40, 0xDC, 0x00, 0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 2, "two glyphs");
        assert_eq!(glyph_text(&glyphs[0]), "\u{20000}");
        assert_eq!(glyphs[0].byte_start, 0);
        assert_eq!(glyphs[0].byte_end, 4);
        assert_eq!(glyph_text(&glyphs[1]), "中");
        assert_eq!(glyphs[1].byte_start, 4);
        assert_eq!(glyphs[1].byte_end, 6);
        assert_eq!(glyphs[0].width_units, 1000.0);
        assert_eq!(glyphs[1].width_units, 1000.0);
    }

    #[test]
    fn utf16_h_orphan_low_surrogate_emits_replacement() {
        let font = empty_composite(CompositeEncoding::Utf16H);
        let bytes = [0xDC, 0x00];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyph_text(&glyphs[0]), "\u{FFFD}");
        assert_eq!(glyphs[0].byte_end - glyphs[0].byte_start, 2);
    }

    #[test]
    fn utf16_h_truncated_surrogate_pair_is_corrupt() {
        let font = empty_composite(CompositeEncoding::Utf16H);
        // High surrogate at the very end with no low half to follow.
        let bytes = [0xD8, 0x40];
        let err = decode_composite_glyphs(&font, &bytes).expect_err("must fail");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("truncated UTF-16 surrogate pair"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn predefined_cmap_without_widths_is_accepted() {
        use super::reject_unsupported_widths;
        // Identity-H always allowed: per-CID widths are looked up directly.
        reject_unsupported_widths(&CompositeEncoding::IdentityH, &{
            let mut w = BTreeMap::new();
            w.insert(1, 1000.0);
            w.insert(2, 500.0);
            w
        })
        .expect("identity-h with /W is supported");
        // Ucs2-H and Utf16H allowed only with empty /W: no way to look up
        // widths for non-CID-keyed encodings.
        reject_unsupported_widths(&CompositeEncoding::Ucs2H, &BTreeMap::new())
            .expect("ucs2-h without /W is supported");
        reject_unsupported_widths(&CompositeEncoding::Utf16H, &BTreeMap::new())
            .expect("utf16-h without /W is supported");
    }

    #[test]
    fn predefined_cmap_with_any_widths_is_rejected() {
        use super::reject_unsupported_widths;
        let mut widths = BTreeMap::new();
        widths.insert(1, 1000.0);
        for encoding in [CompositeEncoding::Ucs2H, CompositeEncoding::Utf16H] {
            let err = reject_unsupported_widths(&encoding, &widths)
                .expect_err("any /W must be rejected for predefined CMaps");
            let msg = format!("{err:?}");
            assert!(
                msg.contains("not supported"),
                "expected unsupported error for {encoding:?}, got: {msg}"
            );
        }
        // Identity-H still OK — it uses /W per CID.
        reject_unsupported_widths(&CompositeEncoding::IdentityH, &widths)
            .expect("identity-h still uses /W per CID");
    }

    #[test]
    fn utf16_h_to_unicode_consulted_for_bmp_only() {
        let mut font = empty_composite(CompositeEncoding::Utf16H);
        // ToUnicode entry for the BMP code "中" overrides direct decode.
        font.unicode_map.insert(0x4E2D, "Z".to_string());
        // ToUnicode entry for a high surrogate must NOT be consulted —
        // the SMP scalar is composed from the four raw bytes instead.
        font.unicode_map.insert(0xD840, "WRONG".to_string());
        let bytes = [0xD8, 0x40, 0xDC, 0x00, 0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(
            glyph_text(&glyphs[0]),
            "\u{20000}",
            "SMP must skip ToUnicode"
        );
        assert_eq!(glyph_text(&glyphs[1]), "Z", "BMP must use ToUnicode");
    }

    fn widths_of(font: &[(&str, PdfValue)], descriptor: &[(&str, PdfValue)]) -> Vec<Option<f64>> {
        let dictionary = |entries: &[(&str, PdfValue)]| -> PdfDictionary {
            entries
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect()
        };
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let mut font = dictionary(font);
        for (key, name) in [("Subtype", "Type1"), ("BaseFont", "Helvetica")] {
            font.insert(key.to_string(), PdfValue::Name(name.to_string()));
        }
        let descriptor = PdfValue::Dictionary(dictionary(descriptor));
        font.insert("FontDescriptor".to_string(), descriptor);
        match load_single_font(&file, &font) {
            Ok(LoadedFont::Simple(font)) => font.widths,
            other => panic!("not a simple font: {other:?}"),
        }
    }

    #[test]
    fn a_widths_array_answers_only_for_the_codes_it_covers() {
        use PdfValue::{Array, Integer, Name, Null};
        let array = || Array(vec![Integer(100), Null, Integer(300), Integer(400)]);
        // Codes 65 to 67, and an element too many.
        let codes = [
            ("Widths", array()),
            ("FirstChar", Integer(65)),
            ("LastChar", Integer(67)),
        ];
        let widths = widths_of(&codes, &[]);
        assert_eq!(
            widths[64..70],
            [Some(0.0), Some(100.0), None, Some(300.0), None, Some(0.0)]
        );
        // The element too many says what /MissingWidth says.
        let widths = widths_of(&codes, &[("MissingWidth", Integer(400))]);
        assert_eq!(widths[67..70], [Some(300.0), Some(400.0), Some(400.0)]);

        let name = || Name("x".to_string());
        // Unreadable bounds leave every code open, an unreadable
        // /MissingWidth the codes outside the array.
        for key in ["FirstChar", "LastChar"] {
            let widths = widths_of(&[("Widths", array()), (key, name())], &[]);
            assert!(widths.iter().all(Option::is_none), "{key}");
        }
        let widths = widths_of(&codes[..2], &[("MissingWidth", name())]);
        assert_eq!(widths[64..66], [None, Some(100.0)]);
        // An empty array is not read alike by the renderers, something that
        // is no array counts as no /Widths, and an embedded program rules the
        // AFM out.
        assert_eq!(widths_of(&[("Widths", Array(vec![]))], &[])[65], None);
        assert_eq!(widths_of(&[("Widths", name())], &[])[65], Some(667.0));
        assert_eq!(widths_of(&[], &[("FontFile3", name())])[65], None);
    }
}
