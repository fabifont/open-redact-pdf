//! What a resource name means at one point of a page.
//!
//! The one place where font loading (`font/mod.rs`) and graphics-state
//! scoping (`interpret.rs`) meet, kept on its own so one owner can change
//! when fonts are loaded and how a name is looked up.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::font::{LoadedFont, load_single_font};
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue};

/// A font as the graphics state holds it: the font itself and not its
/// resource name, because the same name can mean another font in a Form. A
/// font that cannot be loaded is held as its error, which is raised when
/// text is shown with it.
pub(crate) type SelectedFont = Rc<PdfResult<LoadedFont>>;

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
                .or_insert_with(|| Rc::new(load_single_font(file, dict)))
                .clone(),
            Err(PdfError::MissingObject(_)) => Rc::new(Err(PdfError::Unsupported(format!(
                "the font that resource /{name} selects is not in the file"
            )))),
            Err(error) => Rc::new(Err(error)),
        }
    }
}
