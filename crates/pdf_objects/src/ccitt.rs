//! CCITTFaxDecode (PDF 32000-1 7.4.6) on top of `hayro-ccitt`.
//!
//! The decoder itself is the dependency, not this module: 2D reference
//! line tracking is where a hand-rolled implementation produces pixels
//! that look plausible and are wrong, which in a redaction engine means
//! masking the wrong region. What lives here is the PDF half of the
//! problem: reading `DecodeParms` per Table 11, deciding the row count,
//! packing the pixels back into the 1 bpc rows the mask path expects,
//! and reporting every failure as `Unsupported` so a bad fax stream
//! falls back to whole-invocation removal instead of aborting the apply.

use hayro_ccitt::{DecodeSettings, Decoder, DecoderContext, EncodingMode};

use crate::error::{PdfError, PdfResult};
use crate::limits::{Limit, charge, grow, left};
use crate::types::{PdfDictionary, PdfValue};

/// `/Columns` default from ISO 32000-1 Table 11: the scanline width of a
/// standard fax page.
const DEFAULT_COLUMNS: i64 = 1728;

/// Ceiling on the output buffer reserved before decoding proves the data
/// exists (1 MiB, which already holds a 1728 x 4800 fax page). The size
/// the dictionary announces is untrusted; `limit` still
/// bounds what the decode may actually produce.
const MAX_EAGER_ALLOCATION: usize = 1024 * 1024;

/// Decode a CCITT G4 / G3 1D / G3 2D stream to packed 1 bpc samples,
/// MSB first, each row padded to a byte boundary. Row count comes from
/// DecodeParms /Rows when positive, else from the stream dict /Height,
/// and both dimensions must agree with the /Width and /Height the image
/// dictionary announces when it has them. All failures are Unsupported,
/// never Corrupt: a fax stream this module cannot decode into the image
/// it belongs to must route into the image fallback policy, not abort
/// the apply. The exception is an image larger than `limit`, which is refused
/// like every other.
pub(crate) fn ccitt_decode(
    data: &[u8],
    decode_parms: Option<&PdfValue>,
    stream_dict: &PdfDictionary,
    limit: Limit,
) -> PdfResult<Vec<u8>> {
    let parms = match decode_parms {
        None | Some(PdfValue::Null) => None,
        Some(PdfValue::Dictionary(dict)) => Some(dict),
        Some(PdfValue::Array(_)) => {
            return Err(PdfError::Unsupported(
                "per-filter DecodeParms arrays are not supported".to_string(),
            ));
        }
        Some(_) => {
            // Unsupported rather than Corrupt like the other filters: an
            // unreadable parameter here must send this one image into the
            // fallback, not fail the whole apply.
            return Err(PdfError::Unsupported(
                "CCITTFaxDecode DecodeParms is not a dictionary".to_string(),
            ));
        }
    };

    // /K selects the coding: negative is pure 2D (G4), zero is pure 1D,
    // positive allows up to K-1 2D lines after each 1D line (G3 2D).
    let k = integer(parms, "K").unwrap_or(0);
    let encoding = if k < 0 {
        EncodingMode::Group4
    } else if k == 0 {
        EncodingMode::Group3_1D
    } else {
        let k = u32::try_from(k)
            .map_err(|_| PdfError::Unsupported(format!("CCITTFaxDecode /K {k} is out of range")))?;
        EncodingMode::Group3_2D { k }
    };

    let columns = integer(parms, "Columns").unwrap_or(DEFAULT_COLUMNS);
    let columns = u32::try_from(columns)
        .ok()
        .filter(|columns| *columns > 0)
        .ok_or_else(|| {
            PdfError::Unsupported(format!(
                "CCITTFaxDecode /Columns {columns} is not a positive integer"
            ))
        })?;

    // An Image XObject states its own geometry, and the mask path reads
    // the decoded bytes back through it. A stream whose /Width or
    // /Height disagrees is not decodable into that image: a wider stream
    // would be truncated row by row into pixels that belong somewhere
    // else, and a narrower one is short. Both are refused here, where
    // the disagreement is still visible, rather than downstream where
    // only the byte count is left. Non-image callers carry neither key,
    // and for them /Columns and /Rows stand alone.
    let width = dimension(stream_dict, "Width")?;
    let height = dimension(stream_dict, "Height")?;

    // /Rows is optional and defaults to 0, which would decode nothing:
    // the decoder stops as soon as the decoded row count reaches it. The
    // image dictionary's /Height is the real row count in that case, and
    // an image carrying neither cannot be decoded at all.
    let rows = integer(parms, "Rows")
        .filter(|rows| *rows > 0)
        .and_then(|rows| u32::try_from(rows).ok())
        .or(height)
        .ok_or_else(|| {
            PdfError::Unsupported(
                "CCITTFaxDecode stream has neither /Rows nor a usable /Height".to_string(),
            )
        })?;

    if let Some(width) = width
        && width != columns
    {
        return Err(PdfError::Unsupported(format!(
            "CCITTFaxDecode /Columns {columns} does not match the image /Width {width}"
        )));
    }
    if let Some(height) = height
        && height != rows
    {
        return Err(PdfError::Unsupported(format!(
            "CCITTFaxDecode row count {rows} does not match the image /Height {height}"
        )));
    }

    // Rows are padded to a byte boundary, so the output size follows from
    // the dictionary alone. Bounding it before decoding keeps a hostile
    // /Columns x /Height from asking for an allocation the browser cannot
    // serve, and the product below cannot wrap: both sides are u32.
    let expected_len = u64::from(columns.div_ceil(8)) * u64::from(rows);
    if expected_len > left(limit) {
        charge(limit, usize::try_from(expected_len).unwrap_or(usize::MAX))?;
    }
    // Fits usize on every target after the bound above.
    let expected_len = expected_len as usize;
    // A byte is eight pixels, and each of them comes by itself.
    charge(Limit::Steps, expected_len / 4)?;

    let settings = DecodeSettings {
        columns,
        rows,
        end_of_block: flag(parms, "EndOfBlock", true)?,
        end_of_line: flag(parms, "EndOfLine", false)?,
        rows_are_byte_aligned: flag(parms, "EncodedByteAlign", false)?,
        encoding,
        // /BlackIs1 polarity is applied once, in the sink. Asking the
        // decoder to invert as well would apply it twice.
        invert_black: false,
    };

    let mut sink = PackedSink {
        // Reserved against the announced size, but only up to a bound the
        // browser can always serve: the dictionary is untrusted, so a
        // ten-byte stream claiming a 250 MiB image must not reserve that
        // much before the decoder has produced a single row. The vector
        // grows into a real image from there.
        rows: Vec::with_capacity(expected_len.min(MAX_EAGER_ALLOCATION)),
        row_start: 0,
        filled: 0,
        columns: usize::try_from(columns).unwrap_or(usize::MAX),
        black_is_1: flag(parms, "BlackIs1", false)?,
    };
    let mut context = DecoderContext::new(settings);
    hayro_ccitt::decode(data, &mut sink, &mut context)
        .map_err(|error| PdfError::Unsupported(format!("CCITTFaxDecode: {error}")))?;

    // The decoder stops at the first of end-of-block, the row count and
    // the end of the data, so a stream that ran out early returns Ok with
    // fewer rows than the dictionary promised. Short output is a
    // truncated image, and half an image is not something to mask.
    if sink.row_start != expected_len {
        return Err(PdfError::Unsupported(
            "CCITTFaxDecode stream is truncated".to_string(),
        ));
    }
    Ok(sink.rows)
}

/// Read one of the stream dictionary's pixel dimensions. `None` means
/// the key is absent, which is how every non-image caller reads and the
/// only case where the CCITT geometry is allowed to stand alone. A key
/// that is present but not a direct positive integer (an indirect
/// reference, a real, a negative) is refused rather than treated as
/// absent: the mask path resolves it through the file and would then
/// reconcile the decoded bytes against a number this module never saw.
fn dimension(stream_dict: &PdfDictionary, key: &str) -> PdfResult<Option<u32>> {
    match stream_dict.get(key) {
        None | Some(PdfValue::Null) => Ok(None),
        Some(value) => value
            .as_integer()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| {
                PdfError::Unsupported(format!(
                    "CCITTFaxDecode image /{key} is not a direct positive integer"
                ))
            }),
    }
}

/// Read an integer DecodeParms entry, or None when the parameters are
/// absent, the key is absent, or the value is not an integer.
fn integer(parms: Option<&PdfDictionary>, key: &str) -> Option<i64> {
    parms
        .and_then(|dict| dict.get(key))
        .and_then(PdfValue::as_integer)
}

/// Read a boolean DecodeParms entry. PDF spells these as booleans, and
/// some producers write `0`/`1` instead, which reads the same way.
/// Anything else is refused rather than silently defaulted: reading
/// /BlackIs1 as false when it was written as true inverts every pixel.
fn flag(parms: Option<&PdfDictionary>, key: &str, default: bool) -> PdfResult<bool> {
    let Some(value) = parms.and_then(|dict| dict.get(key)) else {
        return Ok(default);
    };
    match value {
        PdfValue::Null => Ok(default),
        PdfValue::Bool(flag) => Ok(*flag),
        PdfValue::Integer(0) => Ok(false),
        PdfValue::Integer(1) => Ok(true),
        _ => Err(PdfError::Unsupported(format!(
            "CCITTFaxDecode /{key} is not a boolean"
        ))),
    }
}

/// Collects the decoder's pixel stream into packed 1 bpc rows, MSB
/// first, each padded to a byte boundary, which is the layout a PDF
/// image stream carries. This is the one place `/BlackIs1` is honoured:
/// with the default `false` a black pixel stores bit 0, which is what
/// DeviceGray renders as black.
///
/// Pixels are packed as they come: a row can be two thousand million pixels
/// wide and still fit the limits as bits.
struct PackedSink {
    rows: Vec<u8>,
    /// Where in `rows` the current row begins.
    row_start: usize,
    /// How many pixels it has.
    filled: usize,
    columns: usize,
    black_is_1: bool,
}

impl Decoder for PackedSink {
    fn push_pixel(&mut self, white: bool) {
        if self.filled == self.columns {
            return;
        }
        if self.filled % 8 == 0 {
            self.rows.push(0);
        }
        if white ^ self.black_is_1
            && let Some(last) = self.rows.last_mut()
        {
            *last |= 0x80 >> (self.filled % 8);
        }
        self.filled += 1;
    }

    fn push_pixel_chunk(&mut self, white: bool, chunk_count: u32) {
        let count = chunk_count as usize;
        let room = (self.columns - self.filled) / 8;
        let whole = if self.filled % 8 == 0 {
            count.min(room)
        } else {
            0
        };
        let byte = if white ^ self.black_is_1 { 0xFF } else { 0 };
        grow(&mut self.rows, whole);
        self.rows.extend(std::iter::repeat_n(byte, whole));
        self.filled += whole * 8;
        for _ in 0..((count - whole) * 8).min(self.columns - self.filled) {
            self.push_pixel(white);
        }
    }

    fn next_line(&mut self) {
        self.row_start += self.columns.div_ceil(8);
        let missing = self.row_start - self.rows.len();
        grow(&mut self.rows, missing);
        self.rows.resize(self.row_start, 0);
        self.filled = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CCITT G4 (K = -1), 16x16, top-left 8x8 black square. Generated with
    /// libtiff group4 compression and verified against the decoder.
    const CCITT_G4_SQUARE: &[u8] = &[0x26, 0xa2, 0xff, 0xff, 0xfe, 0x3f, 0xe0, 0x02, 0x00, 0x20];

    /// Same pattern, CCITT G3 1D (K = 0), with EOL markers.
    const CCITT_G3_1D_SQUARE: &[u8] = &[
        0x00, 0x13, 0x51, 0x66, 0x00, 0x26, 0xa2, 0xcc, 0x00, 0x4d, 0x45, 0x98, 0x00, 0x9a, 0x8b,
        0x30, 0x01, 0x35, 0x16, 0x60, 0x02, 0x6a, 0x2c, 0xc0, 0x04, 0xd4, 0x59, 0x80, 0x09, 0xa8,
        0xb3, 0x00, 0x1a, 0x80, 0x06, 0xa0, 0x01, 0xa8, 0x00, 0x6a, 0x00, 0x1a, 0x80, 0x06, 0xa0,
        0x01, 0xa8, 0x00, 0x6a,
    ];

    /// Same pattern, CCITT G3 2D (K = 4), with EOL markers and tag bits.
    const CCITT_G3_2D_SQUARE: &[u8] = &[
        0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x19, 0xa8,
        0xb3, 0x00, 0x17, 0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x1d, 0x40, 0x02, 0x80, 0x0e,
        0xa0, 0x01, 0x40, 0x07, 0x50, 0x00, 0xa0, 0x03, 0xa8, 0x00, 0x50,
    ];

    /// The 16x16 pattern above as packed 1 bpc rows: the top eight rows
    /// are eight black pixels then eight white ones, the rest is white.
    const EXPECTED_SQUARE: [u8; 32] = [
        0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff,
    ];

    fn parms(entries: &[(&str, PdfValue)]) -> PdfValue {
        let mut dict = PdfDictionary::default();
        for (key, value) in entries {
            dict.insert((*key).to_string(), value.clone());
        }
        PdfValue::Dictionary(dict)
    }

    fn dict_with_height(height: i64) -> PdfDictionary {
        let mut dict = PdfDictionary::default();
        dict.insert("Height".to_string(), PdfValue::Integer(height));
        dict
    }

    /// The image dictionary an Image XObject actually carries.
    fn image_dict(width: i64, height: i64) -> PdfDictionary {
        let mut dict = dict_with_height(height);
        dict.insert("Width".to_string(), PdfValue::Integer(width));
        dict
    }

    fn square_parms(columns: i64, rows: i64) -> PdfValue {
        parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(columns)),
            ("Rows", PdfValue::Integer(rows)),
        ])
    }

    #[test]
    fn decodes_group4() {
        let p = parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(16)),
            ("Rows", PdfValue::Integer(16)),
        ]);
        let out = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap();
        assert_eq!(out, EXPECTED_SQUARE);
    }

    #[test]
    fn decodes_group3_1d_with_eols() {
        let p = parms(&[
            ("K", PdfValue::Integer(0)),
            ("Columns", PdfValue::Integer(16)),
            ("Rows", PdfValue::Integer(16)),
            ("EndOfLine", PdfValue::Bool(true)),
        ]);
        let out = ccitt_decode(
            CCITT_G3_1D_SQUARE,
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap();
        assert_eq!(out, EXPECTED_SQUARE);
    }

    #[test]
    fn decodes_group3_2d_with_eols() {
        let p = parms(&[
            ("K", PdfValue::Integer(4)),
            ("Columns", PdfValue::Integer(16)),
            ("Rows", PdfValue::Integer(16)),
            ("EndOfLine", PdfValue::Bool(true)),
        ]);
        let out = ccitt_decode(
            CCITT_G3_2D_SQUARE,
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap();
        assert_eq!(out, EXPECTED_SQUARE);
    }

    #[test]
    fn rows_fall_back_to_stream_height() {
        // /Rows is optional and defaults to 0, which would decode nothing;
        // the image dictionary's /Height is the real row count.
        let p = parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(16)),
        ]);
        let out = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &dict_with_height(16),
            Limit::DecodedBytes,
        )
        .unwrap();
        assert_eq!(out, EXPECTED_SQUARE);
    }

    #[test]
    fn black_is_1_inverts_polarity() {
        let p = parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(16)),
            ("Rows", PdfValue::Integer(16)),
            ("BlackIs1", PdfValue::Bool(true)),
        ]);
        let out = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap();
        let inverted: Vec<u8> = EXPECTED_SQUARE.iter().map(|byte| !byte).collect();
        assert_eq!(out, inverted);
    }

    #[test]
    fn truncated_stream_is_unsupported_not_corrupt() {
        // A short fax stream has to fall back to whole-invocation removal,
        // not abort the apply, so the error class matters.
        let p = parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(16)),
            ("Rows", PdfValue::Integer(16)),
        ]);
        let err = ccitt_decode(
            &CCITT_G4_SQUARE[..3],
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err:?}");
    }

    #[test]
    fn missing_rows_and_height_is_unsupported() {
        let p = parms(&[
            ("K", PdfValue::Integer(-1)),
            ("Columns", PdfValue::Integer(16)),
        ]);
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &PdfDictionary::default(),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err:?}");
    }

    #[test]
    fn geometry_matching_the_image_dictionary_decodes() {
        // The reconciliation below must not reject the ordinary case: a
        // stream whose /Columns and /Rows are the image's own geometry.
        let p = square_parms(16, 16);
        let out = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &image_dict(16, 16),
            Limit::DecodedBytes,
        )
        .unwrap();
        assert_eq!(out, EXPECTED_SQUARE);
    }

    #[test]
    fn columns_wider_than_the_image_width_is_unsupported() {
        // The dangerous direction: a 16-column stream in an image that
        // says it is 8 wide decodes cleanly, and the mask path would
        // truncate every row to 1 byte, reading the second half of each
        // row as the next row. Those are real pixels at the wrong
        // coordinates, so the redaction rect would land somewhere else.
        let p = square_parms(16, 16);
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &image_dict(8, 16),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        match err {
            PdfError::Unsupported(message) => {
                assert!(message.contains("/Columns 16"), "{message}");
                assert!(message.contains("/Width 8"), "{message}");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn columns_narrower_than_the_image_width_is_unsupported_not_corrupt() {
        // The other direction is short rather than misaligned, and the
        // mask path answers a short buffer with Corrupt, which aborts the
        // whole apply. Refusing here keeps it a per-image fallback.
        let p = square_parms(16, 16);
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &image_dict(32, 16),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        match err {
            PdfError::Unsupported(message) => {
                assert!(message.contains("/Columns 16"), "{message}");
                assert!(message.contains("/Width 32"), "{message}");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn rows_disagreeing_with_the_image_height_is_unsupported() {
        let p = square_parms(16, 16);
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&p),
            &image_dict(16, 32),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        match err {
            PdfError::Unsupported(message) => {
                assert!(message.contains("row count 16"), "{message}");
                assert!(message.contains("/Height 32"), "{message}");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn unreadable_image_dimensions_are_unsupported() {
        // /Width reachable only through the file is a number this module
        // cannot see, while the mask path resolves it and reconciles
        // against it. Refusing beats decoding against a guess.
        let p = square_parms(16, 16);
        let mut dict = dict_with_height(16);
        dict.insert(
            "Width".to_string(),
            PdfValue::Reference(crate::types::ObjectRef {
                object_number: 9,
                generation: 0,
            }),
        );
        let err = ccitt_decode(CCITT_G4_SQUARE, Some(&p), &dict, Limit::DecodedBytes).unwrap_err();
        match err {
            PdfError::Unsupported(message) => assert!(message.contains("/Width"), "{message}"),
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn non_dictionary_decode_parms_is_unsupported() {
        // Every failure in this arm falls back on one image; none of them
        // may abort the apply, which is what Corrupt does here.
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&PdfValue::Integer(5)),
            &image_dict(16, 16),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        match err {
            PdfError::Unsupported(message) => {
                assert!(message.contains("DecodeParms"), "{message}")
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn decode_parms_array_is_unsupported() {
        // Consistent with the LZW arm: a per-filter array is refused with
        // the same message rather than silently read as defaults.
        let parms = PdfValue::Array(vec![PdfValue::Null]);
        let err = ccitt_decode(
            CCITT_G4_SQUARE,
            Some(&parms),
            &dict_with_height(16),
            Limit::DecodedBytes,
        )
        .unwrap_err();
        match err {
            PdfError::Unsupported(message) => {
                assert!(
                    message.contains("per-filter DecodeParms arrays"),
                    "{message}"
                )
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }
}
