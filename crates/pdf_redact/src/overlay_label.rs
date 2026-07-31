//! WinAnsi (cp1252) encoding for overlay label text.
//!
//! The overlay font is Helvetica with /Encoding /WinAnsiEncoding, so label
//! bytes must be WinAnsi. Characters outside WinAnsi are a hard error:
//! silently substituting them would corrupt the label text layer.

use pdf_objects::{PdfError, PdfResult};

#[derive(Debug)]
pub(crate) struct EncodedLabel {
    /// ASCII-only content for a PDF literal string: printable ASCII kept
    /// verbatim (with `(`, `)`, `\` escaped), everything else as `\ooo`.
    pub escaped: String,
    /// The raw WinAnsi byte per character, for width metrics. Not read by
    /// the current emitter, which only needs `escaped`; kept because label
    /// width measurement has to see the same bytes the font will render.
    #[allow(dead_code)]
    pub bytes: Vec<u8>,
}

/// Unicode code point to WinAnsi byte. Covers printable ASCII, the
/// cp1252 0x80..0x9F block, and Latin-1 0xA0..0xFF.
fn winansi_byte(character: char) -> Option<u8> {
    let code = character as u32;
    match code {
        0x20..=0x7E => Some(code as u8),
        0xA0..=0xFF => Some(code as u8),
        _ => match character {
            '\u{20AC}' => Some(0x80), // euro sign
            '\u{201A}' => Some(0x82),
            '\u{0192}' => Some(0x83),
            '\u{201E}' => Some(0x84),
            '\u{2026}' => Some(0x85),
            '\u{2020}' => Some(0x86),
            '\u{2021}' => Some(0x87),
            '\u{02C6}' => Some(0x88),
            '\u{2030}' => Some(0x89),
            '\u{0160}' => Some(0x8A),
            '\u{2039}' => Some(0x8B),
            '\u{0152}' => Some(0x8C),
            '\u{017D}' => Some(0x8E),
            '\u{2018}' => Some(0x91),
            '\u{2019}' => Some(0x92),
            '\u{201C}' => Some(0x93),
            '\u{201D}' => Some(0x94),
            '\u{2022}' => Some(0x95),
            '\u{2013}' => Some(0x96),
            '\u{2014}' => Some(0x97),
            '\u{02DC}' => Some(0x98),
            '\u{2122}' => Some(0x99),
            '\u{0161}' => Some(0x9A),
            '\u{203A}' => Some(0x9B),
            '\u{0153}' => Some(0x9C),
            '\u{017E}' => Some(0x9E),
            '\u{0178}' => Some(0x9F),
            _ => None,
        },
    }
}

pub(crate) fn encode_overlay_label(text: &str) -> PdfResult<EncodedLabel> {
    let mut escaped = String::with_capacity(text.len());
    let mut bytes = Vec::with_capacity(text.len());
    let mut unencodable: Vec<char> = Vec::new();
    for character in text.chars() {
        match winansi_byte(character) {
            Some(byte) => {
                bytes.push(byte);
                match byte {
                    b'(' | b')' | b'\\' => {
                        escaped.push('\\');
                        escaped.push(byte as char);
                    }
                    0x20..=0x7E => escaped.push(byte as char),
                    _ => escaped.push_str(&format!("\\{byte:03o}")),
                }
            }
            None => unencodable.push(character),
        }
    }
    if !unencodable.is_empty() {
        return Err(PdfError::UnsupportedOption(format!(
            "overlay label contains characters outside WinAnsiEncoding: {}",
            unencodable
                .iter()
                .map(|c| format!("'{c}' (U+{:04X})", *c as u32))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(EncodedLabel { escaped, bytes })
}

#[cfg(test)]
mod tests {
    use super::encode_overlay_label;

    #[test]
    fn ascii_label_passes_through() {
        let encoded = encode_overlay_label("[FULLNAME_1]").expect("ascii should encode");
        assert_eq!(encoded.escaped, "[FULLNAME_1]");
        assert_eq!(encoded.bytes, b"[FULLNAME_1]".to_vec());
    }

    #[test]
    fn parentheses_and_backslash_are_escaped() {
        let encoded = encode_overlay_label("(x)\\y").expect("should encode");
        assert_eq!(encoded.escaped, "\\(x\\)\\\\y");
    }

    #[test]
    fn latin1_accents_become_octal_escapes() {
        let encoded = encode_overlay_label("[CITTÀ_1]").expect("accents should encode");
        assert_eq!(encoded.escaped, "[CITT\\300_1]");
        assert_eq!(encoded.bytes[5], 0xC0);
    }

    #[test]
    fn euro_sign_maps_to_cp1252_position() {
        let encoded = encode_overlay_label("€").expect("euro should encode");
        assert_eq!(encoded.escaped, "\\200");
        assert_eq!(encoded.bytes, vec![0x80]);
    }

    #[test]
    fn cjk_is_rejected_with_the_character_named() {
        let err = encode_overlay_label("文").expect_err("cjk must be rejected");
        let message = err.to_string();
        assert!(message.contains("U+6587"), "got: {message}");
    }

    #[test]
    fn control_characters_are_rejected() {
        assert!(encode_overlay_label("a\nb").is_err());
    }
}
