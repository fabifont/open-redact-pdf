//! Character codes to CIDs and to Unicode: composite `/Encoding` names and
//! `/ToUnicode` CMaps.

use std::collections::BTreeMap;

use crate::font::resolved_entry;
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{
    PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue, decode_stream,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompositeEncoding {
    /// `Identity-H`: the two raw bytes ARE the CID; Unicode comes from
    /// the `ToUnicode` CMap (or a CID ≤ 0x7F ASCII fallback).
    IdentityH,
    /// Adobe predefined `*-UCS2-H` CMaps (`UniGB-UCS2-H`, `UniKS-UCS2-H`):
    /// every two bytes encode a BMP Unicode scalar directly. Surrogate
    /// halves are invalid in UCS-2 and decode to `U+FFFD`.
    Ucs2H,
    /// Adobe predefined `*-UTF16-H` CMaps (`UniJIS-UTF16-H`,
    /// `UniCNS-UTF16-H`): the byte stream is UTF-16BE — two bytes per BMP
    /// glyph, four bytes per surrogate pair. The `ToUnicode` map is keyed
    /// by 16-bit codes, so it is consulted for BMP code units only.
    Utf16H,
    /// A CMap stream embedded as the font's `/Encoding`.
    Embedded(CodeMap),
}

/// The part of an embedded `/Encoding` CMap that decides where glyphs go:
/// which bytes form a code, and which CID the code selects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CodeMap {
    /// First and last code of each codespace range, byte by byte.
    codespaces: Vec<(Vec<u8>, Vec<u8>)>,
    ranges: Vec<CidRange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CidRange {
    /// Bytes in a code: `<20>` and `<0020>` are different codes.
    length: usize,
    first: u32,
    last: u32,
    cid: u32,
}

/// How many ranges are compared in a step.
const RANGES_PER_STEP: usize = 8;

impl CodeMap {
    /// What finding one code costs: every range is asked.
    pub(crate) fn lookup_steps(&self) -> usize {
        (self.codespaces.len() + self.ranges.len()) / RANGES_PER_STEP
    }

    /// The length, value and CID of the code `bytes` starts with, or `None`
    /// when it is in no codespace range or has no CID.
    pub(crate) fn next_code(&self, bytes: &[u8]) -> Option<(usize, u32, u16)> {
        let length = (1..=bytes.len().min(4)).find(|length| {
            self.codespaces.iter().any(|(first, last)| {
                first.len() == *length
                    && bytes
                        .iter()
                        .zip(first.iter().zip(last))
                        .all(|(byte, (first, last))| (first..=last).contains(&byte))
            })
        })?;
        let code = code_value(&bytes[..length]);
        // A later entry replaces an earlier one.
        let range =
            self.ranges.iter().rev().find(|range| {
                range.length == length && (range.first..=range.last).contains(&code)
            })?;
        let cid = u16::try_from(range.cid.checked_add(code - range.first)?).ok()?;
        Some((length, code, cid))
    }
}

fn code_value(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u32::from(*byte))
}

/// Resolve the `/Encoding` name on a Type 0 font dictionary into a
/// `CompositeEncoding`. Vertical CMaps (`-V`), CMaps for registries we
/// don't decode (e.g. `90ms-RKSJ-H`), and unknown names return
/// `PdfError::Unsupported`.
fn composite_encoding_from_name(name: &str) -> PdfResult<CompositeEncoding> {
    match name {
        "Identity-H" => Ok(CompositeEncoding::IdentityH),
        "UniGB-UCS2-H" | "UniKS-UCS2-H" => Ok(CompositeEncoding::Ucs2H),
        "UniJIS-UTF16-H" | "UniCNS-UTF16-H" => Ok(CompositeEncoding::Utf16H),
        other => Err(PdfError::Unsupported(format!(
            "Type0 font encoding {other} is not supported"
        ))),
    }
}

/// Reads a Type 0 font's `/Encoding`: the name of a predefined CMap, or an
/// embedded CMap stream (9.7.5). The entry is required, and the codes mean
/// nothing without it.
pub(crate) fn load_composite_encoding(
    file: &PdfFile,
    font_dict: &PdfDictionary,
) -> PdfResult<CompositeEncoding> {
    if let Some(PdfValue::Reference(reference)) = font_dict.get("Encoding") {
        if let Ok(PdfObject::Stream(stream)) = file.get_object(*reference) {
            return read_encoding_cmap(file, stream).map(CompositeEncoding::Embedded);
        }
    }
    match resolved_entry(file, font_dict, "Encoding").and_then(PdfValue::as_name) {
        Some(name) => composite_encoding_from_name(name),
        None => Err(PdfError::Unsupported(
            "a Type0 font without a readable /Encoding is not supported".to_string(),
        )),
    }
}

fn read_encoding_cmap(file: &PdfFile, stream: &PdfStream) -> PdfResult<CodeMap> {
    let unsupported = |message: &str| Err(PdfError::Unsupported(message.to_string()));
    let mut map = CodeMap::default();
    let mut vertical = !matches!(
        resolved_entry(file, &stream.dict, "WMode"),
        None | Some(PdfValue::Null | PdfValue::Integer(0))
    );
    let mut based_on = None;
    let data = decode_stream(stream)?;
    read_cmap(&data, &mut |operator, operands| match operator {
        b"def" => {
            if let [.., Token::Word(b"/WMode"), Token::Word(mode)] = operands {
                vertical |= *mode != b"0";
            }
        }
        b"usecmap" => {
            based_on = operands.last().cloned();
            map.codespaces.push((vec![0, 0], vec![0xFF, 0xFF]));
            map.ranges.push(CidRange {
                length: 2,
                first: 0,
                last: 0xFFFF,
                cid: 0,
            });
        }
        b"codespacerange" => {
            for pair in operands.chunks(2) {
                if let [Token::Code(first), Token::Code(last)] = pair {
                    if first.len() == last.len() {
                        map.codespaces.push((first.clone(), last.clone()));
                    }
                }
            }
        }
        b"cidchar" => {
            for pair in operands.chunks(2) {
                if let [Token::Code(code), cid] = pair {
                    map.add_range(code, code, cid);
                }
            }
        }
        b"cidrange" => {
            for entry in operands.chunks(3) {
                if let [Token::Code(first), Token::Code(last), cid] = entry {
                    map.add_range(first, last, cid);
                }
            }
        }
        _ => {}
    })?;
    if vertical {
        return unsupported("vertical writing (WMode 1) in an /Encoding CMap is not supported");
    }
    // Renderers follow the operator. They disagree about a `/UseCMap` entry
    // that the CMap itself does not repeat.
    match based_on {
        Some(Token::Word(b"/Identity-H")) => Ok(map),
        None if !stream.dict.contains_key("UseCMap") => Ok(map),
        _ => unsupported(
            "an /Encoding CMap based on another CMap is not supported, unless it says \
             `/Identity-H usecmap` itself",
        ),
    }
}

impl CodeMap {
    fn add_range(&mut self, first: &[u8], last: &[u8], cid: &Token<'_>) {
        let Token::Word(digits) = cid else { return };
        let cid = std::str::from_utf8(digits)
            .ok()
            .and_then(|d| d.parse().ok());
        if let Some(cid) = cid.filter(|_| first.len() == last.len() && first.len() <= 4) {
            self.ranges.push(CidRange {
                length: first.len(),
                first: code_value(first),
                last: code_value(last),
                cid,
            });
        }
    }
}

pub(crate) fn load_to_unicode_map(
    file: &PdfFile,
    font_dict: &PdfDictionary,
) -> PdfResult<BTreeMap<u16, String>> {
    let Some(value) = font_dict.get("ToUnicode") else {
        return Ok(BTreeMap::new());
    };
    if let PdfValue::Reference(reference) = value {
        match file.get_object(*reference) {
            Ok(PdfObject::Stream(stream)) => {
                return parse_to_unicode_cmap(&decode_stream(stream)?);
            }
            Ok(PdfObject::Value(_)) => {}
            // A reference to a missing object is null (7.3.10).
            Err(_) => return Ok(BTreeMap::new()),
        }
    }
    match file.resolve(value)? {
        PdfValue::Null => Ok(BTreeMap::new()),
        // The entry has to be a stream. Some writers put the name of the
        // identity CMap there, which says no more than leaving it out.
        PdfValue::Name(name) if name == "Identity-H" || name == "Identity-V" => Ok(BTreeMap::new()),
        _ => Err(PdfError::Unsupported(
            "a /ToUnicode entry that is not a stream is not supported".to_string(),
        )),
    }
}

/// A piece of CMap syntax. What neither kind of CMap needs (strings,
/// dictionary brackets, procedures) is not reported.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    /// `<0041>`: a character code or UTF-16BE text.
    Code(Vec<u8>),
    /// An operator, a number, or a name with its slash.
    Word(&'a [u8]),
    ArrayStart,
    ArrayEnd,
}

/// Walks a CMap and calls `visit` with each operator that matters and the
/// tokens in front of it. A `begin… end…` section is one call, named without
/// the `begin`. Line ends mean nothing in a CMap, so nothing here looks at
/// them. A section that is never closed ends with the data.
///
/// Each token is paid for as an entry, because a section holds all of its.
fn read_cmap<'a>(data: &'a [u8], visit: &mut dyn FnMut(&[u8], &[Token<'a>])) -> PdfResult<()> {
    let mut section: &[u8] = b"";
    let mut operands = Vec::new();
    let mut position = 0;
    while let Some(token) = next_token(data, &mut position) {
        let length = match &token {
            Token::Code(bytes) => bytes.len(),
            _ => 0,
        };
        charge(Limit::FontEntries, text_entries(length))?;
        match token {
            Token::Word(b"def" | b"usecmap") if section.is_empty() => {
                if let Token::Word(operator) = token {
                    visit(operator, &operands);
                }
                operands.clear();
            }
            Token::Word(word) if word.starts_with(b"begin") => {
                section = &word[b"begin".len()..];
                // `begincmap` only opens the outer bracket.
                if section == b"cmap" {
                    section = b"";
                }
                operands.clear();
            }
            Token::Word(word) if word.starts_with(b"end") => {
                visit(section, &operands);
                section = b"";
                operands.clear();
            }
            token => operands.push(token),
        }
    }
    visit(section, &operands);
    Ok(())
}

/// What a text of a CMap counts for: a long one takes the room of many.
fn text_entries(length: usize) -> usize {
    1 + length / 32
}

fn next_token<'a>(data: &'a [u8], position: &mut usize) -> Option<Token<'a>> {
    let is_delimiter =
        |byte: &u8| b"<>[](){}/%".contains(byte) || byte.is_ascii_whitespace() || *byte == 0;
    loop {
        let start = *position;
        let byte = *data.get(start)?;
        let rest = &data[start + 1..];
        let up_to = |end: &dyn Fn(&u8) -> bool| rest.iter().position(end).unwrap_or(rest.len());
        *position += 1;
        match byte {
            b'%' => *position += up_to(&|byte| matches!(byte, b'\n' | b'\r')),
            b'(' => skip_string(data, position),
            b'<' if rest.first() == Some(&b'<') => *position += 1,
            b'<' => {
                let length = up_to(&|byte| *byte == b'>');
                *position += length + 1;
                return Some(Token::Code(hex_bytes(&rest[..length])));
            }
            b'[' => return Some(Token::ArrayStart),
            b']' => return Some(Token::ArrayEnd),
            b'/' => {
                *position += up_to(&is_delimiter);
                return Some(Token::Word(&data[start..*position]));
            }
            byte if is_delimiter(&byte) => {}
            _ => {
                *position += up_to(&is_delimiter);
                return Some(Token::Word(&data[start..*position]));
            }
        }
    }
}

/// Moves past the literal string whose `(` was just read.
fn skip_string(data: &[u8], position: &mut usize) {
    let mut depth = 1;
    while let Some(byte) = data.get(*position) {
        *position += 1;
        match byte {
            b'\\' => *position += 1,
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return;
        }
    }
}

fn hex_bytes(digits: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = digits
        .iter()
        .filter_map(|digit| char::from(*digit).to_digit(16))
        .map(|digit| digit as u8)
        .collect();
    digits
        .chunks(2)
        .map(|pair| (pair[0] << 4) | pair.get(1).copied().unwrap_or(0))
        .collect()
}

/// Reads a `/ToUnicode` CMap (9.10.3).
///
/// A source code longer than two bytes (a UTF-16 surrogate pair in a
/// `*-UTF16-H` font) does not fit the map and is left out. The decoder of
/// those fonts reads such a code as UTF-16 by itself.
fn parse_to_unicode_cmap(data: &[u8]) -> PdfResult<BTreeMap<u16, String>> {
    let mut mapping = BTreeMap::new();
    let mut paid = Ok(());
    read_cmap(data, &mut |operator, operands| match operator {
        b"bfchar" => {
            for pair in operands.chunks(2) {
                if let [Token::Code(code), Token::Code(text)] = pair {
                    if let Some(code) = short_code(code) {
                        mapping.insert(code, utf16_text(text, 0));
                    }
                }
            }
        }
        b"bfrange" => map_bfranges(operands, &mut mapping, &mut paid),
        _ => {}
    })?;
    paid.map(|()| mapping)
}

/// Maps nothing more once `paid` is an error. A range repeats its text for
/// each of up to 65,536 codes, so a few kilobytes could ask for gigabytes.
fn map_bfranges(
    operands: &[Token<'_>],
    mapping: &mut BTreeMap<u16, String>,
    paid: &mut PdfResult<()>,
) {
    let mut operands = operands.iter();
    while let (Some(first), Some(last), Some(target)) =
        (operands.next(), operands.next(), operands.next())
    {
        let codes = match (first, last) {
            (Token::Code(first), Token::Code(last)) => short_code(first).zip(short_code(last)),
            _ => None,
        };
        let mut codes = codes.into_iter().flat_map(|(first, last)| first..=last);
        match target {
            Token::Code(text) => {
                let entries = codes.clone().count() * text_entries(text.len());
                if paid.is_ok() {
                    *paid = charge(Limit::FontEntries, entries);
                }
                if paid.is_err() {
                    return;
                }
                for (offset, code) in codes.enumerate() {
                    mapping.insert(code, utf16_text(text, offset as u16));
                }
            }
            // One text for each code, up to the closing bracket.
            Token::ArrayStart => {
                for text in operands.by_ref() {
                    match text {
                        Token::Code(text) => {
                            if let Some(code) = codes.next() {
                                mapping.insert(code, utf16_text(text, 0));
                            }
                        }
                        _ => break,
                    }
                }
            }
            _ => {}
        }
    }
}

fn short_code(code: &[u8]) -> Option<u16> {
    (matches!(code.len(), 1 | 2)).then(|| code_value(code) as u16)
}

/// The text of a destination, its last UTF-16 unit advanced by `offset`: a
/// range counts up in its last character, whatever stands before it.
fn utf16_text(bytes: &[u8], offset: u16) -> String {
    let mut units: Vec<u16> = match bytes {
        // One byte is a short way to write U+0000 to U+00FF.
        [byte] => vec![u16::from(*byte)],
        // Four bytes with an empty upper half are a UTF-32 value.
        [0, 0, high, low] => vec![u16::from_be_bytes([*high, *low])],
        _ => bytes
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect(),
    };
    if let Some(last) = units.last_mut() {
        *last = last.wrapping_add(offset);
    }
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{CodeMap, CompositeEncoding, read_encoding_cmap};
    use pdf_objects::{PdfError, PdfFile, PdfResult, PdfStream, PdfValue, XrefForm};

    #[test]
    fn composite_encoding_from_name_accepts_known_cmaps() {
        use super::composite_encoding_from_name;
        assert_eq!(
            composite_encoding_from_name("Identity-H").expect("identity-h"),
            CompositeEncoding::IdentityH
        );
        assert_eq!(
            composite_encoding_from_name("UniGB-UCS2-H").expect("gb"),
            CompositeEncoding::Ucs2H
        );
        assert_eq!(
            composite_encoding_from_name("UniKS-UCS2-H").expect("ks"),
            CompositeEncoding::Ucs2H
        );
        assert_eq!(
            composite_encoding_from_name("UniJIS-UTF16-H").expect("jis"),
            CompositeEncoding::Utf16H
        );
        assert_eq!(
            composite_encoding_from_name("UniCNS-UTF16-H").expect("cns"),
            CompositeEncoding::Utf16H
        );
    }

    #[test]
    fn tounicode_skips_oversize_bfchar_keys_but_keeps_bmp_entries() {
        use super::parse_to_unicode_cmap;
        // The 4-byte source code <D840DC00> is the UTF-16 surrogate pair
        // for U+20000. Our u16-keyed map cannot represent it, but a
        // surrounding BMP entry MUST still survive the parse.
        let cmap = b"/CIDInit /ProcSet findresource begin\n\
            12 dict begin\n\
            begincmap\n\
            2 beginbfchar\n\
            <D840DC00> <D840DC00>\n\
            <4E2D> <4E2D>\n\
            endbfchar\n\
            endcmap\n";
        let map = parse_to_unicode_cmap(cmap).expect("cmap");
        assert_eq!(map.get(&0x4E2D).map(String::as_str), Some("中"));
        assert!(
            !map.contains_key(&0xD840),
            "surrogate-pair source must not leak into the BMP map"
        );
    }

    #[test]
    fn tounicode_skips_oversize_bfrange_keys_but_keeps_bmp_entries() {
        use super::parse_to_unicode_cmap;
        let cmap = b"begincmap\n\
            2 beginbfrange\n\
            <D840DC00> <D840DC02> <D840DC00>\n\
            <4E2D> <4E2E> <4E2D>\n\
            endbfrange\n\
            endcmap\n";
        let map = parse_to_unicode_cmap(cmap).expect("cmap");
        assert_eq!(map.get(&0x4E2D).map(String::as_str), Some("中"));
        assert_eq!(map.get(&0x4E2E).map(String::as_str), Some("丮"));
        assert!(!map.contains_key(&0xD840));
    }

    #[test]
    fn composite_encoding_from_name_rejects_vertical_and_unknown() {
        use super::composite_encoding_from_name;
        for name in [
            "Identity-V",
            "UniJIS-UTF16-V",
            "UniGB-UCS2-V",
            "90ms-RKSJ-H",
            "GBK-EUC-H",
            "",
        ] {
            let err = composite_encoding_from_name(name)
                .err()
                .unwrap_or_else(|| panic!("expected error for {name}"));
            let msg = format!("{err:?}");
            assert!(
                msg.contains("not supported"),
                "expected unsupported error for {name}, got: {msg}"
            );
        }
    }

    fn text(cmap: &str, code: u16) -> Option<String> {
        super::parse_to_unicode_cmap(cmap.as_bytes())
            .expect("cmap")
            .remove(&code)
    }

    #[test]
    fn tounicode_does_not_depend_on_line_ends() {
        for cmap in [
            "2 beginbfchar\n<0001> <0041>\n<0002> <0042>\nendbfchar\n",
            "2 beginbfchar\r<0001> <0041>\r<0002> <0042>\rendbfchar\r",
            "begincmap 2 beginbfchar <0001><0041><0002><0042> endbfchar endcmap",
            "2 beginbfchar <0001> % a comment <0009>\n<0041> <0002>\n<0042> endbfchar",
            "1 beginbfrange <0001> <0002> <0041> endbfrange",
            "1 beginbfrange\n<0001> <0002> [<0041>\n<0042>]\nendbfrange",
            "1 beginbfrange <0001>\n<0002>\n[\n<0041>\n<0042>\n]\nendbfrange",
            "/X (begin (nested) \\) string) def 1 beginbfrange <0001> <0002> <0041> endbfrange",
            "1 beginbfrange <0001> <0002> <0041>",
        ] {
            assert_eq!(text(cmap, 1).as_deref(), Some("A"), "{cmap}");
            assert_eq!(text(cmap, 2).as_deref(), Some("B"), "{cmap}");
            assert_eq!(text(cmap, 9), None, "{cmap}");
        }
    }

    #[test]
    fn a_bfrange_counts_up_in_the_last_unit_of_its_text() {
        for (target, first, second) in [
            ("<00660069>", "fi", "fj"),
            ("<D835DC00>", "\u{1D400}", "\u{1D401}"),
            ("<00FF>", "\u{FF}", "\u{100}"),
            ("<41>", "A", "B"),
            ("<00000041>", "A", "B"),
            ("<>", "", ""),
        ] {
            let cmap = format!("1 beginbfrange <05> <06> {target} endbfrange");
            assert_eq!(text(&cmap, 5).as_deref(), Some(first), "{target}");
            assert_eq!(text(&cmap, 6).as_deref(), Some(second), "{target}");
        }
    }

    #[test]
    fn a_bfrange_array_shorter_or_longer_than_its_range_stays_inside_it() {
        let cmap = "2 beginbfrange <01> <03> [<0041>] <05> <05> [<0045> <0046>] endbfrange \
                    1 beginbfchar <09> <0049> endbfchar";
        assert_eq!(text(cmap, 1).as_deref(), Some("A"));
        assert_eq!(text(cmap, 2), None);
        assert_eq!(text(cmap, 5).as_deref(), Some("E"));
        assert_eq!(text(cmap, 6), None);
        assert_eq!(text(cmap, 9).as_deref(), Some("I"));
    }

    fn encoding(dict: &[(&str, PdfValue)], body: &str) -> PdfResult<CodeMap> {
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let stream = PdfStream {
            dict: dict
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
            data: body.as_bytes().to_vec().into(),
        };
        read_encoding_cmap(&file, &stream)
    }

    #[test]
    fn an_encoding_cmap_splits_codes_by_codespace_and_maps_them_to_cids() {
        let map = encoding(
            &[],
            "begincmap /WMode 0 def 2 begincodespacerange <00> <7F> <8140> <9FFC> \
             endcodespacerange 1 begincidrange <41> <43> 65 endcidrange \
             2 begincidchar <8141> 7 <42> 90 endcidchar endcmap",
        )
        .expect("horizontal");
        assert_eq!(map.next_code(&[0x41, 0x81]), Some((1, 0x41, 65)));
        assert_eq!(map.next_code(&[0x81, 0x41]), Some((2, 0x8141, 7)));
        assert_eq!(map.next_code(&[0x42]), Some((1, 0x42, 90)), "later wins");
        assert_eq!(map.next_code(&[0x44]), None, "no CID");
        // 0x9030 lies between 0x8140 and 0x9FFC, but a codespace is
        // checked byte by byte and 0x30 is below 0x40.
        assert_eq!(map.next_code(&[0x90, 0x30]), None, "outside a codespace");
        assert_eq!(map.next_code(&[0x81]), None, "half a code");
    }

    #[test]
    fn an_encoding_cmap_may_build_on_identity_h_alone() {
        let map = encoding(
            &[],
            "/Identity-H usecmap 1 begincidchar <0050> 66 endcidchar",
        )
        .expect("identity");
        assert_eq!(map.next_code(&[0x00, 0x41]), Some((2, 0x41, 0x41)));
        assert_eq!(map.next_code(&[0x00, 0x50]), Some((2, 0x50, 66)));

        let name = |name: &str| PdfValue::Name(name.to_string());
        for (dict, body) in [
            (vec![], "/GBK-EUC-H usecmap"),
            (vec![], "/Identity-V usecmap"),
            (vec![("UseCMap", name("Identity-H"))], ""),
            (vec![("WMode", PdfValue::Integer(1))], ""),
            (vec![], "/WMode 1 def"),
        ] {
            let error = encoding(&dict, body).expect_err(body);
            assert!(matches!(error, PdfError::Unsupported(_)), "{error:?}");
        }
    }
}
