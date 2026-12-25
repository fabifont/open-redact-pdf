//! Character codes to CIDs and to Unicode: composite `/Encoding` names and
//! `/ToUnicode` CMaps.

use std::collections::BTreeMap;

use pdf_objects::document::get_stream;
use pdf_objects::{PdfError, PdfFile, PdfResult, PdfValue, decode_stream};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

/// Resolve the `/Encoding` name on a Type 0 font dictionary into a
/// `CompositeEncoding`. Vertical CMaps (`-V`), CMaps for registries we
/// don't decode (e.g. `90ms-RKSJ-H`), and unknown names return
/// `PdfError::Unsupported`.
pub(crate) fn composite_encoding_from_name(name: &str) -> PdfResult<CompositeEncoding> {
    match name {
        "Identity-H" => Ok(CompositeEncoding::IdentityH),
        "UniGB-UCS2-H" | "UniKS-UCS2-H" => Ok(CompositeEncoding::Ucs2H),
        "UniJIS-UTF16-H" | "UniCNS-UTF16-H" => Ok(CompositeEncoding::Utf16H),
        other => Err(PdfError::Unsupported(format!(
            "Type0 font encoding {other} is not supported"
        ))),
    }
}

pub(crate) fn load_to_unicode_map(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
) -> PdfResult<BTreeMap<u16, String>> {
    let Some(to_unicode_value) = font_dict.get("ToUnicode") else {
        return Ok(BTreeMap::new());
    };
    let to_unicode_ref = match to_unicode_value {
        PdfValue::Reference(reference) => *reference,
        _ => {
            return Err(PdfError::Unsupported(
                "direct ToUnicode streams are not supported".to_string(),
            ));
        }
    };
    let stream = get_stream(file, to_unicode_ref)?;
    let decoded = decode_stream(stream)?;
    parse_to_unicode_cmap(&decoded)
}

fn parse_to_unicode_cmap(data: &[u8]) -> PdfResult<BTreeMap<u16, String>> {
    let text = String::from_utf8_lossy(data);
    let mut mapping = BTreeMap::new();
    enum Mode {
        BfChar,
        BfRange,
    }
    let mut mode = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.ends_with("beginbfchar") {
            mode = Some(Mode::BfChar);
            continue;
        }
        if line.ends_with("endbfchar") {
            mode = None;
            continue;
        }
        if line.ends_with("beginbfrange") {
            mode = Some(Mode::BfRange);
            continue;
        }
        if line.ends_with("endbfrange") {
            mode = None;
            continue;
        }
        match mode {
            Some(Mode::BfChar) => parse_bfchar_line(line, &mut mapping)?,
            Some(Mode::BfRange) => parse_bfrange_line(line, &mut mapping)?,
            None => {}
        }
    }
    Ok(mapping)
}

fn parse_bfchar_line(line: &str, mapping: &mut BTreeMap<u16, String>) -> PdfResult<()> {
    let tokens = extract_hex_tokens(line);
    if tokens.len() < 2 {
        return Ok(());
    }
    // Source codes longer than two bytes (e.g. UTF-16 surrogate pairs in
    // `*-UTF16-H` ToUnicode maps) cannot be represented in our u16-keyed
    // map. Skip the entry rather than failing the entire ToUnicode parse;
    // the composite-font decoder falls back to direct UTF-16 decoding for
    // those code points anyway.
    let Ok(cid) = parse_cid_token(&tokens[0]) else {
        return Ok(());
    };
    mapping.insert(cid, decode_utf16be_lossy(&tokens[1]));
    Ok(())
}

fn parse_bfrange_line(line: &str, mapping: &mut BTreeMap<u16, String>) -> PdfResult<()> {
    let tokens = extract_hex_tokens(line);
    if tokens.len() < 3 {
        return Ok(());
    }
    // Mirror parse_bfchar_line's tolerance for source codes that exceed
    // our u16 key space (4-byte UTF-16 surrogate pairs).
    let (Ok(start), Ok(end)) = (parse_cid_token(&tokens[0]), parse_cid_token(&tokens[1])) else {
        return Ok(());
    };
    if line.contains('[') {
        for (offset, destination) in tokens.iter().skip(2).enumerate() {
            let cid = start.saturating_add(offset as u16);
            if cid > end {
                break;
            }
            mapping.insert(cid, decode_utf16be_lossy(destination));
        }
        return Ok(());
    }

    let base = parse_unicode_scalar(&tokens[2])?;
    for cid in start..=end {
        let scalar = base + u32::from(cid - start);
        mapping.insert(
            cid,
            char::from_u32(scalar).unwrap_or('\u{FFFD}').to_string(),
        );
    }
    Ok(())
}

fn extract_hex_tokens(line: &str) -> Vec<Vec<u8>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_hex = false;
    for character in line.chars() {
        match character {
            '<' => {
                current.clear();
                in_hex = true;
            }
            '>' if in_hex => {
                if let Ok(bytes) = parse_hex_string_token(&current) {
                    tokens.push(bytes);
                }
                in_hex = false;
            }
            _ if in_hex => current.push(character),
            _ => {}
        }
    }
    tokens
}

fn parse_hex_string_token(token: &str) -> PdfResult<Vec<u8>> {
    let filtered = token
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let mut chars = filtered.chars().collect::<Vec<_>>();
    if chars.len() % 2 != 0 {
        chars.push('0');
    }
    let mut bytes = Vec::with_capacity(chars.len() / 2);
    for pair in chars.chunks(2) {
        let byte = u8::from_str_radix(&pair.iter().collect::<String>(), 16)
            .map_err(|_| PdfError::Corrupt("invalid ToUnicode hex token".to_string()))?;
        bytes.push(byte);
    }
    Ok(bytes)
}

fn parse_cid_token(bytes: &[u8]) -> PdfResult<u16> {
    match bytes {
        [single] => Ok(u16::from(*single)),
        [high, low] => Ok(u16::from_be_bytes([*high, *low])),
        _ => Err(PdfError::Unsupported(
            "only one-byte and two-byte CIDs are supported".to_string(),
        )),
    }
}

fn parse_unicode_scalar(bytes: &[u8]) -> PdfResult<u32> {
    match bytes {
        [high, low] => Ok(u32::from(u16::from_be_bytes([*high, *low]))),
        [0, 0, high, low] => Ok(u32::from(u16::from_be_bytes([*high, *low]))),
        _ => Err(PdfError::Unsupported(
            "sequential ToUnicode ranges must use a single UTF-16 code unit".to_string(),
        )),
    }
}

fn decode_utf16be_lossy(bytes: &[u8]) -> String {
    let mut units = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let high = bytes[index];
        let low = *bytes.get(index + 1).unwrap_or(&0);
        units.push(u16::from_be_bytes([high, low]));
        index += 2;
    }
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::CompositeEncoding;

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
        let map = parse_to_unicode_cmap(cmap).expect("parse must succeed");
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
        let map = parse_to_unicode_cmap(cmap).expect("parse must succeed");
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
}
