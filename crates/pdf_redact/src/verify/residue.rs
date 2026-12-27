//! Removed text that the document still says in another place than the
//! content of its pages.

use std::collections::BTreeSet;

use crate::needles::{Needles, REPLACEMENT_TEXT};
use crate::objects::catalog_ref;
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// The first place of a touched page that still says removed text. `pages`
/// has the needles of each by the page's object.
pub(super) fn on_pages(
    file: &PdfFile,
    pages: &[(ObjectRef, Needles)],
) -> Option<(ObjectRef, &'static str)> {
    for (page_ref, needles) in pages.iter().filter(|(_, needles)| !needles.is_empty()) {
        let annotations = file.get_dictionary(*page_ref).ok();
        let annotations = annotations.and_then(|page| file.resolve(page.get("Annots")?).ok());
        for annotation in annotations.and_then(PdfValue::as_array).unwrap_or(&[]) {
            let Ok(annotation) = file.resolve_dict(annotation) else {
                continue;
            };
            if needles.are_in(file, annotation.get("Contents")) {
                return Some((
                    *page_ref,
                    "removed text is still in the comment of an annotation",
                ));
            }
            // A widget has the value itself or from a field above it.
            let mut field = Some(annotation);
            for _ in 0..32 {
                let Some(entries) = field else { break };
                if needles.are_in(file, entries.get("V")) {
                    return Some((*page_ref, "removed text is still the value of a form field"));
                }
                field = entries
                    .get("Parent")
                    .and_then(|parent| file.resolve_dict(parent).ok());
            }
        }
    }
    for object in file.objects.values() {
        let PdfObject::Value(PdfValue::Dictionary(element)) = object else {
            continue;
        };
        if !REPLACEMENT_TEXT
            .iter()
            .any(|key| element.contains_key(*key))
        {
            continue;
        }
        let Some(page_ref) = page_of(file, element) else {
            continue;
        };
        let mut needles = pages.iter().filter(|(page, _)| *page == page_ref);
        if needles.any(|(_, needles)| needles.are_in_list(file, element)) {
            let reason = "removed text is still in the replacement text of a structure element";
            return Some((page_ref, reason));
        }
    }
    None
}

/// The page a structure element belongs to, by its own word or that of an
/// element above it.
fn page_of(file: &PdfFile, element: &PdfDictionary) -> Option<ObjectRef> {
    let mut element = element;
    for _ in 0..128 {
        if let Some(PdfValue::Reference(page_ref)) = element.get("Pg") {
            return Some(*page_ref);
        }
        element = file.resolve_dict(element.get("P")?).ok()?;
    }
    None
}

/// The kinds of places anywhere in the document that say removed text.
pub(super) fn anywhere(file: &PdfFile, needles: &Needles) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    if needles.is_empty() {
        return kinds;
    }
    let mut look = |entries: &PdfDictionary| {
        for (kind, keys) in [
            ("replacement text", &REPLACEMENT_TEXT[..]),
            ("comments of annotations", &["Contents"]),
            ("values of form fields", &["V"]),
        ] {
            let mut keys = keys.iter();
            if !kinds.contains(&kind) && keys.any(|key| needles.are_in(file, entries.get(*key))) {
                kinds.push(kind);
            }
        }
    };
    fn each(value: &PdfValue, look: &mut dyn FnMut(&PdfDictionary)) {
        match value {
            PdfValue::Array(items) => items.iter().for_each(|item| each(item, look)),
            PdfValue::Dictionary(entries) => {
                look(entries);
                entries.values().for_each(|entry| each(entry, look));
            }
            _ => {}
        }
    }
    for object in file.objects.values() {
        match object {
            PdfObject::Value(value) => each(value, &mut look),
            PdfObject::Stream(stream) => {
                stream
                    .dict
                    .values()
                    .for_each(|entry| each(entry, &mut look));
            }
        }
    }
    if title_says(file, needles) {
        kinds.push("titles of the outline");
    }
    kinds
}

fn title_says(file: &PdfFile, needles: &Needles) -> bool {
    let catalog = catalog_ref(file).and_then(|catalog| file.get_dictionary(catalog));
    let Ok(catalog) = catalog else {
        return false;
    };
    let mut seen = BTreeSet::new();
    let mut queue = vec![catalog.get("Outlines")];
    while let Some(item) = queue.pop() {
        if let Some(PdfValue::Reference(item)) = item {
            if !seen.insert(*item) {
                continue;
            }
        }
        let Some(Ok(item)) = item.map(|item| file.resolve_dict(item)) else {
            continue;
        };
        if needles.are_in(file, item.get("Title")) {
            return true;
        }
        queue.extend([item.get("First"), item.get("Next")]);
    }
    false
}
