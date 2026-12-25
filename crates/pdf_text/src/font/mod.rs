//! Font loading and the decoding of shown strings into glyphs.

pub(crate) mod cmap;
pub(crate) mod encoding;
pub(crate) mod scope;
mod std14;

use std::collections::BTreeMap;

use crate::font::cmap::{CodeMap, CompositeEncoding, load_composite_encoding, load_to_unicode_map};
use crate::font::encoding::{SimpleEncoding, decode_simple_byte, parse_simple_encoding};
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
    pub(crate) widths: Vec<f64>,
    pub(crate) first_char: u16,
    pub(crate) unicode_map: BTreeMap<u16, String>,
    pub(crate) encoding: SimpleEncoding,
    /// `/Ascent` and `/Descent` of the font descriptor as written, in
    /// 1/1000 em. `None` when the font has no descriptor or it does not say.
    #[allow(dead_code)] // The interpreter does not ask yet.
    pub(crate) ascent: Option<f64>,
    #[allow(dead_code)]
    pub(crate) descent: Option<f64>,
}

#[derive(Debug, Clone)]
pub(crate) struct CompositeFont {
    /// `/BaseFont`, for error messages.
    pub(crate) name: String,
    pub(crate) encoding: CompositeEncoding,
    pub(crate) default_width: f64,
    pub(crate) widths: BTreeMap<u16, f64>,
    pub(crate) unicode_map: BTreeMap<u16, String>,
    /// `/Ascent` and `/Descent` of the descendant font descriptor as
    /// written, in 1/1000 em. `None` when it does not say.
    #[allow(dead_code)] // The interpreter does not ask yet.
    pub(crate) ascent: Option<f64>,
    #[allow(dead_code)]
    pub(crate) descent: Option<f64>,
}

#[derive(Debug, Clone)]
pub(crate) enum LoadedFont {
    Simple(SimpleFont),
    Composite(CompositeFont),
    /// A font this engine cannot lay out, and why. A page may name such a
    /// font without ever showing text in it, so the error waits for the
    /// first code that is shown.
    Refused(PdfError),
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

/// Loads one font dictionary. A font that cannot be laid out loads as
/// [`LoadedFont::Refused`]: it is showing text with it that fails, not
/// having it in the resources.
pub(crate) fn load_single_font(file: &PdfFile, font_dict: &PdfDictionary) -> PdfResult<LoadedFont> {
    let name = resolved_entry(file, font_dict, "BaseFont")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    Ok(read_font(file, font_dict, name)
        .unwrap_or_else(|error| LoadedFont::Refused(name_the_font(name, error))))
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
            let first_char = resolved_entry(file, font_dict, "FirstChar")
                .and_then(PdfValue::as_integer)
                .unwrap_or(0) as u16;
            // Each element resolves too: a width read as absent silently
            // becomes 600 units, which moves every glyph after it and
            // moves the match geometry a redaction rect is derived from
            // along with them.
            let widths = resolved_entry(file, font_dict, "Widths")
                .and_then(PdfValue::as_array)
                .map(|widths| {
                    widths
                        .iter()
                        .map(|value| {
                            file.resolve(value)
                                .ok()
                                .and_then(PdfValue::as_number)
                                .unwrap_or(600.0)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let unicode_map = load_to_unicode_map(file, font_dict)?;
            let encoding = parse_simple_encoding(file, font_dict);
            let (ascent, descent) = vertical_extent(file, font_descriptor(file, font_dict));
            Ok(LoadedFont::Simple(SimpleFont {
                widths,
                first_char,
                unicode_map,
                encoding,
                ascent,
                descent,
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

/// `/Ascent` and `/Descent` of a font descriptor.
fn vertical_extent(
    file: &PdfFile,
    descriptor: Option<&PdfDictionary>,
) -> (Option<f64>, Option<f64>) {
    let entry = |key| resolved_entry(file, descriptor?, key).and_then(PdfValue::as_number);
    (entry("Ascent"), entry("Descent"))
}

pub(crate) fn decode_font_glyphs(font: &LoadedFont, bytes: &[u8]) -> PdfResult<Vec<DecodedGlyph>> {
    match font {
        LoadedFont::Simple(font) => Ok(bytes
            .iter()
            .copied()
            .enumerate()
            .map(|(byte_index, byte)| {
                let width_units = font
                    .widths
                    .get(u16::from(byte).saturating_sub(font.first_char) as usize)
                    .copied()
                    .unwrap_or(600.0);
                DecodedGlyph {
                    text: decode_simple_byte(font, byte),
                    width_units,
                    byte_start: byte_index,
                    byte_end: byte_index + 1,
                    // Simple-font codes are always single-byte, so the raw
                    // code alone decides whether `Tw` applies (9.3.3).
                    applies_word_spacing: byte == 0x20,
                }
            })
            .collect()),
        LoadedFont::Composite(font) => decode_composite_glyphs(font, bytes),
        LoadedFont::Refused(error) => Err(error.clone()),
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
    //
    // Its ELEMENTS are deliberately left unresolved, unlike `/Widths` and
    // `/Differences`. Every element position in `parse_cid_widths` rejects
    // anything it cannot read with an explicit `Corrupt`, so an indirect
    // element there fails the page loudly. There is no path by which it
    // yields a plausible-but-wrong width, which is the only reason those
    // two needed element resolution.
    let widths = descendant_dict
        .get("W")
        .map(|value| parse_cid_widths(file.resolve(value)?))
        .transpose()?
        .unwrap_or_default();
    reject_unsupported_widths(&encoding, &widths)?;
    let unicode_map = load_to_unicode_map(file, font_dict)?;
    let (ascent, descent) = vertical_extent(file, font_descriptor(file, descendant_dict));

    Ok(CompositeFont {
        name: name.to_string(),
        encoding,
        default_width,
        widths,
        unicode_map,
        ascent,
        descent,
    })
}

fn parse_cid_widths(value: &PdfValue) -> PdfResult<BTreeMap<u16, f64>> {
    let array = value
        .as_array()
        .ok_or_else(|| PdfError::Corrupt("CID font W entry must be an array".to_string()))?;
    let mut widths = BTreeMap::new();
    let mut index = 0usize;
    while index < array.len() {
        let start_cid = array[index]
            .as_integer()
            .ok_or_else(|| PdfError::Corrupt("CID width entry is invalid".to_string()))?
            as u16;
        let next = array
            .get(index + 1)
            .ok_or_else(|| PdfError::Corrupt("CID width entry is truncated".to_string()))?;
        if let Some(width_array) = next.as_array() {
            for (offset, width) in width_array.iter().enumerate() {
                let cid = start_cid
                    .checked_add(offset as u16)
                    .ok_or_else(|| PdfError::Corrupt("CID width index overflow".to_string()))?;
                widths.insert(
                    cid,
                    width.as_number().ok_or_else(|| {
                        PdfError::Corrupt("CID width array contains a non-number".to_string())
                    })?,
                );
            }
            index += 2;
        } else {
            let end_cid = next
                .as_integer()
                .ok_or_else(|| PdfError::Corrupt("CID width range is invalid".to_string()))?
                as u16;
            let width = array
                .get(index + 2)
                .and_then(PdfValue::as_number)
                .ok_or_else(|| PdfError::Corrupt("CID width range is truncated".to_string()))?;
            for cid in start_cid..=end_cid {
                widths.insert(cid, width);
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
        let (length, code, cid) = code_map.next_code(&bytes[byte_start..]).ok_or_else(|| {
            let message = "text is shown with a code its /Encoding CMap does not map";
            name_the_font(&font.name, PdfError::Unsupported(message.to_string()))
        })?;
        let text = u16::try_from(code)
            .ok()
            .filter(|_| length <= 2)
            .and_then(|code| font.unicode_map.get(&code).cloned())
            .unwrap_or_else(|| {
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
        decode_font_glyphs,
    };
    use crate::font::cmap::CompositeEncoding;
    use crate::font::encoding::{SimpleEncoding, SimpleEncodingBase};
    use pdf_objects::{PdfFile, PdfValue, XrefForm};

    fn empty_composite(encoding: CompositeEncoding) -> CompositeFont {
        CompositeFont {
            name: String::new(),
            encoding,
            default_width: 1000.0,
            widths: BTreeMap::new(),
            unicode_map: BTreeMap::new(),
            ascent: None,
            descent: None,
        }
    }

    fn simple_font(differences: BTreeMap<u8, String>) -> SimpleFont {
        SimpleFont {
            widths: vec![278.0; 256],
            first_char: 0,
            unicode_map: BTreeMap::new(),
            encoding: SimpleEncoding {
                base: SimpleEncodingBase::WinAnsi,
                differences,
                builtin: BTreeMap::new(),
            },
            ascent: None,
            descent: None,
        }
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

    #[test]
    fn the_vertical_extent_comes_from_the_descriptor() {
        let entry = |value| PdfValue::Dictionary(BTreeMap::from([("Descent".to_string(), value)]));
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: BTreeMap::new(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let descriptor = entry(PdfValue::Integer(-2959));
        assert_eq!(
            super::vertical_extent(&file, descriptor.as_dictionary()),
            (None, Some(-2959.0))
        );
        assert_eq!(super::vertical_extent(&file, None), (None, None));
    }
}
