//! What a resource name means at one point of a page.
//!
//! The one place where font loading (`font/mod.rs`) and graphics-state
//! scoping (`interpret.rs`) meet, kept on its own so one owner can change
//! when fonts are loaded and how a name is looked up.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::font::{LoadedFont, load_single_font, resolved_entry};
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue};

/// A font as the graphics state holds it: the font itself and not its
/// resource name, because the same name can mean another font in a Form. A
/// font that cannot be loaded is held as its error, which is raised when
/// text is shown with it.
pub(crate) type SelectedFont = Rc<PdfResult<ScopedFont>>;

#[derive(Debug)]
pub(crate) struct ScopedFont {
    pub(crate) font: LoadedFont,
    pub(crate) extent: FontExtent,
}

impl ScopedFont {
    pub(crate) fn load(file: &PdfFile, dict: &PdfDictionary) -> PdfResult<Self> {
        Ok(Self {
            font: load_single_font(file, dict)?,
            extent: font_extent(file, dict).unwrap_or_default(),
        })
    }
}

/// What the font descriptor says about the height of the glyphs, in em from
/// the baseline, lowest first.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct FontExtent {
    /// `/FontBBox`: the union over all glyphs, so one odd glyph sets it.
    pub(crate) bbox: Option<(f64, f64)>,
    /// `/Descent` and `/Ascent`: a line of text.
    pub(crate) metrics: Option<(f64, f64)>,
}

/// A `/FontBBox` that goes beyond this, in em, has glyphs far taller than a
/// line. That alone does not tell what the font is for: text fonts with
/// many symbols or scripts go beyond it as well.
const USUAL_FONT_BBOX: (f64, f64) = (-1.0, 1.5);

/// The same for `/Descent` and `/Ascent`.
const USUAL_DESCENT_ASCENT: (f64, f64) = (-0.5, 1.2);

/// The least `/Ascent` of a font that lines of text are set in. The TeX
/// extension fonts hang their glyphs below the baseline and state 0.04;
/// some producers write 0 for every font.
const LEAST_TEXT_ASCENT: f64 = 0.4;

impl FontExtent {
    /// The extent every glyph of the font has to be given, when the font is
    /// one of large delimiters and integrals. The character does not help
    /// there: CMEX10 has a sum at the code of "P" and usually no
    /// `/ToUnicode`.
    ///
    /// It is told by the line metrics. Only when they do not describe a
    /// line of text does the bounding box count.
    pub(crate) fn tall_ink(&self) -> Option<(f64, f64)> {
        let metrics = self
            .metrics
            .filter(|band| reaches_beyond(*band, USUAL_DESCENT_ASCENT));
        let is_text = metrics.is_none() && self.metrics.is_some_and(|m| m.1 >= LEAST_TEXT_ASCENT);
        if is_text {
            return None;
        }
        let bbox = self
            .bbox
            .filter(|band| reaches_beyond(*band, USUAL_FONT_BBOX));
        match (bbox, metrics) {
            (Some(bbox), Some(metrics)) => Some((bbox.0.min(metrics.0), bbox.1.max(metrics.1))),
            (bbox, metrics) => bbox.or(metrics),
        }
    }
}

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
    /// A reference to an object that is not in the file is null, which is
    /// the same as no entry (7.3.7, 7.3.10). A missing font is still found,
    /// so that the refusal can name it.
    ///
    /// A category that is present but unreadable is an error rather than an
    /// empty one: answering "this scope has no XObjects" would drop every
    /// Form behind it out of extraction and search silently.
    pub(crate) fn entry(&self, category: &str, name: &str) -> PdfResult<Option<&'a PdfValue>> {
        for scope in self.scopes.iter().rev() {
            let Some(entries) = scope.get(category) else {
                continue;
            };
            let entries = match self.file.resolve(entries) {
                Ok(PdfValue::Null) | Err(PdfError::MissingObject(_)) => continue,
                _ => self.file.resolve_dict(entries)?,
            };
            match entries.get(name) {
                None | Some(PdfValue::Null) => {}
                // Nothing is painted for an XObject that is not in the file.
                Some(PdfValue::Reference(target))
                    if category == "XObject"
                        && matches!(
                            self.file.objects.get(target),
                            None | Some(PdfObject::Value(PdfValue::Null))
                        ) => {}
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
                .or_insert_with(|| Rc::new(ScopedFont::load(file, dict)))
                .clone(),
            Err(PdfError::MissingObject(_)) => Rc::new(Err(PdfError::Unsupported(format!(
                "the font that resource /{name} selects is not in the file"
            )))),
            Err(error) => Rc::new(Err(error)),
        }
    }
}

fn reaches_beyond(band: (f64, f64), usual: (f64, f64)) -> bool {
    band.0 < usual.0 || band.1 > usual.1
}

/// A Type0 font has its descriptor on the descendant. `None` without one.
fn font_extent(file: &PdfFile, dict: &PdfDictionary) -> Option<FontExtent> {
    let holder = match resolved_entry(file, dict, "DescendantFonts").and_then(PdfValue::as_array) {
        Some(descendants) => file.resolve_dict(descendants.first()?).ok()?,
        None => dict,
    };
    let descriptor = file.resolve_dict(holder.get("FontDescriptor")?).ok()?;
    let em = |value| Some(file.resolve(value).ok()?.as_number()? / 1000.0);
    let entry = |key| descriptor.get(key).and_then(em);
    let bbox = resolved_entry(file, descriptor, "FontBBox")
        .and_then(PdfValue::as_array)
        .and_then(|bbox| match bbox {
            [_, bottom, _, top] => Some((em(bottom)?, em(top)?)),
            _ => None,
        })
        .map(|(bottom, top)| (bottom.min(top), bottom.max(top)));
    let metrics = match (entry("Descent"), entry("Ascent")) {
        (None, None) => None,
        // Some producers write the descent without its sign.
        (descent, ascent) => Some((-descent.unwrap_or(0.0).abs(), ascent.unwrap_or(0.0))),
    };
    Some(FontExtent { bbox, metrics })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{FontExtent, font_extent};
    use pdf_objects::{PdfDictionary, PdfFile, PdfValue, XrefForm};

    fn tall_ink(bbox: Option<(f64, f64)>, metrics: Option<(f64, f64)>) -> Option<(f64, f64)> {
        FontExtent { bbox, metrics }.tall_ink()
    }

    #[test]
    fn a_text_font_never_widens_the_band() {
        // Arial.
        assert_eq!(tall_ink(Some((-0.325, 1.04)), Some((-0.212, 0.905))), None);
        // Iosevka Thin as Chromium and Cairo describe it, and a CJK font.
        assert_eq!(tall_ink(Some((-1.657, 1.169)), Some((-0.285, 0.965))), None);
        assert_eq!(tall_ink(Some((-1.048, 1.808)), Some((-0.288, 1.16))), None);
        assert_eq!(tall_ink(None, None), None);
    }

    /// CMEX10 and CMSY10 as four producers describe them.
    #[test]
    fn an_extension_font_widens_the_band_to_its_whole_extent() {
        let bbox = Some((-2.96, 0.772));
        // pdfTeX, xdvipdfmx, no metrics at all.
        assert_eq!(tall_ink(bbox, Some((-0.6, 0.04))), bbox);
        assert_eq!(tall_ink(bbox, Some((0.0, 0.0))), bbox);
        assert_eq!(tall_ink(bbox, None), bbox);
        // Cairo, and Ghostscript, which describes the subset.
        assert_eq!(tall_ink(bbox, bbox), bbox);
        let sum = Some((-1.77, 0.05));
        assert_eq!(tall_ink(sum, sum), sum);
        let radical = Some((-0.96, 0.716));
        assert_eq!(tall_ink(radical, radical), radical);
    }

    #[test]
    fn the_extent_comes_from_the_descriptor() {
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: BTreeMap::new(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        let dictionary = |key: &str, value| PdfDictionary::from([(key.to_string(), value)]);
        let descriptor = dictionary("Descent", PdfValue::Integer(-2959));
        let font = dictionary("FontDescriptor", PdfValue::Dictionary(descriptor));
        let extent = Some(FontExtent {
            bbox: None,
            metrics: Some((-2.959, 0.0)),
        });
        assert_eq!(font_extent(&file, &font), extent);
        // A composite font has it on the descendant.
        let descendants = PdfValue::Array(vec![PdfValue::Dictionary(font)]);
        let composite = dictionary("DescendantFonts", descendants);
        assert_eq!(font_extent(&file, &composite), extent);
        assert_eq!(font_extent(&file, &PdfDictionary::new()), None);
    }
}
