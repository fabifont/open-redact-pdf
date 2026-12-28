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
//!   `ASCIIHexDecode`, at 1, 2, 4 or 8 bits per component, in
//!   `/DeviceGray`, `/DeviceRGB`, `/DeviceCMYK`, `/CalGray`, `/CalRGB`,
//!   an `/ICCBased` profile whose equivalent is one of those, or an
//!   `/Indexed` palette over one of those. A PNG predictor runs at any
//!   of those depths, a TIFF predictor only at 8. Sub-byte depths are
//!   masked at their native depth, so `/BitsPerComponent` and
//!   `/ColorSpace` survive the rewrite; only the masked stream changes,
//!   and it is always re-encoded as predictor-free `FlateDecode`.
//! - `CCITTFaxDecode` (Group 4, Group 3 1D, Group 3 2D) terminating such
//!   a chain, at 1 bit per component in a gray device space, which is
//!   the only thing the codec can produce. It decodes to the same packed
//!   rows the raster path already writes, and the mask re-encodes to
//!   plain `FlateDecode`, so the fax codec does not survive the rewrite.
//! - `DCTDecode` (JPEG) at 8 bits per component, and only as the whole
//!   filter chain, because this path reads the raw stream bytes rather
//!   than decoding through the chain. Decoded via `jpeg-decoder` and
//!   re-emitted via `jpeg-encoder` at quality 85.
//!
//! Samples are written through the image's `/Decode` map on the packed
//! path, so an inverted image masks to the colour the plan asked for
//! rather than its complement. A decode array that cannot be inverted,
//! and any decode array at all on the JPEG path or over an `/Indexed`
//! space, is `Unsupported`.
//!
//! `/Indexed` images are masked in index space: the fill colour joins
//! the palette when the bit depth leaves a free code point (the only
//! case where `/ColorSpace` is rewritten, and then only on the
//! copy-on-write dictionary), and otherwise the nearest existing entry
//! is written. That last case is reported through
//! [`MaskedImage::palette_note`] unless the entry matches the fill
//! exactly, which is a full palette that already held the colour.
//!
//! Anything else (16 bits per component, a sub-byte `DCTDecode` image,
//! a `DCTDecode` image wrapped in another filter, a fax stream whose
//! dictionary claims anything but 1 bit of gray, `JBIG2Decode`,
//! `JPXDecode`, `Lab`, `Separation`, `DeviceN`, etc.) returns
//! `Unsupported`.

use jpeg_decoder::{CodingProcess, Decoder as JpegDecoder, ImageInfo, PixelFormat};
use jpeg_encoder::{Encoder as JpegEncoder, ImageBuffer, JpegColorType, rgb_to_ycbcr};
use pdf_graphics::Color;
use pdf_objects::limits::{Limit, ResourceLimits, charge, charge_decoded, for_page, within};
use pdf_objects::{
    PdfDictionary, PdfError, PdfResult, PdfStream, PdfString, PdfValue, decode_samples,
    flate_encode,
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
    /// Set when the fill colour could not be written exactly: an Indexed
    /// image whose palette was already full, and held no entry equal to
    /// the fill, is masked with its nearest one, which is a reportable
    /// outcome, not a silent substitution. `None` on every other path,
    /// the JPEG one included, and `None` when a full palette happened to
    /// hold the fill colour already.
    pub palette_note: Option<String>,
}

/// Mask the rectangular pixel region inside the image with the given
/// fill colour. Convenience wrapper used only by unit tests; the image
/// step has several rectangles and uses [`mask_image_region_multi`].
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn mask_image_region(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rect: ImagePixelRect,
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    mask_image_region_multi(stream, spec, &mut std::iter::once(pixel_rect), fill_color)
}

/// Mask multiple rectangular pixel regions inside the same image with
/// the given fill colour. Decode + encode each happen exactly once
/// regardless of how many rectangles there are. They are asked for only
/// once the samples were found to be there: a slanted target gives one for
/// each row, and the number of rows is whatever the file declares.
pub(crate) fn mask_image_region_multi(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rects: &mut dyn Iterator<Item = ImagePixelRect>,
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    let mut pixel_rects = pixel_rects.peekable();
    if pixel_rects.peek().is_none() {
        return Err(PdfError::Corrupt(
            "mask_image_region_multi requires at least one pixel rect".to_string(),
        ));
    }
    check_mask_support(spec)?;
    match classify_mask_path(spec) {
        Some(MaskPath::Packed) => mask_raw_or_flate(stream, spec, &mut pixel_rects, fill_color),
        Some(MaskPath::Jpeg) => mask_jpeg(stream, spec, &mut pixel_rects, fill_color),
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
    pixel_rects: &mut dyn Iterator<Item = ImagePixelRect>,
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    let components = spec
        .color_space
        .components()
        .expect("check_mask_support accepts no colour space without a component count");
    let width = spec.width;
    let height = spec.height;
    let mut pixels = decode_samples(stream)?;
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
    let fill = fill_samples(spec, fill_color)?;
    let samples: Vec<u16> = match &fill {
        FillSamples::Direct(samples) => samples.clone(),
        // Indexed images carry one sample per pixel: the palette index.
        FillSamples::Indexed { index, .. } => vec![*index],
    };
    for pixel_rect in pixel_rects {
        charge(Limit::Steps, 1 + pixel_rect.h as usize / 8)?;
        paint_mask_rect_packed(
            &mut pixels,
            width,
            components,
            spec.bpc,
            pixel_rect,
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
    let palette_note = write_back_palette(&mut new_dict, &spec.color_space, fill);
    Ok(MaskedImage {
        new_dict,
        new_data: encoded,
        palette_note,
    })
}

/// Carry an Indexed fill's palette decision into the copy-on-write
/// dictionary. A grown palette replaces `/ColorSpace` with the inline
/// `[/Indexed base hival lookup]` form, which deliberately flattens a
/// previously named or indirect colour space onto this copy alone: the
/// original object is untouched, so every other page that references it
/// keeps the palette it had. Returns the note the caller reports when
/// the palette was full and held nothing matching the fill exactly.
fn write_back_palette(
    new_dict: &mut PdfDictionary,
    color_space: &ImageColorSpace,
    fill: FillSamples,
) -> Option<String> {
    let FillSamples::Indexed {
        grown_lookup,
        hival,
        approximated,
        ..
    } = fill
    else {
        return None;
    };
    if let (Some(grown), ImageColorSpace::Indexed { base_value, .. }) = (grown_lookup, color_space)
    {
        new_dict.insert(
            "ColorSpace".to_string(),
            PdfValue::Array(vec![
                PdfValue::Name("Indexed".to_string()),
                (**base_value).clone(),
                PdfValue::Integer(i64::from(hival)),
                PdfValue::String(PdfString(grown)),
            ]),
        );
    }
    approximated.then(|| {
        "fill colour approximated by the nearest palette entry (palette is full)".to_string()
    })
}

fn mask_jpeg(
    stream: &PdfStream,
    spec: &ImageSpec,
    pixel_rects: &mut dyn Iterator<Item = ImagePixelRect>,
    fill_color: Color,
) -> PdfResult<MaskedImage> {
    let declared_width = spec.width;
    let declared_height = spec.height;
    let mut jpeg = Jpeg::open(stream)?;
    let info = jpeg.info;
    let components = match info.pixel_format {
        PixelFormat::L8 => 1u8,
        PixelFormat::RGB24 => 3u8,
        PixelFormat::CMYK32 => 4u8,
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
    let mut pixels = jpeg.decode()?;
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
    let samples = match fill_samples(&sample_spec, fill_color)? {
        FillSamples::Direct(samples) => samples,
        // sample_spec names a device space above and check_mask_support
        // refuses Indexed on this path, so an index fill here would mean
        // the two had drifted apart. Refuse rather than write a palette
        // index into JPEG components.
        FillSamples::Indexed { .. } => {
            return Err(PdfError::Corrupt(
                "DCTDecode mask path computed an indexed fill sample".to_string(),
            ));
        }
    };
    for pixel_rect in pixel_rects {
        charge(Limit::Steps, 1 + pixel_rect.h as usize / 8)?;
        paint_mask_rect_packed(&mut pixels, width, components, 8, pixel_rect, &samples);
    }

    let mut encoded: Vec<u8> = Vec::new();
    {
        let encoder = JpegEncoder::new(&mut encoded, 85);
        encoder
            .encode_image(Samples {
                samples: &pixels,
                width: info.width,
                height: info.height,
                components: usize::from(components),
            })
            .map_err(|err| PdfError::Corrupt(format!("JPEG re-encode failed: {err}")))?;
    }
    let mut new_dict = stream.dict.clone();
    // /Filter stays /DCTDecode; just drop the cached /Length.
    new_dict.remove("Length");
    new_dict.remove("DecodeParms");
    Ok(MaskedImage {
        new_dict,
        new_data: encoded,
        palette_note: None,
    })
}

/// A JPEG of which the header is read.
struct Jpeg<'a> {
    decoder: JpegDecoder<&'a [u8]>,
    data: &'a [u8],
    info: ImageInfo,
}

impl<'a> Jpeg<'a> {
    fn open(stream: &'a PdfStream) -> PdfResult<Self> {
        let data = &stream.data[..];
        let mut decoder = JpegDecoder::new(data);
        decoder.read_info().map_err(unreadable_jpeg)?;
        let info = decoder.info().ok_or_else(|| {
            PdfError::Corrupt("JPEG decoder read a header but no ImageInfo".to_string())
        })?;
        Ok(Self {
            decoder,
            data,
            info,
        })
    }

    /// The samples, a byte each.
    ///
    /// The header says how many there are, in four bytes, so they are paid
    /// for before the decoder reserves them. It holds each component by
    /// itself as well, and the coefficients of a progressive one, two bytes
    /// each. Every scan goes over all of the picture, whatever is in it, but
    /// takes a quarter of the time that making the samples does.
    fn decode(&mut self) -> PdfResult<Vec<u8>> {
        let samples = usize::from(self.info.width)
            .saturating_mul(usize::from(self.info.height))
            .saturating_mul(self.info.pixel_format.pixel_bytes());
        let copies = match self.info.coding_process {
            CodingProcess::DctProgressive => 3,
            _ => 1,
        };
        let scans = self.data.windows(2).filter(|pair| pair == b"\xFF\xDA");
        within(&ResourceLimits::default(), || {
            for_page(|| {
                charge_decoded(Limit::ImageBytes, samples)?;
                charge(Limit::Memory, samples.saturating_mul(copies))?;
                charge(Limit::Steps, (samples / 128).saturating_mul(scans.count()))?;
                self.decoder.decode().map_err(unreadable_jpeg)
            })
        })
    }
}

fn unreadable_jpeg(error: jpeg_decoder::Error) -> PdfError {
    PdfError::Unsupported(format!("DCTDecode JPEG decode failed: {error}"))
}

/// The samples of a JPEG, a byte each, and how many a pixel has.
pub(crate) fn jpeg_samples(stream: &PdfStream) -> PdfResult<(Vec<u8>, u8)> {
    let mut jpeg = Jpeg::open(stream)?;
    let components = match jpeg.info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        _ => 4,
    };
    Ok((jpeg.decode()?, components))
}

/// Samples of 1 (gray), 3 (RGB) or 4 (CMYK) components for the encoder.
///
/// `Encoder::encode` does the same for the nine formats it knows, each with an
/// encoder of its own in the bundle.
struct Samples<'a> {
    samples: &'a [u8],
    width: u16,
    height: u16,
    components: usize,
}

impl ImageBuffer for Samples<'_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        match self.components {
            1 => JpegColorType::Luma,
            3 => JpegColorType::Ycbcr,
            _ => JpegColorType::Cmyk,
        }
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let row = usize::from(self.width) * self.components;
        let start = usize::from(y) * row;
        for pixel in self.samples[start..start + row].chunks_exact(self.components) {
            match *pixel {
                [r, g, b] => {
                    let (y, cb, cr) = rgb_to_ycbcr(r, g, b);
                    buffers[0].push(y);
                    buffers[1].push(cb);
                    buffers[2].push(cr);
                }
                [gray] => buffers[0].push(gray),
                _ => {
                    for (buffer, sample) in buffers.iter_mut().zip(pixel) {
                        buffer.push(255 - sample);
                    }
                }
            }
        }
    }
}

/// Padded row stride in bytes for packed sample data. Each row starts on
/// a byte boundary, so a row that does not fill its last byte keeps
/// padding bits nobody may write.
pub(crate) fn packed_row_stride(width: u32, components: u8, bpc: u8) -> usize {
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
    let x_end = rect.x.saturating_add(rect.w).min(width);
    if rect.x >= x_end {
        return;
    }
    // One row of the fill, which the others copy: an image can have four
    // thousand million pixels of one bit.
    let bits_per_pixel = u64::from(components) * u64::from(bpc);
    let mut fill = vec![0; stride];
    for x in rect.x..x_end {
        // x < width, so this stays below width * components * bpc
        // and cannot overflow u64.
        let mut bit_in_row = u64::from(x) * bits_per_pixel;
        for &sample in samples.iter().take(components as usize) {
            write_bits(&mut fill, 0, bit_in_row, bpc, sample);
            bit_in_row += u64::from(bpc);
        }
    }
    let span = PixelSpan::new(rect.x, x_end, bits_per_pixel);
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
        let row = &mut pixels[row_end - stride..row_end];
        row[span.whole.clone()].copy_from_slice(&fill[span.whole.clone()]);
        for (at, mask) in span.edges {
            if mask != 0 {
                row[at] = (row[at] & !mask) | (fill[at] & mask);
            }
        }
    }
}

/// The bytes of a row that some neighbouring pixels take: those that are
/// theirs alone, and the bits they have of the bytes at either end.
pub(crate) struct PixelSpan {
    pub(crate) whole: std::ops::Range<usize>,
    /// The index of a byte and the bits of it. No bits, no byte.
    pub(crate) edges: [(usize, u8); 2],
}

impl PixelSpan {
    /// The pixels `from..to`, of which there is at least one, in a row that
    /// is known to be in memory.
    pub(crate) fn new(from: u32, to: u32, bits_per_pixel: u64) -> Self {
        let split = |pixel: u32| {
            let bit = u64::from(pixel) * bits_per_pixel;
            ((bit / 8) as usize, (bit % 8) as u32)
        };
        let ((first, first_bit), (last, last_bit)) = (split(from), split(to));
        let from_first = 0xFFu8 >> first_bit;
        let up_to_last = !(0xFFu8.checked_shr(last_bit).unwrap_or(0));
        if first == last {
            return Self {
                whole: first..first,
                edges: [(first, from_first & up_to_last), (last, 0)],
            };
        }
        Self {
            whole: first + usize::from(first_bit > 0)..last,
            edges: [
                (first, if first_bit > 0 { from_first } else { 0 }),
                (last, up_to_last),
            ],
        }
    }
}

/// What to write into the masked pixels, in whatever space the image's
/// samples live in.
pub(crate) enum FillSamples {
    /// One stored sample per component.
    Direct(Vec<u16>),
    /// Indexed: the index sample to write, plus a grown palette and new
    /// hival when the append strategy fired (the caller writes them
    /// back into the COW dict), and whether the entry that was picked
    /// instead renders a different colour than the fill.
    Indexed {
        index: u16,
        grown_lookup: Option<Vec<u8>>,
        hival: u8,
        approximated: bool,
    },
}

/// Map the plan fill colour into the image's sample space via the
/// resolved colour space and its `/Decode` map. Errors on colour spaces
/// without a device family (or an Indexed base without one), which
/// cannot happen for specs that passed [`check_mask_support`].
///
/// A stored sample is not a colour: a viewer runs it through `/Decode`
/// before it means anything. So the wanted colour value is turned into a
/// fraction of the component's range and then pushed back through the
/// inverse of that map, which is the identity only for the default
/// `[0 1]` per component.
pub(crate) fn fill_samples(spec: &ImageSpec, fill_color: Color) -> PdfResult<FillSamples> {
    if let ImageColorSpace::Indexed {
        base,
        hival,
        lookup,
        ..
    } = &spec.color_space
    {
        return indexed_fill_samples(spec.bpc, base, *hival, lookup, fill_color);
    }
    let family = spec.color_space.device_family().ok_or_else(|| {
        PdfError::Unsupported(format!(
            "fill colour cannot be expressed in image colour space {:?}",
            spec.color_space
        ))
    })?;
    Ok(FillSamples::Direct(
        device_fill_bytes(family, fill_color)
            .into_iter()
            .enumerate()
            .map(|(component, value)| {
                store_sample(
                    value,
                    decode_range(spec.decode.as_deref(), component),
                    spec.bpc,
                )
            })
            .collect(),
    ))
}

/// The fill colour as 8-bit samples of one device family, before any
/// `/Decode` map or bit-depth rescale. Shared by the device spaces and
/// by the base space of an Indexed palette, whose entries are 8-bit
/// base-space bytes whatever the image's own bit depth is.
fn device_fill_bytes(family: DeviceFamily, fill_color: Color) -> Vec<u8> {
    let r = fill_color.r;
    let g = fill_color.g;
    let b = fill_color.b;
    match family {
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
    }
}

/// The index to write into an Indexed image's masked pixels.
///
/// Masking stays in index space: converting the image to its base space
/// would inflate a 4 bpc palette image sixfold and force a rewrite of
/// `/BitsPerComponent` on every masked image. So the fill colour has to
/// become an index. When the bit depth leaves an unused code point the
/// exact colour is appended to the palette; when every code point is
/// taken the nearest entry is used, and the caller reports that as an
/// approximation rather than passing it off as the requested fill,
/// unless the palette already held the fill colour exactly.
fn indexed_fill_samples(
    bpc: u8,
    base: &ImageColorSpace,
    hival: u8,
    lookup: &[u8],
    fill_color: Color,
) -> PdfResult<FillSamples> {
    let family = base.device_family().ok_or_else(|| {
        PdfError::Unsupported(format!(
            "fill colour cannot be expressed in indexed base colour space {base:?}"
        ))
    })?;
    let fill_base = device_fill_bytes(family, fill_color);
    let components = fill_base.len();
    let entries = usize::from(hival) + 1;
    // Every value a sample of this depth can hold is a code point, so
    // the palette has room whenever the top one is still unused.
    let capacity = 1usize << bpc;
    if entries < capacity {
        // The resolver only checks the lookup is long enough, so trim
        // any trailing slack: the appended entry has to land exactly at
        // index hival + 1.
        let mut grown = lookup.to_vec();
        grown.truncate(entries * components);
        grown.extend_from_slice(&fill_base);
        return Ok(FillSamples::Indexed {
            // entries < capacity <= 256 bounds hival at 254 here, so
            // neither the index nor the new hival can overflow.
            index: u16::from(hival) + 1,
            grown_lookup: Some(grown),
            hival: hival + 1,
            approximated: false,
        });
    }
    let mut best_index = 0u16;
    let mut best_distance = u64::MAX;
    // An entry past the last code point the bit depth can address is
    // not a candidate: writing its index would store the low bpc bits
    // and paint some other entry's colour. Malformed files that declare
    // more entries than the depth allows lose the unreachable tail here
    // rather than in the sample writer.
    for index in 0..entries.min(capacity) {
        let start = index * components;
        let Some(entry) = lookup.get(start..start + components) else {
            break;
        };
        let distance: u64 = entry
            .iter()
            .zip(&fill_base)
            .map(|(entry, fill)| {
                let delta = i64::from(*entry) - i64::from(*fill);
                (delta * delta) as u64
            })
            .sum();
        if distance < best_distance {
            best_distance = distance;
            best_index = index as u16;
        }
        if best_distance == 0 {
            // Nothing beats an exact match, and the lowest such index
            // keeps the choice deterministic.
            break;
        }
    }
    Ok(FillSamples::Indexed {
        index: best_index,
        grown_lookup: None,
        hival,
        // A full palette that already holds the fill colour renders it
        // exactly, so there is nothing to report. Only a substitution
        // that changes the colour is an approximation.
        approximated: best_distance != 0,
    })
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

    /// Masked JPEGs must not depend on who hands the samples to the encoder.
    #[test]
    fn samples_encode_like_the_formats_of_the_encoder() {
        use jpeg_encoder::ColorType::{Cmyk, Luma, Rgb};
        for (components, format) in [(1, Luma), (3, Rgb), (4, Cmyk)] {
            let (width, height) = (37u16, 21u16);
            let len = usize::from(width) * usize::from(height) * components;
            let samples: Vec<u8> = (0..len).map(|i| (i * i / 7 + i * 31) as u8).collect();
            let (mut ours, mut theirs) = (Vec::new(), Vec::new());
            JpegEncoder::new(&mut ours, 85)
                .encode_image(Samples {
                    samples: &samples,
                    width,
                    height,
                    components,
                })
                .expect("ours");
            JpegEncoder::new(&mut theirs, 85)
                .encode(&samples, width, height, format)
                .expect("theirs");
            assert_eq!(ours, theirs, "{components} components");
        }
    }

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

    fn indexed_spec_for_test(bpc: u8, hival: u8, lookup: Vec<u8>) -> ImageSpec {
        spec_for_test(
            ImageColorSpace::Indexed {
                base: Box::new(ImageColorSpace::DeviceRgb),
                base_value: Box::new(PdfValue::Name("DeviceRGB".to_string())),
                hival,
                lookup,
            },
            bpc,
        )
    }

    /// The device samples of a fill, for the colour spaces that have
    /// them. An index fill here would mean the spec and the caller
    /// disagreed about what the samples mean.
    fn direct(fill: FillSamples) -> Vec<u16> {
        match fill {
            FillSamples::Direct(samples) => samples,
            FillSamples::Indexed { .. } => panic!("expected a direct device fill"),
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
        assert_eq!(direct(fill_samples(&gray8, Color::BLACK).unwrap()), vec![0]);
        let gray4 = spec_for_test(ImageColorSpace::DeviceGray, 4);
        assert_eq!(
            direct(
                fill_samples(
                    &gray4,
                    Color {
                        r: 255,
                        g: 255,
                        b: 255
                    }
                )
                .unwrap()
            ),
            vec![15]
        );
        let cmyk8 = spec_for_test(ImageColorSpace::DeviceCmyk, 8);
        assert_eq!(
            direct(fill_samples(&cmyk8, Color::BLACK).unwrap()),
            vec![0, 0, 0, 255]
        );
    }

    #[test]
    fn fill_samples_routes_cal_and_icc_spaces_through_their_device_rule() {
        // CalGray is the gray rule, CalRGB and an RGB ICC profile the RGB
        // one: the fill block is flat, so the colorimetric shift cannot
        // change which pixels it covers.
        let cal_gray = spec_for_test(ImageColorSpace::CalGray, 8);
        assert_eq!(
            direct(fill_samples(&cal_gray, Color::BLACK).unwrap()),
            vec![0]
        );
        let cal_rgb = spec_for_test(ImageColorSpace::CalRgb, 8);
        assert_eq!(
            direct(
                fill_samples(
                    &cal_rgb,
                    Color {
                        r: 10,
                        g: 20,
                        b: 30
                    }
                )
                .unwrap()
            ),
            vec![10, 20, 30]
        );
        let icc_cmyk = spec_for_test(
            ImageColorSpace::IccBased {
                equivalent: Box::new(ImageColorSpace::DeviceCmyk),
            },
            8,
        );
        assert_eq!(
            direct(fill_samples(&icc_cmyk, Color::BLACK).unwrap()),
            vec![0, 0, 0, 255]
        );
    }

    #[test]
    fn indexed_fill_appends_when_palette_has_room() {
        // 2 bpc, hival 2 (three entries), room for one more.
        let spec = indexed_spec_for_test(2, 2, vec![255, 0, 0, 0, 255, 0, 255, 255, 255]);
        match fill_samples(&spec, Color::BLACK).unwrap() {
            FillSamples::Indexed {
                index,
                grown_lookup,
                hival,
                approximated,
            } => {
                assert_eq!(index, 3);
                assert_eq!(hival, 3);
                assert_eq!(
                    grown_lookup.unwrap(),
                    vec![255, 0, 0, 0, 255, 0, 255, 255, 255, 0, 0, 0]
                );
                assert!(!approximated);
            }
            FillSamples::Direct(_) => panic!("expected Indexed, got Direct"),
        }
    }

    #[test]
    fn indexed_fill_nearest_entry_when_palette_is_full() {
        // 2 bpc, hival 3 (full). Entries: red, green, dark gray, white.
        // Nearest to black is dark gray at index 2.
        let spec =
            indexed_spec_for_test(2, 3, vec![255, 0, 0, 0, 255, 0, 16, 16, 16, 255, 255, 255]);
        match fill_samples(&spec, Color::BLACK).unwrap() {
            FillSamples::Indexed {
                index,
                grown_lookup,
                approximated,
                ..
            } => {
                assert_eq!(index, 2);
                assert!(grown_lookup.is_none());
                assert!(approximated);
            }
            FillSamples::Direct(_) => panic!("expected Indexed, got Direct"),
        }
    }

    #[test]
    fn indexed_fill_at_8bpc_appends_until_the_palette_is_full() {
        // 8 bpc leaves room up to hival 254; at 255 every code point is
        // spoken for and the nearest entry has to do.
        let mut lookup = vec![0u8; 255 * 3];
        lookup[3 * 254] = 4;
        lookup[3 * 254 + 1] = 4;
        lookup[3 * 254 + 2] = 4;
        let spec = indexed_spec_for_test(8, 254, lookup.clone());
        match fill_samples(&spec, Color::BLACK).unwrap() {
            FillSamples::Indexed { index, hival, .. } => {
                assert_eq!(index, 255);
                assert_eq!(hival, 255);
            }
            FillSamples::Direct(_) => panic!("expected Indexed"),
        }
        // One entry more and the append would need index 256, which no
        // 8 bpc sample can hold, so an existing entry has to serve.
        lookup.extend_from_slice(&[8, 8, 8]);
        let spec = indexed_spec_for_test(8, 255, lookup);
        match fill_samples(&spec, Color::BLACK).unwrap() {
            FillSamples::Indexed {
                index,
                grown_lookup,
                hival,
                approximated,
            } => {
                // Entry 0 is (0, 0, 0), an exact match for the fill, so
                // the palette does not grow and nothing is approximated.
                assert_eq!(index, 0);
                assert!(grown_lookup.is_none());
                assert_eq!(hival, 255);
                assert!(!approximated);
            }
            FillSamples::Direct(_) => panic!("expected Indexed"),
        }
    }

    #[test]
    fn indexed_fill_exact_hit_in_a_full_palette_is_not_approximated() {
        // 2 bpc, hival 3 (full). Entries: red, green, black, white. The
        // palette cannot grow, but it already renders the fill colour
        // exactly, so the mask is byte-exact and the report must not
        // call it an approximation.
        let spec = indexed_spec_for_test(2, 3, vec![255, 0, 0, 0, 255, 0, 0, 0, 0, 255, 255, 255]);
        match fill_samples(&spec, Color::BLACK).unwrap() {
            FillSamples::Indexed {
                index,
                grown_lookup,
                hival,
                approximated,
            } => {
                assert_eq!(index, 2);
                assert!(grown_lookup.is_none());
                assert_eq!(hival, 3);
                assert!(!approximated);
            }
            FillSamples::Direct(_) => panic!("expected Indexed, got Direct"),
        }
    }

    #[test]
    fn fill_samples_inverts_the_decode_map() {
        // /Decode [1 0] on 8 bpc DeviceGray: to render black (value 0.0)
        // the stored sample must be 255.
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 8);
        spec.decode = Some(vec![1.0, 0.0]);
        assert_eq!(
            direct(fill_samples(&spec, Color::BLACK).unwrap()),
            vec![255]
        );
        // And white fill stores 0.
        assert_eq!(
            direct(
                fill_samples(
                    &spec,
                    Color {
                        r: 255,
                        g: 255,
                        b: 255
                    }
                )
                .unwrap()
            ),
            vec![0]
        );
    }

    #[test]
    fn fill_samples_partial_range_decode() {
        // /Decode [0 0.5] on 8 bpc gray: black (0.0) stores 0, and a
        // mid-gray fill of value 0.5 stores 255 (the range's top).
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 8);
        spec.decode = Some(vec![0.0, 0.5]);
        assert_eq!(direct(fill_samples(&spec, Color::BLACK).unwrap()), vec![0]);
        assert_eq!(
            direct(
                fill_samples(
                    &spec,
                    Color {
                        r: 128,
                        g: 128,
                        b: 128
                    }
                )
                .unwrap()
            ),
            vec![255]
        );
    }

    #[test]
    fn fill_samples_inverts_each_component_separately() {
        // Only the green channel is inverted, so a black fill stores 0
        // for red and blue and 255 for green.
        let mut spec = spec_for_test(ImageColorSpace::DeviceRgb, 8);
        spec.decode = Some(vec![0.0, 1.0, 1.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            direct(fill_samples(&spec, Color::BLACK).unwrap()),
            vec![0, 255, 0]
        );
    }

    #[test]
    fn fill_samples_inverts_at_reduced_bit_depth() {
        // /Decode [1 0] at 4 bpc: black stores the top of the range, 15.
        let mut spec = spec_for_test(ImageColorSpace::DeviceGray, 4);
        spec.decode = Some(vec![1.0, 0.0]);
        assert_eq!(direct(fill_samples(&spec, Color::BLACK).unwrap()), vec![15]);
    }
}
