//! Optional content (ISO 32000-1 8.11) that the document hides: the refusal,
//! and the sanitizing pass the caller opts into.

mod membership;
mod reduce;
mod steps;
mod strip;
mod survey;
mod unused;

use crate::objects::{DictLocation, catalog_ref, dict_at_mut};
use pdf_objects::{ObjectRef, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue};

pub(crate) use membership::Layers;
pub(crate) use steps::{Reader, Step, Steps, Visit, address, image_parts, number_of, visit_of};
pub(crate) use strip::{Stripped, allow_all_pages, sanitize_hidden_optional_content};

/// Rejects documents that hide optional content, which is the path taken
/// unless the caller opts in via `sanitizeHiddenOcgs`. Hidden content is not
/// shown to the reader but still lives in the file; a user who sees only the
/// visible page cannot select that text as a redaction target, so the engine
/// would silently leave the hidden content in the saved PDF. Erroring up
/// front is the same posture the engine takes for the other silent-leak
/// vectors it refuses: encrypted documents outside the supported handler set,
/// unsupported stream filters and predictors, composite font encodings
/// outside `Identity-H` and the four Unicode-keyed CJK CMaps, Type3 fonts,
/// and unknown operators on a redacted page. Form XObjects that intersect
/// targets are not on that list; they are redacted through a per-page copy.
pub(crate) fn reject_hidden_optional_content(file: &PdfFile) -> PdfResult<()> {
    let Some(properties) = optional_content(file) else {
        return Ok(());
    };
    if let Some(config) = resolved(file, properties, "D").and_then(PdfValue::as_dictionary) {
        let off = resolved(file, config, "OFF").and_then(PdfValue::as_array);
        if off.is_some_and(|entries| !entries.is_empty()) {
            return Err(PdfError::Unsupported(
                "documents with Optional Content Groups that are off by default are not \
                 supported for redaction: hidden layers may carry sensitive content that is \
                 not visible to the user and therefore cannot be safely targeted"
                    .to_string(),
            ));
        }
        // A non-default BaseState hides every group unless explicitly turned
        // on.
        let base_state = resolved(file, config, "BaseState").and_then(PdfValue::as_name);
        if let Some(base_state @ ("OFF" | "Unchanged")) = base_state {
            return Err(PdfError::Unsupported(format!(
                "documents with /OCProperties /D /BaseState /{base_state} are not supported for \
                 redaction because hidden layers cannot be safely targeted"
            )));
        }
    }
    if Layers::hidden_in(file).hide_something() {
        return Err(PdfError::Unsupported(
            "documents with Optional Content that is not shown on the screen are not supported \
             for redaction: hidden layers cannot be safely targeted"
                .to_string(),
        ));
    }
    Ok(())
}

/// The catalog's `/OCProperties`.
fn optional_content(file: &PdfFile) -> Option<&PdfDictionary> {
    let catalog = file.get_dictionary(catalog_ref(file).ok()?).ok()?;
    resolved(file, catalog, "OCProperties")?.as_dictionary()
}

fn resolved<'a>(file: &'a PdfFile, dict: &'a PdfDictionary, key: &str) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

/// Shows every layer. Nothing that a layer hid is left when this is called,
/// and the output must not say that there is.
fn show_all_layers(file: &mut PdfFile, layers: &Layers) -> PdfResult<()> {
    let catalog = catalog_ref(file)?;
    let properties = match file.get_dictionary(catalog)?.get("OCProperties") {
        Some(PdfValue::Reference(properties)) => DictLocation::Object(*properties),
        _ => DictLocation::Inline(catalog, "OCProperties"),
    };
    let clear = |config: &mut PdfDictionary| {
        // `/AS` changes the state of layers by their `/Usage`.
        for key in ["OFF", "ON", "AS"] {
            config.remove(key);
        }
        config.insert("BaseState".to_string(), PdfValue::Name("ON".to_string()));
    };
    let mut config_ref = None;
    if let Some(properties) = dict_at_mut(file, properties) {
        match properties.get_mut("D") {
            Some(PdfValue::Reference(config)) => config_ref = Some(*config),
            Some(PdfValue::Dictionary(config)) => clear(config),
            _ => {}
        }
    }
    if let Some(config) = config_ref.and_then(|at| dict_at_mut(file, DictLocation::Object(at))) {
        clear(config);
    }
    for group in layers.groups() {
        let group: ObjectRef = *group;
        if let Some(PdfObject::Value(PdfValue::Dictionary(group))) = file.objects.get_mut(&group) {
            group.remove("Usage");
        }
    }
    Ok(())
}
