//! What a resource name means at one point of a page.
//!
//! The one place where font loading (`font/mod.rs`) and graphics-state
//! scoping (`interpret.rs`) meet, kept on its own so one owner can change
//! when fonts are loaded and how a name is looked up.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::font::{LoadedFont, load_single_font, resolved_entry};
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue};

/// A font as the graphics state holds it: the font itself and not its
/// resource name, because the same name can mean another font in a Form. A
/// font that cannot be loaded is held as its error, which is raised when
/// text is shown with it.
pub(crate) type SelectedFont = Rc<PdfResult<ScopedFont>>;

#[derive(Debug)]
pub(crate) struct ScopedFont {
    pub(crate) font: LoadedFont,
    /// The lowest and highest ink of the font, in em, when its descriptor
    /// says that glyphs reach far out of the usual band.
    pub(crate) tall_ink: Option<(f64, f64)>,
}

/// A `/FontBBox` that goes beyond this, in em, belongs to a font of large
/// delimiters and integrals and not to a text font. Text fonts for Latin,
/// Greek and Cyrillic stay well within it, stacked accents included.
const USUAL_FONT_BBOX: (f64, f64) = (-1.0, 1.5);

/// The same for `/Descent` and `/Ascent`, which text fonts set tighter.
const USUAL_DESCENT_ASCENT: (f64, f64) = (-0.5, 1.2);

/// The resource dictionaries of the page and of the Forms being drawn,
/// innermost last, and the fonts loaded from them so far.
pub(crate) struct ResourceScopes<'a> {
    file: &'a PdfFile,
    scopes: Vec<&'a PdfDictionary>,
    /// Keyed by where the font dictionary lives in the file, which is the
    /// same for every name and reference that leads to it.
    fonts: BTreeMap<*const PdfDictionary, SelectedFont>,
}

impl<'a> ResourceScopes<'a> {
    pub(crate) fn new(file: &'a PdfFile, page_resources: &'a PdfDictionary) -> Self {
        Self {
            file,
            scopes: vec![page_resources],
            fonts: BTreeMap::new(),
        }
    }

    pub(crate) fn enter(&mut self, resources: &'a PdfDictionary) {
        self.scopes.push(resources);
    }

    pub(crate) fn leave(&mut self) {
        self.scopes.pop();
    }

    /// The entry `name` of the resource category `category`.
    ///
    /// A Form's own entry hides the caller's. A name the Form does not
    /// define is looked up in its callers: that is not legal
    /// (ISO 32000-1 7.8.3), but poppler and Ghostscript do it, so what it
    /// draws is on the page.
    ///
    /// A category that is present but unreadable is an error rather than an
    /// empty one: answering "this scope has no XObjects" would drop every
    /// Form behind it out of extraction and search silently.
    pub(crate) fn entry(&self, category: &str, name: &str) -> PdfResult<Option<&'a PdfValue>> {
        for scope in self.scopes.iter().rev() {
            let Some(entries) = scope.get(category) else {
                continue;
            };
            match self.file.resolve_dict(entries)?.get(name) {
                None | Some(PdfValue::Null) => {}
                found => return Ok(found),
            }
        }
        Ok(None)
    }

    /// `Tf`.
    pub(crate) fn font(&mut self, name: &str) -> SelectedFont {
        match self.entry("Font", name) {
            Ok(Some(value)) => self.load(value, name),
            Ok(None) => Rc::new(Err(PdfError::Unsupported(format!(
                "font resource /{name} could not be resolved"
            )))),
            Err(error) => Rc::new(Err(error)),
        }
    }

    /// `gs`: the font and size the graphics state parameter dictionary
    /// `name` sets, or `None` when it sets none.
    pub(crate) fn graphics_state_font(&mut self, name: &str) -> Option<(SelectedFont, f64)> {
        let file = self.file;
        let parameters = file
            .resolve_dict(self.entry("ExtGState", name).ok()??)
            .ok()?;
        let pair = match file.resolve(parameters.get("Font")?) {
            Ok(PdfValue::Null) | Err(PdfError::MissingObject(_)) => return None,
            Ok(PdfValue::Array(pair)) => pair.as_slice(),
            _ => &[],
        };
        if let [font, size] = pair {
            if let Some(size) = file.resolve(size).ok().and_then(PdfValue::as_number) {
                return Some((self.load(font, name), size));
            }
        }
        let error = PdfError::Unsupported(format!(
            "the /Font entry of graphics state /{name} is not a font and a size"
        ));
        Some((Rc::new(Err(error)), 0.0))
    }

    fn load(&mut self, value: &'a PdfValue, name: &str) -> SelectedFont {
        let file = self.file;
        match file.resolve_dict(value) {
            Ok(dict) => self
                .fonts
                .entry(std::ptr::from_ref(dict))
                .or_insert_with(|| {
                    Rc::new(load_single_font(file, dict).map(|font| ScopedFont {
                        tall_ink: tall_ink(font_bbox(file, dict), descent_ascent(&font)),
                        font,
                    }))
                })
                .clone(),
            Err(PdfError::MissingObject(_)) => Rc::new(Err(PdfError::Unsupported(format!(
                "the font that resource /{name} selects is not in the file"
            )))),
            Err(error) => Rc::new(Err(error)),
        }
    }
}

fn tall_ink(bbox: Option<(f64, f64)>, metrics: Option<(f64, f64)>) -> Option<(f64, f64)> {
    let bbox = bbox.filter(|bbox| reaches_beyond(*bbox, USUAL_FONT_BBOX));
    let metrics = metrics.filter(|band| reaches_beyond(*band, USUAL_DESCENT_ASCENT));
    match (bbox, metrics) {
        (Some(bbox), Some(metrics)) => Some((bbox.0.min(metrics.0), bbox.1.max(metrics.1))),
        (bbox, metrics) => bbox.or(metrics),
    }
}

/// `/Descent` and `/Ascent` in em. Some producers write the descent without
/// its sign.
pub(crate) fn descent_ascent(font: &LoadedFont) -> Option<(f64, f64)> {
    let (ascent, descent) = match font {
        LoadedFont::Simple(font) => (font.ascent, font.descent),
        LoadedFont::Composite(font) => (font.ascent, font.descent),
    };
    if ascent.is_none() && descent.is_none() {
        return None;
    }
    Some((
        -descent.unwrap_or(0.0).abs() / 1000.0,
        ascent.unwrap_or(0.0) / 1000.0,
    ))
}

fn reaches_beyond(band: (f64, f64), usual: (f64, f64)) -> bool {
    band.0 < usual.0 || band.1 > usual.1
}

/// Bottom and top of the descriptor's `/FontBBox`, in em. A Type0 font has
/// its descriptor on the descendant.
fn font_bbox(file: &PdfFile, dict: &PdfDictionary) -> Option<(f64, f64)> {
    let holder = match resolved_entry(file, dict, "DescendantFonts").and_then(PdfValue::as_array) {
        Some(descendants) => file.resolve_dict(descendants.first()?).ok()?,
        None => dict,
    };
    let descriptor = file.resolve_dict(holder.get("FontDescriptor")?).ok()?;
    let [_, bottom, _, top] = resolved_entry(file, descriptor, "FontBBox")?.as_array()? else {
        return None;
    };
    let em = |value| Some(file.resolve(value).ok()?.as_number()? / 1000.0);
    let (bottom, top) = (em(bottom)?, em(top)?);
    Some((bottom.min(top), bottom.max(top)))
}

#[cfg(test)]
mod tests {
    use super::tall_ink;

    #[test]
    fn only_a_font_that_reaches_far_out_widens_the_band() {
        // Arial: bounding box and metrics of a text font.
        assert_eq!(tall_ink(Some((-0.325, 1.04)), Some((-0.212, 0.905))), None);
        // CMEX10 as pdfTeX describes it, whole and without one of the two.
        let (bbox, metrics) = (Some((-2.96, 0.772)), Some((-0.6, 0.04)));
        assert_eq!(tall_ink(bbox, metrics), Some((-2.96, 0.772)));
        assert_eq!(tall_ink(bbox, None), bbox);
        assert_eq!(tall_ink(None, metrics), metrics);
        assert_eq!(tall_ink(None, None), None);
    }
}
