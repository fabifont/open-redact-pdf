//! Partial Image XObject rewriting.
//!
//! When a redaction target only partly overlaps an Image XObject's
//! bounding quad on the page, this module rewrites the image stream so
//! the targeted pixel region is replaced with the plan's `fill_color`
//! while the rest of the image survives. The caller falls back to
//! whole-invocation neutralization for any image whose format we cannot
//! safely decode and re-encode (returns [`PdfError::Unsupported`]).
//!
//! This module is file-blind: colour space resolution and the support
//! decision live in `image_spec.rs`, which hands over a resolved
//! [`ImageSpec`]. Every entry point here takes that spec and never
//! re-reads the image dictionary to decide what its samples mean.
//!
//! Supported formats:
//! - Raw (no `/Filter`) raster and any chain of the text-safe filters
//!   `FlateDecode`, `LZWDecode`, `RunLengthDecode`, `ASCII85Decode` and
//!   `ASCIIHexDecode`, with optional TIFF / PNG predictor, at 1, 2, 4 or
//!   8 bits per component, in `/DeviceGray`, `/DeviceRGB`, or
//!   `/DeviceCMYK`. Sub-byte depths are masked at their native depth, so
//!   `/BitsPerComponent` and `/ColorSpace` survive the rewrite; only the
//!   masked stream changes, and it is always re-encoded as
//!   predictor-free `FlateDecode`.
//! - `DCTDecode` (JPEG) at 8 bits per component, decoded via
//!   `jpeg-decoder` and re-emitted via `jpeg-encoder` at quality 85.
//!
//! Samples are written through the image's `/Decode` map on the packed
//! path, so an inverted image masks to the colour the plan asked for
//! rather than its complement. A decode array that cannot be inverted,
//! and any decode array at all on the JPEG path, is `Unsupported`.
//!
//! Anything else (`/Indexed`, `/ICCBased`, 16 bits per component, a
//! sub-byte `DCTDecode` image, `JBIG2Decode`, `JPXDecode`,
//! `CCITTFaxDecode`, etc.) returns `Unsupported`.

use jpeg_decoder::{Decoder as JpegDecoder, PixelFormat};
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder};
use pdf_graphics::Color;
use pdf_objects::{
    PdfDictionary, PdfError, PdfResult, PdfStream, PdfValue, decode_stream, flate_encode,
};

use crate::image_spec::{
    DeviceFamily, ImageColorSpace, ImageSpec, MaskPath, check_mask_support, classify_mask_path,
};

/// Pixel-space rectangle. `(x, y)` is the top-left corner; `w` and `h`
/// are the inclusive width and height in pixels. Always clipped to the
/// image's bounds before being passed to [`mask_image_region`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImagePixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Rewritten image stream produced by [`mask_image_region`]. The caller
/// builds a `PdfStream` from these fields and either replaces the
/// existing one (single-page reference) or copy-on-writes a fresh
/// indirect object (multi-page reference).
pub(crate) struct MaskedImage {
    pub new_dict: PdfDictionary,
    pub new_data: Vec<u8>,
}

/// Mask the rectangular pixel region inside the image with the given
/// fill colour. Convenience wrapper used only by unit tests; production
/// callers (`apply_partial_masks_for_image`) always group multiple rects
/// per image and use [`mask_image_region_multi`] directly.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn mask_image_region(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rect: ImagePixelRect,
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    mask_image_region_multi(stream, spec, std::slice::from_ref(&pixel_rect), fill_color)
}

/// Mask multiple rectangular pixel regions inside the same image with
/// the given fill colour. Decode + encode each happen exactly once
/// regardless of how many rectangles are supplied — used when one page
/// invokes the same Image XObject multiple times via `Do` with
/// different partial-overlap targets, so every targeted pixel is
/// covered by a single COW copy.
pub(crate) fn mask_image_region_multi(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rects: &[ImagePixelRect],
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    if pixel_rects.is_empty() {
        return Err(PdfError::Corrupt(
            "mask_image_region_multi requires at least one pixel rect".to_string(),
        ));
    }
    check_mask_support(spec)?;
    match classify_mask_path(spec) {
        Some(MaskPath::Packed) => mask_raw_or_flate(stream, spec, pixel_rects, fill_color),
        Some(MaskPath::Jpeg) => mask_jpeg(stream, spec, pixel_rects, fill_color),
        // Unreachable: check_mask_support rejects every chain that does
        // not classify. Kept as an error so a future gate change cannot
        // turn into a panic.
        None => Err(PdfError::Unsupported(format!(
            "Image XObject filter chain {:?} is not supported",
            spec.filters
        ))),
    }
}

fn mask_raw_or_flate(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rects: &[ImagePixelRect],
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    let components = spec
        .color_space
        .components()
        .expect("check_mask_support accepts only device colour spaces");
    let width = spec.width;
    let height = spec.height;
    let mut pixels = decode_stream(stream)?;
    // Rows are packed and padded to a byte boundary, which is the same
    // width * components byte count at 8 bpc.
    let expected_len = packed_row_stride(width, components, spec.bpc)
        .checked_mul(height as usize)
        .ok_or_else(|| PdfError::Corrupt("Image XObject pixel count overflow".to_string()))?;
    if pixels.len() < expected_len {
        return Err(PdfError::Corrupt(format!(
            "Image XObject decoded length {} is less than expected {expected_len}",
            pixels.len()
        )));
    }
    pixels.truncate(expected_len);
    let samples = fill_samples(spec, fill_color)?;
    for pixel_rect in pixel_rects {
        paint_mask_rect_packed(
            &mut pixels,
            width,
            components,
            spec.bpc,
            *pixel_rect,
            &samples,
        );
    }
    let encoded = flate_encode(&pixels)?;
    let mut new_dict = stream.dict.clone();
    new_dict.insert(
        "Filter".to_string(),
        PdfValue::Name("FlateDecode".to_string()),
    );
    // The new bytes are predictor-free raw pixels; drop any prior
    // /DecodeParms that referenced a predictor, /Columns, /Colors,
    // /BitsPerComponent (PNG/TIFF predictor knobs).
    new_dict.remove("DecodeParms");
    new_dict.remove("Length"); // recomputed by the writer
    Ok(MaskedImage {
        new_dict,
        new_data: encoded,
    })
}

fn mask_jpeg(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rects: &[ImagePixelRect],
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    let declared_width = spec.width;
    let declared_height = spec.height;
    let mut decoder = JpegDecoder::new(stream.data.as_slice());
    let mut pixels = decoder
        .decode()
        .map_err(|err| PdfError::Unsupported(format!("DCTDecode JPEG decode failed: {err}")))?;
    let info = decoder.info().ok_or_else(|| {
        PdfError::Corrupt("JPEG decoder produced bytes but no ImageInfo".to_string())
    })?;
    let (components, jpeg_color_type) = match info.pixel_format {
        PixelFormat::L8 => (1u8, JpegColorType::Luma),
        PixelFormat::RGB24 => (3u8, JpegColorType::Rgb),
        PixelFormat::CMYK32 => (4u8, JpegColorType::Cmyk),
        PixelFormat::L16 => {
            return Err(PdfError::Unsupported(
                "16-bit JPEG decode is not supported (Image XObject must be 8 bpc)".to_string(),
            ));
        }
    };
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    if width != declared_width || height != declared_height {
        return Err(PdfError::Corrupt(format!(
            "JPEG decoder reports {width}x{height} but Image XObject /Width /Height say {declared_width}x{declared_height}"
        )));
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(components as usize))
        .ok_or_else(|| PdfError::Corrupt("Image XObject pixel count overflow".to_string()))?;
    if pixels.len() < expected_len {
        return Err(PdfError::Corrupt(format!(
            "JPEG decode produced {} bytes, expected {expected_len}",
            pixels.len()
        )));
    }
    pixels.truncate(expected_len);
    // The decoded buffer carries the JPEG's own component count at 8 bpc,
    // which is what the re-encoder reads back. Express the fill in that
    // space so every component of a masked pixel is written even if the
    // dictionary disagrees with the stream.
    let sample_spec = ImageSpec {
        bpc: 8,
        // Only 1, 3 and 4 reach here: the pixel format match above maps
        // exactly those and returns early for L16.
        color_space: match components {
            1 => ImageColorSpace::DeviceGray,
            3 => ImageColorSpace::DeviceRgb,
            _ => ImageColorSpace::DeviceCmyk,
        },
        ..spec.clone()
    };
    let samples = fill_samples(&sample_spec, fill_color)?;
    for pixel_rect in pixel_rects {
        paint_mask_rect_packed(&mut pixels, width, components, 8, *pixel_rect, &samples);
    }

    let mut encoded: Vec<u8> = Vec::new();
    {
        let encoder = JpegEncoder::new(&mut encoded, 85);
        encoder
            .encode(
                &pixels,
                width as u16,
                height as u16,
                color_type_for_encoder(jpeg_color_type),
            )
            .map_err(|err| PdfError::Corrupt(format!("JPEG re-encode failed: {err}")))?;
    }
    let mut new_dict = stream.dict.clone();
    // /Filter stays /DCTDecode; just drop the cached /Length.
    new_dict.remove("Length");
    new_dict.remove("DecodeParms");
    Ok(MaskedImage {
        new_dict,
        new_data: encoded,
    })
}

fn color_type_for_encoder(decoder_type: JpegColorType) -> jpeg_encoder::ColorType {
    match decoder_type {
        JpegColorType::Luma => jpeg_encoder::ColorType::Luma,
        JpegColorType::Rgb => jpeg_encoder::ColorType::Rgb,
        JpegColorType::Cmyk => jpeg_encoder::ColorType::Cmyk,
        // Other variants are not produced for our supported PixelFormats.
        _ => jpeg_encoder::ColorType::Rgb,
    }
}

/// Padded row stride in bytes for packed sample data. Each row starts on
/// a byte boundary, so a row that does not fill its last byte keeps
/// padding bits nobody may write.
fn packed_row_stride(width: u32, components: u8, bpc: u8) -> usize {
    // Computed in u64 so a hostile /Width cannot wrap the product on a
    // 32-bit target (wasm32). A saturated stride fails the later length
    // check instead of silently addressing the wrong bytes.
    let bits = u64::from(width) * u64::from(components) * u64::from(bpc);
    usize::try_from(bits.div_ceil(8)).unwrap_or(usize::MAX)
}

/// Write `bit_count` bits of `value`, MSB first, starting `bit_in_row`
/// bits after byte `row_start`. Bits that land outside `buf`, including
/// offsets no `usize` can address, are dropped rather than panicking or
/// wrapping onto an unrelated byte.
fn write_bits(buf: &mut [u8], row_start: usize, bit_in_row: u64, bit_count: u8, value: u16) {
    for i in 0..bit_count {
        let bit = (value >> (bit_count - 1 - i)) & 1;
        // bit_in_row is bounded by one row of samples and i by 16, so
        // this sum cannot overflow u64.
        let pos = bit_in_row + u64::from(i);
        // A byte index past usize is past the buffer by definition; on
        // 32-bit targets that is the only way this conversion fails.
        let Ok(byte_in_row) = usize::try_from(pos / 8) else {
            return;
        };
        let Some(byte) = row_start.checked_add(byte_in_row) else {
            return;
        };
        if byte >= buf.len() {
            return;
        }
        let shift = 7 - (pos % 8) as u32;
        if bit == 1 {
            buf[byte] |= 1 << shift;
        } else {
            buf[byte] &= !(1 << shift);
        }
    }
}

/// Write `samples` (one per component, already in the image's own sample
/// space, each < 2^bpc) into every pixel of `rect`. Rows are MSB-first
/// packed and padded to a byte boundary, so 8 bpc is the degenerate case
/// where every sample lands on its own byte.
///
/// The row bound comes from `pixels.len()`, not from a height argument:
/// callers must hand over a buffer truncated to exactly
/// `packed_row_stride(width, components, bpc) * height`, so a rect taller
/// than the image cannot run past the last row.
///
/// Offsets are byte-relative to the start of each row and the in-row bit
/// position is carried in u64, so no intermediate can wrap on a 32-bit
/// target and silently mask the wrong pixels.
fn paint_mask_rect_packed(
    pixels: &mut [u8],
    width: u32,
    components: u8,
    bpc: u8,
    rect: ImagePixelRect,
    samples: &[u16],
) {
    let stride = packed_row_stride(width, components, bpc);
    if stride == 0 {
        return;
    }
    let bits_per_pixel = u64::from(components) * u64::from(bpc);
    let x_end = rect.x.saturating_add(rect.w).min(width);
    let y_end = rect.y.saturating_add(rect.h);
    for y in rect.y..y_end {
        // Stop at the first row the buffer does not fully contain; a
        // short buffer never turns into a partially written row. The
        // surviving row_end also proves row_start <= pixels.len().
        let row_end = match usize::try_from(y)
            .ok()
            .and_then(|y| y.checked_add(1))
            .and_then(|rows| rows.checked_mul(stride))
        {
            Some(row_end) if row_end <= pixels.len() => row_end,
            _ => break,
        };
        let row_start = row_end - stride;
        for x in rect.x..x_end {
            // x < width, so this stays below width * components * bpc
            // and cannot overflow u64.
            let mut bit_in_row = u64::from(x) * bits_per_pixel;
            for &sample in samples.iter().take(components as usize) {
                write_bits(pixels, row_start, bit_in_row, bpc, sample);
                bit_in_row += u64::from(bpc);
            }
        }
    }
}

/// Map the plan fill colour into the image's sample space via the
/// resolved colour space and its `/Decode` map. Errors on colour spaces
/// without a device family, which cannot happen for specs that passed
/// [`check_mask_support`].
///
/// A stored sample is not a colour: a viewer runs it through `/Decode`
/// before it means anything. So the wanted colour value is turned into a
/// fraction of the component's range and then pushed back through the
/// inverse of that map, which is the identity only for the default
/// `[0 1]` per component.
pub(crate) fn fill_samples(spec: &ImageSpec, fill_color: Color) -> PdfResult<Vec<u16>> {
    let family = spec.color_space.device_family().ok_or_else(|| {
        PdfError::Unsupported(format!(
            "fill colour cannot be expressed in image colour space {:?}",
            spec.color_space
        ))
    })?;
    let r = fill_color.r;
    let g = fill_color.g;
    let b = fill_color.b;
    let bytes: Vec<u8> = match family {
        DeviceFamily::Gray => {
            // ITU-R BT.601 luminance.
            let y =
                (0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)).round() as u8;
            vec![y]
        }
        DeviceFamily::Rgb => vec![r, g, b],
        DeviceFamily::Cmyk => {
            // Naive RGB to CMYK (no ICC). For default black fill (0,0,0)
            // this gives C=M=Y=0, K=255, which renders as ink black.
            let rf = f64::from(r) / 255.0;
            let gf = f64::from(g) / 255.0;
            let bf = f64::from(b) / 255.0;
            let k = 1.0 - rf.max(gf).max(bf);
            let denom = (1.0 - k).max(1e-9);
            let c = (1.0 - rf - k) / denom;
            let m = (1.0 - gf - k) / denom;
            let yy = (1.0 - bf - k) / denom;
            vec![
                (c.clamp(0.0, 1.0) * 255.0).round() as u8,
                (m.clamp(0.0, 1.0) * 255.0).round() as u8,
                (yy.clamp(0.0, 1.0) * 255.0).round() as u8,
                (k.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        }
    };
    Ok(bytes
        .into_iter()
        .enumerate()
        .map(|(component, value)| {
            store_sample(
                value,
                decode_range(spec.decode.as_deref(), component),
                spec.bpc,
            )
        })
        .collect())
}

/// The `/Decode` interval for one component: the pair the array names,
/// or the default `[0 1]` when the image carries no decode array. An
/// array too short to name this component reads as the default too;
/// [`check_mask_support`] has already rejected those, so this is only a
/// guard against indexing past the end.
fn decode_range(decode: Option<&[f64]>, component: usize) -> (f64, f64) {
    match decode {
        Some(values) => match (values.get(2 * component), values.get(2 * component + 1)) {
            (Some(dmin), Some(dmax)) => (*dmin, *dmax),
            _ => (0.0, 1.0),
        },
        None => (0.0, 1.0),
    }
}

/// Turn an 8-bit colour component into the `bpc`-deep sample that
/// renders it through `[dmin dmax]`. With the default range this is the
/// plain rescale, identity at 8 bpc.
fn store_sample(value: u8, (dmin, dmax): (f64, f64), bpc: u8) -> u16 {
    let max_val = f64::from((1u32 << bpc) - 1);
    let target = f64::from(value) / 255.0;
    // check_mask_support rejects a degenerate range, so the divisor is
    // non-zero for every spec that reaches the mask paths.
    (((target - dmin) / (dmax - dmin)).clamp(0.0, 1.0) * max_val).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_for_test(cs: ImageColorSpace, bpc: u8) -> ImageSpec {
        ImageSpec {
            width: 8,
            height: 8,
            bpc,
            color_space: cs,
            decode: None,
            filters: Vec::new(),
            smask: None,
            mask: None,
            image_mask: false,
        }
    }

    #[test]
    fn packed_writer_1bpc_partial_bytes() {
        // 16x4 single-component 1 bpc, all ones (0xff). Mask rect
        // x=3 w=7 y=1 h=2 with sample 0: bits 3..10 of rows 1 and 2 clear.
        let mut pixels = vec![0xffu8; 2 * 4];
        paint_mask_rect_packed(
            &mut pixels,
            16,
            1,
            1,
            ImagePixelRect {
                x: 3,
                y: 1,
                w: 7,
                h: 2,
            },
            &[0],
        );
        assert_eq!(
            pixels,
            vec![
                0xff,
                0xff, // row 0 untouched
                0b1110_0000,
                0b0011_1111, // row 1: bits 3..=9 cleared
                0b1110_0000,
                0b0011_1111, // row 2
                0xff,
                0xff, // row 3 untouched
            ]
        );
    }

    #[test]
    fn packed_writer_4bpc_three_components_straddles_bytes() {
        // 3x2 RGB at 4 bpc: 12 bits per pixel, stride ceil(3*3*4/8) = 5.
        // Fill pixel (1, 0) with samples (0xA, 0xB, 0xC): bits 12..24 of
        // row 0 become 1010 1011 1100.
        let mut pixels = vec![0u8; 5 * 2];
        paint_mask_rect_packed(
            &mut pixels,
            3,
            3,
            4,
            ImagePixelRect {
                x: 1,
                y: 0,
                w: 1,
                h: 1,
            },
            &[0xA, 0xB, 0xC],
        );
        assert_eq!(
            pixels,
            vec![0x00, 0x0A, 0xBC, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]
        );
        // Row 1 restarts on its own byte boundary at bit 40, not at bit
        // 36 where continuous packing would put it. Pixel (0, 1) has to
        // land in bytes 5 and 6, leaving row 0's padding nibble alone.
        paint_mask_rect_packed(
            &mut pixels,
            3,
            3,
            4,
            ImagePixelRect {
                x: 0,
                y: 1,
                w: 1,
                h: 1,
            },
            &[0xA, 0xB, 0xC],
        );
        assert_eq!(
            pixels,
            vec![0x00, 0x0A, 0xBC, 0x00, 0x00, 0xAB, 0xC0, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn write_bits_drops_offsets_it_cannot_address() {
        // The bit offset is carried in u64 precisely so a buffer larger
        // than usize::MAX / 8 cannot wrap a write onto an unrelated byte
        // on a 32-bit target. Allocating such a buffer in a test is not
        // practical, so the guard is exercised directly: an offset one
        // byte past the end, and one no usize can address, must both
        // leave the buffer untouched.
        let mut buf = vec![0xffu8; 4];
        write_bits(&mut buf, 0, 32, 1, 0);
        write_bits(&mut buf, 4, 0, 1, 0);
        write_bits(&mut buf, 2, u64::MAX - 7, 8, 0);
        assert_eq!(buf, vec![0xff; 4]);
        // The last in-range bit still writes, so the guards are not
        // simply refusing everything.
        write_bits(&mut buf, 0, 31, 1, 0);
        assert_eq!(buf, vec![0xff, 0xff, 0xff, 0b1111_1110]);
    }

    #[test]
    fn packed_writer_skips_rows_the_buffer_does_not_hold() {
        // A rect that starts past the last row of a short buffer writes
        // nothing at all instead of folding back onto row 0.
        let mut pixels = vec![0xffu8; 4]; // 4x2 at 1 bpc padded to stride 1
        paint_mask_rect_packed(
            &mut pixels,
            4,
            1,
            1,
            ImagePixelRect {
                x: 0,
                y: 4_000_000_000,
                w: 4,
                h: 4,
            },
            &[0],
        );
        assert_eq!(pixels, vec![0xff; 4]);
    }

    #[test]
    fn packed_writer_8bpc_matches_old_byte_writer() {
        // The existing byte-writer test, expressed through the packed path.
        let mut pixels = vec![255u8; 8 * 8 * 3];
        paint_mask_rect_packed(
            &mut pixels,
            8,
            3,
            8,
            ImagePixelRect {
                x: 2,
                y: 2,
                w: 4,
                h: 4,
            },
            &[0, 0, 0],
        );
        for y in 0..8 {
            for x in 0..8 {
                let off = (y * 8 + x) * 3;
                let inside = (2..6).contains(&x) && (2..6).contains(&y);
                let expected = if inside { 0u8 } else { 255u8 };
                assert_eq!(pixels[off], expected, "pixel ({x}, {y})");
                assert_eq!(pixels[off + 1], expected);
                assert_eq!(pixels[off + 2], expected);
            }
        }
    }

    #[test]
    fn packed_writer_clamps_rect_to_image_bounds() {
        // Rect extending past the right and bottom edges must not touch
        // padding bits or panic.
        let mut pixels = vec![0xffu8; 2]; // 6x2 at 1 bpc, stride 1
        paint_mask_rect_packed(
            &mut pixels,
            6,
            1,
            1,
            ImagePixelRect {
                x: 4,
                y: 1,
                w: 10,
                h: 9,
            },
            &[0],
        );
        assert_eq!(pixels, vec![0xff, 0b1111_0011]);
    }

    #[test]
    fn fill_samples_scales_to_bit_depth() {
        // DeviceGray at 8 bpc, black fill: sample 0. Same at 1 bpc: 0.
        // White fill at 4 bpc: 15.
        let gray8 = spec_for_test(ImageColorSpace::DeviceGray, 8);
        assert_eq!(fill_samples(&gray8, Color::BLACK).unwrap(), vec![0]);
        let gray4 = spec_for_test(ImageColorSpace::DeviceGray, 4);
        assert_eq!(
            fill_samples(
                &gray4,
                Color {
                    r: 255,
                    g: 255,
                    b: 255
                }
            )
            .unwrap(),
            vec![15]
        );
        let cmyk8 = spec_for_test(ImageColorSpace::DeviceCmyk, 8);
        assert_eq!(
            fill_samples(&cmyk8, Color::BLACK).unwrap(),
            vec![0, 0, 0, 255]
        );
    }

    #[test]
    fn fill_samples_inverts_the_decode_map() {
        // /Decode [1 0] on 8 bpc DeviceGray: to render black (value 0.0)
        // the stored sample must be 255.
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 8);
        spec.decode = Some(vec![1.0, 0.0]);
        assert_eq!(fill_samples(&spec, Color::BLACK).unwrap(), vec![255]);
        // And white fill stores 0.
        assert_eq!(
            fill_samples(
                &spec,
                Color {
                    r: 255,
                    g: 255,
                    b: 255
                }
            )
            .unwrap(),
            vec![0]
        );
    }

    #[test]
    fn fill_samples_partial_range_decode() {
        // /Decode [0 0.5] on 8 bpc gray: black (0.0) stores 0, and a
        // mid-gray fill of value 0.5 stores 255 (the range's top).
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 8);
        spec.decode = Some(vec![0.0, 0.5]);
        assert_eq!(fill_samples(&spec, Color::BLACK).unwrap(), vec![0]);
        assert_eq!(
            fill_samples(
                &spec,
                Color {
                    r: 128,
                    g: 128,
                    b: 128
                }
            )
            .unwrap(),
            vec![255]
        );
    }

    #[test]
    fn fill_samples_inverts_each_component_separately() {
        // Only the green channel is inverted, so a black fill stores 0
        // for red and blue and 255 for green.
        let mut spec = spec_for_test(ImageColorSpace::DeviceRgb, 8);
        spec.decode = Some(vec![0.0, 1.0, 1.0, 0.0, 0.0, 1.0]);
        assert_eq!(fill_samples(&spec, Color::BLACK).unwrap(), vec![0, 255, 0]);
    }

    #[test]
    fn fill_samples_inverts_at_reduced_bit_depth() {
        // /Decode [1 0] at 4 bpc: black stores the top of the range, 15.
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 4);
        spec.decode = Some(vec![1.0, 0.0]);
        assert_eq!(fill_samples(&spec, Color::BLACK).unwrap(), vec![15]);
    }
}
