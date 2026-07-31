//! Advance-width metrics for the built-in Helvetica overlay font and the
//! label size fitting rule.

// consumed by the overlay emitter in the next change
#![allow(dead_code)]

/// Helvetica advance width for a WinAnsi byte, in 1000-unit em space.
/// The ASCII range carries the exact AFM values. The WinAnsi upper range
/// uses a flat approximation: the emitter always clips the label to the
/// target bounds, so an approximate width can cost fit quality but can
/// never overflow into neighbouring content.
const DEFAULT_WIDTH: u64 = 556;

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
        _ => DEFAULT_WIDTH,
    }
}

pub(crate) fn label_advance_units(bytes: &[u8]) -> u64 {
    bytes.iter().map(|&byte| helvetica_width(byte)).sum()
}

pub(crate) struct LabelFit {
    pub size: f64,
    /// True when even the 4pt floor cannot fit the label inside the
    /// bounds width; the emitter clips it and the report records it.
    pub clipped: bool,
}

/// Fit the label inside the target bounds. The vertical rule is the
/// historical one (60% of the bounds height, capped at 14pt); the
/// horizontal rule shrinks the size until the advance plus the side
/// margins (0.25 em size on each side) fits the bounds width. 4pt is the
/// legibility floor.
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
    let clipped = size * (text_ems + 0.5) > bounds_width * (1.0 + 1e-6);
    LabelFit { size, clipped }
}

#[cfg(test)]
mod tests {
    use super::{fit_label_size, label_advance_units};

    #[test]
    fn advance_sums_known_widths() {
        // '[' 278 + 'A' 667 + ']' 278
        assert_eq!(label_advance_units(b"[A]"), 1223);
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
    fn empty_label_uses_height_rule() {
        let fit = fit_label_size(0, 100.0, 10.0);
        assert_eq!(fit.size, 6.0);
        assert!(!fit.clipped);
    }
}
