//! Advance widths of the standard 14 fonts, the only fonts that may leave
//! out `/Widths` (PDF 32000-1 § 9.6.2.2).
//!
//! The numbers are the `WX` values of Adobe's Core 14 AFM files of 1997 (315
//! Latin glyphs), regrouped here, read from the copy matplotlib ships
//! (`mpl-data/fonts/pdfcorefonts`). Every value that Adobe's AFM files of 1990
//! also carry (228 Latin glyphs, Symbol, most of ZapfDingbats; TeX Live,
//! `fonts/afm/adobe`) is the same there. The oblique Helvetica faces have the
//! widths of the upright ones and all of Courier is 600. Adobe's notice for
//! those files:
//!
//! > Copyright (c) 1985, 1987, 1988, 1989, 1990, 1991, 1992, 1993, 1997
//! > Adobe Systems Incorporated. All Rights Reserved.
//! >
//! > This file and the 14 PostScript(R) AFM files it accompanies may be used,
//! > copied, and distributed for any purpose and without charge, with or
//! > without modification, provided that all copyright notices are retained;
//! > that the AFM files are not distributed without this file; that all
//! > modifications to this file or any of the AFM files are prominently noted
//! > in the modified file(s); and that this paragraph is not modified. Adobe
//! > Systems has no responsibility or obligation to support the use of the
//! > AFM files.

use std::sync::OnceLock;

use crate::font::encoding::{
    SimpleEncoding, SimpleEncodingBase, glyph_name_to_char, mac_roman_byte_to_char,
    standard_byte_to_char, winansi_byte_to_char,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StandardFont {
    /// A column of `LATIN_WIDTHS`.
    Latin(usize),
    Courier,
    Symbol,
    ZapfDingbats,
}

/// The characters of `LATIN_CHARACTERS` in order, with their rows. Every page of
/// a document can name a font without widths, and each asks for 256 of them.
static LATIN_ROWS: OnceLock<Vec<(char, usize)>> = OnceLock::new();

impl StandardFont {
    /// The standard font a `/BaseFont` name means: one of the 14 names or an
    /// alias. A name renderers lay out differently (`Times`, `ArialNarrow`,
    /// a subset prefix) is not a standard font here.
    pub(crate) fn from_base_font(name: &str) -> Option<Self> {
        let name = name.replace(' ', "");
        let row = STANDARD_NAMES
            .iter()
            .position(|names| names.split(' ').any(|known| known == name))?;
        Some(match row {
            0..=5 => Self::Latin(row),
            6 => Self::Courier,
            7 => Self::Symbol,
            _ => Self::ZapfDingbats,
        })
    }

    /// The advance of each of the 256 codes under `encoding`, `None` where it
    /// cannot be said.
    ///
    /// Renderers disagree about a code without a glyph (a tab, a line end, a
    /// code the encoding leaves out) and about the symbolic fonts under a
    /// Latin encoding. Ordinary generators write both, so refusing them all
    /// is no answer. A width counts as known here when pdf.js and at least
    /// one of Ghostscript and poppler were seen to use it.
    pub(crate) fn widths(self, encoding: &SimpleEncoding) -> Vec<Option<f64>> {
        if self == Self::Courier {
            // Also without a glyph: poppler alone leaves such a code out.
            return vec![Some(600.0); 256];
        }
        (0..=u8::MAX)
            .map(|code| {
                let width = match encoding.differences.get(&code) {
                    None => self.width_of_code(encoding, code),
                    // pdf.js goes back to the base encoding for a name it does
                    // not know, the others draw nothing. They agree when
                    // there is nothing in the base encoding either.
                    Some(name) => self.width_of_name(name).or_else(|| {
                        self.width_of_code(encoding, code)
                            .filter(|width| *width == 0)
                    }),
                };
                width.map(f64::from)
            })
            .collect()
    }

    fn width_of_name(self, name: &str) -> Option<u16> {
        match self {
            Self::Symbol => non_zero(SYMBOL_WIDTHS.get(usize::from(symbol_glyph_code(name)? - 32))),
            Self::ZapfDingbats => {
                non_zero(DINGBATS_WIDTHS.get(usize::from(dingbat_glyph_code(name)? - 32)))
            }
            Self::Latin(_) | Self::Courier => self.width_of_character(glyph_name_to_char(name)?),
        }
    }

    /// 0 for a code without a glyph: Ghostscript alone advances such a code
    /// in these fonts, by the width of its `.notdef`.
    fn width_of_code(self, encoding: &SimpleEncoding, code: u8) -> Option<u16> {
        let base = encoding.base;
        let latin = !matches!(
            base,
            SimpleEncodingBase::Identity | SimpleEncodingBase::Standard
        );
        let in_dictionary = encoding.base_in_dictionary;
        let index = usize::from(code).wrapping_sub(32);
        let character = match self {
            // The symbolic fonts keep their built-in encoding under a Latin
            // one that `/Encoding` names, as PyMuPDF writes them. poppler
            // reads Symbol by the Latin glyph names all the same, and so does
            // Ghostscript when the name stands in a dictionary.
            Self::Symbol => {
                let own = SYMBOL_WIDTHS.get(index).copied().unwrap_or(0);
                let disputed = latin
                    && if in_dictionary {
                        code != 32
                    } else {
                        code > 126 && own == 0
                    };
                return (!disputed).then_some(own);
            }
            Self::ZapfDingbats => {
                // poppler does not know the glyphs of 0x80 to 0x8D.
                let disputed = in_dictionary && (0x80..=0x8D).contains(&code);
                let own = DINGBATS_WIDTHS.get(index).copied().unwrap_or(0);
                return (!disputed).then_some(own);
            }
            Self::Latin(_) | Self::Courier => match base {
                // Annex D.2, note 3: the unused codes above 32 are bullets.
                SimpleEncodingBase::WinAnsi if code > 32 => {
                    winansi_byte_to_char(code).or(Some('\u{2022}'))
                }
                SimpleEncodingBase::WinAnsi => winansi_byte_to_char(code),
                SimpleEncodingBase::MacRoman => mac_roman_byte_to_char(code),
                // The built-in encoding of the Latin fonts.
                SimpleEncodingBase::Standard | SimpleEncodingBase::Identity => {
                    standard_byte_to_char(code)
                }
                SimpleEncodingBase::MacExpert => return None,
            },
        };
        let width = character.and_then(|character| self.width_of_character(character));
        Some(width.unwrap_or(0))
    }

    fn width_of_character(self, character: char) -> Option<u16> {
        let character = match character {
            '\u{00A0}' => ' ',
            '\u{00AD}' => '-',
            other => other,
        };
        let rows = LATIN_ROWS.get_or_init(|| {
            let rows = LATIN_CHARACTERS.split('\n').enumerate();
            let mut rows: Vec<(char, usize)> = rows
                .flat_map(|(at, row)| row.chars().map(move |character| (character, at)))
                .collect();
            rows.sort_unstable();
            rows
        });
        let at = rows.binary_search_by_key(&character, |(character, _)| *character);
        let (_, row) = rows[at.ok()?];
        match self {
            Self::Latin(column) => Some(LATIN_WIDTHS[row][column]),
            _ => Some(600),
        }
    }
}

/// The built-in code of a glyph name of Symbol.
pub(crate) fn symbol_glyph_code(name: &str) -> Option<u8> {
    let index = SYMBOL_NAMES
        .split(' ')
        .position(|known| known == name && known != "-")?;
    u8::try_from(index + 32).ok()
}

/// The built-in code of a glyph name of ZapfDingbats.
pub(crate) fn dingbat_glyph_code(name: &str) -> Option<u8> {
    if name == "space" {
        return Some(32);
    }
    let number: u8 = name.strip_prefix('a')?.parse().ok()?;
    let index = DINGBATS_NUMBERS
        .iter()
        .position(|known| number != 0 && *known == number)?;
    u8::try_from(index + 32).ok()
}

fn non_zero(width: Option<&u16>) -> Option<u16> {
    width.copied().filter(|width| *width != 0)
}

/// The advance of a WinAnsi byte in standard Helvetica, in 1/1000 em, or
/// `None` for a byte that encodes no character.
pub fn helvetica_winansi_width(byte: u8) -> Option<u16> {
    StandardFont::Latin(0).width_of_character(winansi_byte_to_char(byte)?)
}

/// The names of each standard font: first the columns of `LATIN_WIDTHS`, then
/// Courier, Symbol and ZapfDingbats. An alias is here only when Ghostscript,
/// poppler and pdf.js were all seen to lay it out like the standard font
/// without `/Encoding`, with each Latin encoding named, and with each in a
/// dictionary. `Symbol,Bold` and its like fail that: under a Latin encoding
/// the three give three answers.
const STANDARD_NAMES: [&str; 9] = [
    "Helvetica Helvetica-Oblique Helvetica-Italic Helvetica,Italic \
     Arial ArialMT Arial-Italic Arial-ItalicMT Arial,Italic",
    "Helvetica-Bold Helvetica-BoldOblique Helvetica-BoldItalic Helvetica,Bold \
     Helvetica,BoldItalic Arial-Bold Arial-BoldMT Arial-BoldItalic Arial-BoldItalicMT \
     Arial,Bold Arial,BoldItalic",
    "Times-Roman TimesNewRoman TimesNewRomanPS TimesNewRomanPSMT",
    "Times-Bold TimesNewRoman-Bold TimesNewRoman,Bold TimesNewRomanPS-Bold \
     TimesNewRomanPS-BoldMT",
    "Times-Italic TimesNewRoman-Italic TimesNewRoman,Italic TimesNewRomanPS-Italic \
     TimesNewRomanPS-ItalicMT",
    "Times-BoldItalic TimesNewRoman-BoldItalic TimesNewRoman,BoldItalic \
     TimesNewRomanPS-BoldItalic TimesNewRomanPS-BoldItalicMT",
    "Courier Courier-Bold Courier-Oblique Courier-BoldOblique Courier,Bold \
     Courier,Italic Courier,BoldItalic CourierNew CourierNew-Bold CourierNew-Italic \
     CourierNew-BoldItalic CourierNew,Bold CourierNew,Italic CourierNew,BoldItalic \
     CourierNewPSMT CourierNewPS-BoldMT CourierNewPS-ItalicMT CourierNewPS-BoldItalicMT",
    "Symbol",
    "ZapfDingbats",
];

/// Helvetica, Helvetica-Bold, Times-Roman, Times-Bold, Times-Italic and
/// Times-BoldItalic. Glyphs that agree in all six share a row.
const LATIN_WIDTHS: [[u16; 6]; 93] = [
    [167, 167, 167, 167, 167, 167],
    [191, 238, 180, 278, 214, 278],
    [222, 278, 278, 278, 278, 278],
    [222, 278, 278, 333, 278, 278],
    [222, 278, 333, 333, 333, 333],
    [260, 280, 200, 220, 275, 220],
    [278, 278, 250, 250, 250, 250],
    [278, 278, 278, 278, 278, 278],
    [278, 278, 333, 389, 333, 389],
    [278, 333, 278, 333, 278, 278],
    [278, 333, 278, 333, 333, 333],
    [278, 333, 333, 333, 278, 333],
    [278, 333, 333, 333, 333, 389],
    [278, 333, 333, 333, 389, 333],
    [299, 400, 344, 394, 300, 382],
    [317, 389, 326, 416, 300, 366],
    [333, 333, 300, 300, 300, 300],
    [333, 333, 333, 333, 333, 333],
    [333, 333, 333, 333, 389, 389],
    [333, 389, 333, 444, 389, 389],
    [333, 500, 444, 500, 556, 500],
    [334, 389, 480, 394, 400, 348],
    [350, 350, 350, 350, 350, 350],
    [355, 474, 408, 555, 420, 555],
    [365, 365, 310, 330, 310, 300],
    [370, 370, 276, 300, 276, 266],
    [389, 389, 500, 500, 500, 500],
    [400, 400, 400, 400, 400, 400],
    [453, 549, 453, 549, 453, 549],
    [469, 584, 469, 581, 422, 570],
    [471, 494, 471, 494, 471, 494],
    [476, 494, 476, 494, 476, 494],
    [500, 500, 444, 444, 389, 389],
    [500, 556, 389, 389, 389, 389],
    [500, 556, 389, 500, 444, 500],
    [500, 556, 444, 444, 444, 444],
    [500, 556, 500, 500, 444, 444],
    [500, 556, 500, 500, 444, 500],
    [500, 556, 500, 556, 444, 500],
    [500, 611, 556, 556, 500, 556],
    [537, 556, 453, 540, 523, 500],
    [549, 549, 549, 549, 549, 549],
    [556, 556, 444, 444, 444, 444],
    [556, 556, 444, 500, 500, 500],
    [556, 556, 500, 500, 500, 500],
    [556, 611, 444, 500, 500, 500],
    [556, 611, 500, 500, 500, 500],
    [556, 611, 500, 556, 500, 500],
    [556, 611, 500, 556, 500, 556],
    [556, 611, 500, 556, 500, 576],
    [556, 611, 611, 667, 556, 611],
    [556, 611, 611, 667, 611, 611],
    [584, 584, 541, 520, 541, 570],
    [584, 584, 564, 570, 675, 570],
    [584, 584, 564, 570, 675, 606],
    [600, 600, 600, 600, 600, 600],
    [611, 611, 444, 500, 500, 500],
    [611, 611, 500, 500, 500, 500],
    [611, 611, 500, 556, 500, 500],
    [611, 611, 556, 611, 611, 667],
    [611, 611, 611, 667, 556, 611],
    [612, 612, 612, 612, 612, 612],
    [643, 743, 588, 672, 544, 608],
    [667, 667, 556, 556, 500, 556],
    [667, 667, 556, 611, 611, 611],
    [667, 667, 611, 667, 611, 667],
    [667, 667, 722, 722, 556, 611],
    [667, 667, 722, 722, 611, 667],
    [667, 722, 667, 667, 611, 667],
    [667, 722, 722, 722, 611, 667],
    [667, 722, 722, 778, 667, 667],
    [667, 722, 778, 833, 778, 778],
    [722, 722, 667, 722, 611, 667],
    [722, 722, 667, 722, 667, 667],
    [722, 722, 722, 722, 667, 722],
    [722, 722, 722, 722, 722, 722],
    [722, 722, 722, 778, 722, 778],
    [722, 778, 722, 722, 667, 667],
    [737, 737, 760, 747, 760, 747],
    [778, 778, 722, 778, 722, 722],
    [833, 833, 889, 944, 833, 889],
    [833, 889, 778, 833, 722, 778],
    [834, 834, 750, 750, 750, 750],
    [889, 889, 667, 722, 667, 722],
    [889, 889, 833, 1000, 833, 833],
    [944, 944, 722, 722, 667, 722],
    [944, 944, 944, 1000, 833, 889],
    [1000, 1000, 889, 1000, 889, 944],
    [1000, 1000, 889, 1000, 944, 944],
    [1000, 1000, 980, 1000, 980, 1000],
    [1000, 1000, 1000, 1000, 889, 1000],
    [1000, 1000, 1000, 1000, 1000, 1000],
    [1015, 975, 921, 930, 920, 832],
];

/// The characters that have the widths of the same row of `LATIN_WIDTHS`,
/// one row per line.
const LATIN_CHARACTERS: &str = r#"⁄
'
ilįĺļł
j
‘’‚
|¦
 ,.·
/\ìíîïīı
IÌÍÎÏĪĮİ
tţ
:;
f
!
[]
ľ
ť
²³¹
()-`¨¯´¸ˆˇ˘˙˚˛˜˝‹›
¡
rŕŗř
“”„
{}
•
"
º
ª
*
°
√
^
◊
∂
zźżž
sśşšș
J
cçćč
vyýÿ
x
kķ
ﬁﬂ
¶
≠≤≥
eèéêëēėęě
aàáâãäåāăą
#$0123456789_¢£¤¥§«»ƒ–†‡€
?
goðòóôõöğģōő
bdpqþđ
hnuñùúûüńņňūůűų
µ
LĹĻŁ
Ľ
~
+<=>±×÷
¬−
∑
¿
ø
ß
F
TZŢŤŹŻŽ
∆
ď
SŚŞŠȘ
PÞ
EÈÉÊËĒĖĘĚ
YÝŸ
VX
B
AÀÁÂÃÄÅĀĂĄ
KĶ
&
RŔŖŘ
CÇĆČ
NÑŃŅŇ
DUÐÙÚÛÜĎĐŪŮŰŲ
H
w
©®
GOQÒÓÔÕÖØĞĢŌŐ
M
m
¼½¾
æ
%
œ
W
Æ
Œ
™
—…
‰
@"#;

/// Symbol by built-in code, from 32. 0: no glyph at that code.
const SYMBOL_WIDTHS: [u16; 223] = [
    250, 333, 713, 500, 549, 833, 778, 439, 333, 333, 500, 549, 250, 549, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 278, 278, 549, 549, 549, 444, 549, 722, 667, 722, 612, 611,
    763, 603, 722, 333, 631, 722, 686, 889, 722, 722, 768, 741, 556, 592, 611, 690, 439, 768, 645,
    795, 611, 333, 863, 333, 658, 500, 500, 631, 549, 549, 494, 439, 521, 411, 603, 329, 603, 549,
    549, 576, 521, 549, 549, 521, 549, 603, 439, 576, 713, 686, 493, 686, 494, 480, 200, 480, 549,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 750, 620, 247, 549, 167, 713, 500, 753, 753, 753, 753, 1042, 987, 603, 987, 603, 400, 549,
    411, 549, 549, 713, 494, 460, 549, 549, 549, 549, 1000, 603, 1000, 658, 823, 686, 795, 987,
    768, 768, 823, 768, 768, 713, 713, 713, 713, 713, 713, 713, 768, 713, 790, 790, 890, 823, 549,
    250, 713, 603, 603, 1042, 987, 603, 987, 603, 494, 329, 790, 790, 786, 713, 384, 384, 384, 384,
    384, 384, 494, 494, 494, 494, 0, 329, 274, 686, 686, 686, 384, 384, 384, 384, 384, 384, 494,
    494, 494,
];

/// The glyph names of Symbol by built-in code, from 32. `-`: no glyph.
const SYMBOL_NAMES: &str = "\
    space exclam universal numbersign existential percent ampersand suchthat \
    parenleft parenright asteriskmath plus comma minus period slash zero one \
    two three four five six seven eight nine colon semicolon less equal \
    greater question congruent Alpha Beta Chi Delta Epsilon Phi Gamma Eta \
    Iota theta1 Kappa Lambda Mu Nu Omicron Pi Theta Rho Sigma Tau Upsilon \
    sigma1 Omega Xi Psi Zeta bracketleft therefore bracketright \
    perpendicular underscore radicalex alpha beta chi delta epsilon phi \
    gamma eta iota phi1 kappa lambda mu nu omicron pi theta rho sigma tau \
    upsilon omega1 omega xi psi zeta braceleft bar braceright similar - - - \
    - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - Euro \
    Upsilon1 minute lessequal fraction infinity florin club diamond heart \
    spade arrowboth arrowleft arrowup arrowright arrowdown degree plusminus \
    second greaterequal multiply proportional partialdiff bullet divide \
    notequal equivalence approxequal ellipsis arrowvertex arrowhorizex \
    carriagereturn aleph Ifraktur Rfraktur weierstrass circlemultiply \
    circleplus emptyset intersection union propersuperset reflexsuperset \
    notsubset propersubset reflexsubset element notelement angle gradient \
    registerserif copyrightserif trademarkserif product radical dotmath \
    logicalnot logicaland logicalor arrowdblboth arrowdblleft arrowdblup \
    arrowdblright arrowdbldown lozenge angleleft registersans copyrightsans \
    trademarksans summation parenlefttp parenleftex parenleftbt \
    bracketlefttp bracketleftex bracketleftbt bracelefttp braceleftmid \
    braceleftbt braceex - angleright integral integraltp integralex \
    integralbt parenrighttp parenrightex parenrightbt bracketrighttp \
    bracketrightex bracketrightbt bracerighttp bracerightmid bracerightbt";

/// ZapfDingbats by built-in code, from 32. 0: no glyph at that code.
const DINGBATS_WIDTHS: [u16; 223] = [
    278, 974, 961, 974, 980, 719, 789, 790, 791, 690, 960, 939, 549, 855, 911, 933, 911, 945, 974,
    755, 846, 762, 761, 571, 677, 763, 760, 759, 754, 494, 552, 537, 577, 692, 786, 788, 788, 790,
    793, 794, 816, 823, 789, 841, 823, 833, 816, 831, 923, 744, 723, 749, 790, 792, 695, 776, 768,
    792, 759, 707, 708, 682, 701, 826, 815, 789, 789, 707, 687, 696, 689, 786, 787, 713, 791, 785,
    791, 873, 761, 762, 762, 759, 759, 892, 892, 788, 784, 438, 138, 277, 415, 392, 392, 668, 668,
    0, 390, 390, 317, 317, 276, 276, 509, 509, 410, 410, 234, 234, 334, 334, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 732, 544, 544, 910, 667, 760, 760, 776, 595, 694, 626, 788,
    788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
    788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
    788, 894, 838, 1016, 458, 748, 924, 748, 918, 927, 928, 928, 834, 873, 828, 924, 924, 917, 930,
    931, 463, 883, 836, 836, 867, 867, 696, 696, 874, 0, 874, 760, 946, 771, 865, 771, 888, 967,
    888, 831, 873, 927, 970, 918,
];

/// The number in each ZapfDingbats glyph name (`a1` to `a206`) by built-in
/// code, from 32. 0: `space` at 32, no glyph anywhere else.
const DINGBATS_NUMBERS: [u8; 223] = [
    0, 1, 2, 202, 3, 4, 5, 119, 118, 117, 11, 12, 13, 14, 15, 16, 105, 17, 18, 19, 20, 21, 22, 23,
    24, 25, 26, 27, 28, 6, 7, 8, 9, 10, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43,
    44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67,
    68, 69, 70, 71, 72, 73, 74, 203, 75, 204, 76, 77, 78, 79, 81, 82, 83, 84, 97, 98, 99, 100, 0,
    89, 90, 93, 94, 91, 92, 205, 85, 206, 86, 87, 88, 95, 96, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 101, 102, 103, 104, 106, 107, 108, 112, 111, 110, 109, 120, 121, 122, 123,
    124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142,
    143, 144, 145, 146, 147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 157, 158, 159, 160, 161,
    163, 164, 196, 165, 192, 166, 167, 168, 169, 170, 171, 172, 173, 162, 174, 175, 176, 177, 178,
    179, 193, 180, 199, 181, 200, 182, 0, 201, 183, 184, 197, 185, 194, 198, 186, 195, 187, 188,
    189, 190, 191,
];

#[cfg(test)]
mod tests {
    use super::{DINGBATS_NUMBERS, LATIN_CHARACTERS, LATIN_WIDTHS, SYMBOL_NAMES, StandardFont};
    use crate::font::encoding::{SimpleEncoding, SimpleEncodingBase};

    fn encoding(base: SimpleEncodingBase, differences: &[(u8, &str)]) -> SimpleEncoding {
        SimpleEncoding {
            base,
            differences: differences
                .iter()
                .map(|(code, name)| (*code, name.to_string()))
                .collect(),
            ..SimpleEncoding::default()
        }
    }

    fn width(font: &str, encoding: &SimpleEncoding, code: u8) -> Option<f64> {
        StandardFont::from_base_font(font)
            .unwrap_or_else(|| panic!("{font} is a standard font"))
            .widths(encoding)[usize::from(code)]
    }

    #[test]
    fn the_tables_cover_the_afm_glyphs_once() {
        let rows: Vec<&str> = LATIN_CHARACTERS.split('\n').collect();
        assert_eq!(rows.len(), LATIN_WIDTHS.len());
        let mut characters: Vec<char> = rows.concat().chars().collect();
        // 315 glyphs in the AFM files; `commaaccent`, a bare mark that has
        // no Unicode character, is left out.
        assert_eq!(characters.len(), 314);
        characters.sort_unstable();
        characters.dedup();
        assert_eq!(characters.len(), 314, "a character is in two rows");
        assert_eq!(SYMBOL_NAMES.split(' ').count(), 223);
        assert_eq!(DINGBATS_NUMBERS.iter().filter(|n| **n != 0).count(), 201);
    }

    #[test]
    fn widths_are_the_afm_ones() {
        // `C <code> ; WX <width>` read from the AFM files.
        let win = encoding(SimpleEncodingBase::WinAnsi, &[]);
        for (font, expected) in [
            // W, a, quotesingle, Euro, eacute, bullet
            ("Helvetica", [944.0, 556.0, 191.0, 556.0, 556.0, 350.0]),
            ("Helvetica-Bold", [944.0, 556.0, 238.0, 556.0, 556.0, 350.0]),
            ("Times-Roman", [944.0, 444.0, 180.0, 500.0, 444.0, 350.0]),
            ("Times-Bold", [1000.0, 500.0, 278.0, 500.0, 444.0, 350.0]),
            ("Times-Italic", [833.0, 500.0, 214.0, 500.0, 444.0, 350.0]),
            (
                "Times-BoldItalic",
                [889.0, 500.0, 278.0, 500.0, 444.0, 350.0],
            ),
            ("Courier-Oblique", [600.0; 6]),
        ] {
            for (code, expected) in [b'W', b'a', b'\'', 0x80, 0xE9, 0x95]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(
                    width(font, &win, code),
                    Some(expected),
                    "{font} {code:#04X}"
                );
            }
        }
        let own = SimpleEncoding::default();
        assert_eq!(width("Symbol", &own, b'a'), Some(631.0)); // alpha
        assert_eq!(width("Symbol", &own, 0xB7), Some(460.0)); // bullet
        assert_eq!(width("ZapfDingbats", &own, b'4'), Some(846.0)); // a20
        assert_eq!(width("ZapfDingbats", &own, 0xFE), Some(918.0)); // a191
    }

    #[test]
    fn a_code_takes_the_width_of_the_glyph_its_encoding_names() {
        // Without /Encoding 0x27 is quoteright (222), under WinAnsi it is
        // quotesingle (191).
        assert_eq!(
            width("Helvetica", &SimpleEncoding::default(), 0x27),
            Some(222.0)
        );
        let win = encoding(
            SimpleEncodingBase::WinAnsi,
            &[(b'A', "i"), (b'B', "Gcommaaccent")],
        );
        assert_eq!(width("Helvetica", &win, 0x27), Some(191.0));
        assert_eq!(width("Helvetica", &win, b'A'), Some(222.0));
        assert_eq!(width("Helvetica", &win, b'B'), Some(778.0));
        // No-break space, soft hyphen, and an unused code, which is a bullet.
        assert_eq!(width("Helvetica", &win, 0xA0), Some(278.0));
        assert_eq!(width("Helvetica", &win, 0xAD), Some(333.0));
        assert_eq!(width("Helvetica", &win, 0x81), Some(350.0));
        // MacRoman 0x8E is eacute.
        let mac = encoding(SimpleEncodingBase::MacRoman, &[]);
        assert_eq!(width("Times-Roman", &mac, 0x8E), Some(444.0));
        // The symbolic fonts keep their own encoding under a Latin one.
        let named = encoding(SimpleEncodingBase::WinAnsi, &[(b'A', "bullet")]);
        assert_eq!(width("Symbol", &named, b'a'), Some(631.0));
        assert_eq!(width("Symbol", &named, b'A'), Some(460.0));
        let named = encoding(
            SimpleEncodingBase::Identity,
            &[(b'A', "a20"), (b'B', "space")],
        );
        assert_eq!(width("ZapfDingbats", &named, b'A'), Some(846.0));
        assert_eq!(width("ZapfDingbats", &named, b'B'), Some(278.0));
    }

    #[test]
    fn every_code_of_the_standard_encoding_has_a_width() {
        // `C <code> ; WX <width>` of Helvetica.afm, whose codes are
        // StandardEncoding: all 149 lines with a code.
        let afm = "32 278 33 278 34 355 35 556 36 556 37 889 38 667 39 222 40 333 41 333 \
            42 389 43 584 44 278 45 333 46 278 47 278 48 556 49 556 50 556 51 556 52 556 \
            53 556 54 556 55 556 56 556 57 556 58 278 59 278 60 584 61 584 62 584 63 556 \
            64 1015 65 667 66 667 67 722 68 722 69 667 70 611 71 778 72 722 73 278 74 500 \
            75 667 76 556 77 833 78 722 79 778 80 667 81 778 82 722 83 667 84 611 85 722 \
            86 667 87 944 88 667 89 667 90 611 91 278 92 278 93 278 94 469 95 556 96 222 \
            97 556 98 556 99 500 100 556 101 556 102 278 103 556 104 556 105 222 106 222 \
            107 500 108 222 109 833 110 556 111 556 112 556 113 556 114 333 115 500 116 278 \
            117 556 118 500 119 722 120 500 121 500 122 500 123 334 124 260 125 334 126 584 \
            161 333 162 556 163 556 164 167 165 556 166 556 167 556 168 556 169 191 170 333 \
            171 556 172 333 173 333 174 500 175 500 177 556 178 556 179 556 180 278 182 537 \
            183 350 184 222 185 333 186 333 187 556 188 1000 189 1000 191 611 193 333 \
            194 333 195 333 196 333 197 333 198 333 199 333 200 333 202 333 203 333 205 333 \
            206 333 207 333 208 1000 225 1000 227 370 232 556 233 778 234 1000 235 365 \
            241 889 245 278 248 222 249 611 250 944 251 611";
        let mut expected = vec![Some(0.0); 256];
        let numbers: Vec<usize> = afm.split_whitespace().flat_map(str::parse).collect();
        assert_eq!(numbers.len(), 2 * 149);
        for pair in numbers.chunks(2) {
            expected[pair[0]] = Some(pair[1] as f64);
        }
        for base in [SimpleEncodingBase::Identity, SimpleEncodingBase::Standard] {
            let widths = StandardFont::Latin(0).widths(&encoding(base, &[]));
            assert_eq!(widths, expected, "{base:?}");
        }
    }

    #[test]
    fn a_code_without_a_glyph_is_as_wide_as_pdf_js_and_another_renderer_make_it() {
        let win = encoding(
            SimpleEncodingBase::WinAnsi,
            &[
                (b'A', "nosuchglyph"),
                (0x01, "nosuchglyph"),
                (0x02, ".notdef"),
            ],
        );
        for code in [0x01, 0x02, b'\t', b'\n', b'\r'] {
            assert_eq!(width("Helvetica", &win, code), Some(0.0));
            assert_eq!(width("Times-Bold", &win, code), Some(0.0));
            assert_eq!(width("Courier", &win, code), Some(600.0));
            assert_eq!(width("Symbol", &win, code), Some(0.0));
            assert_eq!(width("ZapfDingbats", &win, code), Some(0.0));
        }
        // 0x41 has a glyph without the unknown name, and pdf.js alone then
        // takes the width of that one.
        assert_eq!(width("Helvetica", &win, b'A'), None);
        assert_eq!(width("Symbol", &win, b'A'), None);
        assert_eq!(width("Courier", &win, b'A'), Some(600.0));
        // MacRoman 0xB0 is infinity, which Helvetica does not have.
        let mac = encoding(SimpleEncodingBase::MacRoman, &[]);
        assert_eq!(width("Helvetica", &mac, 0xB0), Some(0.0));
        let own = SimpleEncoding::default();
        assert_eq!(width("Symbol", &own, 0x80), Some(0.0));
        assert_eq!(width("ZapfDingbats", &own, 0x7F), Some(0.0));
        let expert = encoding(SimpleEncodingBase::MacExpert, &[]);
        assert_eq!(width("Helvetica", &expert, b'1'), None);
    }

    #[test]
    fn a_base_encoding_in_a_dictionary_leaves_symbol_unreadable() {
        let mut win = encoding(SimpleEncodingBase::WinAnsi, &[(b'B', "beta")]);
        // The name alone: Ghostscript, pdf.js and MuPDF read the built-in
        // code. 0x95 is a bullet to poppler and nothing to pdf.js.
        assert_eq!(width("Symbol", &win, b'a'), Some(631.0));
        assert_eq!(width("Symbol", &win, 0xB7), Some(460.0));
        assert_eq!(width("Symbol", &win, 0x95), None);
        win.base_in_dictionary = true;
        assert_eq!(width("Symbol", &win, b'a'), None);
        assert_eq!(width("Symbol", &win, b' '), Some(250.0));
        assert_eq!(width("Symbol", &win, b'B'), Some(549.0), "by name");
        // Only Ghostscript reads ZapfDingbats by the Latin names, but poppler
        // has no width for 0x80 to 0x8D.
        assert_eq!(width("ZapfDingbats", &win, b'4'), Some(846.0));
        assert_eq!(width("ZapfDingbats", &win, 0x80), None);
        // poppler and pdf.js read both by the built-in code.
        win.base = SimpleEncodingBase::Standard;
        assert_eq!(width("Symbol", &win, b'a'), Some(631.0));
    }

    #[test]
    fn only_names_every_renderer_reads_alike_are_standard() {
        use StandardFont::{Courier, Latin, Symbol, ZapfDingbats};
        for (name, font) in [
            ("Helvetica", Latin(0)),
            ("Helvetica-BoldOblique", Latin(1)),
            ("Arial", Latin(0)),
            ("ArialMT", Latin(0)),
            ("Arial,Bold", Latin(1)),
            ("Arial-BoldItalicMT", Latin(1)),
            ("Times-Roman", Latin(2)),
            ("Times New Roman", Latin(2)),
            ("TimesNewRomanPS-BoldMT", Latin(3)),
            ("TimesNewRoman,Italic", Latin(4)),
            ("Times-BoldItalic", Latin(5)),
            ("Courier-Bold", Courier),
            ("CourierNewPSMT", Courier),
            ("Symbol", Symbol),
            ("ZapfDingbats", ZapfDingbats),
        ] {
            assert_eq!(StandardFont::from_base_font(name), Some(font), "{name}");
        }
        for name in [
            "",
            "Times",
            "ArialNarrow",
            "Arial-Black",
            "ArialMT,Bold",
            "ABCDEF+Helvetica",
            "helvetica",
            "SymbolMT",
            "Symbol,Bold",
            "Symbol,Italic",
            "Symbol,BoldItalic",
            "Courier-Italic",
        ] {
            assert_eq!(StandardFont::from_base_font(name), None, "{name}");
        }
    }
}
