//! Removed text that the document still says in another place than the
//! content of its pages.
//!
//! What is handled here is the sensitive text itself. It is only ever
//! compared, and nothing in this file hands it on.

use std::collections::BTreeSet;

use crate::objects::catalog_ref;
use crate::other_text::{fold, text_string};
use pdf_graphics::{Matrix, Point};
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// Shorter pieces say too little to be looked for.
const LEAST_CHARACTERS: usize = 4;

const REPLACEMENT_TEXT: [&str; 3] = ["ActualText", "Alt", "E"];

/// Text put together from codes, with a space where the pen left a gap.
#[derive(Default)]
pub(super) struct Prose {
    text: String,
    pen: Option<Point>,
}

impl Prose {
    /// Adds what a code stands for. `frame` places it, see `walk::Text`.
    pub(super) fn push(&mut self, text: &str, width_units: f64, frame: Matrix) {
        let origin = Point::new(frame.e, frame.f);
        let gap = self
            .pen
            .map_or(0.0, |pen| (pen.x - origin.x).hypot(pen.y - origin.y));
        let em = frame.c.hypot(frame.d);
        if gap > 3.0 * em {
            self.end_run();
        } else if gap > 0.2 * em {
            self.text.push(' ');
        }
        text.chars().for_each(|c| fold(c, &mut self.text));
        self.pen = Some(frame.transform_point(Point::new(width_units / 1000.0, 0.0)));
    }

    pub(super) fn end_run(&mut self) {
        if self.pen.take().is_some() {
            self.text.push('\n');
        }
    }
}

/// The removed runs of text to look for, without spaces and punctuation.
#[derive(Default)]
pub(super) struct Needles {
    runs: BTreeSet<String>,
    longest: usize,
}

impl Needles {
    /// The runs of `removed` that `left`, what the same page still shows,
    /// does not say. A string that says one of the others repeats something
    /// that is to be seen.
    pub(super) fn new(removed: &Prose, left: &Prose) -> Self {
        let mut needles = Self::default();
        for run in removed.text.lines() {
            let run: String = run.chars().filter(|c| c.is_alphanumeric()).collect();
            if run.chars().count() >= LEAST_CHARACTERS {
                needles.longest = needles.longest.max(run.len());
                needles.runs.insert(run);
            }
        }
        let shown = needles.said_by(&left.text);
        let runs = needles.runs.iter().filter(|run| !shown.contains(run));
        needles.runs = runs.cloned().collect();
        needles
    }

    pub(super) fn add(&mut self, other: &Self) {
        self.longest = self.longest.max(other.longest);
        self.runs.extend(other.runs.iter().cloned());
    }

    fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The runs that `text`, in lower case, has as whole words, however it
    /// spaces them.
    fn said_by(&self, text: &str) -> Vec<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
        let mut said = Vec::new();
        for start in 0..words.len() {
            let mut joined = String::new();
            for word in &words[start..] {
                joined.push_str(word);
                if joined.len() > self.longest {
                    break;
                }
                if self.runs.contains(&joined) {
                    said.push(joined.clone());
                }
            }
        }
        said
    }

    fn are_in(&self, file: &PdfFile, value: Option<&PdfValue>) -> bool {
        if self.is_empty() {
            return false;
        }
        let Some(Ok(PdfValue::String(string))) = value.map(|value| file.resolve(value)) else {
            return false;
        };
        let mut folded = String::new();
        text_string(string)
            .chars()
            .for_each(|c| fold(c, &mut folded));
        !self.said_by(&folded).is_empty()
    }

    pub(super) fn are_in_list(&self, file: &PdfFile, list: &PdfDictionary) -> bool {
        REPLACEMENT_TEXT
            .iter()
            .any(|key| self.are_in(file, list.get(*key)))
    }
}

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
