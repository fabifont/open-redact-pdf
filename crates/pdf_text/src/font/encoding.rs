//! Simple-font encodings: single-byte codes to glyph names and characters.

use std::collections::BTreeMap;

use crate::cff_encoding;
use crate::font::std14::{dingbat_glyph_code, symbol_glyph_code};
use crate::font::{SimpleFont, resolved_entry};
use pdf_objects::document::get_stream;
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{PdfFile, PdfValue, decode_stream};

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SimpleEncoding {
    /// Base named encoding. When unset the fallback is the identity path
    /// (ASCII only).
    pub(crate) base: SimpleEncodingBase,
    /// `base` is the `/BaseEncoding` of an `/Encoding` dictionary, not the
    /// name `/Encoding` itself. Renderers tell the two apart in the symbolic
    /// standard fonts.
    pub(crate) base_in_dictionary: bool,
    /// Byte-level overrides from an `/Encoding` dictionary's `/Differences`
    /// array. Keys are byte codes; values are PDF glyph names (e.g. `"Adieresis"`).
    pub(crate) differences: BTreeMap<u8, String>,
    /// Code → glyph name read out of the embedded font program's own
    /// encoding table. Populated only when the font dictionary names no base
    /// encoding and the program is a readable bare CFF; empty otherwise.
    pub(crate) builtin: BTreeMap<u8, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SimpleEncodingBase {
    /// Fallback: treat bytes as identity if they map to ASCII, otherwise
    /// emit the Unicode replacement character.
    #[default]
    Identity,
    /// PDF `WinAnsiEncoding` — a superset of ISO-8859-1 with Windows-1252
    /// punctuation and symbols in the `0x80..=0x9F` range.
    WinAnsi,
    /// PDF `MacRomanEncoding` — Apple's 8-bit Roman encoding used by
    /// PostScript Type1 fonts that were generated on classic Mac systems.
    /// Codes `0x20..=0x7E` are ASCII; `0x80..=0xFF` carry the Mac Roman
    /// punctuation and accented-letter repertoire (e.g. `0xD2` = U+201C).
    MacRoman,
    /// PDF `StandardEncoding` — Adobe's original 8-bit PostScript encoding.
    /// Matches ASCII through `0x7E` except for a couple of historical
    /// punctuation choices (`0x27` = `quoteright` = U+2019, `0x60` =
    /// `quoteleft` = U+2018) and continues with a sparse high-bit table of
    /// Latin-1 supplement and ligature glyphs.
    Standard,
    /// PDF `MacExpertEncoding`: small capitals, old-style figures, fractions.
    /// No Latin width may be taken for one of its glyphs.
    MacExpert,
}

/// Whose built-in encoding and glyph names a font has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GlyphSet {
    #[default]
    Latin,
    Symbol,
    ZapfDingbats,
}

impl GlyphSet {
    /// By `/BaseFont`, with or without a subset tag and a style: Symbol and
    /// ZapfDingbats under their own names and those of the fonts that
    /// Ghostscript and Word embed for them.
    pub(crate) fn from_base_font(name: &str) -> Self {
        let name = match name.split_once('+') {
            Some((tag, rest)) if tag.len() == 6 => rest,
            _ => name,
        };
        match name.split([',', '-']).next().unwrap_or("") {
            "Symbol" | "SymbolMT" | "StandardSymL" | "StandardSymbolsPS" => Self::Symbol,
            "ZapfDingbats" | "Dingbats" | "D050000L" => Self::ZapfDingbats,
            _ => Self::Latin,
        }
    }

    fn byte_to_char(self, byte: u8) -> Option<char> {
        match self {
            Self::Latin => None,
            Self::Symbol => nth_character(SYMBOL_CHARACTERS, byte),
            Self::ZapfDingbats => dingbat_byte_to_char(byte),
        }
    }
}

pub(crate) fn decode_simple_byte(font: &SimpleFont, byte: u8) -> String {
    if let Some(mapped) = font.unicode_map.get(&u16::from(byte)) {
        if !mapped.is_empty() {
            return mapped.clone();
        }
    }
    let encoding = &font.encoding;
    if let Some(glyph_name) = encoding.differences.get(&byte) {
        return glyph_name_to_text(glyph_name, font.glyph_set)
            .unwrap_or_else(|| '\u{FFFD}'.to_string());
    }
    // The font program's own encoding, consulted only when the dictionary
    // named no base encoding. Unlike `/Differences` above, a name this engine
    // cannot resolve falls *through* to the base table rather than
    // short-circuiting to U+FFFD: the builtin map is best-effort recovery,
    // not an author-declared override.
    if let Some(text) = encoding
        .builtin
        .get(&byte)
        .and_then(|glyph_name| glyph_name_to_text(glyph_name, font.glyph_set))
    {
        return text;
    }
    let character = match encoding.base {
        _ if font.keeps_builtin_encoding() => font.glyph_set.byte_to_char(byte),
        // Annex D.2, note 3: the unused codes above 32 are bullets.
        SimpleEncodingBase::WinAnsi => {
            winansi_byte_to_char(byte).or_else(|| (byte > 32).then_some('\u{2022}'))
        }
        SimpleEncodingBase::MacRoman => mac_roman_byte_to_char(byte),
        SimpleEncodingBase::Standard => standard_byte_to_char(byte),
        SimpleEncodingBase::MacExpert => nth_character(MAC_EXPERT_CHARACTERS, byte),
        // The built-in encoding of the Latin standard fonts (Annex D.1).
        SimpleEncodingBase::Identity if font.standard_latin => standard_byte_to_char(byte),
        SimpleEncodingBase::Identity => return identity_byte_to_text(byte),
    };
    character
        // Generators write a tab or a line end into a string as it is. No
        // encoding has a glyph there, and the reader sees two words.
        .or_else(|| matches!(byte, b'\t' | b'\n' | b'\r').then_some(' '))
        .unwrap_or('\u{FFFD}')
        .to_string()
}

fn identity_byte_to_text(byte: u8) -> String {
    identity_byte_to_char(byte)
        .unwrap_or('\u{FFFD}')
        .to_string()
}

/// The character of `byte` in a table that starts at code 32 and has a
/// U+25A1 at each code without a glyph.
fn nth_character(table: &str, byte: u8) -> Option<char> {
    let mut code = 32;
    // Not `nth`: what it unrolls to is half a kilobyte of the bundle.
    for character in table.chars() {
        if code == u32::from(byte) {
            return (character != '\u{25A1}').then_some(character);
        }
        code += 1;
    }
    None
}

/// `MacExpertEncoding` from code 32 (Annex D.5), by what a reader sees: a
/// small capital is the capital, an old-style, superior or inferior figure
/// the figure.
const MAC_EXPERT_CHARACTERS: &str = "\
    \x20!˝¢$$&´()‥․,-.⁄0123456789:;□—□?□□□□Ð□□¼½¾⅛⅜⅝⅞⅓⅔□□□□□□ﬀﬁﬂﬃﬄ(□)ˆ-`ABC\
    DEFGHIJKLMNOPQRSTUVWXYZ₡1₨˜□□a¢□□□□ÁÀÂÄÃÅÇÉÈÊËÍÌÎÏÑÓÒÔÖÕÚÙÛÜ□843687Š\
    □¢2□¨□ˇo5□,.Ý□$□□Þ□90ŽÆØ¿1Ł□□□□□□¸□□□□□Œ‒-□□□□¡□Ÿ□123456790□ert□□isd\
    □□□□□l˛˘¯bnm,.˙˚";

/// The built-in encoding of Symbol from code 32 (Annex D.6), parallel to the
/// glyph names in `std14.rs`.
const SYMBOL_CHARACTERS: &str = "\
    \x20!∀#∃%&∋()∗+,−./0123456789:;<=>?≅ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ[∴]⊥_‾αβχ\
    δεφγηιϕκλμνοπθρστυϖωξψζ{|}∼□□□□□□□□□□□□□□□□□□□□□□□□□□□□□□□□□€ϒ′≤⁄∞ƒ♣\
    ♦♥♠↔←↑→↓°±″≥×∝∂•÷≠≡≈…⏐⎯↵ℵℑℜ℘⊗⊕∅∩∪⊃⊇⊄⊂⊆∈∉∠∇®©™∏√⋅¬∧∨⇔⇐⇑⇒⇓◊〈®©™∑⎛⎜⎝⎡⎢⎣\
    ⎧⎨⎩⎪□〉∫⌠⎮⌡⎞⎟⎠⎤⎥⎦⎫⎬⎭";

/// The built-in encoding of ZapfDingbats (Annex D.7). Unicode laid its
/// Dingbats block out by it and left out what it had already.
fn dingbat_byte_to_char(byte: u8) -> Option<char> {
    let code = u32::from(byte);
    char::from_u32(match byte {
        0x20 => 0x20,
        0x25 => 0x260E,
        0x2A => 0x261B,
        0x2B => 0x261E,
        0x48 => 0x2605,
        0x6C => 0x25CF,
        0x6E => 0x25A0,
        0x73 => 0x25B2,
        0x74 => 0x25BC,
        0x75 => 0x25C6,
        0x77 => 0x25D7,
        0x21..=0x7E => 0x2701 + code - 0x21,
        0x80..=0x8D => 0x2768 + code - 0x80,
        0xA8 => 0x2663,
        0xA9 => 0x2666,
        0xAA => 0x2665,
        0xAB => 0x2660,
        0xAC..=0xB5 => 0x2460 + code - 0xAC,
        0xD5 => 0x2192,
        0xD6 | 0xD7 => 0x2194 + code - 0xD6,
        0xF0 | 0xFF => return None,
        0xA1..=0xFE => 0x2761 + code - 0xA1,
        _ => return None,
    })
}

/// The longest name that ISO 32000-1, Annex C, table C.1 has room for.
const MAX_GLYPH_NAME_LENGTH: usize = 127;

/// Ligatures of real fonts have up to four letters, a few Arabic ones eight.
const MAX_LIGATURE_PARTS: usize = 8;

/// The text a glyph name stands for: the names of [`glyph_name_to_char`] and
/// of the symbolic fonts, and the rules of the Adobe Glyph List for the
/// rest: a suffix after a full stop is dropped, `_` joins the parts of a
/// ligature, `uni` and `u` spell the code point. Small capitals and old-style
/// figures read as the plain character.
///
/// Each code shown spells its name again, so a name of thousands of parts
/// (`f_f_f…`) would turn a small file into gigabytes.
fn glyph_name_to_text(name: &str, glyph_set: GlyphSet) -> Option<String> {
    if name.len() > MAX_GLYPH_NAME_LENGTH || name.matches('_').count() >= MAX_LIGATURE_PARTS {
        return None;
    }
    if let Some(character) = glyph_name_to_char(name)
        .or_else(|| {
            let code = symbol_glyph_code(name)?;
            GlyphSet::Symbol.byte_to_char(code)
        })
        .or_else(|| {
            let code =
                (glyph_set == GlyphSet::ZapfDingbats).then(|| dingbat_glyph_code(name))??;
            dingbat_byte_to_char(code)
        })
        .or_else(|| code_point_of_name(name))
    {
        return Some(character.to_string());
    }
    let resolve = |part: &str| glyph_name_to_text(part, glyph_set);
    if let Some((base, _)) = name.split_once('.') {
        return resolve(base);
    }
    if name.contains('_') {
        let mut text = String::new();
        for part in name.split('_') {
            text.push_str(&resolve(part)?);
        }
        return Some(text);
    }
    match name {
        "nbspace" | "nonbreakingspace" => return Some(' '.to_string()),
        "sfthyphen" | "softhyphen" => return Some('\u{AD}'.to_string()),
        "dotlessj" => return Some('\u{237}'.to_string()),
        _ => {}
    }
    ["small", "oldstyle", "superior", "inferior"]
        .iter()
        // One style and no more: a hostile name could hold a million.
        .find_map(|style| glyph_name_to_char(name.strip_suffix(style)?))
        .map(|character| character.to_string())
}

/// `uni0041` and `u1F600`.
fn code_point_of_name(name: &str) -> Option<char> {
    let digits = match name.strip_prefix("uni") {
        Some(digits) if digits.len() == 4 => digits,
        _ => name
            .strip_prefix('u')
            .filter(|digits| (4..=6).contains(&digits.len()))?,
    };
    let mut code = 0;
    for digit in digits.chars() {
        code = code * 16 + digit.to_digit(16)?;
    }
    char::from_u32(code)
}

fn identity_byte_to_char(byte: u8) -> Option<char> {
    if byte.is_ascii() {
        Some(byte as char)
    } else {
        None
    }
}

/// Minimal Adobe Glyph List subset: maps PDF glyph names commonly appearing
/// in `/Encoding` `Differences` arrays to their Unicode equivalents. Covers
/// the WinAnsi repertoire plus common additions (Latin supplement, Latin
/// Extended-A, a few math and punctuation glyphs) and every Latin glyph of
/// the standard 14 fonts. Names not present here fall through to `U+FFFD` — the caller handles that.
/// The notice of the list is in THIRD-PARTY-NOTICES.md.
pub(crate) fn glyph_name_to_char(name: &str) -> Option<char> {
    let mapped = match name {
        "space" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" => '-',
        "period" => '.',
        "slash" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        // Common uppercase Latin
        name if name.len() == 1 && name.chars().next().unwrap().is_ascii_alphabetic() => {
            name.chars().next().unwrap()
        }
        // Windows-1252 / WinAnsi punctuation
        "bullet" => '\u{2022}',
        "Euro" => '\u{20AC}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "quoteleft" => '\u{2018}',
        "quoteright" => '\u{2019}',
        "quotesinglbase" => '\u{201A}',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        "quotedblbase" => '\u{201E}',
        "ellipsis" => '\u{2026}',
        "dagger" => '\u{2020}',
        "daggerdbl" => '\u{2021}',
        "perthousand" => '\u{2030}',
        "guilsinglleft" => '\u{2039}',
        "guilsinglright" => '\u{203A}',
        "florin" => '\u{0192}',
        "trademark" => '\u{2122}',
        "circumflex" => '\u{02C6}',
        "tilde" => '\u{02DC}',
        "macron" => '\u{00AF}',
        "breve" => '\u{02D8}',
        "dotaccent" => '\u{02D9}',
        "ring" => '\u{02DA}',
        "ogonek" => '\u{02DB}',
        "caron" => '\u{02C7}',
        "cedilla" => '\u{00B8}',
        "dieresis" => '\u{00A8}',
        "acute" => '\u{00B4}',
        // Latin-1 supplement
        "exclamdown" => '\u{00A1}',
        "cent" => '\u{00A2}',
        "sterling" => '\u{00A3}',
        "currency" => '\u{00A4}',
        "yen" => '\u{00A5}',
        "brokenbar" => '\u{00A6}',
        "section" => '\u{00A7}',
        "copyright" => '\u{00A9}',
        "ordfeminine" => '\u{00AA}',
        "guillemotleft" => '\u{00AB}',
        "logicalnot" => '\u{00AC}',
        "registered" => '\u{00AE}',
        "degree" => '\u{00B0}',
        "plusminus" => '\u{00B1}',
        "twosuperior" => '\u{00B2}',
        "threesuperior" => '\u{00B3}',
        "mu" => '\u{00B5}',
        "paragraph" => '\u{00B6}',
        "periodcentered" => '\u{00B7}',
        "onesuperior" => '\u{00B9}',
        "ordmasculine" => '\u{00BA}',
        "guillemotright" => '\u{00BB}',
        "onequarter" => '\u{00BC}',
        "onehalf" => '\u{00BD}',
        "threequarters" => '\u{00BE}',
        "questiondown" => '\u{00BF}',
        // Latin-1 letters
        "Agrave" => '\u{00C0}',
        "Aacute" => '\u{00C1}',
        "Acircumflex" => '\u{00C2}',
        "Atilde" => '\u{00C3}',
        "Adieresis" => '\u{00C4}',
        "Aring" => '\u{00C5}',
        "AE" => '\u{00C6}',
        "Ccedilla" => '\u{00C7}',
        "Egrave" => '\u{00C8}',
        "Eacute" => '\u{00C9}',
        "Ecircumflex" => '\u{00CA}',
        "Edieresis" => '\u{00CB}',
        "Igrave" => '\u{00CC}',
        "Iacute" => '\u{00CD}',
        "Icircumflex" => '\u{00CE}',
        "Idieresis" => '\u{00CF}',
        "Eth" => '\u{00D0}',
        "Ntilde" => '\u{00D1}',
        "Ograve" => '\u{00D2}',
        "Oacute" => '\u{00D3}',
        "Ocircumflex" => '\u{00D4}',
        "Otilde" => '\u{00D5}',
        "Odieresis" => '\u{00D6}',
        "multiply" => '\u{00D7}',
        "Oslash" => '\u{00D8}',
        "Ugrave" => '\u{00D9}',
        "Uacute" => '\u{00DA}',
        "Ucircumflex" => '\u{00DB}',
        "Udieresis" => '\u{00DC}',
        "Yacute" => '\u{00DD}',
        "Thorn" => '\u{00DE}',
        "germandbls" => '\u{00DF}',
        "agrave" => '\u{00E0}',
        "aacute" => '\u{00E1}',
        "acircumflex" => '\u{00E2}',
        "atilde" => '\u{00E3}',
        "adieresis" => '\u{00E4}',
        "aring" => '\u{00E5}',
        "ae" => '\u{00E6}',
        "ccedilla" => '\u{00E7}',
        "egrave" => '\u{00E8}',
        "eacute" => '\u{00E9}',
        "ecircumflex" => '\u{00EA}',
        "edieresis" => '\u{00EB}',
        "igrave" => '\u{00EC}',
        "iacute" => '\u{00ED}',
        "icircumflex" => '\u{00EE}',
        "idieresis" => '\u{00EF}',
        "eth" => '\u{00F0}',
        "ntilde" => '\u{00F1}',
        "ograve" => '\u{00F2}',
        "oacute" => '\u{00F3}',
        "ocircumflex" => '\u{00F4}',
        "otilde" => '\u{00F5}',
        "odieresis" => '\u{00F6}',
        "divide" => '\u{00F7}',
        "oslash" => '\u{00F8}',
        "ugrave" => '\u{00F9}',
        "uacute" => '\u{00FA}',
        "ucircumflex" => '\u{00FB}',
        "udieresis" => '\u{00FC}',
        "yacute" => '\u{00FD}',
        "thorn" => '\u{00FE}',
        "ydieresis" => '\u{00FF}',
        // Latin Extended-A common entries
        "OE" => '\u{0152}',
        "oe" => '\u{0153}',
        "Scaron" => '\u{0160}',
        "scaron" => '\u{0161}',
        "Ydieresis" => '\u{0178}',
        "Zcaron" => '\u{017D}',
        "zcaron" => '\u{017E}',
        "Lslash" => '\u{0141}',
        "lslash" => '\u{0142}',
        "Idot" | "Idotaccent" => '\u{0130}',
        "dotlessi" => '\u{0131}',
        "fi" => '\u{FB01}',
        "fl" => '\u{FB02}',
        "ff" => '\u{FB00}',
        "ffi" => '\u{FB03}',
        "ffl" => '\u{FB04}',
        _ => {
            // The rest of the standard Latin glyph set, as name and
            // character in turn.
            let mut words = MORE_GLYPH_NAMES.split(' ');
            while let (Some(known), Some(character)) = (words.next(), words.next()) {
                if known == name {
                    return character.chars().next();
                }
            }
            return None;
        }
    };
    Some(mapped)
}

const MORE_GLYPH_NAMES: &str = "\
    Amacron Ā amacron ā Abreve Ă abreve ă Aogonek Ą aogonek ą Cacute Ć \
    cacute ć Ccaron Č ccaron č Dcaron Ď dcaron ď Dcroat Đ dcroat đ Emacron Ē \
    emacron ē Edotaccent Ė edotaccent ė Eogonek Ę eogonek ę Ecaron Ě \
    ecaron ě Gbreve Ğ gbreve ğ Gcommaaccent Ģ gcommaaccent ģ Imacron Ī \
    imacron ī Iogonek Į iogonek į Kcommaaccent Ķ kcommaaccent ķ Lacute Ĺ \
    lacute ĺ Lcommaaccent Ļ lcommaaccent ļ Lcaron Ľ lcaron ľ Nacute Ń \
    nacute ń Ncommaaccent Ņ ncommaaccent ņ Ncaron Ň ncaron ň Omacron Ō \
    omacron ō Ohungarumlaut Ő ohungarumlaut ő Racute Ŕ racute ŕ \
    Rcommaaccent Ŗ rcommaaccent ŗ Rcaron Ř rcaron ř Sacute Ś sacute ś \
    Scedilla Ş scedilla ş Tcommaaccent Ţ tcommaaccent ţ Tcaron Ť tcaron ť \
    Umacron Ū umacron ū Uring Ů uring ů Uhungarumlaut Ű uhungarumlaut ű \
    Uogonek Ų uogonek ų Zacute Ź zacute ź Zdotaccent Ż zdotaccent ż \
    Scommaaccent Ș scommaaccent ș hungarumlaut ˝ fraction ⁄ partialdiff ∂ \
    Delta ∆ summation ∑ minus − radical √ notequal ≠ lessequal ≤ \
    greaterequal ≥ lozenge ◊";

/// Decode a single byte under the PDF `WinAnsiEncoding` table.
///
/// Codes `0x20..=0x7E` are plain ASCII. Codes `0x80..=0x9F` carry the
/// Windows-1252 punctuation repertoire (smart quotes, the Euro sign, the
/// em/en dashes, and so on). Codes `0xA0..=0xFF` are ISO-8859-1.
/// Undefined codes return `None`, which callers render as `U+FFFD`.
pub(crate) fn winansi_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x20..=0x7E => Some(byte as char),
        0x80 => Some('\u{20AC}'),
        0x82 => Some('\u{201A}'),
        0x83 => Some('\u{0192}'),
        0x84 => Some('\u{201E}'),
        0x85 => Some('\u{2026}'),
        0x86 => Some('\u{2020}'),
        0x87 => Some('\u{2021}'),
        0x88 => Some('\u{02C6}'),
        0x89 => Some('\u{2030}'),
        0x8A => Some('\u{0160}'),
        0x8B => Some('\u{2039}'),
        0x8C => Some('\u{0152}'),
        0x8E => Some('\u{017D}'),
        0x91 => Some('\u{2018}'),
        0x92 => Some('\u{2019}'),
        0x93 => Some('\u{201C}'),
        0x94 => Some('\u{201D}'),
        0x95 => Some('\u{2022}'),
        0x96 => Some('\u{2013}'),
        0x97 => Some('\u{2014}'),
        0x98 => Some('\u{02DC}'),
        0x99 => Some('\u{2122}'),
        0x9A => Some('\u{0161}'),
        0x9B => Some('\u{203A}'),
        0x9C => Some('\u{0153}'),
        0x9E => Some('\u{017E}'),
        0x9F => Some('\u{0178}'),
        0xA0..=0xFF => Some(byte as char),
        _ => None,
    }
}

/// Decode a single byte under the PDF `StandardEncoding` table (PDF Annex D,
/// table E.5 — "Adobe Standard Encoding"). ASCII codes pass through
/// except for `0x27` (`quoteright` = U+2019) and `0x60` (`quoteleft` =
/// U+2018), which are Adobe's historical typographic-quote choice. The
/// high-bit range is sparse and carries Latin-1 supplement glyphs,
/// currency, ligatures, and accented-letter bases. Codes not defined in
/// the encoding return `None`.
pub(crate) fn standard_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x27 => Some('\u{2019}'),
        0x60 => Some('\u{2018}'),
        0x20..=0x7E => Some(byte as char),
        0xA1 => Some('\u{00A1}'),
        0xA2 => Some('\u{00A2}'),
        0xA3 => Some('\u{00A3}'),
        0xA4 => Some('\u{2044}'),
        0xA5 => Some('\u{00A5}'),
        0xA6 => Some('\u{0192}'),
        0xA7 => Some('\u{00A7}'),
        0xA8 => Some('\u{00A4}'),
        0xA9 => Some('\u{0027}'),
        0xAA => Some('\u{201C}'),
        0xAB => Some('\u{00AB}'),
        0xAC => Some('\u{2039}'),
        0xAD => Some('\u{203A}'),
        0xAE => Some('\u{FB01}'),
        0xAF => Some('\u{FB02}'),
        0xB1 => Some('\u{2013}'),
        0xB2 => Some('\u{2020}'),
        0xB3 => Some('\u{2021}'),
        0xB4 => Some('\u{00B7}'),
        0xB6 => Some('\u{00B6}'),
        0xB7 => Some('\u{2022}'),
        0xB8 => Some('\u{201A}'),
        0xB9 => Some('\u{201E}'),
        0xBA => Some('\u{201D}'),
        0xBB => Some('\u{00BB}'),
        0xBC => Some('\u{2026}'),
        0xBD => Some('\u{2030}'),
        0xBF => Some('\u{00BF}'),
        0xC1 => Some('\u{0060}'),
        0xC2 => Some('\u{00B4}'),
        0xC3 => Some('\u{02C6}'),
        0xC4 => Some('\u{02DC}'),
        0xC5 => Some('\u{00AF}'),
        0xC6 => Some('\u{02D8}'),
        0xC7 => Some('\u{02D9}'),
        0xC8 => Some('\u{00A8}'),
        0xCA => Some('\u{02DA}'),
        0xCB => Some('\u{00B8}'),
        0xCD => Some('\u{02DD}'),
        0xCE => Some('\u{02DB}'),
        0xCF => Some('\u{02C7}'),
        0xD0 => Some('\u{2014}'),
        0xE1 => Some('\u{00C6}'),
        0xE3 => Some('\u{00AA}'),
        0xE8 => Some('\u{0141}'),
        0xE9 => Some('\u{00D8}'),
        0xEA => Some('\u{0152}'),
        0xEB => Some('\u{00BA}'),
        0xF1 => Some('\u{00E6}'),
        0xF5 => Some('\u{0131}'),
        0xF8 => Some('\u{0142}'),
        0xF9 => Some('\u{00F8}'),
        0xFA => Some('\u{0153}'),
        0xFB => Some('\u{00DF}'),
        _ => None,
    }
}

/// Decode a single byte under the PDF `MacRomanEncoding` table (PDF Annex D).
///
/// Codes `0x20..=0x7E` are plain ASCII. Codes `0x80..=0xFF` carry the Mac
/// Roman repertoire: accented Latin letters, math symbols, punctuation,
/// ligatures, and (at `0xF0`) the Apple logo mapped to the Corporate Use
/// Area `U+F8FF`. Undefined codes return `None`, which callers render as
/// `U+FFFD`.
pub(crate) fn mac_roman_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x20..=0x7E => Some(byte as char),
        0x80 => Some('\u{00C4}'), // Ä
        0x81 => Some('\u{00C5}'), // Å
        0x82 => Some('\u{00C7}'), // Ç
        0x83 => Some('\u{00C9}'), // É
        0x84 => Some('\u{00D1}'), // Ñ
        0x85 => Some('\u{00D6}'), // Ö
        0x86 => Some('\u{00DC}'), // Ü
        0x87 => Some('\u{00E1}'), // á
        0x88 => Some('\u{00E0}'), // à
        0x89 => Some('\u{00E2}'), // â
        0x8A => Some('\u{00E4}'), // ä
        0x8B => Some('\u{00E3}'), // ã
        0x8C => Some('\u{00E5}'), // å
        0x8D => Some('\u{00E7}'), // ç
        0x8E => Some('\u{00E9}'), // é
        0x8F => Some('\u{00E8}'), // è
        0x90 => Some('\u{00EA}'), // ê
        0x91 => Some('\u{00EB}'), // ë
        0x92 => Some('\u{00ED}'), // í
        0x93 => Some('\u{00EC}'), // ì
        0x94 => Some('\u{00EE}'), // î
        0x95 => Some('\u{00EF}'), // ï
        0x96 => Some('\u{00F1}'), // ñ
        0x97 => Some('\u{00F3}'), // ó
        0x98 => Some('\u{00F2}'), // ò
        0x99 => Some('\u{00F4}'), // ô
        0x9A => Some('\u{00F6}'), // ö
        0x9B => Some('\u{00F5}'), // õ
        0x9C => Some('\u{00FA}'), // ú
        0x9D => Some('\u{00F9}'), // ù
        0x9E => Some('\u{00FB}'), // û
        0x9F => Some('\u{00FC}'), // ü
        0xA0 => Some('\u{2020}'), // †
        0xA1 => Some('\u{00B0}'), // °
        0xA2 => Some('\u{00A2}'), // ¢
        0xA3 => Some('\u{00A3}'), // £
        0xA4 => Some('\u{00A7}'), // §
        0xA5 => Some('\u{2022}'), // •
        0xA6 => Some('\u{00B6}'), // ¶
        0xA7 => Some('\u{00DF}'), // ß
        0xA8 => Some('\u{00AE}'), // ®
        0xA9 => Some('\u{00A9}'), // ©
        0xAA => Some('\u{2122}'), // ™
        0xAB => Some('\u{00B4}'), // ´
        0xAC => Some('\u{00A8}'), // ¨
        0xAD => Some('\u{2260}'), // ≠
        0xAE => Some('\u{00C6}'), // Æ
        0xAF => Some('\u{00D8}'), // Ø
        0xB0 => Some('\u{221E}'), // ∞
        0xB1 => Some('\u{00B1}'), // ±
        0xB2 => Some('\u{2264}'), // ≤
        0xB3 => Some('\u{2265}'), // ≥
        0xB4 => Some('\u{00A5}'), // ¥
        0xB5 => Some('\u{00B5}'), // µ
        0xB6 => Some('\u{2202}'), // ∂
        0xB7 => Some('\u{2211}'), // ∑
        0xB8 => Some('\u{220F}'), // ∏
        0xB9 => Some('\u{03C0}'), // π
        0xBA => Some('\u{222B}'), // ∫
        0xBB => Some('\u{00AA}'), // ª
        0xBC => Some('\u{00BA}'), // º
        0xBD => Some('\u{03A9}'), // Ω
        0xBE => Some('\u{00E6}'), // æ
        0xBF => Some('\u{00F8}'), // ø
        0xC0 => Some('\u{00BF}'), // ¿
        0xC1 => Some('\u{00A1}'), // ¡
        0xC2 => Some('\u{00AC}'), // ¬
        0xC3 => Some('\u{221A}'), // √
        0xC4 => Some('\u{0192}'), // ƒ
        0xC5 => Some('\u{2248}'), // ≈
        0xC6 => Some('\u{2206}'), // ∆
        0xC7 => Some('\u{00AB}'), // «
        0xC8 => Some('\u{00BB}'), // »
        0xC9 => Some('\u{2026}'), // …
        0xCA => Some('\u{00A0}'), // non-breaking space
        0xCB => Some('\u{00C0}'), // À
        0xCC => Some('\u{00C3}'), // Ã
        0xCD => Some('\u{00D5}'), // Õ
        0xCE => Some('\u{0152}'), // Œ
        0xCF => Some('\u{0153}'), // œ
        0xD0 => Some('\u{2013}'), // –
        0xD1 => Some('\u{2014}'), // —
        0xD2 => Some('\u{201C}'), // "
        0xD3 => Some('\u{201D}'), // "
        0xD4 => Some('\u{2018}'), // '
        0xD5 => Some('\u{2019}'), // '
        0xD6 => Some('\u{00F7}'), // ÷
        0xD7 => Some('\u{25CA}'), // ◊
        0xD8 => Some('\u{00FF}'), // ÿ
        0xD9 => Some('\u{0178}'), // Ÿ
        0xDA => Some('\u{2044}'), // ⁄
        0xDB => Some('\u{20AC}'), // €
        0xDC => Some('\u{2039}'), // ‹
        0xDD => Some('\u{203A}'), // ›
        0xDE => Some('\u{FB01}'), // ﬁ
        0xDF => Some('\u{FB02}'), // ﬂ
        0xE0 => Some('\u{2021}'), // ‡
        0xE1 => Some('\u{00B7}'), // ·
        0xE2 => Some('\u{201A}'), // ‚
        0xE3 => Some('\u{201E}'), // „
        0xE4 => Some('\u{2030}'), // ‰
        0xE5 => Some('\u{00C2}'), // Â
        0xE6 => Some('\u{00CA}'), // Ê
        0xE7 => Some('\u{00C1}'), // Á
        0xE8 => Some('\u{00CB}'), // Ë
        0xE9 => Some('\u{00C8}'), // È
        0xEA => Some('\u{00CD}'), // Í
        0xEB => Some('\u{00CE}'), // Î
        0xEC => Some('\u{00CF}'), // Ï
        0xED => Some('\u{00CC}'), // Ì
        0xEE => Some('\u{00D3}'), // Ó
        0xEF => Some('\u{00D4}'), // Ô
        0xF0 => Some('\u{F8FF}'), // Apple logo (Corporate Use Area)
        0xF1 => Some('\u{00D2}'), // Ò
        0xF2 => Some('\u{00DA}'), // Ú
        0xF3 => Some('\u{00DB}'), // Û
        0xF4 => Some('\u{00D9}'), // Ù
        0xF5 => Some('\u{0131}'), // ı
        0xF6 => Some('\u{02C6}'), // ˆ
        0xF7 => Some('\u{02DC}'), // ˜
        0xF8 => Some('\u{00AF}'), // ¯
        0xF9 => Some('\u{02D8}'), // ˘
        0xFA => Some('\u{02D9}'), // ˙
        0xFB => Some('\u{02DA}'), // ˚
        0xFC => Some('\u{00B8}'), // ¸
        0xFD => Some('\u{02DD}'), // ˝
        0xFE => Some('\u{02DB}'), // ˛
        0xFF => Some('\u{02C7}'), // ˇ
        _ => None,
    }
}

pub(crate) fn parse_simple_encoding(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
) -> SimpleEncoding {
    // `/Encoding` is a name or a dictionary (9.6.6.1), and either spelling
    // may sit behind a reference, so resolve before deciding which one it
    // is. A reference that lands anywhere else is an encoding the reader
    // cannot read: what it would have said is unknown, so keep the default
    // rather than substituting the font program's opinion.
    //
    // That last part is a known asymmetry, not a principle: the same
    // nonsense value spelled DIRECTLY falls through to the arm below and
    // does consult the font program's built-in encoding. Preserved as-is
    // because it is the pre-existing answer and it fails toward U+FFFD
    // rather than toward a plausible wrong character.
    let encoding_value = match font_dict.get("Encoding") {
        Some(value @ PdfValue::Reference(_)) => match file.resolve(value) {
            Ok(resolved @ (PdfValue::Name(_) | PdfValue::Dictionary(_))) => Some(resolved),
            _ => return SimpleEncoding::default(),
        },
        other => other,
    };
    match encoding_value {
        Some(PdfValue::Name(name)) => SimpleEncoding {
            base: simple_encoding_base_from_name(name),
            ..SimpleEncoding::default()
        },
        Some(PdfValue::Dictionary(dict)) => {
            let named_base = resolved_entry(file, dict, "BaseEncoding")
                .and_then(PdfValue::as_name)
                .map(simple_encoding_base_from_name);
            let differences = resolved_entry(file, dict, "Differences")
                .and_then(PdfValue::as_array)
                .map(|entries| parse_differences_array(file, entries))
                .unwrap_or_default();
            let mut encoding = SimpleEncoding {
                base: named_base.unwrap_or_default(),
                base_in_dictionary: named_base.is_some(),
                differences,
                builtin: BTreeMap::new(),
            };
            if named_base.is_none() {
                apply_builtin_encoding(file, font_dict, &mut encoding);
            }
            encoding
        }
        _ => {
            let mut encoding = SimpleEncoding::default();
            apply_builtin_encoding(file, font_dict, &mut encoding);
            encoding
        }
    }
}

/// Fills in the base encoding from the embedded font program, per PDF 32000-1
/// § 9.6.6.2: a simple font whose dictionary names no base encoding uses the
/// font program's built-in one.
///
/// Only bare CFF programs (`/FontFile3` with `/Subtype /Type1C`) are read.
/// Type1 `/FontFile` and TrueType `/FontFile2` programs are not parsed, and a
/// program that is malformed or uses a construct the reader declines leaves
/// `encoding` untouched — the identity fallback and its `U+FFFD` marker stand
/// rather than the page failing to extract.
fn apply_builtin_encoding(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
    encoding: &mut SimpleEncoding,
) {
    let Some(program) = type1c_font_program(file, font_dict) else {
        return;
    };
    match cff_encoding::parse_builtin_encoding(&program) {
        Some(cff_encoding::BuiltinEncoding::Standard) => {
            encoding.base = SimpleEncodingBase::Standard;
        }
        Some(cff_encoding::BuiltinEncoding::Custom(map)) => encoding.builtin = map,
        None => {}
    }
}

/// Decoded bytes of the font descriptor's `/FontFile3` stream, but only when
/// it declares `/Subtype /Type1C`. Every other font program subtype
/// (`/CIDFontType0C`, `/OpenType`) and every failure along the way is `None`.
fn type1c_font_program(file: &PdfFile, font_dict: &pdf_objects::PdfDictionary) -> Option<Vec<u8>> {
    let descriptor = file.resolve_dict(font_dict.get("FontDescriptor")?).ok()?;
    let PdfValue::Reference(reference) = descriptor.get("FontFile3")? else {
        return None;
    };
    let stream = get_stream(file, *reference).ok()?;
    if resolved_entry(file, &stream.dict, "Subtype").and_then(PdfValue::as_name) != Some("Type1C") {
        return None;
    }
    decode_stream(stream).ok()
}

fn simple_encoding_base_from_name(name: &str) -> SimpleEncodingBase {
    match name {
        "WinAnsiEncoding" => SimpleEncodingBase::WinAnsi,
        "MacRomanEncoding" => SimpleEncodingBase::MacRoman,
        "StandardEncoding" => SimpleEncodingBase::Standard,
        "MacExpertEncoding" => SimpleEncodingBase::MacExpert,
        _ => SimpleEncodingBase::Identity,
    }
}

/// Reads an `/Encoding` dictionary's `/Differences` array into a
/// code-to-glyph-name map (PDF 32000-1 § 9.6.6.1).
///
/// The array is positional: a number sets the running code and each name
/// after it takes that code and bumps it. So an element the reader
/// cannot use is not a local loss. Skipping it while leaving the counter
/// alone hands every later name to the wrong code, and a byte the page
/// draws as one character then extracts as a different, perfectly
/// plausible one. Elements are therefore resolved through the file like
/// any other entry, and anything still unreadable ends the run rather
/// than shifting it: the names after it are dropped until the next code
/// number restarts the count.
fn parse_differences_array(file: &PdfFile, entries: &[PdfValue]) -> BTreeMap<u8, String> {
    let mut output = BTreeMap::new();
    let mut code: u16 = 0;
    let mut have_code = false;
    if charge(Limit::FontEntries, entries.len()).is_err() {
        // The whole call fails with it.
        return output;
    }
    for entry in entries {
        let entry = file.resolve(entry).unwrap_or(&PdfValue::Null);
        match entry {
            PdfValue::Integer(value) => {
                if *value >= 0 && *value <= 255 {
                    code = *value as u16;
                    have_code = true;
                } else {
                    have_code = false;
                }
            }
            PdfValue::Number(value) => {
                let rounded = value.round() as i64;
                if (0..=255).contains(&rounded) {
                    code = rounded as u16;
                    have_code = true;
                } else {
                    have_code = false;
                }
            }
            PdfValue::Name(name) => {
                if have_code && code <= 255 {
                    output.insert(code as u8, name.clone());
                    code += 1;
                    if code > 255 {
                        have_code = false;
                    }
                }
            }
            // Neither a code nor a name, so the position of everything
            // after it is unknown. Stop assigning until the next number.
            _ => have_code = false,
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::type1c_font_program;
    use pdf_objects::{ObjectRef, PdfFile, PdfObject, PdfStream, PdfValue, XrefForm};

    #[test]
    fn an_indirect_font_program_subtype_still_identifies_a_type1c_program() {
        // A `/FontFile3` program is only read when it declares `/Subtype
        // /Type1C`, and that entry may be a reference like any other entry
        // in a stream dictionary. Reading a reference as no name at all
        // leaves the program's built-in encoding unread, and every code
        // only that table assigns then extracts as U+FFFD: text that is on
        // the page under a character no query can match.
        //
        // The program bytes are not parsed here. What is under test is
        // whether the reader gets as far as handing them over.
        let mut objects = BTreeMap::new();
        objects.insert(
            ObjectRef::new(1, 0),
            PdfObject::Stream(PdfStream {
                dict: BTreeMap::from([(
                    "Subtype".to_string(),
                    PdfValue::Reference(ObjectRef::new(2, 0)),
                )]),
                data: b"cff-program".to_vec().into(),
            }),
        );
        objects.insert(
            ObjectRef::new(2, 0),
            PdfObject::Value(PdfValue::Name("Type1C".to_string())),
        );
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: objects.into(),
            trailer: BTreeMap::new(),
            max_object_number: 2,
            xref_form: XrefForm::Classic,
        };
        let font_dict = BTreeMap::from([(
            "FontDescriptor".to_string(),
            PdfValue::Dictionary(BTreeMap::from([(
                "FontFile3".to_string(),
                PdfValue::Reference(ObjectRef::new(1, 0)),
            )])),
        )]);

        assert_eq!(
            type1c_font_program(&file, &font_dict).as_deref(),
            Some(&b"cff-program"[..]),
            "an indirect /Subtype must still identify a Type1C program"
        );
    }
}
