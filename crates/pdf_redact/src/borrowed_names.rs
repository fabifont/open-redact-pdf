//! Names that content uses and does not define itself.
//!
//! An appearance, a glyph procedure, the cell of a pattern or the group of a
//! soft mask should have resources of its own. One that does not finds its
//! names, in most viewers, in the resources of the page. So what the page's own
//! content has no use for any more can still be drawn by something no target is
//! near, and a step may not change what a name means before it has asked here.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::objects::reach;
use pdf_content::{Operation, parse_content_stream};
use pdf_objects::limits::{Limit, for_page, keep, left, spend};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfStream, PdfValue, StreamData, decode_stream,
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
    known: RefCell<Known>,
}

impl BorrowedNames {
    /// Whether an appearance, a glyph procedure, a cell or a mask uses the
    /// name, or a Form that one of them draws. The Forms that a page draws are
    /// not among them: whoever asks has followed those.
    pub(crate) fn has(&self, file: &PdfFile, kind: Named, name: &str) -> bool {
        let known = &mut self.known.borrow_mut();
        let beside = self
            .beside_pages
            .get_or_init(|| Borrowed::beside_pages(file, known));
        beside.has(known, kind, name)
    }

    /// The names that the Forms use which `resources` lead to. A document can
    /// have more Forms than one page has a use for.
    pub(crate) fn by_forms_in(&self, file: &PdfFile, resources: &[&PdfDictionary]) -> Borrowed {
        let mut reached = BTreeSet::new();
        for resources in resources {
            reach(file, resources.values(), &mut reached);
        }
        let mut found = Borrowed::default();
        let known = &mut self.known.borrow_mut();
        found.read_streams(file, known, forms_among(file, reached.iter()));
        found
    }

    /// Whether `by_forms_in` found the name.
    pub(crate) fn is_in(&self, found: &Borrowed, kind: Named, name: &str) -> bool {
        found.has(&self.known.borrow(), kind, name)
    }

    /// Whether some content could not be read, and may use any name.
    pub(crate) fn are_incomplete(&self) -> bool {
        self.beside_pages
            .get()
            .is_some_and(|beside| beside.is_incomplete)
    }
}

/// What a stream uses, by the numbers of the names, once each.
type Used = Rc<[(Named, u32)]>;

/// What was read so far. A name can have 64 KB and be in thousands of
/// streams, so each is there once and has a number.
#[derive(Default)]
struct Known {
    numbers: BTreeMap<Rc<str>, u32>,
    names: Vec<Rc<str>>,
    /// With the data that was read: a step can have written the stream anew
    /// since. `None` for one that cannot be read.
    streams: BTreeMap<ObjectRef, (StreamData, Option<Used>)>,
    steps: u64,
}

impl Known {
    fn number(&self, name: &str) -> Option<u32> {
        let is_paid = spend(1 + looking_up(name));
        self.numbers.get(name).copied().filter(|_| is_paid)
    }

    /// The names the stream uses, or `None` when they cannot be told: any name
    /// may be among them then.
    fn used_by(&mut self, stream_ref: ObjectRef, stream: &PdfStream) -> Option<Used> {
        /// The search ends after this many steps. The stream that takes it
        /// there can take as many as a page. Whoever asks can do with not
        /// knowing, and the work on one page must not grow with the document.
        const MOST_STEPS: u64 = 8_000_000;
        if let Some((data, known)) = self.streams.get(&stream_ref)
            && std::ptr::eq(&**data, &*stream.data)
        {
            return known.clone();
        }
        if self.steps > MOST_STEPS {
            return None;
        }
        let before = left(Limit::Steps);
        let used = for_page(|| {
            let content = decode_stream(stream).and_then(|data| parse_content_stream(&data));
            let mut used = BTreeSet::new();
            for (kind, name) in content.ok()?.operations.iter().filter_map(name_in) {
                used.insert((kind, self.add(name)?));
            }
            keep(used.len() * size_of::<(Named, u32)>()).then(|| used.into_iter().collect())
        });
        self.steps += before.saturating_sub(left(Limit::Steps)) + 1;
        let known = (stream.data.clone(), used.clone());
        self.streams.insert(stream_ref, known);
        used
    }

    fn add(&mut self, name: &str) -> Option<u32> {
        if let Some(number) = self.number(name) {
            return Some(number);
        }
        if !keep(name.len() + 5 * size_of::<Rc<str>>()) {
            return None;
        }
        let number = u32::try_from(self.names.len()).ok()?;
        let name: Rc<str> = name.into();
        self.names.push(Rc::clone(&name));
        self.numbers.insert(name, number);
        Some(number)
    }

    fn is_defined(&self, file: &PdfFile, own: &PdfDictionary, kind: Named, name: u32) -> Defined {
        let entries = own.get(kind.category());
        let entries = entries.and_then(|entries| file.resolve_dict(entries).ok());
        let Some(entries) = entries.filter(|entries| !entries.is_empty()) else {
            return Defined::Not;
        };
        let name = &self.names[name as usize];
        if !spend(looking_up(name)) {
            return Defined::Not;
        }
        match entries.get(&**name) {
            Some(PdfValue::Reference(target)) => match file.objects.get(target) {
                None | Some(PdfObject::Value(PdfValue::Null)) => Defined::Not,
                Some(PdfObject::Stream(stream))
                    if kind == Named::XObject && is_form(file, stream) =>
                {
                    Defined::Form(*target)
                }
                Some(_) => Defined::Here,
            },
            None | Some(PdfValue::Null) => Defined::Not,
            Some(_) => Defined::Here,
        }
    }
}

/// What finding a long name among others takes, in steps. It is compared with
/// about ten of them, and those can be alike to the last byte.
fn looking_up(name: &str) -> usize {
    name.len() / 32 * 8
}

/// What a name means in the resources of the stream that uses it.
enum Defined {
    Not,
    Here,
    Form(ObjectRef),
}

/// Names that some streams use and do not define.
#[derive(Default)]
pub(crate) struct Borrowed {
    names: BTreeSet<(Named, u32)>,
    /// Content that cannot be read can use any name.
    is_incomplete: bool,
}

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
    fn has(&self, known: &Known, kind: Named, name: &str) -> bool {
        self.is_incomplete
            || known
                .number(name)
                .is_some_and(|number| self.names.contains(&(kind, number)))
    }

    fn beside_pages(file: &PdfFile, known: &mut Known) -> Self {
        let mut places = Places::default();
        for (object_ref, object) in &file.objects {
            match object {
                PdfObject::Value(value) => places.look_at(file, value),
                PdfObject::Stream(stream) => {
                    let entry = |key: &str| file.resolve(stream.dict.get(key)?).ok();
                    if entry("PatternType").and_then(PdfValue::as_integer) == Some(1) {
                        places.streams.push(*object_ref);
                    }
                    places.look_in(file, &stream.dict);
                }
            }
        }
        places.follow_appearances(file);
        // What the Forms of one page took does not count here.
        let steps = std::mem::take(&mut known.steps);

        let mut found = Self::default();
        let mut streams = std::mem::take(&mut places.streams);
        found.read_fonts(file, known, places.fonts, &mut streams);
        found.read_streams(file, known, streams);
        // One of them draws a Form of somebody else's, which borrows as well.
        let mut names = found.names.iter();
        if names.any(|(kind, _)| *kind == Named::XObject) && !found.is_incomplete {
            found.read_streams(file, known, forms_among(file, file.objects.keys()));
        }
        known.steps = steps;
        found
    }

    /// Reads content streams, and the Forms they draw by a name of their own.
    fn read_streams(&mut self, file: &PdfFile, known: &mut Known, mut queue: Vec<ObjectRef>) {
        let mut read = BTreeSet::new();
        while let Some(stream_ref) = queue.pop() {
            let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
                continue;
            };
            if self.is_incomplete || !read.insert(stream_ref) || !spend(1) {
                continue;
            }
            let used = known.used_by(stream_ref, stream);
            match (used, form_resources(file, &stream.dict)) {
                (Some(used), Ok(own)) => {
                    self.add(file, known, used.iter().copied(), own, &mut queue)
                }
                _ => self.is_incomplete = true,
            }
        }
    }

    /// Any number of fonts can share their glyph procedures, so what those use
    /// is put together once and held against the resources of each font.
    fn read_fonts<'a>(
        &mut self,
        file: &PdfFile,
        known: &mut Known,
        mut fonts: Vec<(&'a PdfDictionary, Option<&'a PdfDictionary>)>,
        forms: &mut Vec<ObjectRef>,
    ) {
        let addresses = |(glyphs, own): &(&'a PdfDictionary, Option<&'a PdfDictionary>)| {
            let own = own.map_or(std::ptr::null(), std::ptr::from_ref);
            (std::ptr::from_ref(*glyphs), own)
        };
        fonts.sort_by_key(addresses);
        fonts.dedup_by_key(|font| addresses(font));
        for fonts in fonts.chunk_by(|a, b| std::ptr::eq(a.0, b.0)) {
            let glyphs = fonts[0].0.values().filter_map(|glyph| match glyph {
                PdfValue::Reference(glyph) => Some(*glyph),
                _ => None,
            });
            let mut all = BTreeSet::new();
            for glyph in glyphs.collect::<BTreeSet<_>>() {
                let Some(PdfObject::Stream(stream)) = file.objects.get(&glyph) else {
                    continue;
                };
                match known.used_by(glyph, stream) {
                    Some(used) if spend(1 + used.len()) => all.extend(used.iter().copied()),
                    _ => {
                        self.is_incomplete = true;
                        return;
                    }
                }
            }
            for (_, own) in fonts {
                self.add(file, known, all.iter().copied(), *own, forms);
            }
        }
    }

    /// Notes the names that `own` does not define, and hands the Forms behind
    /// the others to `forms`.
    fn add(
        &mut self,
        file: &PdfFile,
        known: &Known,
        used: impl Iterator<Item = (Named, u32)>,
        own: Option<&PdfDictionary>,
        forms: &mut Vec<ObjectRef>,
    ) {
        for (kind, name) in used {
            if !spend(2) {
                return;
            }
            let defined = own.map(|own| known.is_defined(file, own, kind, name));
            match defined.unwrap_or(Defined::Not) {
                // The names are held already.
                Defined::Not => _ = self.names.insert((kind, name)),
                Defined::Here => {}
                Defined::Form(form) => forms.push(form),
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

fn forms_among<'r>(file: &PdfFile, refs: impl Iterator<Item = &'r ObjectRef>) -> Vec<ObjectRef> {
    refs.filter(|object_ref| {
        matches!(file.objects.get(object_ref), Some(PdfObject::Stream(stream)) if is_form(file, stream))
    })
    .copied()
    .collect()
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
