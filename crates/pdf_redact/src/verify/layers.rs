//! Whether the hidden layers of a document are gone from all of it.
//!
//! What a page and its Forms show is compared code by code and path by path
//! elsewhere. This looks at what no walk goes through: patterns, the groups
//! of masks, the appearances of annotations and the glyphs of Type3 fonts.

use super::{Document, LAYERS, drawing, failure};
use crate::ocg::Layers;
use pdf_content::parse_content_stream;
use pdf_objects::{PdfDictionary, PdfFile, PdfObject, PdfResult, PdfValue, decode_stream};

/// A mark, an XObject or an annotation that still named a layer would be
/// shown now, because the output shows all layers. So would the content of a
/// mark whose name was taken away.
pub(super) fn are_forgotten(
    original: Document<'_>,
    after: Document<'_>,
    layers: &Layers,
) -> PdfResult<()> {
    drawing::is_left(original, after, layers)?;
    let before = original.file;
    for (object_ref, object) in &after.file.objects {
        let names_one = match object {
            PdfObject::Value(value) => names_layer_in(before, after.file, layers, value),
            PdfObject::Stream(stream) => names_layer(before, after.file, layers, &stream.dict),
        };
        if names_one {
            let reason = "something still belongs to a layer that was hidden";
            return Err(failure(None, LAYERS, reason));
        }
        let (PdfObject::Stream(new), Some(PdfObject::Stream(old))) =
            (object, before.objects.get(object_ref))
        else {
            continue;
        };
        let names = hidden_names(before, layers, &old.dict);
        if names.is_empty() {
            continue;
        }
        let content = decode_stream(new).and_then(|data| parse_content_stream(&data))?;
        let is_left = content.operations.iter().any(|operation| {
            matches!(&operation.operands[..], [PdfValue::Name(tag), PdfValue::Name(name)]
                if operation.operator == "BDC" && tag == "OC" && names.contains(&name))
        });
        if is_left {
            let reason = "a content stream still has a layer that was hidden";
            return Err(failure(None, LAYERS, reason));
        }
    }
    Ok(())
}

/// The names that a stream had for hidden layers in resources of its own.
fn hidden_names<'a>(
    file: &'a PdfFile,
    layers: &Layers,
    dict: &'a PdfDictionary,
) -> Vec<&'a String> {
    let entries = |dict: &'a PdfDictionary, key: &str| file.resolve_dict(dict.get(key)?).ok();
    let lists = entries(dict, "Resources").and_then(|own| entries(own, "Properties"));
    let lists = lists.into_iter().flatten();
    lists
        .filter(|(_, list)| layers.decide_on(file, list))
        .map(|(name, _)| name)
        .collect()
}

fn names_layer_in(before: &PdfFile, after: &PdfFile, layers: &Layers, value: &PdfValue) -> bool {
    match value {
        PdfValue::Array(items) => items
            .iter()
            .any(|item| names_layer_in(before, after, layers, item)),
        PdfValue::Dictionary(dict) => names_layer(before, after, layers, dict),
        _ => false,
    }
}

fn names_layer(before: &PdfFile, after: &PdfFile, layers: &Layers, dict: &PdfDictionary) -> bool {
    // Memberships are asked of the original, which has the numbers of the
    // groups that were hidden.
    let hides = |value: &PdfValue| match value {
        PdfValue::Reference(at) if !before.objects.contains_key(at) => false,
        value => layers.decide_on(before, value),
    };
    let lists = dict.get("Properties");
    let lists = lists.and_then(|lists| after.resolve_dict(lists).ok());
    dict.get("OC").is_some_and(hides)
        || lists.is_some_and(|lists| lists.values().any(hides))
        || dict
            .values()
            .any(|value| names_layer_in(before, after, layers, value))
}
