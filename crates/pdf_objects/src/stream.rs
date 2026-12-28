use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::error::{PdfError, PdfResult};
use crate::limits::{
    Limit, Output, ResourceLimits, charge, charge_decoded, for_page, left, part_of_page, within,
};
use crate::types::{PdfStream, PdfValue};

/// Compress `data` with FlateDecode (zlib / deflate) at the default
/// compression level. Used by the writer when re-emitting rewritten content
/// streams so the saved PDF does not bloat with plaintext content bytes.
pub fn flate_encode(data: &[u8]) -> PdfResult<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .map_err(|error| PdfError::Corrupt(format!("flate encode failed: {error}")))?;
    encoder
        .finish()
        .map_err(|error| PdfError::Corrupt(format!("flate encode finalize failed: {error}")))
}

/// The same for data that comes in parts.
pub(crate) struct FlateEncoder(ZlibEncoder<Vec<u8>>);

impl Default for FlateEncoder {
    fn default() -> Self {
        Self(ZlibEncoder::new(Vec::new(), Compression::default()))
    }
}

impl FlateEncoder {
    pub(crate) fn push(&mut self, data: &[u8]) {
        let written = self.0.write_all(data);
        written.expect("writing to memory does not fail");
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        self.0.finish().expect("writing to memory does not fail")
    }
}

/// How many filters a stream may chain. Two or three occur; each one more is
/// a pass over up to [`Limit::DecodedBytes`].
const MAX_FILTERS: usize = 16;

/// What setting a filter up costs in steps, before its first byte. A Form is
/// decoded each time it is drawn, and most are short.
const FILTER_STEPS: usize = 192;

/// Decodes a stream, paying for what each of its filters makes
/// ([`Limit::DecodedBytes`]). The last result says little about the work: 250
/// MB of spaces from a first filter are nothing after an `/ASCIIHexDecode`.
pub fn decode_stream(stream: &PdfStream) -> PdfResult<Vec<u8>> {
    part_of_page(|| decode_within(stream, Limit::DecodedBytes))
}

/// The same for the samples of an image, which count as such
/// ([`Limit::ImageBytes`]) and for each image by itself.
pub fn decode_samples(stream: &PdfStream) -> PdfResult<Vec<u8>> {
    within(&ResourceLimits::default(), || {
        for_page(|| decode_within(stream, Limit::ImageBytes))
    })
}

fn decode_within(stream: &PdfStream, kind: Limit) -> PdfResult<Vec<u8>> {
    let filter_names = normalize_filter_list(stream.dict.get("Filter"))?;
    if filter_names.len() > MAX_FILTERS {
        return Err(PdfError::Unsupported(format!(
            "stream chains more than {MAX_FILTERS} filters"
        )));
    }
    let decode_parms = stream.dict.get("DecodeParms");
    if filter_names.is_empty() {
        charge_decoded(kind, stream.data.len())?;
    }
    let mut decoded: Option<Vec<u8>> = None;
    for (index, filter_name) in filter_names.iter().enumerate() {
        let is_last = index + 1 == filter_names.len();
        charge(Limit::Steps, FILTER_STEPS)?;
        let data = decoded.as_deref().unwrap_or(&stream.data);
        let next = match filter_name.as_str() {
            // LZW needs `DecodeParms /EarlyChange`; every other filter ignores
            // DecodeParms here because predictors are applied after the chain.
            "LZWDecode" | "LZW" => {
                let early_change = if is_last {
                    lzw_early_change(decode_parms)?
                } else {
                    true
                };
                // Each code is a string to copy, and can stand for one byte.
                charge(Limit::Steps, data.len() / 4)?;
                lzw_decode(data, early_change, kind)?
            }
            // CCITT needs its DecodeParms and the stream dictionary: the
            // row count lives in /Rows when present and in the image's
            // /Height when it is not. It also has to be the last filter,
            // because it turns coded runs into pixels rather than bytes
            // another filter could read.
            "CCITTFaxDecode" | "CCF" => {
                if !is_last {
                    return Err(PdfError::Unsupported(
                        "CCITTFaxDecode must terminate the filter chain".to_string(),
                    ));
                }
                crate::ccitt::ccitt_decode(data, decode_parms, &stream.dict, kind)?
            }
            _ => apply_filter(filter_name, data, kind)?,
        };
        charge_decoded(kind, next.len())?;
        decoded = Some(next);
    }
    apply_predictor(
        decoded.unwrap_or_else(|| stream.data.to_vec()),
        decode_parms,
    )
}

/// Return the /Filter entry as an ordered list of filter names, whether
/// the source dictionary uses the single-name shorthand or the array
/// form. Empty list means no filters applied (raw data).
fn normalize_filter_list(value: Option<&PdfValue>) -> PdfResult<Vec<String>> {
    match value {
        None => Ok(Vec::new()),
        Some(PdfValue::Null) => Ok(Vec::new()),
        Some(PdfValue::Name(name)) => Ok(vec![name.clone()]),
        Some(PdfValue::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    PdfValue::Name(name) => names.push(name.clone()),
                    _ => {
                        return Err(PdfError::Corrupt(
                            "stream /Filter array contains a non-name entry".to_string(),
                        ));
                    }
                }
            }
            Ok(names)
        }
        Some(_) => Err(PdfError::Corrupt(
            "stream /Filter is neither a name nor an array of names".to_string(),
        )),
    }
}

fn apply_filter(filter: &str, data: &[u8], kind: Limit) -> PdfResult<Vec<u8>> {
    match filter {
        "FlateDecode" | "Fl" => inflate(data, kind),
        "ASCII85Decode" | "A85" => ascii85_decode(data, kind),
        "ASCIIHexDecode" | "AHx" => ascii_hex_decode(data, kind),
        "LZWDecode" | "LZW" => lzw_decode(data, true, kind),
        "RunLengthDecode" | "RL" => run_length_decode(data, kind),
        other => Err(PdfError::Unsupported(format!(
            "stream filter /{other} is not supported"
        ))),
    }
}

/// Read the `DecodeParms /EarlyChange` flag for an LZW stream. PDF
/// defaults to `1` when the entry is missing; `0` disables the
/// one-code-early width switch that TIFF-flavoured LZW implementations
/// use. Any other value is rejected as corrupt so we never silently
/// misalign on an unknown flag.
fn lzw_early_change(decode_parms: Option<&PdfValue>) -> PdfResult<bool> {
    let Some(value) = decode_parms else {
        return Ok(true);
    };
    let dict = match value {
        PdfValue::Dictionary(dict) => dict,
        PdfValue::Null => return Ok(true),
        PdfValue::Array(_) => {
            return Err(PdfError::Unsupported(
                "per-filter DecodeParms arrays are not supported".to_string(),
            ));
        }
        _ => {
            return Err(PdfError::Corrupt(
                "DecodeParms is not a dictionary".to_string(),
            ));
        }
    };
    match dict.get("EarlyChange").and_then(PdfValue::as_integer) {
        None => Ok(true),
        Some(1) => Ok(true),
        Some(0) => Ok(false),
        Some(other) => Err(PdfError::Corrupt(format!(
            "unsupported LZW EarlyChange value {other}"
        ))),
    }
}

fn inflate(data: &[u8], kind: Limit) -> PdfResult<Vec<u8>> {
    // One byte more than there may be, to hear whether there are more. The
    // caller pays for what it gets, and then that byte is an error.
    let limit = usize::try_from(left(kind))
        .unwrap_or(usize::MAX)
        .min(isize::MAX as usize - 1)
        + 1;
    let mut decoder = ZlibDecoder::new(data).take(limit as u64);
    let mut output = Vec::new();
    // Grown by a quarter and not doubled: an image can take most of the
    // memory there is, and doubling asks for as much again.
    loop {
        let length = output.len();
        // Most streams are short and come to less than this in one go.
        let least = data.len().saturating_mul(4).clamp(1 << 10, 1 << 16);
        output.reserve_exact((length / 4).max(least).min(limit - length + 1));
        let room = (output.capacity() - length) as u64;
        let read = decoder
            .by_ref()
            .take(room)
            .read_to_end(&mut output)
            .map_err(|error| {
                PdfError::Corrupt(format!("failed to decode flate stream: {error}"))
            })?;
        if (read as u64) < room {
            output.shrink_to_fit();
            return Ok(output);
        }
    }
}

/// Decode an LZW-encoded byte run (PDF § 7.4.4). Uses the TIFF-compatible
/// variable-width code flavour: 9–12-bit codes, 256 = CLEAR, 257 = EOD,
/// the literal dictionary seeds indices 0–255, and growth starts at 258.
/// `early_change` mirrors `DecodeParms /EarlyChange` — `true` (the PDF
/// default) switches to a wider code one entry before the dictionary is
/// fully populated at the current width.
fn lzw_decode(data: &[u8], early_change: bool, kind: Limit) -> PdfResult<Vec<u8>> {
    const CLEAR: u32 = 256;
    const EOD: u32 = 257;
    const MAX_WIDTH: u32 = 12;
    let width_threshold = |width: u32| {
        if early_change {
            (1u32 << width) - 1
        } else {
            1u32 << width
        }
    };

    let mut reader = BitReader::new(data);
    let mut dict: Vec<Vec<u8>> = Vec::with_capacity(1 << MAX_WIDTH);
    dict.extend((0..=u8::MAX).map(|byte| vec![byte]));
    dict.push(Vec::new()); // 256 — placeholder for CLEAR
    dict.push(Vec::new()); // 257 — placeholder for EOD
    let seeds = dict.len();

    let mut output = Output::new(kind);
    let mut code_width: u32 = 9;
    let mut previous: Option<Vec<u8>> = None;
    loop {
        let Some(code) = reader.read_bits(code_width) else {
            break;
        };
        if code == EOD {
            break;
        }
        if code == CLEAR {
            dict.truncate(seeds);
            code_width = 9;
            previous = None;
            continue;
        }
        let entry = if (code as usize) < dict.len() {
            let entry = dict[code as usize].clone();
            if entry.is_empty() {
                return Err(PdfError::Corrupt(format!(
                    "LZW code {code} references placeholder entry"
                )));
            }
            entry
        } else if code as usize == dict.len() {
            // Standard LZW K+K[0] special case: the code points at the
            // entry we are about to add, so reconstruct it from the
            // previous entry plus its own first byte.
            let prev = previous
                .clone()
                .ok_or_else(|| PdfError::Corrupt("LZW code out of sequence".to_string()))?;
            let first = *prev
                .first()
                .ok_or_else(|| PdfError::Corrupt("LZW previous entry was empty".to_string()))?;
            let mut entry = prev;
            entry.push(first);
            entry
        } else {
            return Err(PdfError::Corrupt(format!(
                "LZW code {code} outside dictionary"
            )));
        };
        output.push(&entry)?;
        if let Some(prev_entry) = previous.take() {
            let mut new_entry = prev_entry;
            new_entry.push(entry[0]);
            if dict.len() < (1 << MAX_WIDTH) {
                dict.push(new_entry);
            }
            // The encoder bumps width against `next_code` (the index of the
            // slot just filled, i.e. `dict.len()` here) AFTER the insert.
            // The decoder trails the encoder by one dictionary entry — the
            // push for code N happens while processing code N+1 — so the
            // decoder has to compare against `dict.len() + 1` to bump width
            // at the same boundary the encoder did.
            if (dict.len() as u32).saturating_add(1) >= width_threshold(code_width)
                && code_width < MAX_WIDTH
            {
                code_width += 1;
            }
        }
        previous = Some(entry);
    }
    Ok(output.finish())
}

/// MSB-first bit reader used by the LZW decoder. The PDF spec § 7.4.4.2
/// states codes are packed "with the high-order bit of each code
/// appearing first", so bytes are consumed from the front of the stream
/// and codes are shifted out from the top of an accumulating buffer.
/// When the backing data runs out mid-code, the remaining bits are
/// zero-padded — matching the encoder contract in § 7.4.4.3.
struct BitReader<'a> {
    data: &'a [u8],
    byte_index: usize,
    bit_buffer: u32,
    bit_count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            byte_index: 0,
            bit_buffer: 0,
            bit_count: 0,
        }
    }

    fn read_bits(&mut self, width: u32) -> Option<u32> {
        while self.bit_count < width {
            if self.byte_index >= self.data.len() {
                if self.bit_count == 0 {
                    return None;
                }
                // Pad with zero bits to flush the final partial code.
                let pad = width - self.bit_count;
                self.bit_buffer <<= pad;
                let mask = (1u32 << width) - 1;
                let code = self.bit_buffer & mask;
                self.bit_count = 0;
                self.bit_buffer = 0;
                return Some(code);
            }
            self.bit_buffer = (self.bit_buffer << 8) | u32::from(self.data[self.byte_index]);
            self.byte_index += 1;
            self.bit_count += 8;
        }
        self.bit_count -= width;
        let mask = (1u32 << width) - 1;
        let code = (self.bit_buffer >> self.bit_count) & mask;
        self.bit_buffer &= (1u32 << self.bit_count) - 1;
        Some(code)
    }
}

/// Decode an ASCII85-encoded byte run (PDF § 7.4.3). Whitespace is
/// ignored, `z` expands to four zero bytes, and `~>` terminates the
/// stream; a short final group is padded with `u` and the decoded
/// tail is truncated accordingly.
fn ascii85_decode(data: &[u8], kind: Limit) -> PdfResult<Vec<u8>> {
    let mut output = Output::new(kind);
    let mut group = [0u8; 5];
    let mut group_len = 0usize;

    for &byte in data {
        if byte == b'~' {
            break; // `~>` EOD marker; the `>` is allowed to follow or be absent.
        }
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C) {
            continue;
        }
        if byte == b'z' {
            if group_len != 0 {
                return Err(PdfError::Corrupt(
                    "ASCII85 'z' shortcut inside a partial group".to_string(),
                ));
            }
            output.push(&[0u8; 4])?;
            continue;
        }
        if !(b'!'..=b'u').contains(&byte) {
            return Err(PdfError::Corrupt(format!(
                "invalid ASCII85 byte 0x{byte:02X}"
            )));
        }
        group[group_len] = byte - b'!';
        group_len += 1;
        if group_len == 5 {
            let value = (group[0] as u64) * 85u64.pow(4)
                + (group[1] as u64) * 85u64.pow(3)
                + (group[2] as u64) * 85u64.pow(2)
                + (group[3] as u64) * 85
                + (group[4] as u64);
            if value > u32::MAX as u64 {
                return Err(PdfError::Corrupt(
                    "ASCII85 group value exceeds 32 bits".to_string(),
                ));
            }
            output.push(&(value as u32).to_be_bytes())?;
            group_len = 0;
        }
    }

    if group_len > 0 {
        if group_len == 1 {
            return Err(PdfError::Corrupt(
                "ASCII85 final group contains a single byte".to_string(),
            ));
        }
        // Pad with the max digit so truncating yields the right tail.
        for entry in group.iter_mut().skip(group_len) {
            *entry = 84;
        }
        let value = (group[0] as u64) * 85u64.pow(4)
            + (group[1] as u64) * 85u64.pow(3)
            + (group[2] as u64) * 85u64.pow(2)
            + (group[3] as u64) * 85
            + (group[4] as u64);
        let bytes = (value as u32).to_be_bytes();
        output.push(&bytes[..group_len - 1])?;
    }

    Ok(output.finish())
}

/// Decode an ASCIIHex-encoded byte run (PDF § 7.4.2). Whitespace is
/// ignored, `>` terminates the stream, and a trailing odd nibble is
/// treated as if followed by `0`.
fn ascii_hex_decode(data: &[u8], kind: Limit) -> PdfResult<Vec<u8>> {
    let mut output = Output::new(kind);
    let mut high: Option<u8> = None;
    for &byte in data {
        if byte == b'>' {
            break;
        }
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C) {
            continue;
        }
        let nibble = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => {
                return Err(PdfError::Corrupt(format!(
                    "invalid ASCIIHex byte 0x{byte:02X}"
                )));
            }
        };
        match high.take() {
            None => high = Some(nibble),
            Some(h) => output.push(&[(h << 4) | nibble])?,
        }
    }
    if let Some(h) = high {
        output.push(&[h << 4])?;
    }
    Ok(output.finish())
}

/// Decode a RunLengthDecode byte run (PDF § 7.4.5). Each control byte `L`
/// either introduces a literal run (`0..=127` → copy `L+1` bytes), a
/// repeated byte (`129..=255` → repeat the next byte `257-L` times), or
/// the end-of-data marker (`128`). A stream that ends before the EOD
/// marker is accepted — some producers omit it — but truncated literal
/// or repeat runs are treated as corruption.
fn run_length_decode(data: &[u8], kind: Limit) -> PdfResult<Vec<u8>> {
    let mut output = Output::new(kind);
    let mut index = 0usize;
    while index < data.len() {
        let length_byte = data[index];
        index += 1;
        if length_byte == 128 {
            return Ok(output.finish());
        }
        if length_byte < 128 {
            let run_len = usize::from(length_byte) + 1;
            let end = index
                .checked_add(run_len)
                .ok_or_else(|| PdfError::Corrupt("RunLengthDecode index overflow".to_string()))?;
            if end > data.len() {
                return Err(PdfError::Corrupt(
                    "RunLengthDecode literal run runs past end of stream".to_string(),
                ));
            }
            output.push(&data[index..end])?;
            index = end;
        } else {
            let repeat = 257usize - usize::from(length_byte);
            if index >= data.len() {
                return Err(PdfError::Corrupt(
                    "RunLengthDecode repeat run is missing its payload byte".to_string(),
                ));
            }
            let byte = data[index];
            index += 1;
            output.repeat(byte, repeat)?;
        }
    }
    Ok(output.finish())
}

fn apply_predictor(data: Vec<u8>, decode_parms: Option<&PdfValue>) -> PdfResult<Vec<u8>> {
    let parms = match decode_parms {
        None => return Ok(data),
        Some(PdfValue::Dictionary(dict)) => dict,
        Some(PdfValue::Null) => return Ok(data),
        Some(PdfValue::Array(_)) => {
            // Per-filter DecodeParms arrays are legal when multiple filters are
            // chained. We only support a single FlateDecode filter today so any
            // array-valued DecodeParms is unexpected.
            return Err(PdfError::Unsupported(
                "per-filter DecodeParms arrays are not supported".to_string(),
            ));
        }
        Some(_) => {
            return Err(PdfError::Corrupt(
                "DecodeParms is not a dictionary".to_string(),
            ));
        }
    };

    let predictor = parms
        .get("Predictor")
        .and_then(PdfValue::as_integer)
        .unwrap_or(1);
    match predictor {
        1 => Ok(data),
        2 => tiff_predictor_decode(data, parms),
        10..=15 => png_predictor_decode(data, parms),
        other => Err(PdfError::Unsupported(format!(
            "predictor {other} is not supported"
        ))),
    }
}

/// Undone in place, like the other predictor: an image can be as large as the
/// limits allow, and a second copy of it is not needed.
fn tiff_predictor_decode(
    mut data: Vec<u8>,
    parms: &crate::types::PdfDictionary,
) -> PdfResult<Vec<u8>> {
    let columns = parms
        .get("Columns")
        .and_then(PdfValue::as_integer)
        .unwrap_or(1);
    let colors = parms
        .get("Colors")
        .and_then(PdfValue::as_integer)
        .unwrap_or(1);
    let bits_per_component = parms
        .get("BitsPerComponent")
        .and_then(PdfValue::as_integer)
        .unwrap_or(8);

    if bits_per_component != 8 {
        return Err(PdfError::Unsupported(format!(
            "TIFF predictor with BitsPerComponent {bits_per_component} is not supported"
        )));
    }
    if columns <= 0 || colors <= 0 {
        return Err(PdfError::Corrupt(
            "TIFF predictor Columns/Colors must be positive".to_string(),
        ));
    }
    // As in the PNG predictor: a hostile product must not wrap, to 0 least of
    // all. A saturated stride is longer than any data and fails the check.
    let colors = usize::try_from(colors).unwrap_or(usize::MAX);
    let row_stride = usize::try_from(columns)
        .unwrap_or(usize::MAX)
        .saturating_mul(colors);
    if data.len() % row_stride != 0 {
        return Err(PdfError::Corrupt(format!(
            "TIFF predictor row length mismatch: data={} stride={row_stride}",
            data.len()
        )));
    }
    for row in data.chunks_exact_mut(row_stride) {
        // The first pixel in a row is stored as it is.
        for index in colors..row.len() {
            row[index] = row[index].wrapping_add(row[index - colors]);
        }
    }
    Ok(data)
}

fn png_predictor_decode(
    mut data: Vec<u8>,
    parms: &crate::types::PdfDictionary,
) -> PdfResult<Vec<u8>> {
    let columns = parms
        .get("Columns")
        .and_then(PdfValue::as_integer)
        .unwrap_or(1);
    let colors = parms
        .get("Colors")
        .and_then(PdfValue::as_integer)
        .unwrap_or(1);
    let bits_per_component = parms
        .get("BitsPerComponent")
        .and_then(PdfValue::as_integer)
        .unwrap_or(8);

    if !matches!(bits_per_component, 1 | 2 | 4 | 8 | 16) {
        return Err(PdfError::Corrupt(format!(
            "PNG predictor BitsPerComponent {bits_per_component} is not a legal value"
        )));
    }
    if columns <= 0 || colors <= 0 {
        return Err(PdfError::Corrupt(
            "PNG predictor Columns/Colors must be positive".to_string(),
        ));
    }
    // Rows are packed MSB-first and padded to a byte boundary, so below
    // 8 bpc a pixel is narrower than a byte: the row shrinks and the
    // left neighbour moves closer. At 8 bpc these are the byte-per-
    // component lengths the predictor started with.
    //
    // The lengths are computed in u64 so a hostile /Columns cannot wrap
    // the product on a 32-bit target (wasm32); a saturated length fails
    // the row-length check below instead of addressing the wrong bytes.
    let bits_per_pixel = (colors as u64).saturating_mul(bits_per_component as u64);
    let bytes_per_pixel = usize::try_from(bits_per_pixel.div_ceil(8))
        .unwrap_or(usize::MAX)
        .max(1);
    let row_bits = (columns as u64).saturating_mul(bits_per_pixel);
    let row_data_len = usize::try_from(row_bits.div_ceil(8)).unwrap_or(usize::MAX);
    // Plus the leading filter byte.
    let Some(row_stride) = row_data_len.checked_add(1) else {
        return Err(PdfError::Corrupt(
            "PNG predictor row is wider than this target can address".to_string(),
        ));
    };

    if data.len() % row_stride != 0 {
        return Err(PdfError::Corrupt(format!(
            "PNG predictor row length mismatch: data={} stride={row_stride}",
            data.len()
        )));
    }
    let row_count = data.len() / row_stride;
    for row in 0..row_count {
        // A row moves down by the filter bytes of those up to it, so what it
        // is written over has been read.
        let read = row * row_stride + 1;
        let write = row * row_data_len;
        let filter = data[read - 1];
        if filter > 4 {
            return Err(PdfError::Corrupt(format!(
                "unknown PNG row filter type {filter}"
            )));
        }
        for index in 0..row_data_len {
            let at = write + index;
            let has_left = index >= bytes_per_pixel;
            let left = if has_left {
                data[at - bytes_per_pixel]
            } else {
                0
            };
            let up = if row > 0 { data[at - row_data_len] } else { 0 };
            let predicted = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                _ => {
                    let up_left = if has_left && row > 0 {
                        data[at - row_data_len - bytes_per_pixel]
                    } else {
                        0
                    };
                    paeth(left, up, up_left)
                }
            };
            data[at] = data[read + index].wrapping_add(predicted);
        }
    }
    data.truncate(row_count * row_data_len);
    Ok(data)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::measured;
    use crate::types::{PdfDictionary, PdfStream, PdfValue};
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn make_stream(dict: PdfDictionary, data: Vec<u8>) -> PdfStream {
        PdfStream {
            dict,
            data: data.into(),
        }
    }

    /// 40 spaces after the first filter and nothing after the second.
    #[test]
    fn every_filter_of_a_chain_is_counted() {
        let dict = std::collections::BTreeMap::from([(
            "Filter".to_string(),
            PdfValue::Array(vec![
                PdfValue::Name("FlateDecode".to_string()),
                PdfValue::Name("ASCIIHexDecode".to_string()),
            ]),
        )]);
        let data = super::flate_encode(&[b' '; 40]).unwrap();
        let stream = make_stream(dict, data);
        for (allowed, accepted) in [(40, true), (39, false)] {
            let limits = ResourceLimits {
                decoded_bytes: allowed,
                ..ResourceLimits::default()
            };
            let (decoded, most) = measured(&limits, || decode_stream(&stream));
            assert_eq!(decoded.is_ok(), accepted, "{allowed}");
            assert_eq!(most.decoded_bytes, 40);
        }
    }

    #[test]
    fn passthrough_when_no_filter() {
        let dict = PdfDictionary::new();
        let stream = make_stream(dict, vec![1, 2, 3]);
        assert_eq!(decode_stream(&stream).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn inflates_flate_decode() {
        let raw = b"hello world";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
        let stream = make_stream(dict, compressed);
        assert_eq!(decode_stream(&stream).unwrap(), raw.to_vec());
    }

    #[test]
    fn applies_png_up_predictor() {
        // Original 2 rows of 4 bytes each.
        let original: [u8; 8] = [10, 20, 30, 40, 15, 22, 33, 44];

        // Encode with filter type 2 (Up) on row 2, type 0 on row 1.
        let mut encoded = Vec::new();
        encoded.push(0); // row 0: None
        encoded.extend_from_slice(&original[0..4]);
        encoded.push(2); // row 1: Up
        let diff: Vec<u8> = original[4..8]
            .iter()
            .zip(original[0..4].iter())
            .map(|(v, up)| v.wrapping_sub(*up))
            .collect();
        encoded.extend_from_slice(&diff);

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&encoded).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
        let mut parms = PdfDictionary::new();
        parms.insert("Predictor".to_string(), PdfValue::Integer(12));
        parms.insert("Columns".to_string(), PdfValue::Integer(4));
        dict.insert("DecodeParms".to_string(), PdfValue::Dictionary(parms));

        let stream = make_stream(dict, compressed);
        let decoded = decode_stream(&stream).expect("decode");
        assert_eq!(decoded, original.to_vec());
    }

    #[test]
    fn applies_tiff_predictor() {
        // Original 2 rows of 4 bytes each, 1 color, 8 bits per component.
        let original: [u8; 8] = [10, 20, 30, 40, 15, 22, 33, 44];

        // TIFF predictor encodes each row independently: first byte as-is,
        // subsequent bytes as (current - previous). No filter byte prefix.
        let mut encoded = Vec::new();
        for row in original.chunks(4) {
            encoded.push(row[0]);
            for index in 1..row.len() {
                encoded.push(row[index].wrapping_sub(row[index - 1]));
            }
        }

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&encoded).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
        let mut parms = PdfDictionary::new();
        parms.insert("Predictor".to_string(), PdfValue::Integer(2));
        parms.insert("Columns".to_string(), PdfValue::Integer(4));
        dict.insert("DecodeParms".to_string(), PdfValue::Dictionary(parms));

        let stream = make_stream(dict, compressed);
        let decoded = decode_stream(&stream).expect("decode");
        assert_eq!(decoded, original.to_vec());
    }

    fn predictor_parms(predictor: i64, colors: i64, bits: i64, columns: i64) -> PdfValue {
        let mut parms = PdfDictionary::new();
        parms.insert("Predictor".to_string(), PdfValue::Integer(predictor));
        parms.insert("Colors".to_string(), PdfValue::Integer(colors));
        parms.insert("BitsPerComponent".to_string(), PdfValue::Integer(bits));
        parms.insert("Columns".to_string(), PdfValue::Integer(columns));
        PdfValue::Dictionary(parms)
    }

    #[test]
    fn a_predictor_row_wider_than_the_address_space_is_corrupt() {
        // 2^32 * 2^32 wraps to a stride of 0, and dividing by it panicked.
        let wide = 1i64 << 32;
        for predictor in [2, 12] {
            for (colors, columns) in [(wide, wide), (i64::MAX, 2), (-1, 4), (4, -1)] {
                let parms = predictor_parms(predictor, colors, 8, columns);
                let error = apply_predictor(vec![1, 2, 3, 4], Some(&parms)).unwrap_err();
                assert!(matches!(error, PdfError::Corrupt(_)), "{error}");
            }
        }
    }

    #[test]
    fn png_predictor_sub_byte_gray1() {
        // 10 columns, 1 colour, 1 bpc: 2 data bytes per row (the last
        // row byte is padding) plus the type byte. Row 1 uses Up
        // filtering against row 0.
        let raw_rows: [[u8; 2]; 2] = [[0b1010_1010, 0b1100_0000], [0b0101_0101, 0b0100_0000]];
        let mut data = Vec::new();
        data.push(0x00); // None
        data.extend_from_slice(&raw_rows[0]);
        data.push(0x02); // Up
        let up: Vec<u8> = raw_rows[1]
            .iter()
            .zip(raw_rows[0].iter())
            .map(|(cur, prev)| cur.wrapping_sub(*prev))
            .collect();
        data.extend_from_slice(&up);

        let parms = predictor_parms(15, 1, 1, 10);
        let decoded = apply_predictor(data, Some(&parms)).expect("1 bpc predictor");
        assert_eq!(
            decoded,
            vec![0b1010_1010, 0b1100_0000, 0b0101_0101, 0b0100_0000]
        );
    }

    #[test]
    fn png_predictor_sub_byte_rgb4_left_neighbour_is_two_bytes_back() {
        // 4 columns, 3 colours, 4 bpc: 12 bits per pixel, so the left
        // neighbour sits ceil(12 / 8) = 2 bytes back and a row is
        // ceil(4 * 12 / 8) = 6 bytes. Reading the distance as `colors`
        // (3, the 8 bpc answer) decodes to different bytes.
        let raw: [u8; 6] = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC];
        let mut data = vec![0x01]; // Sub
        for (index, byte) in raw.iter().enumerate() {
            let left = if index >= 2 { raw[index - 2] } else { 0 };
            data.push(byte.wrapping_sub(left));
        }

        let parms = predictor_parms(15, 3, 4, 4);
        let decoded = apply_predictor(data, Some(&parms)).expect("4 bpc predictor");
        assert_eq!(decoded, raw.to_vec());
    }

    #[test]
    fn png_predictor_illegal_bit_depth_is_corrupt() {
        // 3 is not a legal /BitsPerComponent anywhere in PDF, so the
        // stream is malformed rather than merely outside our subset.
        let parms = predictor_parms(15, 1, 3, 4);
        match apply_predictor(vec![0x00, 0x00, 0x00], Some(&parms)) {
            Err(PdfError::Corrupt(msg)) => assert!(msg.contains("BitsPerComponent"), "got: {msg}"),
            other => panic!("expected Corrupt, got: {other:?}"),
        }
    }

    #[test]
    fn tiff_predictor_at_one_bit_stays_unsupported() {
        // Sub-byte TIFF prediction differs from the byte-wise rule (it
        // subtracts the previous sample, not the previous byte), and no
        // real file has been seen carrying it.
        let parms = predictor_parms(2, 1, 1, 10);
        match apply_predictor(vec![0xAA, 0xC0], Some(&parms)) {
            Err(PdfError::Unsupported(msg)) => {
                assert!(msg.contains("TIFF predictor"), "got: {msg}")
            }
            other => panic!("expected Unsupported, got: {other:?}"),
        }
    }

    #[test]
    fn decodes_ascii85_full_group() {
        // Full 4-byte group "Man " → ASCII85 "9jqo^".
        let encoded = b"9jqo^~>".to_vec();
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("ASCII85Decode".into()));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), b"Man ".to_vec());
    }

    #[test]
    fn decodes_ascii85_z_shortcut() {
        let encoded = b"z~>".to_vec();
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("ASCII85Decode".into()));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), vec![0, 0, 0, 0]);
    }

    #[test]
    fn decodes_filter_chain_ascii85_then_flate() {
        // Encode plaintext with FlateDecode first, then ASCII85 wrap. The
        // order the filter list uses is the DECODE order, so reading the
        // stream applies ASCII85 first and FlateDecode second — the same
        // order we use to produce the bytes in reverse.
        let plaintext = b"PdfStreamFilterChainTest".to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&plaintext).unwrap();
        let flate_bytes = encoder.finish().unwrap();

        // ASCII85 encode the FlateDecode payload.
        let mut ascii85 = String::new();
        for chunk in flate_bytes.chunks(4) {
            let mut buf = [0u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            let value = u32::from_be_bytes(buf);
            if chunk.len() == 4 && value == 0 {
                ascii85.push('z');
                continue;
            }
            let mut digits = [0u8; 5];
            let mut v = value as u64;
            for i in (0..5).rev() {
                digits[i] = (v % 85) as u8 + b'!';
                v /= 85;
            }
            let take = chunk.len() + 1;
            for &digit in &digits[..take] {
                ascii85.push(digit as char);
            }
        }
        ascii85.push_str("~>");

        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Array(vec![
                PdfValue::Name("ASCII85Decode".into()),
                PdfValue::Name("FlateDecode".into()),
            ]),
        );
        let stream = make_stream(dict, ascii85.into_bytes());
        assert_eq!(decode_stream(&stream).unwrap(), plaintext);
    }

    #[test]
    fn decodes_ascii_hex() {
        let encoded = b"48656C6C6F>".to_vec();
        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("ASCIIHexDecode".into()),
        );
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), b"Hello".to_vec());
    }

    #[test]
    fn rejects_unsupported_predictor() {
        let mut dict = PdfDictionary::new();
        let mut parms = PdfDictionary::new();
        parms.insert("Predictor".to_string(), PdfValue::Integer(3));
        dict.insert("DecodeParms".to_string(), PdfValue::Dictionary(parms));
        let stream = make_stream(dict, vec![0, 0, 0, 0]);
        match decode_stream(&stream) {
            Err(PdfError::Unsupported(msg)) => {
                assert!(msg.contains("predictor"), "got: {msg}")
            }
            other => panic!("expected Unsupported, got: {other:?}"),
        }
    }

    /// Encode `input` with the TIFF-compatible LZW variant used by PDF
    /// (9–12-bit codes, 256 = CLEAR, 257 = EOD). `early_change` mirrors
    /// `DecodeParms /EarlyChange`: `true` switches width one code earlier.
    fn encode_lzw(input: &[u8], early_change: bool) -> Vec<u8> {
        use std::collections::HashMap;

        let mut out: Vec<u8> = Vec::new();
        let mut bit_buffer: u64 = 0;
        let mut bit_count: u32 = 0;
        let flush_code = |code: u32,
                          width: u32,
                          bit_buffer: &mut u64,
                          bit_count: &mut u32,
                          out: &mut Vec<u8>| {
            *bit_buffer = (*bit_buffer << width) | u64::from(code);
            *bit_count += width;
            while *bit_count >= 8 {
                *bit_count -= 8;
                out.push(((*bit_buffer >> *bit_count) & 0xFF) as u8);
                *bit_buffer &= (1u64 << *bit_count) - 1;
            }
        };

        // Start every stream with CLEAR.
        flush_code(256, 9, &mut bit_buffer, &mut bit_count, &mut out);

        let mut dict: HashMap<Vec<u8>, u32> = HashMap::new();
        for b in 0u32..256 {
            dict.insert(vec![b as u8], b);
        }
        let mut next_code: u32 = 258;
        let mut code_width: u32 = 9;

        let mut buffer: Vec<u8> = Vec::new();
        for &byte in input {
            let mut extended = buffer.clone();
            extended.push(byte);
            if dict.contains_key(&extended) {
                buffer = extended;
            } else {
                let code = dict[&buffer];
                flush_code(code, code_width, &mut bit_buffer, &mut bit_count, &mut out);
                dict.insert(extended, next_code);
                next_code += 1;
                let threshold = if early_change {
                    (1u32 << code_width) - 1
                } else {
                    1u32 << code_width
                };
                if next_code >= threshold && code_width < 12 {
                    code_width += 1;
                }
                buffer = vec![byte];
            }
        }
        if !buffer.is_empty() {
            let code = dict[&buffer];
            flush_code(code, code_width, &mut bit_buffer, &mut bit_count, &mut out);
        }
        flush_code(257, code_width, &mut bit_buffer, &mut bit_count, &mut out);
        if bit_count > 0 {
            out.push(((bit_buffer << (8 - bit_count)) & 0xFF) as u8);
        }
        out
    }

    #[test]
    fn decodes_lzw_spec_example() {
        // PDF 1.7 spec § 7.4.4.3, Annex A.3: "-----A---B" encodes to the
        // 8 nine-bit codes 256, 45, 258, 258, 65, 259, 66, 257, which pack
        // MSB-first into these nine bytes.
        let data = vec![0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let stream = make_stream(dict, data);
        assert_eq!(decode_stream(&stream).unwrap(), b"-----A---B".to_vec());
    }

    #[test]
    fn decodes_lzw_roundtrip_default_early_change() {
        let plaintext = b"the quick brown fox jumps over the lazy dog".to_vec();
        let encoded = encode_lzw(&plaintext, true);
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), plaintext);
    }

    #[test]
    fn decodes_lzw_roundtrip_early_change_zero() {
        let plaintext = b"the quick brown fox jumps over the lazy dog".to_vec();
        let encoded = encode_lzw(&plaintext, false);
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let mut parms = PdfDictionary::new();
        parms.insert("EarlyChange".to_string(), PdfValue::Integer(0));
        dict.insert("DecodeParms".to_string(), PdfValue::Dictionary(parms));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), plaintext);
    }

    #[test]
    fn decodes_lzw_with_tiff_predictor() {
        // Original 2 rows × 4 bytes, 1 colour, 8 bits per component.
        // TIFF predictor leaves the first byte per row as-is and stores
        // the rest as delta from the previous byte. The LZW filter sits
        // on top: it compresses the predictor-encoded bytes.
        let original: [u8; 8] = [10, 20, 30, 40, 15, 22, 33, 44];
        let mut predictor_encoded = Vec::new();
        for row in original.chunks(4) {
            predictor_encoded.push(row[0]);
            for index in 1..row.len() {
                predictor_encoded.push(row[index].wrapping_sub(row[index - 1]));
            }
        }
        let lzw_bytes = encode_lzw(&predictor_encoded, true);
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let mut parms = PdfDictionary::new();
        parms.insert("Predictor".to_string(), PdfValue::Integer(2));
        parms.insert("Columns".to_string(), PdfValue::Integer(4));
        dict.insert("DecodeParms".to_string(), PdfValue::Dictionary(parms));
        let stream = make_stream(dict, lzw_bytes);
        assert_eq!(decode_stream(&stream).unwrap(), original.to_vec());
    }

    #[test]
    fn decodes_lzw_exercises_code_width_transitions() {
        // Build an input long enough to force the dictionary past 511
        // entries so the decoder exercises the 9→10 and 10→11 bit width
        // transitions. ~1200 unique trigrams from a pangram-ish repeat
        // suffices.
        let mut plaintext = Vec::new();
        for i in 0u16..1200 {
            plaintext.push(b'a' + (i % 26) as u8);
            plaintext.push(b'A' + (i % 26) as u8);
            plaintext.push(b'0' + (i % 10) as u8);
        }
        let encoded = encode_lzw(&plaintext, true);
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), plaintext);
    }

    #[test]
    fn decodes_run_length_literal_runs() {
        // Length byte 2 means "copy next 3 bytes literally". EOD = 128.
        let encoded = vec![2, b'A', b'B', b'C', 128];
        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("RunLengthDecode".into()),
        );
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), b"ABC".to_vec());
    }

    #[test]
    fn decodes_run_length_repeat_runs() {
        // Length byte 0xFF (255) means "repeat next byte (257-255)=2 times".
        let encoded = vec![0xFF, b'Z', 128];
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("RL".into()));
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), b"ZZ".to_vec());
    }

    #[test]
    fn decodes_run_length_mixed_runs_without_eod() {
        // "ABBBCD" packed as literal A, repeat B x3, literal CD. No trailing
        // EOD byte — some producers omit it and we treat that as end of
        // stream rather than corruption.
        let encoded = vec![0, b'A', 0xFE, b'B', 1, b'C', b'D'];
        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("RunLengthDecode".into()),
        );
        let stream = make_stream(dict, encoded);
        assert_eq!(decode_stream(&stream).unwrap(), b"ABBBCD".to_vec());
    }

    #[test]
    fn decodes_filter_chain_run_length_then_flate() {
        // Flate-compress a plaintext, then wrap the Flate bytes as a pure
        // literal RunLengthDecode stream. Decoding has to run RL first and
        // then Flate on the recovered payload — guarding the dispatch
        // order inside `decode_stream`.
        let plaintext = b"RunLengthInsideAFilterChain".to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&plaintext).unwrap();
        let flate_bytes = encoder.finish().unwrap();

        // Encode `flate_bytes` as RunLengthDecode using only literal runs
        // of up to 128 bytes followed by the 128 EOD marker.
        let mut rl_bytes = Vec::new();
        let mut offset = 0usize;
        while offset < flate_bytes.len() {
            let run_len = (flate_bytes.len() - offset).min(128);
            rl_bytes.push((run_len - 1) as u8);
            rl_bytes.extend_from_slice(&flate_bytes[offset..offset + run_len]);
            offset += run_len;
        }
        rl_bytes.push(128);

        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Array(vec![
                PdfValue::Name("RunLengthDecode".into()),
                PdfValue::Name("FlateDecode".into()),
            ]),
        );
        let stream = make_stream(dict, rl_bytes);
        assert_eq!(decode_stream(&stream).unwrap(), plaintext);
    }

    #[test]
    fn rejects_run_length_truncated_literal_run() {
        // Length byte 3 claims 4 bytes of literal but only 2 follow.
        let encoded = vec![3, b'A', b'B'];
        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("RunLengthDecode".into()),
        );
        let stream = make_stream(dict, encoded);
        let err = decode_stream(&stream).unwrap_err();
        assert!(matches!(err, PdfError::Corrupt(_)), "got: {err:?}");
    }

    #[test]
    fn rejects_run_length_truncated_repeat_run() {
        // Length byte 200 implies a repeat with a payload byte, but the
        // payload is missing (stream ends immediately after the length).
        let encoded = vec![200];
        let mut dict = PdfDictionary::new();
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("RunLengthDecode".into()),
        );
        let stream = make_stream(dict, encoded);
        let err = decode_stream(&stream).unwrap_err();
        assert!(matches!(err, PdfError::Corrupt(_)), "got: {err:?}");
    }

    #[test]
    fn rejects_lzw_out_of_range_code() {
        // Single 9-bit code 0x1FF (= 511) after a CLEAR is outside the
        // still-256-entry dictionary and not equal to `next_code` yet,
        // so the decoder must refuse rather than silently emit.
        let mut out: Vec<u8> = Vec::new();
        let mut bit_buffer: u64 = 0;
        let mut bit_count: u32 = 0;
        let mut push = |code: u32, width: u32| {
            bit_buffer = (bit_buffer << width) | u64::from(code);
            bit_count += width;
            while bit_count >= 8 {
                bit_count -= 8;
                out.push(((bit_buffer >> bit_count) & 0xFF) as u8);
                bit_buffer &= (1u64 << bit_count) - 1;
            }
        };
        push(256, 9); // CLEAR
        push(511, 9); // invalid
        if bit_count > 0 {
            out.push(((bit_buffer << (8 - bit_count)) & 0xFF) as u8);
        }
        let mut dict = PdfDictionary::new();
        dict.insert("Filter".to_string(), PdfValue::Name("LZWDecode".into()));
        let stream = make_stream(dict, out);
        let err = decode_stream(&stream).unwrap_err();
        assert!(matches!(err, PdfError::Corrupt(_)), "got: {err:?}");
    }
}
