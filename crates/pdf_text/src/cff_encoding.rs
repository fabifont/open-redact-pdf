//! Minimal CFF reader, scoped to one question: which glyph name does a byte
//! code select in an embedded Type1C font program?
//!
//! PDF 32000-1 section 9.6.6.2 says a simple font whose dictionary names no
//! base encoding uses the *font program's* built-in encoding. For an embedded
//! bare CFF (`/FontDescriptor /FontFile3` with a stream `/Subtype /Type1C`)
//! that encoding lives in the CFF `Encoding` table, and it is the only place
//! such a font publishes it. Without reading it every high byte those fonts
//! draw decodes to `U+FFFD`.
//!
//! The scope is deliberately one table deep: the header, the top-level
//! INDEXes, the Top DICT, the charset and the Encoding, which together answer
//! code -> GID -> SID -> glyph name. No charstring is interpreted, no outline
//! or metric is read, no Private DICT or subroutine is touched, and CID-keyed
//! CFFs (a `ROS` operator) are declined outright. Type1 (`/FontFile`) and
//! TrueType (`/FontFile2`) programs are not parsed at all.
//!
//! Every read is bounds-checked and every failure is a plain `None`. A
//! malformed or unsupported font program must leave decoding exactly as it
//! was rather than erroring the page, so the honest `U+FFFD` marker survives
//! anything this module cannot understand.

use std::collections::BTreeMap;
use std::ops::Range;

/// What an embedded CFF says its built-in encoding is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuiltinEncoding {
    /// The font program uses the predefined CFF Standard Encoding, which is
    /// the same table as PDF `StandardEncoding`. The caller already has that
    /// table, so no per-code map is produced.
    Standard,
    /// A custom `Encoding` table, resolved to code -> PDF glyph name.
    Custom(BTreeMap<u8, String>),
}

/// Reads the built-in encoding out of a bare CFF font program.
///
/// Returns `None` when the program is not a readable single-font CFF, when it
/// is CID-keyed, when it uses the predefined Expert encoding (which this
/// engine does not decode), or when anything in it fails to parse.
pub(crate) fn parse_builtin_encoding(data: &[u8]) -> Option<BuiltinEncoding> {
    // Header: major, minor, hdrSize, offSize. Only CFF 1 is a bare Type1C
    // program; CFF2 (major 2) carries no Encoding table at all.
    if *data.first()? != 1 {
        return None;
    }
    let header_size = usize::from(*data.get(2)?);
    if header_size < 4 || header_size > data.len() {
        return None;
    }

    let name_index = read_index(data, header_size)?;
    let top_dict_index = read_index(data, name_index.end)?;
    let string_index = read_index(data, top_dict_index.end)?;

    // A bare CFF used as a PDF font program holds exactly one font; the Top
    // DICT INDEX of a multi-font CFF would need a name lookup this module
    // deliberately does not do.
    let top_dict_range = top_dict_index.items.first()?.clone();
    let top_dict = parse_top_dict(data.get(top_dict_range)?)?;

    if top_dict.is_cid {
        return None;
    }

    // The Encoding operator defaults to 0, the predefined Standard Encoding.
    match top_dict.encoding_offset.unwrap_or(0) {
        0 => Some(BuiltinEncoding::Standard),
        // Predefined Expert Encoding. Its repertoire (small caps, oldstyle
        // figures, fractions) has no place in the engine's glyph-name table,
        // so decline it rather than pretend.
        1 => None,
        offset => {
            let offset = usize::try_from(offset).ok()?;
            let char_strings_offset = usize::try_from(top_dict.char_strings_offset?).ok()?;
            let glyph_count = read_index(data, char_strings_offset)?.items.len();
            if glyph_count == 0 {
                return None;
            }
            let charset = read_charset(data, top_dict.charset_offset.unwrap_or(0), glyph_count)?;
            let map = read_encoding(data, offset, &charset, &string_index)?;
            if map.is_empty() {
                return None;
            }
            Some(BuiltinEncoding::Custom(map))
        }
    }
}

/// A parsed CFF INDEX: the absolute byte range of every item plus the offset
/// one past the structure, which is where the next one starts. The ranges
/// index the whole CFF buffer, which is carried along so they stay usable.
struct CffIndex<'a> {
    data: &'a [u8],
    items: Vec<Range<usize>>,
    end: usize,
}

/// Reads the INDEX starting at `start` (CFF spec section 5).
///
/// Offsets inside an INDEX are 1-based against the byte preceding its data
/// block, so every item range is resolved against that base and checked
/// against the buffer before it is handed back.
fn read_index(data: &[u8], start: usize) -> Option<CffIndex<'_>> {
    let count = usize::from(read_u16(data, start)?);
    if count == 0 {
        // A count of zero is the whole structure: no offSize, no offsets.
        return Some(CffIndex {
            data,
            items: Vec::new(),
            end: start.checked_add(2)?,
        });
    }
    let offset_size = usize::from(*data.get(start.checked_add(2)?)?);
    if !(1..=4).contains(&offset_size) {
        return None;
    }
    let offsets_start = start.checked_add(3)?;
    let offsets_len = count.checked_add(1)?.checked_mul(offset_size)?;
    // The byte preceding the data block, which offset 1 points at.
    let data_base = offsets_start.checked_add(offsets_len)?.checked_sub(1)?;

    let mut offsets = Vec::with_capacity(count + 1);
    for index in 0..=count {
        let at = offsets_start.checked_add(index.checked_mul(offset_size)?)?;
        let raw = data.get(at..at.checked_add(offset_size)?)?;
        let mut value: usize = 0;
        for byte in raw {
            value = value.checked_mul(256)?.checked_add(usize::from(*byte))?;
        }
        offsets.push(value);
    }
    // The spec fixes the first offset at 1. Checking it is the cheapest way
    // to notice that `start` is not pointing at an INDEX at all.
    if offsets[0] != 1 {
        return None;
    }

    let mut items = Vec::with_capacity(count);
    for index in 0..count {
        let item_start = data_base.checked_add(offsets[index])?;
        let item_end = data_base.checked_add(offsets[index + 1])?;
        if item_start > item_end || item_end > data.len() {
            return None;
        }
        items.push(item_start..item_end);
    }
    let end = data_base.checked_add(offsets[count])?;
    if end > data.len() {
        return None;
    }
    Some(CffIndex { data, items, end })
}

/// The three Top DICT entries this module needs, plus the CID marker.
#[derive(Default)]
struct TopDict {
    charset_offset: Option<i32>,
    encoding_offset: Option<i32>,
    char_strings_offset: Option<i32>,
    /// A `ROS` operator (12 30) makes the font CID-keyed: its charset maps
    /// GIDs to CIDs rather than to glyph-name SIDs, and it carries no
    /// Encoding at all.
    is_cid: bool,
}

/// Maximum DICT operand stack depth (CFF spec section 4). A buffer that
/// pushes past it is malformed, and the cap also bounds the allocation.
const MAX_DICT_OPERANDS: usize = 48;

/// Parses a CFF DICT (spec section 4), keeping only the operators above.
fn parse_top_dict(data: &[u8]) -> Option<TopDict> {
    let mut dict = TopDict::default();
    let mut operands: Vec<f64> = Vec::new();
    let mut position = 0usize;
    while position < data.len() {
        let byte = data[position];
        match byte {
            0..=21 => {
                let operator = if byte == 12 {
                    let escaped = *data.get(position + 1)?;
                    position += 2;
                    0x0c00u16 | u16::from(escaped)
                } else {
                    position += 1;
                    u16::from(byte)
                };
                match operator {
                    15 => dict.charset_offset = operands.last().copied().and_then(as_i32),
                    16 => dict.encoding_offset = operands.last().copied().and_then(as_i32),
                    17 => dict.char_strings_offset = operands.last().copied().and_then(as_i32),
                    0x0c1e => dict.is_cid = true,
                    _ => {}
                }
                operands.clear();
            }
            28 => {
                let value =
                    i16::from_be_bytes([*data.get(position + 1)?, *data.get(position + 2)?]);
                operands.push(f64::from(value));
                position += 3;
            }
            29 => {
                let value = i32::from_be_bytes([
                    *data.get(position + 1)?,
                    *data.get(position + 2)?,
                    *data.get(position + 3)?,
                    *data.get(position + 4)?,
                ]);
                operands.push(f64::from(value));
                position += 5;
            }
            30 => {
                let (value, next) = parse_real_operand(data, position + 1)?;
                operands.push(value);
                position = next;
            }
            32..=246 => {
                operands.push(f64::from(i16::from(byte) - 139));
                position += 1;
            }
            247..=250 => {
                let low = f64::from(*data.get(position + 1)?);
                operands.push((f64::from(byte) - 247.0) * 256.0 + low + 108.0);
                position += 2;
            }
            251..=254 => {
                let low = f64::from(*data.get(position + 1)?);
                operands.push(-((f64::from(byte) - 251.0) * 256.0) - low - 108.0);
                position += 2;
            }
            // 22..=27, 31 and 255 are reserved: the buffer is not a DICT.
            _ => return None,
        }
        if operands.len() > MAX_DICT_OPERANDS {
            return None;
        }
    }
    Some(dict)
}

/// Decodes a nibble-packed real operand (CFF spec table 5), returning its
/// value and the offset just past the terminating nibble.
///
/// No operator this module reads takes a real operand, so an unparseable
/// number yields `0.0` rather than failing: what matters is consuming exactly
/// the right number of bytes so the rest of the DICT stays aligned.
fn parse_real_operand(data: &[u8], start: usize) -> Option<(f64, usize)> {
    let mut text = String::new();
    let mut position = start;
    loop {
        let byte = *data.get(position)?;
        position += 1;
        for nibble in [byte >> 4, byte & 0x0f] {
            match nibble {
                0..=9 => text.push((b'0' + nibble) as char),
                0x0a => text.push('.'),
                0x0b => text.push('E'),
                0x0c => text.push_str("E-"),
                0x0e => text.push('-'),
                0x0f => return Some((text.parse::<f64>().unwrap_or(0.0), position)),
                // 0x0d is reserved; treat it as padding.
                _ => {}
            }
        }
    }
}

/// Narrows a DICT operand to the integer offset the spec says it is.
fn as_i32(value: f64) -> Option<i32> {
    if value.is_finite() && value >= f64::from(i32::MIN) && value <= f64::from(i32::MAX) {
        Some(value as i32)
    } else {
        None
    }
}

/// Reads the charset (CFF spec section 13) as GID -> SID.
///
/// Offsets 0, 1 and 2 select the predefined ISOAdobe, Expert and
/// ExpertSubset charsets; anything larger is an offset to a real table in
/// format 0, 1 or 2.
fn read_charset(data: &[u8], offset: i32, glyph_count: usize) -> Option<Vec<u16>> {
    match offset {
        0 => {
            // ISOAdobe is the identity mapping over SIDs 0..=228.
            if glyph_count > 229 {
                return None;
            }
            Some((0..glyph_count).map(|gid| gid as u16).collect())
        }
        1 => predefined_charset(&EXPERT_CHARSET_SIDS, glyph_count),
        2 => predefined_charset(&EXPERT_SUBSET_CHARSET_SIDS, glyph_count),
        _ => {
            let offset = usize::try_from(offset).ok()?;
            let format = *data.get(offset)?;
            // Glyph 0 is always `.notdef` (SID 0) and is not stored.
            let mut sids = Vec::with_capacity(glyph_count);
            sids.push(0u16);
            let mut position = offset.checked_add(1)?;
            match format {
                0 => {
                    while sids.len() < glyph_count {
                        sids.push(read_u16(data, position)?);
                        position = position.checked_add(2)?;
                    }
                }
                1 | 2 => {
                    while sids.len() < glyph_count {
                        let first = read_u16(data, position)?;
                        let (left, width) = if format == 1 {
                            (u16::from(*data.get(position.checked_add(2)?)?), 3)
                        } else {
                            (read_u16(data, position.checked_add(2)?)?, 4)
                        };
                        position = position.checked_add(width)?;
                        for step in 0..=left {
                            if sids.len() >= glyph_count {
                                break;
                            }
                            sids.push(first.checked_add(step)?);
                        }
                    }
                }
                _ => return None,
            }
            Some(sids)
        }
    }
}

/// Takes the first `glyph_count` entries of a predefined charset, refusing a
/// font that claims more glyphs than the charset defines.
fn predefined_charset(table: &[u16], glyph_count: usize) -> Option<Vec<u16>> {
    if glyph_count > table.len() {
        return None;
    }
    Some(table[..glyph_count].to_vec())
}

/// Reads a custom Encoding table (CFF spec section 12) as code -> glyph name.
///
/// Format 0 lists one code per glyph; format 1 lists ranges of codes. The
/// high bit of the format byte adds a supplement block, whose entries name
/// their glyph by SID directly and override the base assignment.
fn read_encoding(
    data: &[u8],
    offset: usize,
    charset: &[u16],
    strings: &CffIndex<'_>,
) -> Option<BTreeMap<u8, String>> {
    let format = *data.get(offset)?;
    let mut mapping: BTreeMap<u8, String> = BTreeMap::new();
    let mut position = offset.checked_add(1)?;

    match format & 0x7f {
        0 => {
            let code_count = usize::from(*data.get(position)?);
            position = position.checked_add(1)?;
            for index in 0..code_count {
                let code = *data.get(position.checked_add(index)?)?;
                // Codes are assigned to glyphs 1..=nCodes; glyph 0 is
                // `.notdef` and is never encoded.
                let gid = index.checked_add(1)?;
                if let Some(name) = glyph_name(charset, gid, strings) {
                    mapping.insert(code, name);
                }
            }
            position = position.checked_add(code_count)?;
        }
        1 => {
            let range_count = usize::from(*data.get(position)?);
            position = position.checked_add(1)?;
            let mut gid = 1usize;
            for _ in 0..range_count {
                let first = u16::from(*data.get(position)?);
                let left = u16::from(*data.get(position.checked_add(1)?)?);
                position = position.checked_add(2)?;
                for step in 0..=left {
                    let code = first.checked_add(step)?;
                    if code > 0xff {
                        // A range that walks past the single-byte code space
                        // is malformed, not merely truncated.
                        return None;
                    }
                    if let Some(name) = glyph_name(charset, gid, strings) {
                        mapping.insert(code as u8, name);
                    }
                    gid = gid.checked_add(1)?;
                }
            }
        }
        _ => return None,
    }

    if format & 0x80 != 0 {
        let supplement_count = usize::from(*data.get(position)?);
        position = position.checked_add(1)?;
        for _ in 0..supplement_count {
            let code = *data.get(position)?;
            let sid = read_u16(data, position.checked_add(1)?)?;
            position = position.checked_add(3)?;
            if let Some(name) = sid_to_name(sid, strings) {
                mapping.insert(code, name);
            }
        }
    }

    Some(mapping)
}

/// Resolves a glyph index through the charset to its PDF glyph name.
fn glyph_name(charset: &[u16], gid: usize, strings: &CffIndex<'_>) -> Option<String> {
    sid_to_name(*charset.get(gid)?, strings)
}

/// Resolves a SID: below 391 it indexes the predefined standard strings,
/// at or above it indexes the font's own String INDEX.
fn sid_to_name(sid: u16, strings: &CffIndex<'_>) -> Option<String> {
    let sid = usize::from(sid);
    if let Some(name) = CFF_STANDARD_STRINGS.get(sid) {
        return Some((*name).to_string());
    }
    let range = strings.items.get(sid - CFF_STANDARD_STRINGS.len())?.clone();
    // Glyph names are ASCII in practice; anything else is not a name.
    std::str::from_utf8(strings.data.get(range)?)
        .ok()
        .map(str::to_string)
}

fn read_u16(data: &[u8], at: usize) -> Option<u16> {
    let high = *data.get(at)?;
    let low = *data.get(at.checked_add(1)?)?;
    Some(u16::from_be_bytes([high, low]))
}
const CFF_STANDARD_STRINGS: [&str; 391] = [
    ".notdef",
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quoteright",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "quoteleft",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
    "exclamdown",
    "cent",
    "sterling",
    "fraction",
    "yen",
    "florin",
    "section",
    "currency",
    "quotesingle",
    "quotedblleft",
    "guillemotleft",
    "guilsinglleft",
    "guilsinglright",
    "fi",
    "fl",
    "endash",
    "dagger",
    "daggerdbl",
    "periodcentered",
    "paragraph",
    "bullet",
    "quotesinglbase",
    "quotedblbase",
    "quotedblright",
    "guillemotright",
    "ellipsis",
    "perthousand",
    "questiondown",
    "grave",
    "acute",
    "circumflex",
    "tilde",
    "macron",
    "breve",
    "dotaccent",
    "dieresis",
    "ring",
    "cedilla",
    "hungarumlaut",
    "ogonek",
    "caron",
    "emdash",
    "AE",
    "ordfeminine",
    "Lslash",
    "Oslash",
    "OE",
    "ordmasculine",
    "ae",
    "dotlessi",
    "lslash",
    "oslash",
    "oe",
    "germandbls",
    "onesuperior",
    "logicalnot",
    "mu",
    "trademark",
    "Eth",
    "onehalf",
    "plusminus",
    "Thorn",
    "onequarter",
    "divide",
    "brokenbar",
    "degree",
    "thorn",
    "threequarters",
    "twosuperior",
    "registered",
    "minus",
    "eth",
    "multiply",
    "threesuperior",
    "copyright",
    "Aacute",
    "Acircumflex",
    "Adieresis",
    "Agrave",
    "Aring",
    "Atilde",
    "Ccedilla",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Egrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Igrave",
    "Ntilde",
    "Oacute",
    "Ocircumflex",
    "Odieresis",
    "Ograve",
    "Otilde",
    "Scaron",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Ugrave",
    "Yacute",
    "Ydieresis",
    "Zcaron",
    "aacute",
    "acircumflex",
    "adieresis",
    "agrave",
    "aring",
    "atilde",
    "ccedilla",
    "eacute",
    "ecircumflex",
    "edieresis",
    "egrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "igrave",
    "ntilde",
    "oacute",
    "ocircumflex",
    "odieresis",
    "ograve",
    "otilde",
    "scaron",
    "uacute",
    "ucircumflex",
    "udieresis",
    "ugrave",
    "yacute",
    "ydieresis",
    "zcaron",
    "exclamsmall",
    "Hungarumlautsmall",
    "dollaroldstyle",
    "dollarsuperior",
    "ampersandsmall",
    "Acutesmall",
    "parenleftsuperior",
    "parenrightsuperior",
    "twodotenleader",
    "onedotenleader",
    "zerooldstyle",
    "oneoldstyle",
    "twooldstyle",
    "threeoldstyle",
    "fouroldstyle",
    "fiveoldstyle",
    "sixoldstyle",
    "sevenoldstyle",
    "eightoldstyle",
    "nineoldstyle",
    "commasuperior",
    "threequartersemdash",
    "periodsuperior",
    "questionsmall",
    "asuperior",
    "bsuperior",
    "centsuperior",
    "dsuperior",
    "esuperior",
    "isuperior",
    "lsuperior",
    "msuperior",
    "nsuperior",
    "osuperior",
    "rsuperior",
    "ssuperior",
    "tsuperior",
    "ff",
    "ffi",
    "ffl",
    "parenleftinferior",
    "parenrightinferior",
    "Circumflexsmall",
    "hyphensuperior",
    "Gravesmall",
    "Asmall",
    "Bsmall",
    "Csmall",
    "Dsmall",
    "Esmall",
    "Fsmall",
    "Gsmall",
    "Hsmall",
    "Ismall",
    "Jsmall",
    "Ksmall",
    "Lsmall",
    "Msmall",
    "Nsmall",
    "Osmall",
    "Psmall",
    "Qsmall",
    "Rsmall",
    "Ssmall",
    "Tsmall",
    "Usmall",
    "Vsmall",
    "Wsmall",
    "Xsmall",
    "Ysmall",
    "Zsmall",
    "colonmonetary",
    "onefitted",
    "rupiah",
    "Tildesmall",
    "exclamdownsmall",
    "centoldstyle",
    "Lslashsmall",
    "Scaronsmall",
    "Zcaronsmall",
    "Dieresissmall",
    "Brevesmall",
    "Caronsmall",
    "Dotaccentsmall",
    "Macronsmall",
    "figuredash",
    "hypheninferior",
    "Ogoneksmall",
    "Ringsmall",
    "Cedillasmall",
    "questiondownsmall",
    "oneeighth",
    "threeeighths",
    "fiveeighths",
    "seveneighths",
    "onethird",
    "twothirds",
    "zerosuperior",
    "foursuperior",
    "fivesuperior",
    "sixsuperior",
    "sevensuperior",
    "eightsuperior",
    "ninesuperior",
    "zeroinferior",
    "oneinferior",
    "twoinferior",
    "threeinferior",
    "fourinferior",
    "fiveinferior",
    "sixinferior",
    "seveninferior",
    "eightinferior",
    "nineinferior",
    "centinferior",
    "dollarinferior",
    "periodinferior",
    "commainferior",
    "Agravesmall",
    "Aacutesmall",
    "Acircumflexsmall",
    "Atildesmall",
    "Adieresissmall",
    "Aringsmall",
    "AEsmall",
    "Ccedillasmall",
    "Egravesmall",
    "Eacutesmall",
    "Ecircumflexsmall",
    "Edieresissmall",
    "Igravesmall",
    "Iacutesmall",
    "Icircumflexsmall",
    "Idieresissmall",
    "Ethsmall",
    "Ntildesmall",
    "Ogravesmall",
    "Oacutesmall",
    "Ocircumflexsmall",
    "Otildesmall",
    "Odieresissmall",
    "OEsmall",
    "Oslashsmall",
    "Ugravesmall",
    "Uacutesmall",
    "Ucircumflexsmall",
    "Udieresissmall",
    "Yacutesmall",
    "Thornsmall",
    "Ydieresissmall",
    "001.000",
    "001.001",
    "001.002",
    "001.003",
    "Black",
    "Bold",
    "Book",
    "Light",
    "Medium",
    "Regular",
    "Roman",
    "Semibold",
];

const EXPERT_CHARSET_SIDS: [u16; 166] = [
    0, 1, 229, 230, 231, 232, 233, 234, 235, 236, 237, 238, 13, 14, 15, 99, 239, 240, 241, 242,
    243, 244, 245, 246, 247, 248, 27, 28, 249, 250, 251, 252, 253, 254, 255, 256, 257, 258, 259,
    260, 261, 262, 263, 264, 265, 266, 109, 110, 267, 268, 269, 270, 271, 272, 273, 274, 275, 276,
    277, 278, 279, 280, 281, 282, 283, 284, 285, 286, 287, 288, 289, 290, 291, 292, 293, 294, 295,
    296, 297, 298, 299, 300, 301, 302, 303, 304, 305, 306, 307, 308, 309, 310, 311, 312, 313, 314,
    315, 316, 317, 318, 158, 155, 163, 319, 320, 321, 322, 323, 324, 325, 326, 150, 164, 169, 327,
    328, 329, 330, 331, 332, 333, 334, 335, 336, 337, 338, 339, 340, 341, 342, 343, 344, 345, 346,
    347, 348, 349, 350, 351, 352, 353, 354, 355, 356, 357, 358, 359, 360, 361, 362, 363, 364, 365,
    366, 367, 368, 369, 370, 371, 372, 373, 374, 375, 376, 377, 378,
];

const EXPERT_SUBSET_CHARSET_SIDS: [u16; 87] = [
    0, 1, 231, 232, 235, 236, 237, 238, 13, 14, 15, 99, 239, 240, 241, 242, 243, 244, 245, 246,
    247, 248, 27, 28, 249, 250, 251, 253, 254, 255, 256, 257, 258, 259, 260, 261, 262, 263, 264,
    265, 266, 109, 110, 267, 268, 269, 270, 272, 300, 301, 302, 305, 314, 315, 158, 155, 163, 320,
    321, 322, 323, 324, 325, 326, 150, 164, 169, 327, 328, 329, 330, 331, 332, 333, 334, 335, 336,
    337, 338, 339, 340, 341, 342, 343, 344, 345, 346,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a CFF INDEX with two-byte offsets over the given items.
    fn index(items: &[&[u8]]) -> Vec<u8> {
        if items.is_empty() {
            return vec![0, 0];
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(items.len() as u16).to_be_bytes());
        out.push(2);
        let mut offset: u16 = 1;
        out.extend_from_slice(&offset.to_be_bytes());
        for item in items {
            offset += item.len() as u16;
            out.extend_from_slice(&offset.to_be_bytes());
        }
        for item in items {
            out.extend_from_slice(item);
        }
        out
    }

    /// A DICT integer in the fixed 5-byte form, so back-patching offsets
    /// cannot change the DICT's length.
    fn dict_int(value: i32) -> Vec<u8> {
        let mut out = vec![29u8];
        out.extend_from_slice(&value.to_be_bytes());
        out
    }

    fn card16(value: u16) -> [u8; 2] {
        value.to_be_bytes()
    }

    /// A synthetic single-font CFF, assembled the way a real one is laid
    /// out: header, Name / Top DICT / String / Global Subr INDEXes, then the
    /// charset, Encoding and CharStrings the Top DICT points at.
    #[derive(Default)]
    struct TestCff {
        charset: Vec<u8>,
        encoding: Vec<u8>,
        charset_offset_override: Option<i32>,
        encoding_offset_override: Option<i32>,
        omit_encoding_operator: bool,
        glyph_count: usize,
        strings: Vec<String>,
        cid: bool,
    }

    impl TestCff {
        fn build(&self) -> Vec<u8> {
            let charstring_items: Vec<Vec<u8>> =
                (0..self.glyph_count).map(|_| vec![14u8]).collect();
            let charstring_refs: Vec<&[u8]> = charstring_items.iter().map(Vec::as_slice).collect();
            let charstrings = index(&charstring_refs);
            let name = index(&[b"TestFont".as_slice()]);
            let string_refs: Vec<&[u8]> = self.strings.iter().map(|s| s.as_bytes()).collect();
            let strings = index(&string_refs);
            let global_subrs = index(&[]);

            let top_dict = |charset_off: i32, encoding_off: i32, charstrings_off: i32| {
                let mut out = Vec::new();
                if self.cid {
                    // ROS: registry SID, ordering SID, supplement.
                    out.extend(dict_int(391));
                    out.extend(dict_int(392));
                    out.extend(dict_int(0));
                    out.extend_from_slice(&[12, 30]);
                }
                out.extend(dict_int(
                    self.charset_offset_override.unwrap_or(charset_off),
                ));
                out.push(15);
                if !self.omit_encoding_operator {
                    out.extend(dict_int(
                        self.encoding_offset_override.unwrap_or(encoding_off),
                    ));
                    out.push(16);
                }
                out.extend(dict_int(charstrings_off));
                out.push(17);
                out
            };

            let placeholder = index(&[top_dict(0, 0, 0).as_slice()]);
            let prefix = 4 + name.len() + placeholder.len() + strings.len() + global_subrs.len();
            let charset_off = prefix;
            let encoding_off = charset_off + self.charset.len();
            let charstrings_off = encoding_off + self.encoding.len();
            let top = index(&[top_dict(
                charset_off as i32,
                encoding_off as i32,
                charstrings_off as i32,
            )
            .as_slice()]);
            assert_eq!(top.len(), placeholder.len(), "fixed-width operands drifted");

            let mut out = vec![1u8, 0, 4, 2];
            out.extend(name);
            out.extend(top);
            out.extend(strings);
            out.extend(global_subrs);
            out.extend_from_slice(&self.charset);
            out.extend_from_slice(&self.encoding);
            out.extend(charstrings);
            out
        }
    }

    /// Format 0 charset: one SID per glyph after the implicit `.notdef`.
    fn charset_format0(sids: &[u16]) -> Vec<u8> {
        let mut out = vec![0u8];
        for sid in sids {
            out.extend_from_slice(&card16(*sid));
        }
        out
    }

    /// Format 0 encoding: one code per glyph, assigned to glyphs 1..=n.
    fn encoding_format0(codes: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8, codes.len() as u8];
        out.extend_from_slice(codes);
        out
    }

    fn custom(data: &[u8]) -> BTreeMap<u8, String> {
        match parse_builtin_encoding(data) {
            Some(BuiltinEncoding::Custom(map)) => map,
            other => panic!("expected a custom encoding, got {other:?}"),
        }
    }

    #[test]
    fn index_reads_a_hand_built_buffer() {
        // count 2, offSize 1, offsets 1/4/6, data "abcde".
        let raw = [
            0x00, 0x02, 0x01, 0x01, 0x04, 0x06, b'a', b'b', b'c', b'd', b'e',
        ];
        let parsed = read_index(&raw, 0).expect("index parses");
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(&raw[parsed.items[0].clone()], b"abc");
        assert_eq!(&raw[parsed.items[1].clone()], b"de");
        assert_eq!(parsed.end, raw.len(), "end lands one past the data");
    }

    #[test]
    fn empty_index_is_two_bytes_and_holds_nothing() {
        let raw = [0x00, 0x00, 0xff];
        let parsed = read_index(&raw, 0).expect("empty index parses");
        assert!(parsed.items.is_empty());
        assert_eq!(parsed.end, 2);
    }

    #[test]
    fn index_rejects_offsets_running_past_the_buffer() {
        // Same shape as above, but the last offset claims data that is not
        // there.
        let raw = [0x00, 0x01, 0x01, 0x01, 0x40, b'a'];
        assert!(read_index(&raw, 0).is_none());
    }

    #[test]
    fn format0_encoding_maps_codes_to_glyph_names() {
        let cff = TestCff {
            // A, B, agrave, adieresis, eacute, udieresis.
            charset: charset_format0(&[34, 35, 203, 202, 207, 224]),
            encoding: encoding_format0(&[0x41, 0x42, 0xe0, 0xe4, 0xe9, 0xfc]),
            glyph_count: 7,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.get(&0x41).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x42).map(String::as_str), Some("B"));
        assert_eq!(map.get(&0xe0).map(String::as_str), Some("agrave"));
        assert_eq!(map.get(&0xe4).map(String::as_str), Some("adieresis"));
        assert_eq!(map.get(&0xe9).map(String::as_str), Some("eacute"));
        assert_eq!(map.get(&0xfc).map(String::as_str), Some("udieresis"));
        assert_eq!(map.len(), 6, "no code outside the table is invented");
    }

    #[test]
    fn format1_encoding_maps_code_ranges() {
        // Two ranges: 0x41 plus one more code, then 0xe0 alone. Glyphs are
        // consumed in order across the ranges.
        let encoding = vec![1u8, 2, 0x41, 1, 0xe0, 0];
        let cff = TestCff {
            charset: charset_format0(&[34, 35, 203]),
            encoding,
            glyph_count: 4,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.get(&0x41).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x42).map(String::as_str), Some("B"));
        assert_eq!(map.get(&0xe0).map(String::as_str), Some("agrave"));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn encoding_supplement_names_its_glyph_by_sid() {
        // Format 0 with the supplement bit set: one extra code that names
        // `eacute` (SID 207) directly, bypassing the charset.
        let mut encoding = encoding_format0(&[0x41, 0xe0]);
        encoding[0] |= 0x80;
        encoding.push(1); // nSups
        encoding.push(0xe9);
        encoding.extend_from_slice(&card16(207));
        let cff = TestCff {
            charset: charset_format0(&[34, 203]),
            encoding,
            glyph_count: 3,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.get(&0x41).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0xe0).map(String::as_str), Some("agrave"));
        assert_eq!(
            map.get(&0xe9).map(String::as_str),
            Some("eacute"),
            "the supplement adds a code the base table never assigned"
        );
    }

    #[test]
    fn supplement_overrides_the_base_assignment() {
        let mut encoding = encoding_format0(&[0x41]);
        encoding[0] |= 0x80;
        encoding.push(1);
        encoding.push(0x41);
        encoding.extend_from_slice(&card16(35)); // B
        let cff = TestCff {
            charset: charset_format0(&[34]),
            encoding,
            glyph_count: 2,
            ..Default::default()
        }
        .build();
        assert_eq!(custom(&cff).get(&0x41).map(String::as_str), Some("B"));
    }

    #[test]
    fn charset_format1_assigns_sid_ranges() {
        // One range: first SID 34 (A), nLeft 2, so glyphs 1..=3 are A, B, C.
        let charset = vec![1u8, 0x00, 34, 2];
        let cff = TestCff {
            charset,
            encoding: encoding_format0(&[0x61, 0x62, 0x63]),
            glyph_count: 4,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.get(&0x61).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x62).map(String::as_str), Some("B"));
        assert_eq!(map.get(&0x63).map(String::as_str), Some("C"));
    }

    #[test]
    fn charset_format2_assigns_wide_sid_ranges() {
        // Same range, but nLeft is a Card16.
        let charset = vec![2u8, 0x00, 34, 0x00, 2];
        let cff = TestCff {
            charset,
            encoding: encoding_format0(&[0x61, 0x62, 0x63]),
            glyph_count: 4,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.get(&0x61).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x63).map(String::as_str), Some("C"));
    }

    #[test]
    fn predefined_isoadobe_charset_is_the_identity_mapping() {
        // charset offset 0: glyph n carries SID n, so glyph 34 is `A`.
        let cff = TestCff {
            charset_offset_override: Some(0),
            encoding: encoding_format0(&(1u8..=34).collect::<Vec<_>>()),
            glyph_count: 35,
            ..Default::default()
        }
        .build();
        assert_eq!(custom(&cff).get(&34).map(String::as_str), Some("A"));
    }

    #[test]
    fn sids_past_the_standard_strings_come_from_the_string_index() {
        let cff = TestCff {
            charset: charset_format0(&[391]),
            encoding: encoding_format0(&[0x41]),
            glyph_count: 2,
            strings: vec!["orpcustom".to_string()],
            ..Default::default()
        }
        .build();
        assert_eq!(
            custom(&cff).get(&0x41).map(String::as_str),
            Some("orpcustom")
        );
    }

    #[test]
    fn predefined_standard_encoding_is_reported_not_mapped() {
        let with_operator = TestCff {
            charset: charset_format0(&[34]),
            encoding_offset_override: Some(0),
            glyph_count: 2,
            ..Default::default()
        }
        .build();
        assert_eq!(
            parse_builtin_encoding(&with_operator),
            Some(BuiltinEncoding::Standard)
        );

        // The Encoding operator defaults to 0 when absent, which is the same
        // predefined Standard Encoding.
        let without_operator = TestCff {
            charset: charset_format0(&[34]),
            omit_encoding_operator: true,
            glyph_count: 2,
            ..Default::default()
        }
        .build();
        assert_eq!(
            parse_builtin_encoding(&without_operator),
            Some(BuiltinEncoding::Standard)
        );
    }

    #[test]
    fn predefined_expert_encoding_is_declined() {
        let cff = TestCff {
            charset: charset_format0(&[34]),
            encoding_offset_override: Some(1),
            glyph_count: 2,
            ..Default::default()
        }
        .build();
        assert_eq!(parse_builtin_encoding(&cff), None);
    }

    #[test]
    fn cid_keyed_fonts_are_declined() {
        let cff = TestCff {
            charset: charset_format0(&[34]),
            encoding: encoding_format0(&[0x41]),
            glyph_count: 2,
            cid: true,
            ..Default::default()
        }
        .build();
        assert_eq!(parse_builtin_encoding(&cff), None);
    }

    #[test]
    fn cff2_and_foreign_buffers_are_declined() {
        assert_eq!(parse_builtin_encoding(&[]), None);
        assert_eq!(parse_builtin_encoding(&[2, 0, 5, 2, 0, 0, 0, 0]), None);
        assert_eq!(parse_builtin_encoding(b"%PDF-1.7\n"), None);
    }

    #[test]
    fn malformed_buffers_return_none_without_panicking() {
        let cff = TestCff {
            charset: charset_format0(&[34, 35, 203, 202, 207, 224]),
            encoding: encoding_format0(&[0x41, 0x42, 0xe0, 0xe4, 0xe9, 0xfc]),
            glyph_count: 7,
            ..Default::default()
        }
        .build();
        assert!(
            parse_builtin_encoding(&cff).is_some(),
            "control case parses"
        );

        // Every truncation of a valid program.
        for length in 0..cff.len() {
            let _ = parse_builtin_encoding(&cff[..length]);
        }
        // Every single-byte corruption, cycled through a few values.
        for position in 0..cff.len() {
            for replacement in [0x00u8, 0x01, 0x0c, 0x1e, 0x7f, 0x80, 0xff] {
                let mut damaged = cff.clone();
                damaged[position] = replacement;
                let _ = parse_builtin_encoding(&damaged);
            }
        }
    }

    #[test]
    fn glyph_indices_past_the_charset_are_skipped_not_fatal() {
        // Four codes but a charset that names only two glyphs: the extra
        // codes drop out and the readable ones survive.
        let cff = TestCff {
            charset: charset_format0(&[34, 35]),
            encoding: encoding_format0(&[0x41, 0x42, 0xe0, 0xe4]),
            glyph_count: 3,
            ..Default::default()
        }
        .build();
        let map = custom(&cff);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&0x41).map(String::as_str), Some("A"));
        assert_eq!(map.get(&0x42).map(String::as_str), Some("B"));
    }

    #[test]
    fn standard_strings_table_is_complete() {
        assert_eq!(CFF_STANDARD_STRINGS.len(), 391);
        assert_eq!(CFF_STANDARD_STRINGS[0], ".notdef");
        assert_eq!(CFF_STANDARD_STRINGS[1], "space");
        assert_eq!(CFF_STANDARD_STRINGS[390], "Semibold");
    }
}
