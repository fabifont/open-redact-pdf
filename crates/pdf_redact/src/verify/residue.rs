//! Removed text that the document still says in another place than the
//! content of its pages.

use std::collections::BTreeSet;

use super::{TouchedPage, annotation, rounded};
use crate::needles::{Needles, REPLACEMENT_TEXT};
use crate::objects::catalog_ref;
use pdf_graphics::Rect;
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// The first place of a touched page that still says removed text: the index
/// of the page, what it is, and where when it is an annotation. What only has
/// a word in common with it goes to `warnings`.
pub(super) fn on_pages(
    file: &PdfFile,
    pages: &[TouchedPage<'_>],
    warnings: &mut Vec<String>,
) -> Option<(usize, &'static str, Option<Rect>)> {
    for touched in pages.iter().filter(|page| !page.needles.is_empty()) {
        let (mut in_common, mut first) = (0, None);
        for annotation in annotation::of_page(file, touched.page) {
            let area = || {
                let places = annotation::places(file, touched.page, annotation)?;
                Some(places[1].bounding_rect())
            };
            if let Some(reason) = touched.needles.are_in_annotation(file, annotation) {
                return Some((touched.index, reason, area()));
            }
            if touched.words.are_in_annotation(file, annotation).is_some() {
                in_common += 1;
                first = first.or_else(|| area().map(rounded));
            }
        }
        if in_common > 0 {
            let place = first.map_or(String::new(), |[left, lower, right, upper]| {
                format!(", the first from {left}, {lower} to {right}, {upper}")
            });
            warnings.push(format!(
                "page {}: {in_common} comment(s) or form field(s) have a word in common with the \
                 removed text{place}",
                touched.index
            ));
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
        let mut here = pages.iter().filter(|page| page.page.page_ref == page_ref);
        if let Some(page) = here.find(|page| page.needles.are_in_list(file, element)) {
            let reason = "removed text is still in the replacement text of a structure element";
            return Some((page.index, reason, None));
        }
        let mut here = pages.iter().filter(|page| page.page.page_ref == page_ref);
        if let Some(page) = here.find(|page| page.words.are_in_list(file, element)) {
            let warning = description_warning(page.index);
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }
    None
}

/// For replacement text of other content on a page.
pub(super) fn description_warning(page_index: usize) -> String {
    format!(
        "page {page_index}: the description of other content has a word in common with the \
         removed text"
    )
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
        let mut look_for = |kind: &'static str, is_there: &dyn Fn() -> bool| {
            if !kinds.contains(&kind) && is_there() {
                kinds.push(kind);
            }
        };
        look_for("replacement text", &|| needles.are_in_list(file, entries));
        look_for("comments of annotations", &|| {
            needles.are_in_comment(file, entries)
        });
        // The keys of a field are names of other things elsewhere.
        let is_field = ["FT", "T", "Parent"]
            .iter()
            .any(|key| entries.contains_key(*key));
        look_for("values of form fields", &|| {
            is_field && needles.are_in_field(file, entries)
        });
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
