//! Removed text that the document still says in another place than the
//! content of its pages.

use std::collections::BTreeSet;

use super::{TouchedPage, annotation, rounded};
use crate::needles::{Needles, REPLACEMENT_TEXT};
use crate::objects::catalog_ref;
use crate::other_text::glyphs_of_content;
use pdf_graphics::{Rect, set_of};
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfValue};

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
        // A title too, but fields and annotations have a /T of their own.
        let is_element = element.get("S").and_then(PdfValue::as_name).is_some();
        let title = element.get("T").filter(|_| is_element);
        let has_text = |key: &&str| element.contains_key(*key);
        if title.is_none() && !REPLACEMENT_TEXT.iter().any(has_text) {
            continue;
        }
        let are_in =
            |needles: &Needles| needles.are_in_list(file, element) || needles.are_in(file, title);
        let Some(page_ref) = page_of(file, element) else {
            continue;
        };
        let mut here = pages.iter().filter(|page| page.page.page_ref == page_ref);
        if let Some(page) = here.find(|page| are_in(&page.needles)) {
            let reason = "removed text is still in the text or the title of a structure element";
            return Some((page.index, reason, None));
        }
        let mut here = pages.iter().filter(|page| page.page.page_ref == page_ref);
        if let Some(page) = here.find(|page| are_in(&page.words)) {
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

/// What the strings are that a dictionary has under a key, for the keys where
/// that can be said. What is not in here is another entry of the document.
const KINDS: &[(&str, &str)] = &[
    ("URI", "targets of links"),
    ("JS", "scripts"),
    ("TU", "names of form fields"),
    ("TM", "names of form fields"),
    ("Opt", "choices of form fields"),
    ("MK", "captions of buttons"),
    ("Subj", "subjects of annotations"),
    ("OverlayText", "labels of annotations"),
    ("Name", "names of layers"),
    ("F", "names of files"),
    ("UF", "names of files"),
    ("Desc", "names of files"),
    (
        "T",
        "titles of annotations, form fields and structure elements",
    ),
    ("ID", "attributes of structure elements"),
    ("Summary", "attributes of structure elements"),
    ("Info", "document information"),
    ("Metadata", "metadata"),
    ("Names", "names of destinations, scripts and files"),
    ("Limits", "names of destinations, scripts and files"),
    ("Dest", "names of destinations, scripts and files"),
    ("D", "names of destinations, scripts and files"),
];

/// Keys that are looked at by themselves, or by the step that cleans the
/// navigation.
const KNOWN: &[&str] = &[
    "ActualText",
    "Alt",
    "E",
    "Phoneme",
    "Contents",
    "RC",
    "V",
    "DV",
    "RV",
    "Title",
    "P",
];

/// The kinds of places anywhere in the document that say removed text. The
/// strings of the document are all looked at, whatever their key; of its
/// streams the metadata and the scripts are.
pub(super) fn anywhere(
    file: &PdfFile,
    pages: &[PageInfo],
    needles: &Needles,
) -> PdfResult<Vec<&'static str>> {
    let mut search = Search {
        file,
        needles,
        kinds: Vec::new(),
    };
    if needles.is_empty() {
        return Ok(search.kinds);
    }
    for (object_ref, object) in file.objects.iter() {
        match object {
            PdfObject::Value(value) => search.look(value, None),
            PdfObject::Stream(stream) => search.look_in(&stream.dict, None),
        }
        // The document information hangs off the trailer.
        if file.trailer.get("Info") == Some(&PdfValue::Reference(*object_ref)) {
            if let PdfObject::Value(PdfValue::Dictionary(entries)) = object {
                let strings = entries.values();
                strings.for_each(|value| search.look(value, Some("Info")));
            }
        }
    }
    if title_says(file, needles) {
        search.kinds.push("titles of the outline");
    }
    if outside_page_says(file, pages, needles)? {
        search.kinds.push("content of pages outside the page tree");
    }
    Ok(search.kinds)
}

struct Search<'a> {
    file: &'a PdfFile,
    needles: &'a Needles,
    kinds: Vec<&'static str>,
}

impl Search<'_> {
    fn note(&mut self, kind: &'static str, is_there: impl FnOnce(&Self) -> bool) {
        if !self.kinds.contains(&kind) && is_there(self) {
            self.kinds.push(kind);
        }
    }

    fn look_in(&mut self, entries: &PdfDictionary, key: Option<&str>) {
        let file = self.file;
        self.note("replacement text", |s| s.needles.are_in_list(file, entries));
        self.note("comments of annotations", |s| {
            s.needles.are_in_comment(file, entries)
        });
        // The keys of a field are names of other things elsewhere.
        let is_field = ["FT", "T", "Parent"]
            .iter()
            .any(|key| entries.contains_key(*key));
        self.note("values of form fields", |s| {
            is_field && s.needles.are_in_field(file, entries)
        });
        for (own, value) in entries {
            if KNOWN.contains(&own.as_str()) {
                self.look(value, None);
                continue;
            }
            // What /MK has inside is of its kind.
            let has_kind = KINDS.iter().any(|(known, _)| known == own);
            let key = key.filter(|key| *key == "MK" && !has_kind).unwrap_or(own);
            self.look(value, Some(key));
        }
    }

    /// `key` is what the value stands under. A reference is followed when a
    /// string is behind it, or a stream that is known to be text.
    fn look(&mut self, value: &PdfValue, key: Option<&str>) {
        let kind = || {
            let known = KINDS.iter().find(|(known, _)| Some(*known) == key);
            known.map_or("other entries of the document", |(_, kind)| *kind)
        };
        match value {
            PdfValue::String(string) if key.is_some() => {
                self.note(kind(), |s| s.needles.are_in_string(string));
            }
            PdfValue::Reference(object_ref) => match self.file.objects.get(object_ref) {
                Some(PdfObject::Value(PdfValue::String(string))) if key.is_some() => {
                    self.note(kind(), |s| s.needles.are_in_string(string));
                }
                Some(PdfObject::Stream(_)) if matches!(key, Some("JS" | "Metadata")) => {
                    let file = self.file;
                    self.note(kind(), |s| s.needles.are_in_long_text(file, Some(value)));
                }
                _ => {}
            },
            PdfValue::Array(items) => items.iter().for_each(|item| self.look(item, key)),
            PdfValue::Dictionary(entries) => self.look_in(entries, key),
            _ => {}
        }
    }
}

/// Whether the document has the XFA description of its form, whose values and
/// captions repeat what the pages say in a language of its own.
pub(super) fn has_xfa(file: &PdfFile) -> bool {
    let catalog = catalog_ref(file).and_then(|catalog| file.get_dictionary(catalog));
    let form = catalog.ok().and_then(|catalog| catalog.get("AcroForm"));
    let form = form.and_then(|form| file.resolve_dict(form).ok());
    form.is_some_and(|form| form.contains_key("XFA"))
}

/// Whether a page that no reader turns to says removed text: the template of a
/// form (ISO 32000-1 12.7.6). One that cannot be read says nothing.
fn outside_page_says(file: &PdfFile, pages: &[PageInfo], needles: &Needles) -> PdfResult<bool> {
    let in_tree = set_of(pages.iter().map(|page| page.page_ref));
    for (object_ref, object) in file.objects.iter() {
        let PdfObject::Value(PdfValue::Dictionary(entries)) = object else {
            continue;
        };
        let kind = entries.get("Type").and_then(PdfValue::as_name);
        if !matches!(kind, Some("Page" | "Template"))
            || in_tree.contains(object_ref)
        {
            continue;
        }
        let resources = entries.get("Resources");
        let resources = resources.and_then(|value| file.resolve_dict(value).ok());
        let contents = match entries
            .get("Contents")
            .map(|value| (value, file.resolve(value)))
        {
            Some((_, Ok(PdfValue::Array(parts)))) => parts.clone(),
            Some((content, _)) => vec![content.clone()],
            None => continue,
        };
        let contents = contents.iter().filter_map(|part| match part {
            PdfValue::Reference(part) => Some(*part),
            _ => None,
        });
        let contents = contents.collect();
        let glyphs = glyphs_of_content(file, contents, resources.cloned().unwrap_or_default());
        if glyphs.is_ok_and(|glyphs| needles.are_shown_by(&glyphs)) {
            return Ok(true);
        }
        charge(Limit::Steps, 0)?;
    }
    Ok(false)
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
