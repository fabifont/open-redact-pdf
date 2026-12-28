//! Names, strings and tokens. The file and its content streams write them
//! alike, and both parsers read them here.
//!
//! One of them can be as long as a file says, and what is made of it takes a
//! multiple of that: a byte of a name can need four. So a name and a token
//! have a greatest length, and a string is paid for before it is made.

use crate::error::{PdfError, PdfResult};
use crate::limits::{Limit, charge, unhex};
use crate::serializer::decode_name;
use crate::types::PdfString;

/// A name has 127 bytes at most by ISO 32000-1 annex C, and writers go beyond
/// that by little.
const LONGEST_NAME: usize = 1 << 16;

/// Neither a number nor an operator has a use for more.
const LONGEST_TOKEN: usize = 1 << 10;

pub fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C | 0x00)
}

pub fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_regular(byte: u8) -> bool {
    !is_whitespace(byte) && !is_delimiter(byte)
}

/// The regular characters from `start` on, none when a delimiter or white
/// space is there.
pub fn read_token(bytes: &[u8], start: usize) -> PdfResult<&[u8]> {
    let rest = bytes.get(start..).unwrap_or_default();
    let looked_at = &rest[..rest.len().min(LONGEST_TOKEN + 1)];
    let end = looked_at.iter().position(|byte| !is_regular(*byte));
    match end {
        None if looked_at.len() > LONGEST_TOKEN => Err(PdfError::Parse(format!(
            "a number or an operator of more than {LONGEST_TOKEN} bytes at byte {start}"
        ))),
        end => Ok(&looked_at[..end.unwrap_or(looked_at.len())]),
    }
}

/// The name whose first character is at `start`, behind the slash, and where
/// it ends. Renderers take a `#` without two hex digits as it stands.
pub fn read_name(bytes: &[u8], start: usize) -> PdfResult<(String, usize)> {
    let mut raw = Vec::new();
    let mut position = start;
    while let Some(byte) = bytes
        .get(position)
        .copied()
        .filter(|byte| is_regular(*byte))
    {
        if raw.len() == LONGEST_NAME {
            return Err(PdfError::Parse(format!(
                "a name of more than {LONGEST_NAME} bytes at byte {start}"
            )));
        }
        let digit = |offset: usize| {
            let digit = char::from(*bytes.get(position + offset)?).to_digit(16)?;
            u8::try_from(digit).ok()
        };
        let escaped = (byte == b'#')
            .then(|| Some(16 * digit(1)? + digit(2)?))
            .flatten();
        raw.push(escaped.unwrap_or(byte));
        position += if escaped.is_some() { 3 } else { 1 };
    }
    Ok((decode_name(&raw), position))
}

/// The literal string whose first character is at `start`, behind the
/// parenthesis, and where it ends (ISO 32000-1 7.3.4.2). Its bytes are paid
/// for, as many as it is written with.
pub fn read_literal_string(bytes: &[u8], start: usize) -> PdfResult<(PdfString, usize)> {
    let unterminated = || PdfError::Parse("unterminated literal string".to_string());
    let (mut end, mut open) = (start, 1usize);
    while open > 0 {
        match bytes.get(end).ok_or_else(unterminated)? {
            b'\\' => end += 1,
            b'(' => open += 1,
            b')' => open -= 1,
            _ => {}
        }
        end += 1;
    }
    let written = bytes.get(start..end - 1).ok_or_else(unterminated)?;
    charge(Limit::Memory, written.len())?;
    let mut output = Vec::with_capacity(written.len());
    let mut rest = written.iter().copied().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            output.push(byte);
            continue;
        }
        match rest.next() {
            Some(b'n') => output.push(b'\n'),
            Some(b'r') => output.push(b'\r'),
            Some(b't') => output.push(b'\t'),
            Some(b'b') => output.push(0x08),
            Some(b'f') => output.push(0x0C),
            Some(b'\n') | None => {}
            Some(b'\r') => {
                rest.next_if_eq(&b'\n');
            }
            Some(first @ b'0'..=b'7') => {
                let mut value = first - b'0';
                for _ in 0..2 {
                    let Some(next) = rest.next_if(|next| matches!(next, b'0'..=b'7')) else {
                        break;
                    };
                    // What does not fit into a byte is dropped.
                    value = (value << 3) | (next - b'0');
                }
                output.push(value);
            }
            Some(other) => output.push(other),
        }
    }
    output.shrink_to_fit();
    Ok((PdfString(output), end))
}

/// The hexadecimal string whose first digit is at `start`, and where it ends.
/// Its bytes are paid for.
pub fn read_hex_string(bytes: &[u8], start: usize) -> PdfResult<(PdfString, usize)> {
    let rest = bytes.get(start..).unwrap_or_default();
    let length = rest.iter().position(|byte| *byte == b'>');
    let length = length.ok_or_else(|| PdfError::Parse("unterminated hex string".to_string()))?;
    charge(Limit::Memory, length.div_ceil(2))?;
    let string =
        unhex(&rest[..length]).ok_or_else(|| PdfError::Parse("invalid hex string".to_string()))?;
    Ok((PdfString(string), start + length + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(text: &[u8]) -> Result<(Vec<u8>, usize), PdfError> {
        read_literal_string(text, 1).map(|(string, end)| (string.0, end))
    }

    #[test]
    fn a_literal_string_is_read_with_its_escapes() {
        let text = b"(a\\(b(c)\\)\\n\\r\\t\\b\\f\\\\\\x\\1\\0533\\777\\\r\n\\\n) Tj";
        let (string, end) = literal(text).unwrap();
        assert_eq!(string, b"a(b(c))\n\r\t\x08\x0C\\x\x01+3\xFF");
        assert_eq!(&text[end..], b" Tj");
        for text in [&b"(a"[..], b"(a\\)", b"((a)", b"(a\\"] {
            assert!(literal(text).is_err());
        }
    }

    #[test]
    fn what_no_name_or_number_needs_is_refused() {
        let long = |length: usize| vec![b'7'; length];
        assert!(read_token(&long(LONGEST_TOKEN), 0).is_ok());
        assert!(read_token(&long(LONGEST_TOKEN + 1), 0).is_err());
        assert!(read_name(&long(LONGEST_NAME), 0).is_ok());
        assert!(read_name(&long(LONGEST_NAME + 1), 0).is_err());
    }
}
