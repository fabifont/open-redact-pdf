//! File-aware Image XObject description.
//!
//! An image dictionary alone does not say what its samples mean:
//! `/ColorSpace` can be a device name, a name that only makes sense
//! against the page's `/Resources /ColorSpace` dictionary, an indirect
//! reference, or an array whose meaning lives in another object
//! (`[/ICCBased 13 0 R]`, `[/Indexed /DeviceRGB 255 14 0 R]`). This
//! module resolves all of that against the [`PdfFile`] once, so the
//! rewriting paths in `image_mask.rs` stay file-blind and every support
//! decision is taken from a single resolved [`ImageSpec`].
//!
//! [`check_mask_support`] is the one gate that decides whether the
//! partial-mask path can handle an image. It never decodes anything, so
//! it can also answer the question ahead of time.

use pdf_objects::{
    ObjectRef, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue, decode_stream,
};

/// Deepest `/ColorSpace` indirection chain we follow. Legal files never
/// come close; a deeper chain is either a cycle or an abuse, and is
/// reported as an unresolved colour space rather than followed.
const MAX_COLOR_SPACE_DEPTH: u8 = 4;

/// Report label for an image whose colour space entry is absent. A null
/// entry reads the same way: PDF 32000-1 7.3.9 makes null equivalent to
/// omitting the key, and the rest of this module already treats
/// `/Filter`, `/Decode`, `/SMask` and `/Mask` that way.
const MISSING_COLOR_SPACE: &str = "missing /ColorSpace";

/// The device rule a fill colour is converted through before it is
/// written into an image's samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceFamily {
    Gray,
    Rgb,
    Cmyk,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ImageColorSpace {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    CalGray,
    CalRgb,
    /// ICC profile stream resolved to the device space it renders
    /// through: /Alternate when present, else /N 1, 3 or 4.
    IccBased {
        equivalent: Box<ImageColorSpace>,
    },
    /// Samples are palette indices. `base_value` keeps the original
    /// base-space PdfValue so a grown palette can be written back.
    Indexed {
        base: Box<ImageColorSpace>,
        base_value: Box<PdfValue>,
        hival: u8,
        lookup: Vec<u8>,
    },
    /// Resolved but outside the mask path (Lab, Separation, DeviceN,
    /// Pattern, unresolvable names). The string is the report label.
    Other(String),
}

impl ImageColorSpace {
    /// Samples per pixel: 1 for gray/indexed, 3 for RGB, 4 for CMYK.
    /// None for Other.
    pub(crate) fn components(&self) -> Option<u8> {
        match self {
            ImageColorSpace::DeviceGray | ImageColorSpace::CalGray => Some(1),
            ImageColorSpace::DeviceRgb | ImageColorSpace::CalRgb => Some(3),
            ImageColorSpace::DeviceCmyk => Some(4),
            ImageColorSpace::IccBased { equivalent } => equivalent.components(),
            ImageColorSpace::Indexed { .. } => Some(1),
            ImageColorSpace::Other(_) => None,
        }
    }

    /// The device rule the fill colour is converted through. None for
    /// Indexed (handled in index space) and Other.
    pub(crate) fn device_family(&self) -> Option<DeviceFamily> {
        match self {
            ImageColorSpace::DeviceGray | ImageColorSpace::CalGray => Some(DeviceFamily::Gray),
            ImageColorSpace::DeviceRgb | ImageColorSpace::CalRgb => Some(DeviceFamily::Rgb),
            ImageColorSpace::DeviceCmyk => Some(DeviceFamily::Cmyk),
            ImageColorSpace::IccBased { equivalent } => equivalent.device_family(),
            ImageColorSpace::Indexed { .. } | ImageColorSpace::Other(_) => None,
        }
    }
}

/// Everything the mask paths need to know about one Image XObject,
/// resolved against the file it lives in.
#[derive(Debug, Clone)]
pub(crate) struct ImageSpec {
    pub width: u32,
    pub height: u32,
    pub bpc: u8,
    pub color_space: ImageColorSpace,
    // Resolved here so the codec paths never re-read the dictionary.
    // The mask paths invert this map when they compute stored samples,
    // so a `[1 0]` image still masks to the colour the plan asked for.
    pub decode: Option<Vec<f64>>,
    pub filters: Vec<String>,
    pub smask: Option<ObjectRef>,
    pub mask: Option<PdfValue>,
    pub image_mask: bool,
}

/// Which decode-and-re-encode path a supported spec routes to.
pub(crate) enum MaskPath {
    Packed,
    Jpeg,
}

pub(crate) fn resolve_image_spec(
    file: &PdfFile,
    resources: &PdfDictionary,
    dict: &PdfDictionary,
) -> PdfResult<ImageSpec> {
    // Resolved, like the `/Subtype` read that classified this XObject as an
    // image in the first place (`load_xobjects`). A guard that reads only
    // the direct spelling would refuse the very dictionary that read sent
    // here.
    if dict
        .get("Subtype")
        .and_then(|value| file.resolve(value).ok())
        .and_then(PdfValue::as_name)
        != Some("Image")
    {
        return Err(PdfError::Unsupported(
            "image-mask path requires /Subtype /Image".to_string(),
        ));
    }

    let image_mask = dict
        .get("ImageMask")
        .map(|value| file.resolve(value))
        .transpose()?
        .and_then(PdfValue::as_bool)
        .unwrap_or(false);

    let width = resolved_integer(file, dict.get("Width"))?
        .ok_or_else(|| PdfError::Corrupt("Image XObject is missing /Width".to_string()))?;
    let height = resolved_integer(file, dict.get("Height"))?
        .ok_or_else(|| PdfError::Corrupt("Image XObject is missing /Height".to_string()))?;
    if width <= 0 || height <= 0 {
        return Err(PdfError::Corrupt(
            "Image XObject /Width or /Height is zero".to_string(),
        ));
    }
    // The sample grid is indexed in `u32` while `/Width` arrives as an
    // unbounded `i64`, so the conversion is checked: a positive multiple
    // of 2^32 would otherwise truncate to zero and hand the mask path an
    // empty grid. The geometry pass refuses such a dimension on the base
    // image, but an `/SMask` or stencil `/Mask` dictionary reaches this
    // resolver without passing through it, so this is the only place its
    // own dimensions are judged. Unsupported rather than Corrupt, so an
    // absurd alpha routes the whole image group to the loud fallback the
    // plan's policy governs.
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err(PdfError::Unsupported(format!(
            "Image XObject dimensions {width}x{height} are outside the supported pixel grid"
        )));
    };

    // A stencil mask carries no colour space entry and is 1 bit per
    // sample by definition, so neither is read from the dictionary.
    let (bpc, color_space) = if image_mask {
        (1u8, ImageColorSpace::DeviceGray)
    } else {
        let bpc = resolved_integer(file, dict.get("BitsPerComponent"))?.unwrap_or(8);
        if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
            return Err(PdfError::Corrupt(format!(
                "Image XObject /BitsPerComponent {bpc} is not a legal value"
            )));
        }
        let color_space = match dict.get("ColorSpace") {
            None | Some(PdfValue::Null) => ImageColorSpace::Other(MISSING_COLOR_SPACE.to_string()),
            Some(value) => resolve_color_space(file, resources, value, 0)?,
        };
        (bpc as u8, color_space)
    };

    let decode = match dict
        .get("Decode")
        .map(|value| file.resolve(value))
        .transpose()?
    {
        None | Some(PdfValue::Null) => None,
        Some(PdfValue::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let number = file.resolve(item)?.as_number().ok_or_else(|| {
                    PdfError::Corrupt("Image /Decode entry is not a number".to_string())
                })?;
                values.push(number);
            }
            Some(values)
        }
        Some(_) => {
            return Err(PdfError::Corrupt(
                "Image /Decode is not an array".to_string(),
            ));
        }
    };

    let smask = match dict.get("SMask") {
        None | Some(PdfValue::Null) => None,
        Some(PdfValue::Reference(reference)) => Some(*reference),
        Some(_) => {
            return Err(PdfError::Corrupt(
                "Image /SMask is not an indirect reference".to_string(),
            ));
        }
    };

    // /Mask is either a stencil-mask stream reference or a colour-key
    // array. Keep the reference as-is for the former, but flatten one
    // level of indirection so a colour-key array written as an indirect
    // object reads the same as a direct one.
    let mask = match dict.get("Mask") {
        None | Some(PdfValue::Null) => None,
        Some(value @ PdfValue::Reference(_)) => match file.resolve(value) {
            Ok(PdfValue::Array(items)) => Some(PdfValue::Array(items.clone())),
            _ => Some(value.clone()),
        },
        Some(value) => Some(value.clone()),
    };

    Ok(ImageSpec {
        width,
        height,
        bpc,
        color_space,
        decode,
        filters: collect_filter_names(dict)?,
        smask,
        mask,
        image_mask,
    })
}

/// Resolve the spec of an alpha image: an `/SMask` target, or the
/// stencil stream an image's `/Mask` points at. Same as
/// [`resolve_image_spec`] except for the two ways an alpha differs from
/// a colour image.
///
/// A missing `/ColorSpace` defaults to `/DeviceGray` rather than being
/// reported as missing: an `/SMask` has one component by definition
/// (PDF 32000-1 8.9.5.4), so an absent entry says nothing the samples do
/// not already say. And `/ImageMask true` is tolerated and cleared,
/// because the caller rewrites the stencil's samples directly at the
/// 1 bpc gray layout the flag already implies, which is exactly what
/// making a stencil paint over a region needs.
///
/// No page resources are consulted: an alpha stream is reached through
/// the image dictionary, not through a resource name, so a colour space
/// that only resolves against a page would be a colour space this alpha
/// cannot legally carry. Such a spec stays unresolved and
/// [`check_mask_support`] refuses it.
pub(crate) fn resolve_alpha_spec(file: &PdfFile, dict: &PdfDictionary) -> PdfResult<ImageSpec> {
    let mut spec = resolve_image_spec(file, &PdfDictionary::default(), dict)?;
    spec.image_mask = false;
    if spec.color_space == ImageColorSpace::Other(MISSING_COLOR_SPACE.to_string()) {
        spec.color_space = ImageColorSpace::DeviceGray;
    }
    Ok(spec)
}

/// Dict-only support check, never decodes. Single gate shared by the
/// mask path and any pre-flight pass, so the two cannot drift. Checks in
/// blocker-first order: /ImageMask, filter chain, colour space, bit
/// depth, /Decode.
pub(crate) fn check_mask_support(spec: &ImageSpec) -> PdfResult<()> {
    if spec.image_mask {
        return Err(PdfError::Unsupported(
            "stencil masks (/ImageMask true) cannot be partially masked".to_string(),
        ));
    }
    if classify_mask_path(spec).is_none() {
        return Err(PdfError::Unsupported(format!(
            "Image XObject filter chain {:?} is not supported",
            spec.filters
        )));
    }
    match &spec.color_space {
        // Cal* and ICCBased fold onto the device rule they render
        // through. The masked block is a flat fill, so the /Gamma,
        // /WhitePoint or profile shift only changes the exact shade it
        // renders as, never which pixels it covers.
        ImageColorSpace::DeviceGray
        | ImageColorSpace::DeviceRgb
        | ImageColorSpace::DeviceCmyk
        | ImageColorSpace::CalGray
        | ImageColorSpace::CalRgb => {}
        ImageColorSpace::IccBased { equivalent } if equivalent.device_family().is_some() => {}
        ImageColorSpace::Indexed { base, .. } if base.device_family().is_some() => {
            // Indexed is masked in index space, which the DCTDecode path
            // cannot carry: it re-encodes through the decoder's own
            // component space. classify_mask_path is filter-only, so a
            // legal file never lands here; the arm keeps a future gate
            // change from writing palette indices into JPEG samples.
            if matches!(classify_mask_path(spec), Some(MaskPath::Jpeg)) {
                return Err(PdfError::Unsupported(
                    "Image XObject [/Indexed ...] on the DCTDecode path is not supported"
                        .to_string(),
                ));
            }
        }
        other => {
            return Err(PdfError::Unsupported(format!(
                "Image XObject colour space {} is not supported",
                color_space_label(other)
            )));
        }
    }
    // A fax stream is bilevel by construction: the decoder emits one bit
    // per pixel and nothing else. A dictionary that claims otherwise
    // describes samples the codec cannot produce, so the mask path would
    // be reading its own guess rather than the image, and the image falls
    // back instead.
    if is_ccitt_chain(&spec.filters) {
        if spec.color_space.device_family() != Some(DeviceFamily::Gray) {
            return Err(PdfError::Unsupported(format!(
                "Image XObject /CCITTFaxDecode colour space {} is not supported (only a gray device colour space)",
                color_space_label(&spec.color_space)
            )));
        }
        if spec.bpc != 1 {
            return Err(PdfError::Unsupported(format!(
                "Image XObject /CCITTFaxDecode /BitsPerComponent {} is not supported (only 1)",
                spec.bpc
            )));
        }
    }
    // Sub-byte depths are a packed-path capability: the packed writer
    // masks at native depth, so /BitsPerComponent and /ColorSpace stay
    // as they were. The JPEG path re-encodes through the decoder's own
    // 8 bpc sample space, which cannot express them, and 16 bpc stays
    // out on both paths.
    let jpeg = matches!(classify_mask_path(spec), Some(MaskPath::Jpeg));
    let supported = if jpeg {
        spec.bpc == 8
    } else {
        matches!(spec.bpc, 1 | 2 | 4 | 8)
    };
    if !supported {
        return Err(PdfError::Unsupported(format!(
            "Image XObject /BitsPerComponent {} is not supported (only {})",
            spec.bpc,
            if jpeg {
                "8 on the DCTDecode path"
            } else {
                "1, 2, 4 and 8"
            }
        )));
    }
    check_decode_support(spec)?;
    Ok(())
}

/// The mask path writes samples, not colours, so it can only honour a
/// `/Decode` map it can invert: one pair per component, finite, and wide
/// enough that some sample renders the fill colour.
fn check_decode_support(spec: &ImageSpec) -> PdfResult<()> {
    let Some(decode) = &spec.decode else {
        return Ok(());
    };
    if matches!(classify_mask_path(spec), Some(MaskPath::Jpeg)) {
        // The DCTDecode path re-encodes through the decoder's own sample
        // space, which carries no way to express the map.
        return Err(PdfError::Unsupported(
            "Image XObject /Decode on a DCTDecode image is not supported".to_string(),
        ));
    }
    if matches!(spec.color_space, ImageColorSpace::Indexed { .. }) {
        // Over an Indexed space the map runs on the index, not on a
        // colour: it decides which palette entry a stored sample picks.
        // Inverting that is rare enough to be easy to get silently
        // wrong, and getting it wrong paints some other palette colour
        // where the plan asked for the fill.
        return Err(PdfError::Unsupported(
            "Image XObject /Decode on an [/Indexed ...] image is not supported".to_string(),
        ));
    }
    // Reached only after the colour space check above, which admits no
    // space without a device family beyond Indexed, handled just above,
    // so the component count is always known.
    let components = usize::from(spec.color_space.components().unwrap_or(0));
    let expected = 2 * components;
    if decode.len() != expected {
        return Err(PdfError::Unsupported(format!(
            "Image XObject /Decode with {} entries instead of {expected} is not supported",
            decode.len()
        )));
    }
    for component in 0..components {
        let dmin = decode[2 * component];
        let dmax = decode[2 * component + 1];
        if !dmin.is_finite() || !dmax.is_finite() || (dmax - dmin).abs() <= 1e-9 {
            return Err(PdfError::Unsupported(format!(
                "Image XObject /Decode range [{dmin} {dmax}] for component {component} is not supported"
            )));
        }
    }
    Ok(())
}

/// Filters whose output is the packed sample bytes the mask path reads,
/// with the inline-image abbreviations PDF 32000-1 Table 94 allows. Each
/// one is decoded by `decode_stream`, predictors included, and the mask
/// path re-encodes to plain Flate afterwards, so any chain built from
/// them is safe. `JBIG2Decode` and `JPXDecode` stay out: nothing here
/// decodes them.
const PACKED_SAFE_FILTERS: &[&str] = &[
    "FlateDecode",
    "Fl",
    "LZWDecode",
    "LZW",
    "RunLengthDecode",
    "RL",
    "ASCII85Decode",
    "A85",
    "ASCIIHexDecode",
    "AHx",
];

/// `CCITTFaxDecode` and its inline-image abbreviation. It is not in
/// `PACKED_SAFE_FILTERS` because it can only ever be the last filter:
/// `decode_stream` turns coded runs into pixels, not into bytes another
/// filter could read.
const CCITT_FILTERS: &[&str] = &["CCITTFaxDecode", "CCF"];

/// True for a chain that ends in CCITT and wraps it in nothing but
/// packed-safe filters, which is what `decode_stream` accepts.
fn is_ccitt_chain(filters: &[String]) -> bool {
    match filters.split_last() {
        Some((last, leading)) => {
            CCITT_FILTERS.contains(&last.as_str())
                && leading
                    .iter()
                    .all(|filter| PACKED_SAFE_FILTERS.contains(&filter.as_str()))
        }
        None => false,
    }
}

pub(crate) fn classify_mask_path(spec: &ImageSpec) -> Option<MaskPath> {
    // DCTDecode has to be the whole chain: `mask_jpeg` reads the raw
    // stream bytes, so a wrapper like [/ASCII85Decode /DCTDecode] would
    // feed the JPEG decoder ASCII text.
    if spec.filters.iter().any(|filter| filter == "DCTDecode") {
        return match spec.filters.len() {
            1 => Some(MaskPath::Jpeg),
            _ => None,
        };
    }
    // A fax stream decodes to the same packed 1 bpc rows the packed path
    // already writes, and the mask path re-encodes to plain Flate, so the
    // codec does not survive the rewrite and does not have to.
    if is_ccitt_chain(&spec.filters) {
        return Some(MaskPath::Packed);
    }
    spec.filters
        .iter()
        .all(|filter| PACKED_SAFE_FILTERS.contains(&filter.as_str()))
        .then_some(MaskPath::Packed)
}

fn color_space_label(cs: &ImageColorSpace) -> String {
    match cs {
        ImageColorSpace::DeviceGray => "/DeviceGray".to_string(),
        ImageColorSpace::DeviceRgb => "/DeviceRGB".to_string(),
        ImageColorSpace::DeviceCmyk => "/DeviceCMYK".to_string(),
        ImageColorSpace::CalGray => "[/CalGray]".to_string(),
        ImageColorSpace::CalRgb => "[/CalRGB]".to_string(),
        ImageColorSpace::IccBased { equivalent } => {
            format!("[/ICCBased {}]", color_space_label(equivalent))
        }
        ImageColorSpace::Indexed { base, hival, .. } => {
            format!("[/Indexed {} {hival}]", color_space_label(base))
        }
        ImageColorSpace::Other(reason) => format!("({reason})"),
    }
}

fn resolve_color_space(
    file: &PdfFile,
    resources: &PdfDictionary,
    value: &PdfValue,
    depth: u8,
) -> PdfResult<ImageColorSpace> {
    if depth > MAX_COLOR_SPACE_DEPTH {
        return Ok(ImageColorSpace::Other(
            "colour space indirection is nested too deeply".to_string(),
        ));
    }
    match value {
        // Reached through a reference to a free object or an explicit
        // null; absent, not malformed.
        PdfValue::Null => Ok(ImageColorSpace::Other(MISSING_COLOR_SPACE.to_string())),
        PdfValue::Name(name) => resolve_color_space_name(file, resources, name, depth),
        PdfValue::Reference(_) => {
            let resolved = file.resolve(value)?;
            resolve_color_space(file, resources, resolved, depth + 1)
        }
        PdfValue::Array(items) => resolve_color_space_array(file, resources, items, depth),
        _ => Err(PdfError::Corrupt(
            "image /ColorSpace has unexpected type".to_string(),
        )),
    }
}

fn resolve_color_space_name(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
    depth: u8,
) -> PdfResult<ImageColorSpace> {
    match name {
        "DeviceGray" | "G" => return Ok(ImageColorSpace::DeviceGray),
        "DeviceRGB" | "RGB" => return Ok(ImageColorSpace::DeviceRgb),
        "DeviceCMYK" | "CMYK" => return Ok(ImageColorSpace::DeviceCmyk),
        "Pattern" => {
            return Err(PdfError::Corrupt(
                "Pattern is not a legal image colour space".to_string(),
            ));
        }
        _ => {}
    }
    // Anything else names an entry in the page's colour space resources.
    let Some(resource_value) = resources.get("ColorSpace") else {
        return Ok(ImageColorSpace::Other(format!(
            "named colour space /{name} not found in page resources"
        )));
    };
    let color_spaces = file.resolve_dict(resource_value)?;
    match color_spaces.get(name) {
        Some(entry) => resolve_color_space(file, resources, entry, depth + 1),
        None => Ok(ImageColorSpace::Other(format!(
            "named colour space /{name} not found in page resources"
        ))),
    }
}

fn resolve_color_space_array(
    file: &PdfFile,
    resources: &PdfDictionary,
    items: &[PdfValue],
    depth: u8,
) -> PdfResult<ImageColorSpace> {
    let family = items.first().and_then(PdfValue::as_name).ok_or_else(|| {
        PdfError::Corrupt("image /ColorSpace array has no family name".to_string())
    })?;
    match family {
        "ICCBased" => resolve_iccbased(file, resources, items, depth),
        "Indexed" | "I" => resolve_indexed(file, resources, items, depth),
        "CalGray" => Ok(ImageColorSpace::CalGray),
        "CalRGB" => Ok(ImageColorSpace::CalRgb),
        "DeviceGray" | "G" => Ok(ImageColorSpace::DeviceGray),
        "DeviceRGB" | "RGB" => Ok(ImageColorSpace::DeviceRgb),
        "DeviceCMYK" | "CMYK" => Ok(ImageColorSpace::DeviceCmyk),
        other => Ok(ImageColorSpace::Other(format!("[/{other} ...]"))),
    }
}

fn resolve_iccbased(
    file: &PdfFile,
    resources: &PdfDictionary,
    items: &[PdfValue],
    depth: u8,
) -> PdfResult<ImageColorSpace> {
    let Some(PdfValue::Reference(profile_ref)) = items.get(1) else {
        return Err(PdfError::Corrupt(
            "[/ICCBased ...] requires an indirect profile stream".to_string(),
        ));
    };
    // The profile is a stream, so PdfFile::resolve would reject it; it
    // has to be fetched as an object.
    let PdfObject::Stream(profile) = file.get_object(*profile_ref)? else {
        return Err(PdfError::Corrupt(
            "[/ICCBased ...] profile object is not a stream".to_string(),
        ));
    };
    // A null /Alternate is an absent /Alternate, so /N still decides.
    let alternate = profile
        .dict
        .get("Alternate")
        .filter(|value| !matches!(value, PdfValue::Null));
    let equivalent = match alternate {
        Some(alternate) => resolve_color_space(file, resources, alternate, depth + 1)?,
        None => match resolved_integer(file, profile.dict.get("N"))? {
            Some(1) => ImageColorSpace::DeviceGray,
            Some(3) => ImageColorSpace::DeviceRgb,
            Some(4) => ImageColorSpace::DeviceCmyk,
            Some(other) => return Ok(ImageColorSpace::Other(format!("[/ICCBased /N {other}]"))),
            None => {
                return Ok(ImageColorSpace::Other(
                    "[/ICCBased ...] without /Alternate or /N".to_string(),
                ));
            }
        },
    };
    if equivalent.device_family().is_none() {
        return Ok(ImageColorSpace::Other(format!(
            "[/ICCBased {}]",
            color_space_label(&equivalent)
        )));
    }
    Ok(ImageColorSpace::IccBased {
        equivalent: Box::new(equivalent),
    })
}

fn resolve_indexed(
    file: &PdfFile,
    resources: &PdfDictionary,
    items: &[PdfValue],
    depth: u8,
) -> PdfResult<ImageColorSpace> {
    if items.len() < 4 {
        return Err(PdfError::Corrupt(
            "[/Indexed ...] needs a base space, a hival and a lookup".to_string(),
        ));
    }
    let base = resolve_color_space(file, resources, &items[1], depth + 1)?;
    let Some(base_components) = base.components().filter(|_| base.device_family().is_some()) else {
        return Ok(ImageColorSpace::Other(format!(
            "[/Indexed {} ...]",
            color_space_label(&base)
        )));
    };
    let hival = resolved_integer(file, Some(&items[2]))?
        .filter(|value| (0..=255).contains(value))
        .ok_or_else(|| PdfError::Corrupt("[/Indexed ...] /hival is not in 0..=255".to_string()))?
        as u8;
    let lookup = resolve_indexed_lookup(file, &items[3])?;
    let expected = (usize::from(hival) + 1) * usize::from(base_components);
    if lookup.len() < expected {
        return Err(PdfError::Corrupt(format!(
            "[/Indexed ...] lookup table has {} bytes, expected at least {expected}",
            lookup.len()
        )));
    }
    Ok(ImageColorSpace::Indexed {
        base: Box::new(base),
        base_value: Box::new(items[1].clone()),
        hival,
        lookup,
    })
}

fn resolve_indexed_lookup(file: &PdfFile, value: &PdfValue) -> PdfResult<Vec<u8>> {
    match value {
        PdfValue::String(bytes) => Ok(bytes.0.clone()),
        // The palette may itself be a compressed stream.
        PdfValue::Reference(reference) => match file.get_object(*reference)? {
            PdfObject::Value(PdfValue::String(bytes)) => Ok(bytes.0.clone()),
            PdfObject::Stream(stream) => decode_stream(stream),
            _ => Err(PdfError::Corrupt(
                "[/Indexed ...] lookup object is neither a string nor a stream".to_string(),
            )),
        },
        _ => Err(PdfError::Corrupt(
            "[/Indexed ...] lookup is neither a string nor a stream".to_string(),
        )),
    }
}

fn collect_filter_names(dict: &PdfDictionary) -> PdfResult<Vec<String>> {
    match dict.get("Filter") {
        None | Some(PdfValue::Null) => Ok(Vec::new()),
        Some(PdfValue::Name(name)) => Ok(vec![name.clone()]),
        Some(PdfValue::Array(values)) => values
            .iter()
            .map(|value| {
                value.as_name().map(str::to_string).ok_or_else(|| {
                    PdfError::Corrupt("Image /Filter array entry is not a name".to_string())
                })
            })
            .collect(),
        Some(_) => Err(PdfError::Corrupt(
            "Image /Filter has unexpected type".to_string(),
        )),
    }
}

fn resolved_integer(file: &PdfFile, value: Option<&PdfValue>) -> PdfResult<Option<i64>> {
    match value {
        None | Some(PdfValue::Null) => Ok(None),
        Some(value) => Ok(file.resolve(value)?.as_integer()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_objects::{ObjectRef, PdfObject, PdfStream, XrefForm};
    use std::collections::BTreeMap;

    fn empty_file() -> PdfFile {
        PdfFile {
            version: "1.7".to_string(),
            objects: BTreeMap::new(),
            trailer: PdfDictionary::default(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        }
    }

    fn image_dict(cs: PdfValue, bpc: i64) -> PdfDictionary {
        let mut dict = PdfDictionary::default();
        dict.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        dict.insert("Width".to_string(), PdfValue::Integer(4));
        dict.insert("Height".to_string(), PdfValue::Integer(4));
        dict.insert("BitsPerComponent".to_string(), PdfValue::Integer(bpc));
        dict.insert("ColorSpace".to_string(), cs);
        dict
    }

    #[test]
    fn resolves_direct_device_names() {
        let file = empty_file();
        let resources = PdfDictionary::default();
        let dict = image_dict(PdfValue::Name("DeviceRGB".to_string()), 8);
        let spec = resolve_image_spec(&file, &resources, &dict).unwrap();
        assert_eq!(spec.color_space, ImageColorSpace::DeviceRgb);
        assert_eq!(spec.color_space.components(), Some(3));
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn accepts_an_image_whose_subtype_is_indirect() {
        // `load_xobjects` resolves `/Subtype` before it decides an XObject
        // is an image and sends its dictionary here. A guard reading only
        // the direct spelling would then refuse a dictionary that read
        // already accepted, failing the whole apply on a document whose
        // only unusual trait is where it put a name.
        let mut file = empty_file();
        file.insert_object(
            ObjectRef::new(1, 0),
            PdfObject::Value(PdfValue::Name("Image".to_string())),
        );
        let resources = PdfDictionary::default();
        let mut dict = image_dict(PdfValue::Name("DeviceRGB".to_string()), 8);
        dict.insert(
            "Subtype".to_string(),
            PdfValue::Reference(ObjectRef::new(1, 0)),
        );
        let spec = resolve_image_spec(&file, &resources, &dict).expect("indirect /Subtype");
        assert_eq!(spec.color_space, ImageColorSpace::DeviceRgb);
    }

    #[test]
    fn resolves_named_colour_space_through_resources() {
        let file = empty_file();
        let mut cs_dict = PdfDictionary::default();
        cs_dict.insert("CS0".to_string(), PdfValue::Name("DeviceRGB".to_string()));
        let mut resources = PdfDictionary::default();
        resources.insert("ColorSpace".to_string(), PdfValue::Dictionary(cs_dict));
        let dict = image_dict(PdfValue::Name("CS0".to_string()), 8);
        let spec = resolve_image_spec(&file, &resources, &dict).unwrap();
        assert_eq!(spec.color_space, ImageColorSpace::DeviceRgb);
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn resolves_iccbased_profile_stream_and_accepts_it() {
        let mut file = empty_file();
        let profile_ref = ObjectRef {
            object_number: 5,
            generation: 0,
        };
        let mut profile_dict = PdfDictionary::default();
        profile_dict.insert("N".to_string(), PdfValue::Integer(3));
        file.objects.insert(
            profile_ref,
            PdfObject::Stream(PdfStream {
                dict: profile_dict,
                data: Vec::new(),
            }),
        );
        file.max_object_number = 5;
        let cs = PdfValue::Array(vec![
            PdfValue::Name("ICCBased".to_string()),
            PdfValue::Reference(profile_ref),
        ]);
        let dict = image_dict(cs, 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::IccBased {
                equivalent: Box::new(ImageColorSpace::DeviceRgb)
            }
        );
        // The profile only shifts how the surviving pixels render; the
        // masked block is a flat fill, so the device rule underneath is
        // enough to express it.
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn cal_spaces_are_accepted_through_their_device_rule() {
        let file = empty_file();
        for (family, expected) in [
            ("CalGray", ImageColorSpace::CalGray),
            ("CalRGB", ImageColorSpace::CalRgb),
        ] {
            let cs = PdfValue::Array(vec![
                PdfValue::Name(family.to_string()),
                PdfValue::Dictionary(PdfDictionary::default()),
            ]);
            let dict = image_dict(cs, 8);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert_eq!(spec.color_space, expected, "[/{family} ...]");
            assert!(check_mask_support(&spec).is_ok(), "[/{family} ...]");
        }
    }

    #[test]
    fn resolves_indexed_with_string_lookup_and_accepts_it() {
        let file = empty_file();
        let cs = PdfValue::Array(vec![
            PdfValue::Name("Indexed".to_string()),
            PdfValue::Name("DeviceRGB".to_string()),
            PdfValue::Integer(1),
            PdfValue::String(pdf_objects::PdfString(vec![0, 0, 0, 255, 255, 255])),
        ]);
        let dict = image_dict(cs, 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        match &spec.color_space {
            ImageColorSpace::Indexed {
                base,
                hival,
                lookup,
                ..
            } => {
                assert_eq!(**base, ImageColorSpace::DeviceRgb);
                assert_eq!(*hival, 1);
                assert_eq!(lookup.len(), 6);
            }
            other => panic!("expected Indexed, got {other:?}"),
        }
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn indexed_with_a_decode_array_is_rejected() {
        // A /Decode over index space remaps which palette entry a stored
        // sample selects. Inverting that is easy to get subtly wrong, and
        // getting it wrong paints a palette colour that is not the fill,
        // so the image falls back instead.
        let file = empty_file();
        let cs = PdfValue::Array(vec![
            PdfValue::Name("Indexed".to_string()),
            PdfValue::Name("DeviceRGB".to_string()),
            PdfValue::Integer(1),
            PdfValue::String(pdf_objects::PdfString(vec![0, 0, 0, 255, 255, 255])),
        ]);
        let mut dict = image_dict(cs, 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Integer(1), PdfValue::Integer(0)]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/Decode"), "{err}");
        assert!(err.to_string().contains("Indexed"), "{err}");
    }

    #[test]
    fn indexed_on_the_jpeg_path_is_rejected() {
        // Unreachable through a legal file (DCTDecode carries its own
        // component space), but the gate runs the filter and colour space
        // checks independently, so the combination is refused rather than
        // masked in a space the re-encoder cannot write.
        let file = empty_file();
        let cs = PdfValue::Array(vec![
            PdfValue::Name("Indexed".to_string()),
            PdfValue::Name("DeviceRGB".to_string()),
            PdfValue::Integer(1),
            PdfValue::String(pdf_objects::PdfString(vec![0, 0, 0, 255, 255, 255])),
        ]);
        let mut dict = image_dict(cs, 8);
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("DCTDecode".to_string()),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("Indexed"), "{err}");
        assert!(err.to_string().contains("DCTDecode"), "{err}");
    }

    #[test]
    fn blocker_order_names_the_filter_before_the_bit_depth() {
        // A 1 bpc JBIG2 image must report the codec, not the bit depth.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 1);
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("JBIG2Decode".to_string()),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(err.to_string().contains("JBIG2Decode"), "{err}");
        assert!(!err.to_string().contains("BitsPerComponent"), "{err}");
    }

    #[test]
    fn classifies_text_safe_filter_chains_and_rejects_the_rest() {
        let file = empty_file();
        let chains: &[(&[&str], Option<&str>)] = &[
            (&[], Some("packed")),
            (&["FlateDecode"], Some("packed")),
            (&["LZWDecode"], Some("packed")),
            (&["RL"], Some("packed")),
            (&["ASCIIHexDecode", "FlateDecode"], Some("packed")),
            (&["A85", "LZW"], Some("packed")),
            (&["DCTDecode"], Some("jpeg")),
            // Wrapped JPEG: mask_jpeg reads the raw bytes, so the
            // wrapper would hand the decoder ASCII.
            (&["ASCII85Decode", "DCTDecode"], None),
            (&["DCTDecode", "FlateDecode"], None),
            // CCITT decodes to the same packed rows, but only as the
            // last filter: it emits pixels, not bytes for the next one.
            (&["CCITTFaxDecode"], Some("packed")),
            (&["CCF"], Some("packed")),
            (&["ASCII85Decode", "CCITTFaxDecode"], Some("packed")),
            (&["FlateDecode", "CCF"], Some("packed")),
            (&["CCITTFaxDecode", "FlateDecode"], None),
            (&["CCITTFaxDecode", "CCITTFaxDecode"], None),
            (&["DCTDecode", "CCITTFaxDecode"], None),
            (&["JBIG2Decode", "CCITTFaxDecode"], None),
            (&["JBIG2Decode"], None),
            (&["JPXDecode"], None),
            (&["FlateDecode", "JPXDecode"], None),
            (&["Crypt"], None),
        ];
        for (chain, expected) in chains {
            let mut dict = image_dict(PdfValue::Name("DeviceRGB".to_string()), 8);
            dict.insert(
                "Filter".to_string(),
                PdfValue::Array(
                    chain
                        .iter()
                        .map(|name| PdfValue::Name((*name).to_string()))
                        .collect(),
                ),
            );
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            let label = match classify_mask_path(&spec) {
                Some(MaskPath::Packed) => Some("packed"),
                Some(MaskPath::Jpeg) => Some("jpeg"),
                None => None,
            };
            assert_eq!(label, *expected, "chain {chain:?}");
        }
    }

    #[test]
    fn bit_depth_gate_admits_sub_byte_packed_images_but_not_jpeg() {
        let file = empty_file();
        for bpc in [1, 2, 4, 8] {
            let dict = image_dict(PdfValue::Name("DeviceGray".to_string()), bpc);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert!(check_mask_support(&spec).is_ok(), "{bpc} bpc packed");
        }
        // 16 bpc is legal PDF but stays out: two-byte samples are not
        // what the fixture corpus or the writer have been exercised on.
        let dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 16);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/BitsPerComponent 16"), "{err}");
        // Sub-byte depths are a packed-path capability. The JPEG path
        // re-encodes through the decoder's own 8 bpc sample space, so a
        // 4 bpc DCTDecode image has to fall back, not mask at 8 and
        // leave the dictionary claiming 4.
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 4);
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("DCTDecode".to_string()),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/BitsPerComponent 4"), "{err}");
        assert!(err.to_string().contains("DCTDecode"), "{err}");
    }

    #[test]
    fn ccitt_gate_admits_one_bit_gray_and_nothing_else() {
        let file = empty_file();
        let ccitt_dict = |cs: PdfValue, bpc: i64, chain: &[&str]| {
            let mut dict = image_dict(cs, bpc);
            dict.insert(
                "Filter".to_string(),
                PdfValue::Array(
                    chain
                        .iter()
                        .map(|name| PdfValue::Name((*name).to_string()))
                        .collect(),
                ),
            );
            dict
        };

        // The shape a scanned page arrives in, bare and wrapped.
        for chain in [&["CCITTFaxDecode"][..], &["ASCII85Decode", "CCF"][..]] {
            let dict = ccitt_dict(PdfValue::Name("DeviceGray".to_string()), 1, chain);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert!(check_mask_support(&spec).is_ok(), "chain {chain:?}");
        }

        // A fax stream carries one bit per pixel; a dictionary claiming 8
        // describes samples the codec cannot produce.
        let dict = ccitt_dict(
            PdfValue::Name("DeviceGray".to_string()),
            8,
            &["CCITTFaxDecode"],
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("CCITTFaxDecode"), "{err}");
        assert!(err.to_string().contains("/BitsPerComponent 8"), "{err}");

        // Same for a colour space the codec has no samples for, whether
        // it is a device space or an [/Indexed ...] palette over one.
        let indexed = PdfValue::Array(vec![
            PdfValue::Name("Indexed".to_string()),
            PdfValue::Name("DeviceGray".to_string()),
            PdfValue::Integer(1),
            PdfValue::String(pdf_objects::PdfString(vec![0, 255])),
        ]);
        for cs in [PdfValue::Name("DeviceRGB".to_string()), indexed] {
            let dict = ccitt_dict(cs.clone(), 1, &["CCITTFaxDecode"]);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            let err = check_mask_support(&spec).unwrap_err();
            assert!(matches!(err, PdfError::Unsupported(_)), "{cs:?}: {err}");
            assert!(err.to_string().contains("CCITTFaxDecode"), "{cs:?}: {err}");
            assert!(err.to_string().contains("colour space"), "{cs:?}: {err}");
        }
    }

    #[test]
    fn stencil_mask_is_reported_as_a_stencil_mask() {
        let file = empty_file();
        let mut dict = PdfDictionary::default();
        dict.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        dict.insert("Width".to_string(), PdfValue::Integer(4));
        dict.insert("Height".to_string(), PdfValue::Integer(4));
        dict.insert("ImageMask".to_string(), PdfValue::Bool(true));
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert!(spec.image_mask);
        assert_eq!(spec.bpc, 1);
        let err = check_mask_support(&spec).unwrap_err();
        assert!(err.to_string().contains("stencil masks"), "{err}");
    }

    #[test]
    fn alpha_spec_defaults_the_colour_space_and_clears_the_stencil_flag() {
        let file = empty_file();
        // A stencil /Mask target: no colour space, no bit depth, just the
        // flag. The alpha path rewrites its samples directly at the
        // 1 bpc gray layout the flag implies, so the flag is cleared and
        // the gate that refuses stencils no longer fires.
        let mut stencil = PdfDictionary::default();
        stencil.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        stencil.insert("Width".to_string(), PdfValue::Integer(4));
        stencil.insert("Height".to_string(), PdfValue::Integer(4));
        stencil.insert("ImageMask".to_string(), PdfValue::Bool(true));
        let spec = resolve_alpha_spec(&file, &stencil).unwrap();
        assert!(!spec.image_mask);
        assert_eq!(spec.bpc, 1);
        assert_eq!(spec.color_space, ImageColorSpace::DeviceGray);
        assert!(check_mask_support(&spec).is_ok());

        // An /SMask carries one component by definition, so an absent
        // /ColorSpace is not a blocker the way it is for a colour image.
        let mut smask = PdfDictionary::default();
        smask.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        smask.insert("Width".to_string(), PdfValue::Integer(4));
        smask.insert("Height".to_string(), PdfValue::Integer(4));
        smask.insert("BitsPerComponent".to_string(), PdfValue::Integer(8));
        let spec = resolve_alpha_spec(&file, &smask).unwrap();
        assert_eq!(spec.color_space, ImageColorSpace::DeviceGray);
        assert!(check_mask_support(&spec).is_ok());
        // The same dictionary read as a colour image still reports the
        // missing entry: the default belongs to the alpha path alone.
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &smask).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::Other(MISSING_COLOR_SPACE.to_string())
        );
    }

    #[test]
    fn dimensions_outside_the_pixel_grid_are_refused_on_both_paths() {
        // `/Width` is an unbounded i64 from the parser and the sample
        // grid is indexed in u32, so a positive multiple of 2^32 would
        // truncate to an empty grid. The colour image is also caught by
        // the geometry pass, but an alpha dictionary never goes through
        // it: this resolver is the only judge of an /SMask's or stencil
        // /Mask's own dimensions.
        let file = empty_file();
        for (width, height) in [(4_294_967_296, 4), (4, 4_294_967_296), (1 << 33, 1 << 33)] {
            let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
            dict.insert("Width".to_string(), PdfValue::Integer(width));
            dict.insert("Height".to_string(), PdfValue::Integer(height));

            let error = resolve_image_spec(&file, &PdfDictionary::default(), &dict)
                .expect_err("an oversized dimension must not resolve to a truncated grid");
            assert!(
                matches!(error, PdfError::Unsupported(_)),
                "{width}x{height}: expected Unsupported so the group falls back, got {error:?}"
            );
            assert!(
                error.to_string().contains("pixel grid"),
                "{width}x{height}: {error}"
            );

            let error = resolve_alpha_spec(&file, &dict)
                .expect_err("an alpha reaches no other dimension guard");
            assert!(matches!(error, PdfError::Unsupported(_)), "{error:?}");
        }

        // The same dictionary at a representable size still resolves, so
        // the refusal is about the grid and nothing else.
        let sane = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &sane)
            .expect("a representable size resolves");
        assert_eq!((spec.width, spec.height), (4, 4));
    }

    #[test]
    fn alpha_spec_still_refuses_a_codec_it_cannot_read() {
        // The default colour space is not a licence to guess at samples:
        // a JPX alpha has to reach the caller as Unsupported so the whole
        // image group falls back instead of masking colour alone.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("JPXDecode".to_string()),
        );
        let spec = resolve_alpha_spec(&file, &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("JPXDecode"), "{err}");
    }

    #[test]
    fn missing_colour_space_is_reported_honestly() {
        let file = empty_file();
        let mut dict = PdfDictionary::default();
        dict.insert("Subtype".to_string(), PdfValue::Name("Image".to_string()));
        dict.insert("Width".to_string(), PdfValue::Integer(4));
        dict.insert("Height".to_string(), PdfValue::Integer(4));
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::Other("missing /ColorSpace".to_string())
        );
        let err = check_mask_support(&spec).unwrap_err();
        assert!(err.to_string().contains("missing /ColorSpace"), "{err}");
    }

    #[test]
    fn unresolvable_named_colour_space_falls_back_instead_of_aborting() {
        let file = empty_file();
        let dict = image_dict(PdfValue::Name("CS7".to_string()), 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::Other(
                "named colour space /CS7 not found in page resources".to_string()
            )
        );
        assert!(matches!(
            check_mask_support(&spec),
            Err(PdfError::Unsupported(_))
        ));
    }

    #[test]
    fn indexed_lookup_shorter_than_the_palette_is_corrupt() {
        let file = empty_file();
        let cs = PdfValue::Array(vec![
            PdfValue::Name("Indexed".to_string()),
            PdfValue::Name("DeviceRGB".to_string()),
            PdfValue::Integer(2),
            PdfValue::String(pdf_objects::PdfString(vec![0, 0, 0, 255, 255, 255])),
        ]);
        let dict = image_dict(cs, 8);
        assert!(matches!(
            resolve_image_spec(&file, &PdfDictionary::default(), &dict),
            Err(PdfError::Corrupt(_))
        ));
    }

    #[test]
    fn reads_decode_smask_and_filters() {
        let file = empty_file();
        let smask_ref = ObjectRef {
            object_number: 9,
            generation: 0,
        };
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Integer(1), PdfValue::Integer(0)]),
        );
        dict.insert("SMask".to_string(), PdfValue::Reference(smask_ref));
        dict.insert(
            "Filter".to_string(),
            PdfValue::Array(vec![PdfValue::Name("FlateDecode".to_string())]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(spec.decode, Some(vec![1.0, 0.0]));
        assert_eq!(spec.smask, Some(smask_ref));
        assert_eq!(spec.filters, vec!["FlateDecode".to_string()]);
        // [1 0] is a legal one-component inversion, so the gate accepts
        // it and the mask path stores the inverse sample.
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn identity_decode_is_accepted() {
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceRGB".to_string()), 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![
                PdfValue::Integer(0),
                PdfValue::Integer(1),
                PdfValue::Integer(0),
                PdfValue::Integer(1),
                PdfValue::Integer(0),
                PdfValue::Integer(1),
            ]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn decode_array_of_the_wrong_length_is_rejected() {
        // Two entries for a three-component space says nothing about
        // components 1 and 2, so the image falls back instead of being
        // masked through a guessed range.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceRGB".to_string()), 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Integer(0), PdfValue::Integer(1)]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/Decode"), "{err}");
    }

    #[test]
    fn degenerate_decode_range_is_rejected() {
        // [0.5 0.5] collapses every sample onto one value, so no stored
        // sample renders the fill colour: the map cannot be inverted.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Number(0.5), PdfValue::Number(0.5)]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/Decode"), "{err}");
    }

    #[test]
    fn decode_on_the_jpeg_path_is_rejected() {
        // The DCTDecode path re-encodes through the decoder's own sample
        // space, which cannot carry a decode map.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("DeviceGray".to_string()), 8);
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("DCTDecode".to_string()),
        );
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Integer(1), PdfValue::Integer(0)]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(matches!(err, PdfError::Unsupported(_)), "{err}");
        assert!(err.to_string().contains("/Decode"), "{err}");
    }

    #[test]
    fn blocker_order_names_the_colour_space_before_the_decode_array() {
        // An unsupported colour space and an unusable /Decode at once
        // must report the colour space: /Decode is the last check.
        let file = empty_file();
        let mut dict = image_dict(PdfValue::Name("CS7".to_string()), 8);
        dict.insert(
            "Decode".to_string(),
            PdfValue::Array(vec![PdfValue::Number(0.5), PdfValue::Number(0.5)]),
        );
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        let err = check_mask_support(&spec).unwrap_err();
        assert!(err.to_string().contains("colour space"), "{err}");
        assert!(!err.to_string().contains("/Decode"), "{err}");
    }

    #[test]
    fn resolves_colour_space_reached_through_an_indirect_reference() {
        let mut file = empty_file();
        let cs_ref = ObjectRef {
            object_number: 7,
            generation: 0,
        };
        file.objects.insert(
            cs_ref,
            PdfObject::Value(PdfValue::Name("DeviceRGB".to_string())),
        );
        file.max_object_number = 7;
        let dict = image_dict(PdfValue::Reference(cs_ref), 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(spec.color_space, ImageColorSpace::DeviceRgb);
        assert!(check_mask_support(&spec).is_ok());
    }

    #[test]
    fn resolves_one_element_device_arrays() {
        let file = empty_file();
        for (name, expected) in [
            ("DeviceGray", ImageColorSpace::DeviceGray),
            ("DeviceRGB", ImageColorSpace::DeviceRgb),
            ("DeviceCMYK", ImageColorSpace::DeviceCmyk),
        ] {
            let cs = PdfValue::Array(vec![PdfValue::Name(name.to_string())]);
            let dict = image_dict(cs, 8);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert_eq!(spec.color_space, expected, "[/{name}]");
            assert!(check_mask_support(&spec).is_ok(), "[/{name}]");
        }
    }

    #[test]
    fn resolves_inline_image_abbreviations() {
        let file = empty_file();
        for (name, expected, components) in [
            ("G", ImageColorSpace::DeviceGray, 1u8),
            ("RGB", ImageColorSpace::DeviceRgb, 3),
            ("CMYK", ImageColorSpace::DeviceCmyk, 4),
        ] {
            let dict = image_dict(PdfValue::Name(name.to_string()), 8);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert_eq!(spec.color_space, expected, "/{name}");
            assert_eq!(spec.color_space.components(), Some(components), "/{name}");
            assert!(check_mask_support(&spec).is_ok(), "/{name}");
        }
    }

    #[test]
    fn null_colour_space_falls_back_like_a_missing_one() {
        // Directly null, and null reached through a reference: both are
        // absent per PDF 32000-1 7.3.9, so the image falls back to
        // whole-invocation removal instead of aborting the apply.
        let mut file = empty_file();
        let null_ref = ObjectRef {
            object_number: 8,
            generation: 0,
        };
        file.objects
            .insert(null_ref, PdfObject::Value(PdfValue::Null));
        file.max_object_number = 8;
        for value in [PdfValue::Null, PdfValue::Reference(null_ref)] {
            let dict = image_dict(value.clone(), 8);
            let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
            assert_eq!(
                spec.color_space,
                ImageColorSpace::Other(MISSING_COLOR_SPACE.to_string()),
                "{value:?}"
            );
            assert!(
                matches!(check_mask_support(&spec), Err(PdfError::Unsupported(_))),
                "{value:?}"
            );
        }
    }

    #[test]
    fn null_iccbased_alternate_falls_through_to_n() {
        let mut file = empty_file();
        let profile_ref = ObjectRef {
            object_number: 5,
            generation: 0,
        };
        let mut profile_dict = PdfDictionary::default();
        profile_dict.insert("Alternate".to_string(), PdfValue::Null);
        profile_dict.insert("N".to_string(), PdfValue::Integer(4));
        file.objects.insert(
            profile_ref,
            PdfObject::Stream(PdfStream {
                dict: profile_dict,
                data: Vec::new(),
            }),
        );
        file.max_object_number = 5;
        let cs = PdfValue::Array(vec![
            PdfValue::Name("ICCBased".to_string()),
            PdfValue::Reference(profile_ref),
        ]);
        let dict = image_dict(cs, 8);
        let spec = resolve_image_spec(&file, &PdfDictionary::default(), &dict).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::IccBased {
                equivalent: Box::new(ImageColorSpace::DeviceCmyk)
            }
        );
    }

    #[test]
    fn cyclic_named_colour_space_hits_the_depth_cap_and_falls_back() {
        // /CS0 names /CS1 which names /CS0 again. The depth cap has to
        // end the walk with a fallback, not a hang and not an abort.
        let file = empty_file();
        let mut cs_dict = PdfDictionary::default();
        cs_dict.insert("CS0".to_string(), PdfValue::Name("CS1".to_string()));
        cs_dict.insert("CS1".to_string(), PdfValue::Name("CS0".to_string()));
        let mut resources = PdfDictionary::default();
        resources.insert("ColorSpace".to_string(), PdfValue::Dictionary(cs_dict));
        let dict = image_dict(PdfValue::Name("CS0".to_string()), 8);
        let spec = resolve_image_spec(&file, &resources, &dict).unwrap();
        assert_eq!(
            spec.color_space,
            ImageColorSpace::Other("colour space indirection is nested too deeply".to_string())
        );
        assert!(matches!(
            check_mask_support(&spec),
            Err(PdfError::Unsupported(_))
        ));
    }
}
