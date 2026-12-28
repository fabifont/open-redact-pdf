use std::collections::BTreeMap;
use std::ops::Range;

use pdf_graphics::{Matrix, Point, Rect};
use pdf_objects::{
    ObjectRef, PageInfo, PdfError, PdfFile, PdfResult, PdfString, PdfValue, decode_name,
    decode_stream,
    document::get_stream,
    limits::{
        ELEMENT_COST, Limit, charge, charge_decoded, charge_values, entry_cost, grow, memory_of,
        part_of_page, unhex, value_cost,
    },
    parser::MAX_NESTING_DEPTH,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub operator: String,
    pub operands: Vec<PdfValue>,
}

/// The memory the operations take, as parsing them pays for it.
pub fn operations_memory(operations: &[Operation]) -> usize {
    let operands = |operation: &Operation| {
        let held = operation.operands.iter().map(memory_of).sum::<usize>();
        held + 4 * size_of::<PdfValue>()
    };
    operations.iter().map(operands).sum()
}

#[derive(Debug, Clone)]
pub struct ContentStream {
    pub operations: Vec<Operation>,
}

#[derive(Debug, Clone)]
pub struct ParsedPageContent {
    pub operations: Vec<Operation>,
}

#[derive(Debug, Clone)]
pub struct OperandString {
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintOperator {
    Stroke,
    Fill,
    FillEvenOdd,
    StrokeFill,
    StrokeFillEvenOdd,
    CloseStroke,
    CloseFill,
    CloseFillEvenOdd,
    NoPaint,
}

impl PaintOperator {
    pub fn from_operator(operator: &str) -> Option<Self> {
        match operator {
            "S" => Some(Self::Stroke),
            "s" => Some(Self::CloseStroke),
            "f" | "F" => Some(Self::Fill),
            "f*" => Some(Self::FillEvenOdd),
            "B" => Some(Self::StrokeFill),
            "B*" => Some(Self::StrokeFillEvenOdd),
            "b" => Some(Self::CloseFill),
            "b*" => Some(Self::CloseFillEvenOdd),
            "n" => Some(Self::NoPaint),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PathSegment {
    MoveTo(Point),
    LineTo(Point),
    CurveTo(Point, Point, Point),
    Rect(Rect),
    ClosePath,
}

#[derive(Debug, Clone, Copy)]
pub struct TextState {
    pub text_matrix: Matrix,
    pub line_matrix: Matrix,
    pub font_size: f64,
    pub character_spacing: f64,
    pub word_spacing: f64,
    pub text_rise: f64,
    pub horizontal_scaling: f64,
    pub leading: f64,
}

impl Default for TextState {
    fn default() -> Self {
        Self {
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
            font_size: 12.0,
            character_spacing: 0.0,
            word_spacing: 0.0,
            text_rise: 0.0,
            horizontal_scaling: 100.0,
            leading: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GraphicsState {
    pub ctm: Matrix,
    pub stroke_width: f64,
    pub text_state: TextState,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::identity(),
            stroke_width: 1.0,
            text_state: TextState::default(),
        }
    }
}

pub fn parse_page_contents(file: &PdfFile, page: &PageInfo) -> PdfResult<ParsedPageContent> {
    part_of_page(|| {
        let content = page_bytes(file, page)?;
        let operations = parse_operations(&content.bytes, &content.joints, &content.added)?;
        Ok(ParsedPageContent { operations })
    })
}

/// The content streams of a page as one.
struct PageBytes {
    bytes: Vec<u8>,
    /// Where each part but the first begins.
    joints: Vec<usize>,
    /// Those of them behind a line break that no part has.
    added: Vec<usize>,
}

fn page_bytes(file: &PdfFile, page: &PageInfo) -> PdfResult<PageBytes> {
    if let [content_ref] = page.content_refs[..] {
        let mut bytes = decode_stream(get_stream(file, content_ref)?)?;
        if bytes.last() != Some(&b'\n') {
            bytes.push(b'\n');
        }
        return Ok(PageBytes {
            bytes,
            joints: Vec::new(),
            added: Vec::new(),
        });
    }
    let mut bytes = Vec::new();
    // `/Contents` may name one stream as often as it likes. It is decoded the
    // first time, and `decoded` says where in `bytes` the result is.
    let mut decoded: BTreeMap<ObjectRef, Range<usize>> = BTreeMap::new();
    charge(
        Limit::Memory,
        page.content_refs.len() * 2 * size_of::<usize>(),
    )?;
    let (mut joints, mut added) = (Vec::new(), Vec::new());
    for content_ref in &page.content_refs {
        let start = bytes.len();
        if start > 0 {
            joints.push(start);
        }
        if let Some(range) = decoded.get(content_ref) {
            charge_decoded(Limit::DecodedBytes, range.len())?;
            bytes.extend_from_within(range.clone());
        } else {
            let part = decode_stream(get_stream(file, *content_ref)?)?;
            bytes.extend_from_slice(&part);
            decoded.insert(*content_ref, start..bytes.len());
        }
        // The parts are one content, divided between two tokens (ISO 32000-1
        // 7.8.2), so white space belongs here. A line that ends by itself
        // needs none, and then a comment at its end is over.
        if !matches!(bytes[start..].last(), Some(b'\n' | b'\r')) {
            bytes.push(b'\n');
            added.push(bytes.len());
        }
    }
    Ok(PageBytes {
        bytes,
        joints,
        added,
    })
}

/// How many graphics states a content stream may have saved at once. Everything
/// that walks the content keeps them, and one takes a hundred times the memory
/// of its `q`.
const MAX_SAVED_STATES: usize = 1 << 16;

/// More than any operator takes: `scn` has one for each of 32 colorants and a
/// name.
const MOST_OPERANDS: usize = 64;

/// What it takes to read an operator with its operands, to copy it and to let
/// go of it.
const OPERATOR_STEPS: usize = 3;

/// What a walker keeps for a `q`, in sizes of a value. A Form has a stack of
/// its own on top of those of its callers.
const SAVED_STATE_COST: usize = 10;

pub fn parse_content_stream(bytes: &[u8]) -> PdfResult<ContentStream> {
    part_of_page(|| {
        Ok(ContentStream {
            operations: parse_operations(bytes, &[], &[])?,
        })
    })
}

/// Parses content that was put together from the parts of a page's
/// `/Contents`, see [`parse_page_contents`].
///
/// A part may only end between two tokens. Nothing tells a number, a name or
/// an operator that was cut in two from two of them, so those are read as
/// two, as the rule has it. A string, a comment or the data of an inline image
/// that runs on in the next part is a mistake for certain, and viewers draw
/// different pages then. That is an error: what the engine would say about
/// the page is not what its reader sees.
fn parse_operations(bytes: &[u8], joints: &[usize], added: &[usize]) -> PdfResult<Vec<Operation>> {
    let mut parser = ContentParser::new(bytes);
    (parser.joints, parser.added) = (joints, added);
    let mut operations = Vec::new();
    let mut operands = Vec::new();
    let mut saved_states = 0usize;
    while !parser.eof() {
        parser.skip_ws_and_comments();
        if parser.eof() {
            break;
        }
        if let Some(value) = parser.try_parse_operand()? {
            // No operator takes this many, and a list of them doubles as it
            // grows.
            if operands.len() >= MOST_OPERANDS {
                pay(ELEMENT_COST)?;
            }
            grow(&mut operands, 1);
            operands.push(value);
            continue;
        }
        // `try_parse_operand` skipped whitespace before returning `None`,
        // so this is where the operator token itself starts. An inline
        // image needs that offset: its payload is captured from the `B`
        // of `BI` onwards.
        let operator_start = parser.position;
        let operator = parser.parse_operator()?;
        // The operation in its list, the name of the operator and the buffer
        // of the operands.
        pay(3 + usize::from(!operands.is_empty()))?;
        charge(Limit::Operators, 1)?;
        charge(Limit::Steps, OPERATOR_STEPS)?;
        match operator.as_str() {
            "m" | "l" | "c" | "v" | "y" | "h" => charge(Limit::PathSegments, 1)?,
            "re" => charge(Limit::PathSegments, 4)?,
            _ => {}
        }
        // A buffer that has grown has room for at least four operands.
        operands.shrink_to_fit();
        match operator.as_str() {
            "q" => {
                pay(SAVED_STATE_COST)?;
                saved_states += 1;
            }
            "Q" => saved_states = saved_states.saturating_sub(1),
            _ => {}
        }
        if saved_states > MAX_SAVED_STATES {
            return Err(PdfError::Unsupported(format!(
                "page content saves the graphics state more than {MAX_SAVED_STATES} deep"
            )));
        }
        if operator == "BI" {
            // An inline image carries its samples inside the content
            // stream, and those bytes are not a PDF value: they are
            // whatever the image's filter and colour space say they are.
            // Capture the whole `BI ... ID ... EI` run as one opaque
            // operand so a page re-serialized from these operations
            // still paints it. Anything left on the operand stack in
            // front of it is dropped, as before.
            let raw = parser.capture_inline_image(operator_start)?;
            operands.clear();
            operations.push(Operation {
                operator,
                operands: vec![PdfValue::String(PdfString(raw.to_vec()))],
            });
            continue;
        }
        grow(&mut operations, 1);
        if let Some(count) = operand_count(&operator) {
            let surplus = operands.len().saturating_sub(count);
            operands.drain(..surplus);
        }
        operations.push(Operation {
            operator,
            operands: std::mem::take(&mut operands),
        });
    }
    if parser.comment_is_cut {
        return Err(cut_in_two("a comment"));
    }
    if !operands.is_empty() {
        return Err(PdfError::Parse(
            "content stream ended with dangling operands".to_string(),
        ));
    }
    Ok(operations)
}

fn cut_in_two(what: &str) -> PdfError {
    PdfError::Unsupported(format!(
        "{what} on the page begins in one content stream and ends in the next: viewers \
         read that in different ways"
    ))
}

/// How many operands an operator takes (ISO 32000-1 annex A), or `None` when
/// that varies or the operator is not known.
///
/// When there are more, poppler, Ghostscript and pdf.js take the last ones, so
/// `(a) (b) Tj` shows "b". Dropping the others here is what makes extraction,
/// the rewrite and the check of it agree with them.
fn operand_count(operator: &str) -> Option<usize> {
    Some(match operator {
        "gs" | "w" | "J" | "j" | "M" | "ri" | "i" | "Tc" | "Tw" | "TL" | "Ts" | "Tz" | "Tr"
        | "Tj" | "TJ" | "'" | "g" | "G" | "cs" | "CS" | "Do" => 1,
        "d" | "Td" | "TD" | "Tf" | "m" | "l" => 2,
        "\"" | "rg" | "RG" => 3,
        "v" | "y" | "re" | "k" | "K" => 4,
        "c" | "cm" | "Tm" => 6,
        _ => return None,
    })
}

struct ContentParser<'a> {
    bytes: &'a [u8],
    position: usize,
    /// How many arrays and dictionaries are open.
    depth: usize,
    /// Where a part of the content begins that was a stream of its own.
    joints: &'a [usize],
    /// Those of them behind a line break that is not in the document.
    added: &'a [usize],
    comment_is_cut: bool,
}

impl<'a> ContentParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            position: 0,
            depth: 0,
            joints: &[],
            added: &[],
            comment_is_cut: false,
        }
    }

    fn eof(&self) -> bool {
        self.position >= self.bytes.len()
    }

    fn current(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(byte) = self.current() {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0x00 => self.position += 1,
                b'%' => {
                    while let Some(next) = self.current() {
                        self.position += 1;
                        if next == b'\n' || next == b'\r' {
                            break;
                        }
                    }
                    self.comment_is_cut |= self.line_runs_on();
                }
                _ => break,
            }
        }
    }

    /// Whether the line that ends here goes on, with something in it, in the
    /// next part for viewers that put nothing between the parts.
    fn line_runs_on(&self) -> bool {
        let mut position = self.position;
        while self.added.binary_search(&position).is_ok() {
            let rest = &self.bytes[position..];
            let end = rest.iter().position(|byte| matches!(byte, b'\n' | b'\r'));
            let line = &rest[..end.unwrap_or(rest.len())];
            if !line.iter().all(|byte| is_whitespace(*byte)) {
                return true;
            }
            position += line.len() + 1;
        }
        false
    }

    /// Fails when one of the parts begins inside the token that began at
    /// `start` and ends here.
    fn is_in_one_part(&self, start: usize) -> PdfResult<()> {
        let next = self.joints.partition_point(|joint| *joint <= start);
        match self.joints.get(next) {
            Some(joint) if *joint < self.position => Err(cut_in_two("a string")),
            _ => Ok(()),
        }
    }

    /// Parses an array or a dictionary. Everything that walks a value
    /// recurses, so the depth is limited as it is in the object parser.
    fn nested(&mut self, parse: fn(&mut Self) -> PdfResult<PdfValue>) -> PdfResult<PdfValue> {
        if self.depth == MAX_NESTING_DEPTH {
            return Err(PdfError::Unsupported(format!(
                "content operands are nested more than {MAX_NESTING_DEPTH} deep"
            )));
        }
        self.depth += 1;
        let value = parse(self);
        self.depth -= 1;
        value
    }

    fn try_parse_operand(&mut self) -> PdfResult<Option<PdfValue>> {
        self.skip_ws_and_comments();
        let value = self.parse_operand()?;
        if let Some(value) = &value {
            pay(value_cost(value))?;
        }
        Ok(value)
    }

    fn parse_operand(&mut self) -> PdfResult<Option<PdfValue>> {
        match self.current() {
            Some(b'/') => self.parse_name().map(Some),
            Some(b'(') => self.parse_literal_string().map(Some),
            Some(b'[') => self.nested(Self::parse_array).map(Some),
            Some(b'<') if self.bytes.get(self.position + 1) == Some(&b'<') => {
                self.nested(Self::parse_dictionary).map(Some)
            }
            Some(b'<') => self.parse_hex_string().map(Some),
            Some(b't') if self.peek_keyword("true") => {
                self.position += 4;
                Ok(Some(PdfValue::Bool(true)))
            }
            Some(b'f') if self.peek_keyword("false") => {
                self.position += 5;
                Ok(Some(PdfValue::Bool(false)))
            }
            Some(b'n') if self.peek_keyword("null") => {
                self.position += 4;
                Ok(Some(PdfValue::Null))
            }
            Some(byte) if byte == b'+' || byte == b'-' || byte.is_ascii_digit() || byte == b'.' => {
                self.parse_number().map(Some)
            }
            _ => Ok(None),
        }
    }

    fn parse_operator(&mut self) -> PdfResult<String> {
        self.skip_ws_and_comments();
        let start = self.position;
        while let Some(byte) = self.current() {
            if is_whitespace(byte) || is_delimiter(byte) {
                break;
            }
            self.position += 1;
        }
        // A brace is a delimiter without a meaning in a content stream
        // (ISO 32000-1 7.2.2). Ghostscript and pdf.js skip it as an operator
        // they do not know, and so does extraction.
        if self.position == start && matches!(self.current(), Some(b'{' | b'}')) {
            self.position += 1;
        }
        if self.position == start {
            return Err(PdfError::Parse("expected operator token".to_string()));
        }
        Ok(String::from_utf8_lossy(&self.bytes[start..self.position]).to_string())
    }

    fn parse_name(&mut self) -> PdfResult<PdfValue> {
        self.position += 1;
        let mut raw = Vec::new();
        while let Some(byte) = self.current() {
            if is_whitespace(byte) || is_delimiter(byte) {
                break;
            }
            // Renderers take a `#` without two hex digits as it stands.
            let escaped = (byte == b'#')
                .then(|| self.bytes.get(self.position + 1..self.position + 3))
                .flatten()
                .and_then(|digits| Some(16 * hex_digit(digits[0])? + hex_digit(digits[1])?));
            raw.push(escaped.unwrap_or(byte));
            self.position += if escaped.is_some() { 3 } else { 1 };
        }
        Ok(PdfValue::Name(decode_name(&raw)))
    }

    fn parse_literal_string(&mut self) -> PdfResult<PdfValue> {
        let start = self.position;
        self.position += 1;
        let mut output = Vec::new();
        let mut depth = 1usize;
        while let Some(byte) = self.current() {
            self.position += 1;
            match byte {
                b'\\' => {
                    let escaped = self
                        .current()
                        .ok_or_else(|| PdfError::Parse("unterminated string escape".to_string()))?;
                    self.position += 1;
                    match escaped {
                        b'n' => output.push(b'\n'),
                        b'r' => output.push(b'\r'),
                        b't' => output.push(b'\t'),
                        b'b' => output.push(0x08),
                        b'f' => output.push(0x0C),
                        b'(' | b')' | b'\\' => output.push(escaped),
                        b'\n' => {}
                        b'\r' => {
                            if self.current() == Some(b'\n') {
                                self.position += 1;
                            }
                        }
                        b'0'..=b'7' => {
                            let mut octal = vec![escaped];
                            for _ in 0..2 {
                                match self.current() {
                                    Some(next @ b'0'..=b'7') => {
                                        octal.push(next);
                                        self.position += 1;
                                    }
                                    _ => break,
                                }
                            }
                            // PDF spec: octal value is taken modulo 256
                            let value =
                                u16::from_str_radix(std::str::from_utf8(&octal).unwrap_or("0"), 8)
                                    .unwrap_or(0);
                            output.push((value % 256) as u8);
                        }
                        other => output.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    output.push(byte);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.is_in_one_part(start)?;
                        return Ok(PdfValue::String(PdfString(output)));
                    }
                    output.push(byte);
                }
                _ => output.push(byte),
            }
        }
        Err(PdfError::Parse("unterminated literal string".to_string()))
    }

    fn parse_hex_string(&mut self) -> PdfResult<PdfValue> {
        self.position += 1;
        let start = self.position;
        while self.current() != Some(b'>') {
            if self.eof() {
                return Err(PdfError::Parse("unterminated hex string".to_string()));
            }
            self.position += 1;
        }
        let digits = &self.bytes[start..self.position];
        self.position += 1;
        self.is_in_one_part(start - 1)?;
        let bytes =
            unhex(digits).ok_or_else(|| PdfError::Parse("invalid hex string".to_string()))?;
        Ok(PdfValue::String(PdfString(bytes)))
    }

    fn parse_array(&mut self) -> PdfResult<PdfValue> {
        self.position += 1;
        let mut values = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.current() {
                Some(b']') => {
                    self.position += 1;
                    break;
                }
                Some(_) => {
                    pay(ELEMENT_COST)?;
                    grow(&mut values, 1);
                    values.push(
                        self.try_parse_operand()?.ok_or_else(|| {
                            PdfError::Parse("unsupported array value".to_string())
                        })?,
                    );
                }
                None => return Err(PdfError::Parse("unterminated array".to_string())),
            }
        }
        values.shrink_to_fit();
        Ok(PdfValue::Array(values))
    }

    fn parse_number(&mut self) -> PdfResult<PdfValue> {
        let start = self.position;
        if matches!(self.current(), Some(b'+' | b'-')) {
            self.position += 1;
        }
        while let Some(byte) = self.current() {
            if !(byte.is_ascii_digit() || byte == b'.') {
                break;
            }
            self.position += 1;
        }
        let token = String::from_utf8_lossy(&self.bytes[start..self.position]).to_string();
        if token.contains('.') {
            token
                .parse::<f64>()
                .ok()
                // Digits enough to overflow would be written as `inf`.
                .filter(|number| number.is_finite())
                .map(PdfValue::Number)
                .ok_or_else(|| {
                    let shown: String = token.chars().take(40).collect();
                    PdfError::Parse(format!("invalid content number: {shown}"))
                })
        } else {
            token
                .parse::<i64>()
                .map(PdfValue::Integer)
                .map_err(|_| PdfError::Parse(format!("invalid content integer: {token}")))
        }
    }

    fn parse_dictionary(&mut self) -> PdfResult<PdfValue> {
        self.position += 2; // skip <<
        let mut dictionary = pdf_objects::PdfDictionary::new();
        loop {
            self.skip_ws_and_comments();
            if self.current() == Some(b'>') && self.bytes.get(self.position + 1) == Some(&b'>') {
                self.position += 2;
                break;
            }
            if self.eof() {
                return Err(PdfError::Parse(
                    "unterminated dictionary in content stream".to_string(),
                ));
            }
            pay(entry_cost(dictionary.len()))?;
            let key = match self.parse_name()? {
                PdfValue::Name(name) => name,
                _ => unreachable!(),
            };
            pay(key.len() / size_of::<PdfValue>())?;
            let value = self.try_parse_operand()?.ok_or_else(|| {
                PdfError::Parse("unsupported dictionary value in content stream".to_string())
            })?;
            dictionary.insert(key, value);
        }
        Ok(PdfValue::Dictionary(dictionary))
    }

    /// Consume an inline image: after `BI` has been read as an operator,
    /// walk the key/value pairs, `ID`, the binary data, and `EI`, then
    /// hand back the complete run starting at `start` (the offset of the
    /// `B` in `BI`) through the `I` of `EI` inclusive. The caller keeps
    /// those bytes verbatim; re-encoding them is not possible, because
    /// only the image's own dictionary says how to read them.
    fn capture_inline_image(&mut self, start: usize) -> PdfResult<&'a [u8]> {
        let bytes = self.bytes;
        // Read key/value pairs until we hit the ID operator
        loop {
            self.skip_ws_and_comments();
            if self.eof() {
                return Err(PdfError::Parse("unterminated inline image".to_string()));
            }
            // Check for ID keyword (must be followed by single whitespace byte)
            if self.current() == Some(b'I')
                && self.bytes.get(self.position + 1) == Some(&b'D')
                && self
                    .bytes
                    .get(self.position + 2)
                    .map(|&byte| is_whitespace(byte))
                    .unwrap_or(false)
            {
                self.position += 3; // skip "ID" + one whitespace byte
                break;
            }
            // Otherwise consume a key/value pair (name + operand)
            if self.current() == Some(b'/') {
                let _ = self.parse_name()?;
                let _ = self.try_parse_operand()?;
            } else {
                // Skip unknown token
                self.position += 1;
            }
        }

        let data = self.position;

        // Now scan for EI preceded by whitespace
        // PDF spec: EI must be preceded by a whitespace byte and followed by
        // whitespace or EOF
        while self.position < self.bytes.len() {
            if self.bytes[self.position] == b'E'
                && self.bytes.get(self.position + 1) == Some(&b'I')
                && self.position > 0
                && is_whitespace(self.bytes[self.position - 1])
                && self
                    .bytes
                    .get(self.position + 2)
                    .map(|&byte| is_whitespace(byte) || is_delimiter(byte))
                    .unwrap_or(true)
            // EOF after EI is fine
            {
                // Between the data and its `EI` is a place like any other.
                let is_inside = |joint: &usize| {
                    let rest = bytes.get(*joint..self.position).unwrap_or_default();
                    (*joint > data || self.added.contains(joint) && *joint == data)
                        && !rest.iter().all(|byte| is_whitespace(*byte))
                };
                if self.joints.iter().any(is_inside) {
                    return Err(cut_in_two("an inline image"));
                }
                self.position += 2; // skip "EI"
                return Ok(&bytes[start..self.position]);
            }
            self.position += 1;
        }
        Err(PdfError::Parse(
            "unterminated inline image data".to_string(),
        ))
    }

    fn peek_keyword(&self, keyword: &str) -> bool {
        self.bytes
            .get(self.position..self.position + keyword.len())
            .map(|slice| slice == keyword.as_bytes())
            .unwrap_or(false)
    }
}

/// Pays for operators and operands, in sizes of a value.
fn pay(values: usize) -> PdfResult<()> {
    charge_values(values)
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0x00)
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn hex_digit(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

#[cfg(test)]
mod tests {
    use super::{PdfResult, parse_content_stream, parse_operations};
    use pdf_objects::{PdfString, PdfValue, serialize_value};

    #[test]
    fn parses_dictionary_operand_in_content_stream() {
        let stream = b"/Span <</MCID 0>> BDC\nBT\nET\nEMC\n";
        let parsed = parse_content_stream(stream).expect("should parse dictionary operand");
        let bdc = &parsed.operations[0];
        assert_eq!(bdc.operator, "BDC");
        assert_eq!(bdc.operands.len(), 2);
        assert!(matches!(&bdc.operands[1], PdfValue::Dictionary(_)));
    }

    #[test]
    fn inline_image_data_does_not_disturb_surrounding_operations() {
        let stream =
            b"BT\n(Hello) Tj\nET\nBI\n/W 1 /H 1 /CS /G /BPC 8\nID \xFF\nEI\nBT\n(World) Tj\nET\n";
        let parsed = parse_content_stream(stream).expect("should parse inline image");
        let operators: Vec<&str> = parsed
            .operations
            .iter()
            .map(|op| op.operator.as_str())
            .collect();
        assert!(operators.contains(&"Tj"));
        // The inline image is captured whole rather than dropped, so a
        // re-serialized page can still paint it.
        assert_eq!(operators.iter().filter(|&&op| op == "BI").count(), 1);
        // Both text-showing operations should survive
        let tj_count = operators.iter().filter(|&&op| op == "Tj").count();
        assert_eq!(tj_count, 2, "both Tj operators should be present");
    }

    #[test]
    fn inline_image_round_trips_as_an_opaque_operation() {
        let content =
            b"q 10 0 0 10 100 700 cm\nBI /W 2 /H 2 /CS /G /BPC 8 ID \x00\x40\x80\xff EI\nQ\n";
        let stream = parse_content_stream(content).unwrap();
        let bi: Vec<_> = stream
            .operations
            .iter()
            .filter(|op| op.operator == "BI")
            .collect();
        assert_eq!(bi.len(), 1);
        match &bi[0].operands[..] {
            [PdfValue::String(raw)] => {
                assert!(raw.0.starts_with(b"BI"));
                assert!(raw.0.ends_with(b"EI"));
                assert!(raw.0.windows(4).any(|w| w == b"\x00\x40\x80\xff"));
            }
            other => panic!("expected one raw operand, got {other:?}"),
        }
    }

    #[test]
    fn content_parser_round_trips_binary_literal_strings() {
        let encoded = serialize_value(&PdfValue::String(PdfString(vec![
            0x00, 0x01, 0x00, 0x02, 0x00, 0x20, 0x00, 0x43, 0xff,
        ])));
        let stream = format!("{encoded} Tj\n");
        let parsed = parse_content_stream(stream.as_bytes()).expect("content parsing should work");
        let operand = parsed
            .operations
            .first()
            .and_then(|operation| operation.operands.first())
            .expect("string operand should be present");
        assert_eq!(
            operand,
            &PdfValue::String(PdfString(vec![
                0x00, 0x01, 0x00, 0x02, 0x00, 0x20, 0x00, 0x43, 0xff,
            ]))
        );
    }

    #[test]
    fn a_name_matches_the_dictionary_key_with_the_same_bytes() {
        // The key of a resource comes from the object parser. Neither
        // spelling here is UTF-8, and the two are one name.
        let parsed = parse_content_stream(b"/T#E9 24 Tf\n/T\xE9 24 Tf\n/T#E8 24 Tf\n")
            .expect("should parse names");
        let names: Vec<_> = parsed
            .operations
            .iter()
            .map(|operation| operation.operands[0].as_name().unwrap())
            .collect();
        assert_eq!(names[0], pdf_objects::decode_name(b"T\xE9"));
        assert_eq!(names[0], names[1]);
        assert_ne!(names[0], names[2]);
        assert_eq!(serialize_value(&parsed.operations[0].operands[0]), "/T#E9");
    }

    /// ISO 32000-1 7.2.2 and 7.3.5, and for the `#` that is no escape what
    /// poppler, Ghostscript and pdf.js do.
    #[test]
    fn names_end_and_unescape_where_renderers_say() {
        let names = |content: &[u8]| -> Vec<String> {
            parse_content_stream(content)
                .expect("should parse")
                .operations
                .iter()
                .flat_map(|operation| &operation.operands)
                .map(|operand| operand.as_name().expect("a name").to_string())
                .collect()
        };
        assert_eq!(names(b"/A{B} gs /C}gs"), ["A", "C"]);
        assert_eq!(names(b"/A#42 gs /A#4a gs"), ["AB", "AJ"]);
        assert_eq!(names(b"/A#G1 gs /A#4 gs /A# gs"), ["A#G1", "A#4", "A#"]);
        assert_eq!(names(b"/A#+4 gs"), ["A#+4"]);
    }

    #[test]
    fn a_brace_is_an_operator_of_its_own() {
        let parsed = parse_content_stream(b"{(a) Tj}").expect("should parse");
        let operators: Vec<_> = parsed
            .operations
            .iter()
            .map(|operation| operation.operator.as_str())
            .collect();
        assert_eq!(operators, ["{", "Tj", "}"]);
    }

    /// The operators of `parts`, put together the way a page is.
    fn operators(parts: &[&str]) -> PdfResult<Vec<String>> {
        let (mut bytes, mut joints, mut added) = (Vec::new(), Vec::new(), Vec::new());
        for part in parts {
            if !bytes.is_empty() {
                joints.push(bytes.len());
            }
            bytes.extend_from_slice(part.as_bytes());
            if !part.ends_with(['\n', '\r']) {
                bytes.push(b'\n');
                added.push(bytes.len());
            }
        }
        let operations = parse_operations(&bytes, &joints, &added)?;
        Ok(operations
            .into_iter()
            .map(|operation| operation.operator)
            .collect())
    }

    #[test]
    fn a_part_can_end_between_any_two_tokens() {
        for parts in [
            &["q", "Q"][..],
            &["[(a) 5", "(b)] TJ"],
            &["(a)", "Tj"],
            &["/Span <</MCID", "0", ">> BDC"],
            &["(a) Tj % said\n", "(b) Tj"],
            &["(a) Tj % said\r", "(b) Tj"],
            &["(a) Tj % said", "\n(b) Tj"],
            &["(a) Tj % said", "", " \r(b) Tj"],
            &["(a) Tj % said", ""],
            &["BI /W 1", "/H 1 ID x EI"],
            &["BI /W 1 /H 1 ID x", " EI Q"],
            &["BI /W 1 /H 1 ID x EI", "Q"],
        ] {
            assert!(operators(parts).is_ok(), "{parts:?}");
        }
    }

    #[test]
    fn what_is_cut_in_two_for_certain_is_an_error() {
        for (parts, what) in [
            (&["(a", "b) Tj"][..], "a string"),
            (&["(a\n", "b) Tj"], "a string"),
            (&["(a\\", "103) Tj"], "a string"),
            (&["[(x) (a", "", "b)] TJ"], "a string"),
            (&["<41", "42> Tj"], "a string"),
            (&["q % said", "Q\nq"], "a comment"),
            (&["q % said", "", "Q"], "a comment"),
            (&["[1 % said", "2] 0 d"], "a comment"),
            (&["BI /W 2 /H 1 ID x", "y EI"], "an inline image"),
            (&["BI /W 2 /H 1 ID", "xy EI"], "an inline image"),
        ] {
            let error = operators(parts).expect_err("cut in two").to_string();
            assert!(error.contains(what), "{parts:?}: {error}");
        }
    }
}
