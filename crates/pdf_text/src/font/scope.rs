//! Which font a resource name means inside one resource dictionary.
//!
//! The one place where font loading (`font/mod.rs`) and graphics-state
//! scoping (`interpret.rs`) meet, kept on its own so one owner can change
//! when fonts are loaded and how a name is looked up.

use std::collections::BTreeMap;

use crate::text::{LoadedFont, load_single_font, resolved_entry};
use pdf_objects::{PdfFile, PdfResult, PdfValue};

/// Maps ExtGState resource name → (synthetic font key in the fonts map, font size).
pub(crate) type ExtGStateFontMap = BTreeMap<String, (String, f64)>;

pub(crate) fn load_fonts(
    file: &PdfFile,
    resources: &pdf_objects::PdfDictionary,
) -> PdfResult<(BTreeMap<String, LoadedFont>, ExtGStateFontMap)> {
    let mut fonts = BTreeMap::new();
    let mut extgstate_fonts = BTreeMap::new();

    // Load fonts from the Font resource dictionary
    if let Some(fonts_value) = resources.get("Font") {
        let fonts_dict = file.resolve_dict(fonts_value)?;
        for (name, font_value) in fonts_dict {
            let font_dict = file.resolve_dict(font_value)?;
            let font = load_single_font(file, font_dict)?;
            fonts.insert(name.clone(), font);
        }
    }

    // Scan ExtGState entries for Font arrays
    if let Some(extgstate_value) = resources.get("ExtGState") {
        if let Ok(extgstate_dict) = file.resolve_dict(extgstate_value) {
            for (gs_name, gs_value) in extgstate_dict {
                let Ok(gs_dict) = file.resolve_dict(gs_value) else {
                    continue;
                };
                let Some(font_array) =
                    resolved_entry(file, gs_dict, "Font").and_then(PdfValue::as_array)
                else {
                    continue;
                };
                if font_array.len() < 2 {
                    continue;
                }
                let font_size = file
                    .resolve(&font_array[1])
                    .ok()
                    .and_then(PdfValue::as_number)
                    .unwrap_or(12.0);
                let Ok(font_dict) = file.resolve_dict(&font_array[0]) else {
                    continue;
                };
                let Ok(font) = load_single_font(file, font_dict) else {
                    continue;
                };
                let synthetic_key = format!("__gs:{gs_name}");
                fonts.insert(synthetic_key.clone(), font);
                extgstate_fonts.insert(gs_name.clone(), (synthetic_key, font_size));
            }
        }
    }

    Ok((fonts, extgstate_fonts))
}
