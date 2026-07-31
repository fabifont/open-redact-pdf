//! Advance-width metrics for the built-in Helvetica overlay font and the
//! label size fitting rule.

/// Width used for the five cp1252 slots that encode no character
/// (0x81, 0x8D, 0x8F, 0x90, 0x9D) and for the control ranges. Every byte
/// `encode_overlay_label` can emit carries a real AFM advance below, so
/// this value is unreachable through the label path.
const DEFAULT_WIDTH: u64 = 556;

/// Helvetica advance width for a WinAnsi byte, in 1000-unit em space.
///
/// Both halves carry the exact Adobe Helvetica AFM advances: printable
/// ASCII first, then the WinAnsi (cp1252) upper range grouped by value.
/// Accented composites take their base letter's advance, which is what
/// the AFM records for them (`Agrave` is 667 like `A`, `eacute` is 556
/// like `e`, and the dotless-i composites are 278 rather than the 222 of
/// a plain `i`).
pub(crate) fn helvetica_width(byte: u8) -> u64 {
    match byte {
        b' ' | b'!' | b',' | b'.' | b'/' | b':' | b';' => 278,
        b'"' => 355,
        b'#' | b'$' | b'?' | b'0'..=b'9' | b'_' => 556,
        b'%' => 889,
        b'&' => 667,
        b'\'' => 191,
        b'(' | b')' => 333,
        b'[' | b']' | b'\\' => 278,
        b'*' => 389,
        b'+' | b'<' | b'=' | b'>' | b'~' => 584,
        b'-' => 333,
        b'@' => 1015,
        b'A' | b'B' | b'E' | b'K' | b'P' | b'V' | b'X' | b'Y' => 667,
        b'C' | b'D' | b'H' | b'N' | b'R' | b'U' => 722,
        b'F' | b'T' | b'Z' => 611,
        b'G' | b'O' | b'Q' => 778,
        b'I' => 278,
        b'J' => 500,
        b'L' => 556,
        b'M' => 833,
        b'S' => 667,
        b'W' => 944,
        b'^' => 469,
        b'`' => 333,
        b'a' | b'b' | b'd' | b'e' | b'g' | b'h' | b'n' | b'o' | b'p' | b'q' | b'u' => 556,
        b'c' | b'k' | b's' | b'v' | b'x' | b'y' | b'z' => 500,
        b'f' | b't' => 278,
        b'i' | b'j' | b'l' => 222,
        b'm' => 833,
        b'r' => 333,
        b'w' => 722,
        b'{' | b'}' => 334,
        b'|' => 260,

        // quotesinglbase, quoteleft, quoteright
        0x82 | 0x91 | 0x92 => 222,
        // brokenbar
        0xA6 => 260,
        // space (no-break), periodcentered, Igrave..Idieresis,
        // igrave..idieresis
        0xA0 | 0xB7 | 0xCC..=0xCF | 0xEC..=0xEF => 278,
        // quotedblbase, circumflex, guilsinglleft, quotedblleft,
        // quotedblright, tilde, guilsinglright, exclamdown, dieresis,
        // hyphen, macron, twosuperior, threesuperior, acute, cedilla,
        // onesuperior
        0x84 | 0x88 | 0x8B | 0x93 | 0x94 | 0x98 | 0x9B | 0xA1 | 0xA8 | 0xAD | 0xAF | 0xB2
        | 0xB3 | 0xB4 | 0xB8 | 0xB9 => 333,
        // bullet
        0x95 => 350,
        // ordmasculine
        0xBA => 365,
        // ordfeminine
        0xAA => 370,
        // degree
        0xB0 => 400,
        // scaron, zcaron, ccedilla, yacute, ydieresis
        0x9A | 0x9E | 0xE7 | 0xFD | 0xFF => 500,
        // paragraph
        0xB6 => 537,
        // Euro, florin, dagger, daggerdbl, endash, cent, sterling,
        // currency, yen, section, mu, guillemotleft, guillemotright,
        // agrave..aring, egrave..edieresis, eth, ntilde,
        // ograve..odieresis, ugrave..udieresis, thorn
        0x80
        | 0x83
        | 0x86
        | 0x87
        | 0x96
        | 0xA2..=0xA5
        | 0xA7
        | 0xAB
        | 0xB5
        | 0xBB
        | 0xE0..=0xE5
        | 0xE8..=0xEB
        | 0xF0..=0xF6
        | 0xF9..=0xFC
        | 0xFE => 556,
        // logicalnot, plusminus, multiply, divide
        0xAC | 0xB1 | 0xD7 | 0xF7 => 584,
        // Zcaron, questiondown, germandbls, oslash
        0x8E | 0xBF | 0xDF | 0xF8 => 611,
        // Scaron, Ydieresis, Agrave..Aring, Egrave..Edieresis, Yacute,
        // Thorn
        0x8A | 0x9F | 0xC0..=0xC5 | 0xC8..=0xCB | 0xDD | 0xDE => 667,
        // Ccedilla, Eth, Ntilde, Ugrave..Udieresis
        0xC7 | 0xD0 | 0xD1 | 0xD9..=0xDC => 722,
        // copyright, registered
        0xA9 | 0xAE => 737,
        // Ograve..Odieresis, Oslash
        0xD2..=0xD6 | 0xD8 => 778,
        // onequarter, onehalf, threequarters
        0xBC..=0xBE => 834,
        // ae
        0xE6 => 889,
        // oe
        0x9C => 944,
        // ellipsis, perthousand, OE, emdash, trademark, AE
        0x85 | 0x89 | 0x8C | 0x97 | 0x99 | 0xC6 => 1000,

        _ => DEFAULT_WIDTH,
    }
}

pub(crate) fn label_advance_units(bytes: &[u8]) -> u64 {
    bytes.iter().map(|&byte| helvetica_width(byte)).sum()
}

pub(crate) struct LabelFit {
    pub size: f64,
    /// True when even the 4pt floor cannot fit the label inside the
    /// bounds, horizontally (advance plus side margins wider than the
    /// bounds) or vertically (ink height taller than the bounds); the
    /// emitter clips it and the report records it.
    pub clipped: bool,
}

/// Fit the label inside the target bounds. The vertical rule is the
/// historical one (60% of the bounds height, capped at 14pt); the
/// horizontal rule shrinks the size until the advance plus the side
/// margins (0.25 em size on each side) fits the bounds width. 4pt is the
/// legibility floor.
///
/// `clipped` is true whenever the 4pt floor forces the label past the
/// bounds in either axis, because the emitter clips the label to those
/// bounds and the report has to name every label the reader will see
/// truncated.
pub(crate) fn fit_label_size(
    advance_units: u64,
    bounds_width: f64,
    bounds_height: f64,
) -> LabelFit {
    let height_driven = bounds_height * 0.6;
    let text_ems = advance_units as f64 / 1000.0;
    let width_driven = if text_ems > 0.0 {
        bounds_width / (text_ems + 0.5)
    } else {
        height_driven
    };
    let size = height_driven.min(width_driven).clamp(4.0, 14.0);
    let horizontal_overflow = size * (text_ems + 0.5) > bounds_width * (1.0 + 1e-6);
    // Label ink reaches 0.918 em above the bounds bottom: 0.2 em of
    // baseline offset (the emitter's vertical margin) plus 0.718 em of
    // Helvetica cap height. Past that the clip rect cuts the glyph tops
    // off, which counts as clipped just as much as running off the side.
    let vertical_overflow = size * 0.918 > bounds_height * (1.0 + 1e-6);
    LabelFit {
        size,
        clipped: horizontal_overflow || vertical_overflow,
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_WIDTH, fit_label_size, helvetica_width, label_advance_units};

    /// The cp1252 code points that encode no character.
    const UNDEFINED_SLOTS: [u8; 5] = [0x81, 0x8D, 0x8F, 0x90, 0x9D];

    #[test]
    fn advance_sums_known_widths() {
        // '[' 278 + 'A' 667 + ']' 278
        assert_eq!(label_advance_units(b"[A]"), 1223);
    }

    #[test]
    fn advance_sums_winansi_upper_range_widths() {
        // 'A' with grave takes A's 667, 'e' with acute takes e's 556, and
        // the AE ligature is a full 1000 em unit wide.
        assert_eq!(helvetica_width(0xC0), 667);
        assert_eq!(helvetica_width(0xE9), 556);
        assert_eq!(helvetica_width(0xC6), 1000);
        // "[ÀéÆ]" in WinAnsi: 278 + 667 + 556 + 1000 + 278
        assert_eq!(label_advance_units(&[b'[', 0xC0, 0xE9, 0xC6, b']']), 2779);
    }

    #[test]
    fn accented_label_is_not_oversized_against_a_flat_estimate() {
        // The old flat 556 estimate charged 556 for every upper byte, so
        // a run of wide glyphs was sized too large and then truncated by
        // the clip without being reported. The real advances must be
        // strictly wider here.
        let wide = [0xC6_u8, 0xC6, 0xC6, 0xC6];
        assert!(label_advance_units(&wide) > 556 * wide.len() as u64);
    }

    #[test]
    fn undefined_cp1252_slots_are_the_only_default_width_users() {
        for byte in UNDEFINED_SLOTS {
            assert_eq!(helvetica_width(byte), DEFAULT_WIDTH);
        }
        // Exhaustive over Unicode: every byte the label encoder can emit
        // carries a real AFM advance, so the fallback is unreachable
        // through the label path.
        for code in 0u32..=0x10FFFF {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let Ok(encoded) = crate::overlay_label::encode_overlay_label(&character.to_string())
            else {
                continue;
            };
            for byte in encoded.bytes {
                assert!(
                    !UNDEFINED_SLOTS.contains(&byte),
                    "U+{code:04X} encoded to undefined cp1252 slot {byte:#04X}"
                );
            }
        }
    }

    #[test]
    fn tall_wide_box_caps_at_14pt() {
        let fit = fit_label_size(label_advance_units(b"[X]"), 400.0, 100.0);
        assert_eq!(fit.size, 14.0);
        assert!(!fit.clipped);
    }

    #[test]
    fn typical_word_box_fits_without_clipping() {
        // 60x12pt box, a realistic redacted word, label [FULLNAME_1]
        let advance = label_advance_units(b"[FULLNAME_1]");
        let fit = fit_label_size(advance, 60.0, 12.0);
        assert!(fit.size >= 4.0 && fit.size <= 7.2, "size was {}", fit.size);
        assert!(!fit.clipped);
    }

    #[test]
    fn tiny_box_with_long_label_reports_clipped() {
        let advance = label_advance_units(b"[VERYLONGPLACEHOLDER_123]");
        let fit = fit_label_size(advance, 20.0, 10.0);
        assert_eq!(fit.size, 4.0);
        assert!(fit.clipped);
    }

    #[test]
    fn short_wide_box_reports_clipped_from_the_height_floor() {
        // 200pt of width is plenty, but 3pt of height cannot hold even the
        // 4pt floor, so the clip rect truncates the glyphs vertically.
        let fit = fit_label_size(label_advance_units(b"[X]"), 200.0, 3.0);
        assert_eq!(fit.size, 4.0);
        assert!(fit.clipped);
    }

    #[test]
    fn empty_label_uses_height_rule() {
        let fit = fit_label_size(0, 100.0, 10.0);
        assert_eq!(fit.size, 6.0);
        assert!(!fit.clipped);
    }
}
