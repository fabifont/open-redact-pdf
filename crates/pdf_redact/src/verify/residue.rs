//! Removed text that the document still says in another place than the
//! content of its pages.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use super::{TouchedPage, annotation, rounded};
use crate::borrowed_names::is_form;
use crate::needles::{Needles, REPLACEMENT_TEXT};
use crate::objects::catalog_ref;
use crate::other_text::{glyphs_of_content, glyphs_of_stream};
use pdf_graphics::{Rect, set_of};
use pdf_objects::limits::{Limit, allow_pages, charge, dictionary_memory, for_page, left};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfValue, SharedDictionary,
};
use pdf_text::form_resources;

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
    (ITEM, "titles of the outline"),
    (LABEL, "prefixes of page labels"),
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

/// What is behind these keys is looked at by itself wherever it is.
const KNOWN: &[&str] = &["ActualText", "Alt", "E", "Phoneme", "Contents", "RC"];

/// A key that no kind has.
const OTHER: &str = "";

/// Stand for the title of an outline item and the prefix of a page label, whose
/// keys mean something else in other places.
const ITEM: &str = "an item";
const LABEL: &str = "a label";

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
        arrays: BTreeMap::new(),
        queue: Vec::new(),
    };
    if needles.is_empty() {
        return Ok(search.kinds);
    }
    // The document information hangs off the trailer, which is no object.
    let info = file.trailer.get("Info");
    for (key, value) in &file.trailer {
        match (key.as_str(), file.resolve(value)) {
            ("Info", Ok(PdfValue::Dictionary(entries))) => {
                let strings = entries.values();
                strings.for_each(|value| search.look(value, Some("Info")));
            }
            // It identifies the file.
            ("ID", _) => {}
            _ => search.look(value, Some(OTHER)),
        }
    }
    let mut arrays = Vec::new();
    for (object_ref, object) in file.objects.iter() {
        match object {
            _ if info == Some(&PdfValue::Reference(*object_ref)) => {}
            PdfObject::Value(PdfValue::Array(_)) => arrays.push(*object_ref),
            PdfObject::Value(value) => search.look(value, None),
            PdfObject::Stream(stream) => search.look_in(&stream.dict, None),
        }
    }
    // What an array is about is said by the key that leads to it.
    search.look_at_arrays();
    for array in arrays {
        if let Entry::Vacant(new) = search.arrays.entry(array) {
            new.insert(Some(OTHER));
            search.queue.push(array);
            search.look_at_arrays();
        }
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
    /// The arrays met that are objects of their own, with the first key that
    /// led to them. Each is looked at once.
    arrays: BTreeMap<ObjectRef, Option<&'static str>>,
    queue: Vec<ObjectRef>,
}

/// The key as [`KINDS`] has it.
fn kind_key(key: &str) -> &'static str {
    let known = KINDS.iter().find(|(known, _)| *known == key);
    known.map_or(OTHER, |(known, _)| known)
}

impl<'a> Search<'a> {
    fn note(&mut self, kind: &'static str, is_there: impl FnOnce(&Self) -> bool) {
        if !self.kinds.contains(&kind) && is_there(self) {
            self.kinds.push(kind);
        }
    }

    fn look_at_arrays(&mut self) {
        while let Some(array) = self.queue.pop() {
            let key = self.arrays.get(&array).copied().flatten();
            if let Ok(value) = self.file.get_value(array) {
                self.look(value, key);
            }
        }
    }

    fn look_in(&mut self, entries: &'a PdfDictionary, key: Option<&'static str>) {
        let file = self.file;
        self.note("replacement text", |s| s.needles.are_in_list(file, entries));
        self.note("comments of annotations", |s| {
            s.needles.are_in_comment(file, entries)
        });
        // The keys of a field are names of other things elsewhere.
        let has = |keys: &[&str]| keys.iter().any(|key| entries.contains_key(*key));
        let is_field = has(&["FT", "T", "Parent"]);
        self.note("values of form fields", |s| {
            is_field && s.needles.are_in_field(file, entries)
        });
        // An item of the outline, and the label of some pages.
        let is_item = has(&["Parent"]) && has(&["Dest", "A", "Next", "Prev", "First"]);
        let is_label = entries
            .keys()
            .all(|key| ["Type", "S", "P", "St"].contains(&key.as_str()));
        for (own, value) in entries {
            let kind = match own.as_str() {
                "V" | "DV" | "RV" if is_field => None,
                "Title" if is_item => Some(ITEM),
                "P" if is_label => Some(LABEL),
                own if KNOWN.contains(&own) => None,
                // What /MK has inside is of its kind.
                own => match (kind_key(own), key) {
                    (OTHER, Some("MK")) => key,
                    (own, _) => Some(own),
                },
            };
            self.look(value, kind);
        }
    }

    /// `key` is what the value stands under. A reference is followed when a
    /// string or an array is behind it, or a stream that is known to be text.
    fn look(&mut self, value: &'a PdfValue, key: Option<&'static str>) {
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
                Some(PdfObject::Value(PdfValue::Array(_))) => {
                    if let Entry::Vacant(new) = self.arrays.entry(*object_ref) {
                        new.insert(key);
                        self.queue.push(*object_ref);
                    }
                }
                Some(PdfObject::Stream(_)) if matches!(key, Some("JS" | "Metadata")) => {
                    let file = self.file;
                    self.note(kind(), |s| s.needles.are_in_long_text(file, Some(value)));
                }
                _ => {}
            },
            PdfValue::Array(items) => items.iter().for_each(|item| {
                // Under a key that is looked at by itself, that goes as far as
                // the strings of one array.
                let is_deeper = match item {
                    PdfValue::Array(_) => true,
                    PdfValue::Reference(array) => matches!(
                        self.file.objects.get(array),
                        Some(PdfObject::Value(PdfValue::Array(_)))
                    ),
                    _ => false,
                };
                self.look(item, if is_deeper { key.or(Some(OTHER)) } else { key });
            }),
            PdfValue::Dictionary(entries) => self.look_in(entries, key),
            _ => {}
        }
    }
}

/// Warns of removed text in a Form, a pattern or a soft mask that the resources
/// of a changed page list and that the apply did not change. It can be seen
/// beside the targets, on another page, or nowhere: that is not looked for, and
/// nothing is taken out. A Form that the page draws has been checked with it.
///
/// `originals` are the Forms the page drew before. The report has said so when
/// one of them is still there.
pub(super) fn beside_the_pages(
    file: &PdfFile,
    pages: &[TouchedPage<'_>],
    originals: &BTreeSet<ObjectRef>,
    needles: &Needles,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    /// The search ends after this many steps. The stream that takes it there
    /// can take as many as one page more.
    const MOST_STEPS: u64 = 1_000_000;
    if needles.is_empty() {
        return Ok(());
    }
    // What a page lists can be all that the document draws.
    allow_pages(1);
    let steps = left(Limit::Steps);
    let mut searched: BTreeSet<ObjectRef> = originals.clone();
    // Copies of the resources to read text with, by the address of the original:
    // any number of streams can share one.
    let mut copies: BTreeMap<*const PdfDictionary, SharedDictionary> = BTreeMap::new();
    let mut is_cut_short = false;
    for touched in pages {
        let mut queue: Vec<&PdfDictionary> = vec![&touched.page.resources];
        copies.insert(std::ptr::from_ref(queue[0]), touched.page.resources.clone());
        let mut says_it = false;
        // Thousands of Forms can share one dictionary, which lists them all.
        let mut gone_through: BTreeSet<*const PdfDictionary> = BTreeSet::new();
        while let Some(resources) = queue.pop() {
            if says_it || is_cut_short {
                break;
            }
            if !gone_through.insert(std::ptr::from_ref(resources)) {
                continue;
            }
            for stream_ref in listed_streams(file, resources)? {
                let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
                    continue;
                };
                is_cut_short |= steps - left(Limit::Steps) > MOST_STEPS;
                if says_it || is_cut_short {
                    break;
                }
                let own = form_resources(file, &stream.dict).ok().flatten();
                queue.extend(own);
                if touched.drawn.contains(&stream_ref) || searched.contains(&stream_ref) {
                    continue;
                }
                searched.insert(stream_ref);
                let resources = own.unwrap_or(resources);
                let resources = match copies.entry(std::ptr::from_ref(resources)) {
                    Entry::Occupied(known) => known.get().clone(),
                    Entry::Vacant(new) => {
                        charge(Limit::Memory, dictionary_memory(resources))?;
                        new.insert(resources.clone().into()).clone()
                    }
                };
                let glyphs = for_page(|| glyphs_of_stream(file, stream_ref, resources));
                says_it = glyphs.is_ok_and(|glyphs| needles.are_shown_by(&glyphs));
                charge(Limit::Steps, 0)?;
            }
        }
        if says_it {
            warnings.push(format!(
                "page {}: removed text is still said by a Form XObject, a pattern or a soft mask \
                 that the resources of the page list; it is not removed from the file and may be \
                 seen beside the targets",
                touched.index
            ));
        }
    }
    if is_cut_short {
        warnings.push(
            "the Forms, patterns and soft masks that changed pages list are too many to be \
             searched for removed text"
                .to_string(),
        );
    }
    Ok(())
}

/// The content streams that resources name: Forms, the cells of patterns and
/// the groups of soft masks.
fn listed_streams(file: &PdfFile, resources: &PdfDictionary) -> PdfResult<Vec<ObjectRef>> {
    let mut found = Vec::new();
    for category in ["XObject", "Pattern", "ExtGState"] {
        let entries = resources.get(category);
        let Some(entries) = entries.and_then(|entries| file.resolve_dict(entries).ok()) else {
            continue;
        };
        charge(Limit::Steps, 4 * entries.len())?;
        found.extend(entries.values().filter_map(|value| {
            let value = match category {
                "ExtGState" => {
                    let mask = file.resolve_dict(value).ok()?.get("SMask")?;
                    file.resolve_dict(mask).ok()?.get("G")?
                }
                _ => value,
            };
            let PdfValue::Reference(stream_ref) = value else {
                return None;
            };
            match file.objects.get(stream_ref)? {
                PdfObject::Stream(stream) if category != "XObject" || is_form(file, stream) => {
                    Some(*stream_ref)
                }
                _ => None,
            }
        }));
    }
    Ok(found)
}

/// Whether the document has names for scripts or attached files.
pub(super) fn names_scripts_or_files(file: &PdfFile) -> bool {
    let catalog = catalog_ref(file).and_then(|catalog| file.get_dictionary(catalog));
    let names = catalog.ok().and_then(|catalog| catalog.get("Names"));
    let names = names.and_then(|names| file.resolve_dict(names).ok());
    names.is_some_and(|names| {
        ["JavaScript", "EmbeddedFiles"]
            .iter()
            .any(|key| names.contains_key(*key))
    })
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
        if !matches!(kind, Some("Page" | "Template")) || in_tree.contains(object_ref) {
            continue;
        }
        let resources = entries.get("Resources");
        let resources = resources.and_then(|value| file.resolve_dict(value).ok());
        let contents = match entries
            .get("Contents")
            .map(|value| (value, file.resolve(value)))
        {
            Some((_, Ok(PdfValue::Array(parts)))) => &parts[..],
            Some((content, _)) => std::slice::from_ref(content),
            None => continue,
        };
        charge(Limit::Steps, contents.len())?;
        let contents = contents.iter().filter_map(|part| match part {
            PdfValue::Reference(part) => Some(*part),
            _ => None,
        });
        let contents = contents.collect();
        let glyphs = glyphs_of_content(
            file,
            contents,
            resources.map(annotation::copied).unwrap_or_default(),
        );
        if glyphs.is_ok_and(|glyphs| needles.are_shown_by(&glyphs)) {
            return Ok(true);
        }
        charge(Limit::Steps, 0)?;
    }
    Ok(false)
}
