//! Names that content uses and does not define itself.
//!
//! An appearance, a glyph procedure, the cell of a pattern or the group of a
//! soft mask should have resources of its own. One that does not finds its
//! names, in most viewers, in the resources of the page. So what the page's own
//! content has no use for any more can still be drawn by something no target is
//! near, and a step may not change what a name means before it has asked here.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use pdf_content::{Operation, parse_content_stream};
use pdf_objects::limits::{for_page, keep, spend};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfStream, PdfValue, decode_stream,
};
use pdf_text::form_resources;

/// A category of resources that an operator names.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Named {
    XObject,
    Pattern,
    ExtGState,
    Properties,
}

impl Named {
    fn category(self) -> &'static str {
        match self {
            Self::XObject => "XObject",
            Self::Pattern => "Pattern",
            Self::ExtGState => "ExtGState",
            Self::Properties => "Properties",
        }
    }
}

/// The borrowed names of a document, worked out when somebody asks. The answer
/// is about the whole file: whose resources a name is looked up in is not
/// worked out, so a name that is borrowed anywhere counts as borrowed from
/// every page.
#[derive(Default)]
pub(crate) struct BorrowedNames {
    beside_pages: OnceCell<Borrowed>,
    by_any_stream: OnceCell<Borrowed>,
}

impl BorrowedNames {
    /// Whether an appearance, a glyph procedure, a cell or a mask uses the
    /// name, or a Form that one of them draws. The Forms that a page draws are
    /// not among them: whoever asks has followed those.
    pub(crate) fn has(&self, file: &PdfFile, kind: Named, name: &str) -> bool {
        let known = self.beside_pages.get_or_init(|| Borrowed::of(file, false));
        known.has(kind, name)
    }

    /// The same, or any Form.
    pub(crate) fn has_in_any_form(&self, file: &PdfFile, kind: Named, name: &str) -> bool {
        let known = self.by_any_stream.get_or_init(|| Borrowed::of(file, true));
        known.has(kind, name)
    }
}

#[derive(Default)]
struct Borrowed {
    names: BTreeSet<(Named, String)>,
    /// Content that cannot be read can use any name.
    is_incomplete: bool,
}

/// What a stream uses, once for each name.
type Used = BTreeSet<(Named, String)>;

/// Where to look.
#[derive(Default)]
struct Places<'a> {
    streams: Vec<ObjectRef>,
    /// The `/CharProcs` and the `/Resources` of each Type3 font.
    fonts: Vec<(&'a PdfDictionary, Option<&'a PdfDictionary>)>,
    /// What `/AP` leads to, down to the streams.
    appearances: Vec<&'a PdfValue>,
}

impl Borrowed {
    fn has(&self, kind: Named, name: &str) -> bool {
        self.is_incomplete || self.names.contains(&(kind, name.to_string()))
    }

    fn of(file: &PdfFile, every_form: bool) -> Self {
        let mut places = Places::default();
        for (object_ref, object) in &file.objects {
            match object {
                PdfObject::Value(value) => places.look_at(file, value),
                PdfObject::Stream(stream) => {
                    let entry = |key: &str| file.resolve(stream.dict.get(key)?).ok();
                    let is_cell = entry("PatternType").and_then(PdfValue::as_integer) == Some(1);
                    if is_cell || (every_form && is_form(file, stream)) {
                        places.streams.push(*object_ref);
                    }
                    places.look_in(file, &stream.dict);
                }
            }
        }
        places.follow_appearances(file);

        let mut found = Self::default();
        let mut read = BTreeSet::new();
        found.read_streams(file, places.streams, &mut read);
        found.read_fonts(file, &places.fonts, &mut read);
        // One of them draws a Form of somebody else's, which borrows as well.
        let draws_one = found.names.iter().any(|(kind, _)| *kind == Named::XObject);
        if draws_one && !every_form && !found.is_incomplete {
            let forms = file.objects.iter().filter_map(|(object_ref, object)| {
                matches!(object, PdfObject::Stream(stream) if is_form(file, stream))
                    .then_some(*object_ref)
            });
            found.read_streams(file, forms.collect(), &mut read);
        }
        found
    }

    /// Reads content streams, and the Forms they draw by a name of their own.
    fn read_streams(
        &mut self,
        file: &PdfFile,
        mut queue: Vec<ObjectRef>,
        read: &mut BTreeSet<ObjectRef>,
    ) {
        while let Some(stream_ref) = queue.pop() {
            let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
                continue;
            };
            if !read.insert(stream_ref) || !spend(1) {
                continue;
            }
            match (names_in(stream), form_resources(file, &stream.dict)) {
                (Some(used), Ok(own)) => self.add(file, used, own, &mut queue),
                _ => self.is_incomplete = true,
            }
        }
    }

    /// Any number of fonts can share their glyph procedures, so those are read
    /// once and what they use is held against the resources of each font.
    fn read_fonts(
        &mut self,
        file: &PdfFile,
        fonts: &[(&PdfDictionary, Option<&PdfDictionary>)],
        read: &mut BTreeSet<ObjectRef>,
    ) {
        let mut by_glyph: BTreeMap<ObjectRef, Used> = BTreeMap::new();
        let mut by_font: BTreeMap<*const PdfDictionary, Used> = BTreeMap::new();
        let mut known = BTreeSet::new();
        let mut forms = Vec::new();
        for (glyphs, own) in fonts {
            let address = std::ptr::from_ref(*glyphs);
            if !known.insert((address, own.map_or(std::ptr::null(), std::ptr::from_ref))) {
                continue;
            }
            let used = by_font.entry(address).or_insert_with(|| {
                let mut all = Used::new();
                for glyph in glyphs.values() {
                    let PdfValue::Reference(glyph) = glyph else {
                        continue;
                    };
                    let Some(PdfObject::Stream(stream)) = file.objects.get(glyph) else {
                        continue;
                    };
                    let used = by_glyph.entry(*glyph).or_insert_with(|| {
                        let names = names_in(stream);
                        self.is_incomplete |= names.is_none();
                        names.unwrap_or_default()
                    });
                    if !spend(1 + used.len()) {
                        break;
                    }
                    all.extend(used.iter().cloned());
                }
                all
            });
            if !spend(1 + 2 * used.len()) {
                return;
            }
            self.add(file, used.clone(), *own, &mut forms);
        }
        self.read_streams(file, forms, read);
    }

    /// Notes the names that `own` does not define, and hands the Forms behind
    /// the others to `forms`.
    fn add(
        &mut self,
        file: &PdfFile,
        used: Used,
        own: Option<&PdfDictionary>,
        forms: &mut Vec<ObjectRef>,
    ) {
        for (kind, name) in used {
            let entries = own.and_then(|own| file.resolve_dict(own.get(kind.category())?).ok());
            match entries.and_then(|entries| entries.get(&name)) {
                Some(PdfValue::Reference(target)) if is_there(file, target) => {
                    let object = file.objects.get(target);
                    let is_drawn = kind == Named::XObject;
                    if is_drawn && matches!(object, Some(PdfObject::Stream(s)) if is_form(file, s))
                    {
                        forms.push(*target);
                    }
                }
                None | Some(PdfValue::Reference(_) | PdfValue::Null) => {
                    if !keep(name.len() + 2 * size_of::<String>()) {
                        return;
                    }
                    self.names.insert((kind, name));
                }
                Some(_) => {}
            }
        }
    }
}

impl<'a> Places<'a> {
    fn look_at(&mut self, file: &'a PdfFile, value: &'a PdfValue) {
        match value {
            PdfValue::Array(items) => items.iter().for_each(|item| self.look_at(file, item)),
            PdfValue::Dictionary(entries) => self.look_in(file, entries),
            _ => {}
        }
    }

    fn look_in(&mut self, file: &'a PdfFile, entries: &'a PdfDictionary) {
        let dictionary = |key: &str| file.resolve_dict(entries.get(key)?).ok();
        if let Some(glyphs) = dictionary("CharProcs") {
            self.fonts.push((glyphs, dictionary("Resources")));
        }
        if let Some(PdfValue::Reference(group)) = dictionary("SMask").and_then(|mask| mask.get("G"))
        {
            self.streams.push(*group);
        }
        self.appearances.extend(entries.get("AP"));
        entries.values().for_each(|value| self.look_at(file, value));
    }

    /// `/AP` has a stream for each way to show the annotation, or a dictionary
    /// of them for its states; in the names of the catalog it is a tree.
    fn follow_appearances(&mut self, file: &'a PdfFile) {
        let mut met = BTreeSet::new();
        while let Some(value) = self.appearances.pop() {
            match value {
                PdfValue::Reference(target) => {
                    if !spend(1) || !met.insert(*target) {
                        continue;
                    }
                    match file.objects.get(target) {
                        Some(PdfObject::Stream(_)) => self.streams.push(*target),
                        Some(PdfObject::Value(value)) => self.appearances.push(value),
                        None => {}
                    }
                }
                PdfValue::Array(items) => self.appearances.extend(items),
                PdfValue::Dictionary(entries) => self.appearances.extend(entries.values()),
                _ => {}
            }
        }
    }
}

pub(crate) fn is_form(file: &PdfFile, stream: &PdfStream) -> bool {
    let subtype = stream.dict.get("Subtype").map(|value| file.resolve(value));
    matches!(subtype, Some(Ok(PdfValue::Name(name))) if name == "Form")
}

/// Whether a reference leads to something other than null.
fn is_there(file: &PdfFile, target: &ObjectRef) -> bool {
    !matches!(
        file.objects.get(target),
        None | Some(PdfObject::Value(PdfValue::Null))
    )
}

/// The names a stream uses, or `None` when it cannot be read.
fn names_in(stream: &PdfStream) -> Option<Used> {
    for_page(|| {
        let content = decode_stream(stream).and_then(|data| parse_content_stream(&data));
        let operations = content.ok()?.operations;
        let used = operations.iter().filter_map(name_in);
        Some(used.map(|(kind, name)| (kind, name.to_string())).collect())
    })
}

/// The resource that an operation uses by its name.
fn name_in(operation: &Operation) -> Option<(Named, &str)> {
    let kind = match operation.operator.as_str() {
        "Do" => Named::XObject,
        "scn" | "SCN" => Named::Pattern,
        "gs" => Named::ExtGState,
        "BDC" | "DP" => Named::Properties,
        _ => return None,
    };
    Some((kind, operation.operands.last()?.as_name()?))
}
