//! The structure tree (ISO 32000-1 14.7): the elements that own something
//! an apply took out of a page, and the objects the tree keeps in the file.

use std::collections::{BTreeMap, BTreeSet};

use super::marks::{ChangedStream, as_mcid};
use super::navigation::tree_pairs;
use super::removed_text::{RemovedText, quoting_strings};
use super::{REPLACEMENT_TEXT, detach};
use crate::needles::Needles;
use crate::objects::{DictLocation, catalog_ref, dict_at_mut};
use pdf_objects::limits::spend;
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// Deeper than any document nests its headings, lists and tables.
const MAX_DEPTH: usize = 128;

/// A Form the page draws, with what differs in its redacted copy.
pub(crate) struct ChangedForm {
    pub(super) original: ObjectRef,
    pub(super) copy: ObjectRef,
    pub(super) stream: ChangedStream,
}

/// What one page's part of the apply means to the tree.
pub(crate) struct PageChanges {
    pub(super) page_ref: ObjectRef,
    pub(super) page: ChangedStream,
    pub(super) forms: Vec<ChangedForm>,
    /// The annotations the page still has, or `None` when none was touched.
    pub(super) annotations: Option<BTreeSet<ObjectRef>>,
    /// What was cut out of the page on the way, for the sweep at the end.
    pub(super) detached: Vec<PdfValue>,
    /// The removed runs of text that the page does not show any more.
    pub(super) needles: Needles,
    /// All that was removed, for the text about the pages.
    pub(super) text: RemovedText,
}

impl PageChanges {
    /// The changed streams: the Forms, then the page.
    pub(super) fn streams(&self) -> impl Iterator<Item = &ChangedStream> {
        let forms = self.forms.iter().map(|form| &form.stream);
        forms.chain([&self.page])
    }
}

/// Takes the replacement text off every element that owns changed content,
/// and off its ancestors, whose text stands for their whole content
/// (14.9.3, 14.9.4). Points `/MCR` and `/OBJR` entries at the redacted copy
/// of a Form, and drops the `/OBJR` of an annotation that is gone.
///
/// An element of one of the pages that says a removed run of text loses its
/// replacement text as well, whatever it owns: the description of a figure
/// can repeat a name that stands beside it.
///
/// Changed content without an owner costs every element the text that quotes
/// what was removed. When the tree cannot be read, every element loses its
/// replacement text.
///
/// Called once for all `pages`: a walk through the tree of a long document
/// costs more than redacting one of its pages.
pub(super) fn clean_structure(
    file: &mut PdfFile,
    pages: &[&PageChanges],
    removed_text: &RemovedText,
    detached: &mut Vec<PdfValue>,
    warnings: &mut Vec<String>,
) {
    if pages.is_empty() {
        return;
    }
    let Some(mut root) = take_root(file) else {
        return;
    };
    let mut cleaner = Cleaner {
        pages,
        page_at: BTreeMap::new(),
        form_at: BTreeMap::new(),
        form_places: Vec::new(),
        removed_text,
        owners: BTreeSet::new(),
        found: Vec::new(),
        visited: BTreeSet::new(),
        too_deep: false,
        is_direct: false,
        detached,
    };
    for (index, page) in pages.iter().enumerate() {
        cleaner.page_at.insert(page.page_ref, index);
        cleaner
            .found
            .push(vec![Found::default(); page.forms.len() + 1]);
        for (form_index, form) in page.forms.iter().enumerate() {
            let new = cleaner.form_places.len();
            let at = *cleaner.form_at.entry(form.original).or_insert(new);
            if at == new {
                cleaner.form_places.push(Vec::new());
            }
            cleaner.form_places[at].push((index, form_index));
        }
    }
    if let RootAt::Object(root_ref) = root.at {
        cleaner.visited.insert(root_ref);
    }
    cleaner.ask_parent_tree(file, &root.entries);
    cleaner.visit_kids(file, &mut root.entries, None, 0);
    root.put_back(file);

    // Owners the walk did not come across, with their ancestors.
    let mut queue: Vec<ObjectRef> = cleaner.owners.iter().copied().collect();
    while let Some(element_ref) = queue.pop() {
        if !cleaner.visited.insert(element_ref) {
            continue;
        }
        let is_owner = cleaner.owners.contains(&element_ref);
        let parent = file.change_outside(element_ref, |file, object| {
            let PdfObject::Value(PdfValue::Dictionary(element)) = object else {
                return None;
            };
            cleaner.silence(file, element, is_owner);
            match element.get("P") {
                Some(PdfValue::Reference(parent)) => Some(*parent),
                _ => None,
            }
        });
        queue.extend(parent.flatten());
    }

    let (mut unreadable, mut unowned) = (cleaner.too_deep, false);
    for (index, page) in pages.iter().enumerate() {
        for (stream_index, stream) in page.streams().enumerate() {
            let found = &cleaner.found[index][stream_index];
            if stream.mcids.iter().any(|mcid| !found.mcids.contains(mcid)) {
                unowned = true;
                unreadable |= found.leads_nowhere;
            }
        }
    }
    if !unreadable && !unowned {
        return;
    }
    let quoting = (!unreadable).then(|| quoting_strings(file, removed_text));
    let goes = |value: &PdfValue| match (&quoting, value) {
        (None, _) => true,
        (Some(quoting), PdfValue::Reference(object_ref)) => quoting.contains(object_ref),
        (_, PdfValue::String(string)) => removed_text.is_quoted_by_string(string),
        _ => false,
    };
    let mut silenced = false;
    file.objects.change_each(|_, object| {
        if let PdfObject::Value(value) = object {
            silenced |= silence_elements(value, &goes, detached);
        }
    });
    if silenced {
        let what = if unreadable {
            "the replacement text of every element was removed"
        } else {
            "replacement text that quotes it was removed from every element"
        };
        warnings.push(format!(
            "the structure tree does not say which element owns some of the removed content; \
             {what}"
        ));
    }
}

/// The root of the tree, out of the file while the tree is walked, like
/// every element below it. The catalog can hold it directly (7.7.2).
struct Root {
    at: RootAt,
    entries: PdfDictionary,
}

enum RootAt {
    Object(ObjectRef),
    Catalog(ObjectRef),
}

const ROOT_KEY: &str = "StructTreeRoot";

fn take_root(file: &mut PdfFile) -> Option<Root> {
    let catalog_ref = catalog_ref(file).ok()?;
    let catalog = dict_at_mut(file, DictLocation::Object(catalog_ref))?;
    let at = match catalog.get(ROOT_KEY)? {
        PdfValue::Reference(root_ref) => RootAt::Object(*root_ref),
        _ => RootAt::Catalog(catalog_ref),
    };
    let root = dict_at_mut(
        file,
        match at {
            RootAt::Object(root_ref) => DictLocation::Object(root_ref),
            RootAt::Catalog(catalog_ref) => DictLocation::Inline(catalog_ref, ROOT_KEY),
        },
    )?;
    let entries = std::mem::take(root);
    Some(Root { at, entries })
}

impl Root {
    fn put_back(self, file: &mut PdfFile) {
        let at = match self.at {
            RootAt::Object(root_ref) => DictLocation::Object(root_ref),
            RootAt::Catalog(catalog_ref) => DictLocation::Inline(catalog_ref, ROOT_KEY),
        };
        if let Some(root) = dict_at_mut(file, at) {
            *root = self.entries;
        }
    }
}

/// What was found out about the owners of one changed stream.
#[derive(Clone, Default)]
struct Found {
    /// The changed `/MCID`s an owner was found for.
    mcids: BTreeSet<usize>,
    /// The stream has a `/StructParents` the parent tree does not know.
    leads_nowhere: bool,
}

struct Cleaner<'a> {
    pages: &'a [&'a PageChanges],
    /// Positions in `pages`.
    page_at: BTreeMap<ObjectRef, usize>,
    /// By original, the position in `form_places`, which has the page and the
    /// position in its `forms`.
    form_at: BTreeMap<ObjectRef, usize>,
    form_places: Vec<Vec<(usize, usize)>>,
    removed_text: &'a RemovedText,
    /// The elements the parent tree names for changed content.
    owners: BTreeSet<ObjectRef>,
    /// For each page one per stream, in the order of
    /// [`PageChanges::streams`].
    found: Vec<Vec<Found>>,
    visited: BTreeSet<ObjectRef>,
    too_deep: bool,
    /// Changed content was met since the last element that holds any.
    is_direct: bool,
    detached: &'a mut Vec<PdfValue>,
}

impl Cleaner<'_> {
    /// Looks changed content up in the `/ParentTree` (14.7.4.4). The walk
    /// from the root answers the same question; a file where the two
    /// disagree has the elements of both cleaned.
    fn ask_parent_tree(&mut self, file: &PdfFile, root: &PdfDictionary) {
        let tree = root.get("ParentTree");
        let mut entries: BTreeMap<i64, &PdfValue> = BTreeMap::new();
        for (key, value) in tree.map_or_else(Vec::new, |tree| tree_pairs(file, tree, "Nums")) {
            if let Some(key) = key.as_integer() {
                entries.entry(key).or_insert(value);
            }
        }
        // The owners of a stream's marks: none without `/StructParents`, and
        // `None` when that leads nowhere.
        let parents = |stream_ref: ObjectRef| -> Option<&[PdfValue]> {
            let holder = match file.objects.get(&stream_ref) {
                Some(PdfObject::Value(PdfValue::Dictionary(page))) => page,
                Some(PdfObject::Stream(stream)) => &stream.dict,
                _ => return None,
            };
            let Some(key) = holder.get("StructParents") else {
                return Some(&[]);
            };
            let entry = entries.get(&file.resolve(key).ok()?.as_integer()?)?;
            file.resolve(entry).ok()?.as_array()
        };
        for (index, page) in self.pages.iter().enumerate() {
            let of_page = parents(page.page_ref);
            let refs = page.forms.iter().map(|form| form.original);
            let refs = refs.chain([page.page_ref]);
            for (stream_index, (stream_ref, stream)) in refs.zip(page.streams()).enumerate() {
                let own = parents(stream_ref);
                self.found[index][stream_index].leads_nowhere = own.is_none();
                for mcid in &stream.mcids {
                    let owner = |parents: Option<&[PdfValue]>| match parents?.get(*mcid)? {
                        PdfValue::Reference(owner) => Some(*owner),
                        _ => None,
                    };
                    let through_page = || {
                        let is_free = !page.page.defined.contains(mcid);
                        owner(of_page.filter(|_| is_free))
                    };
                    if let Some(owner) = owner(own).or_else(through_page) {
                        self.found[index][stream_index].mcids.insert(*mcid);
                        self.owners.insert(owner);
                    }
                }
            }
        }
    }

    /// Walks the `/K` of `parent`, an element or the root. Says whether
    /// anything below owns changed content.
    fn visit_kids(
        &mut self,
        file: &mut PdfFile,
        parent: &mut PdfDictionary,
        page: Option<ObjectRef>,
        depth: usize,
    ) -> bool {
        let Some(mut kids) = parent.remove("K") else {
            return false;
        };
        let changed = self.visit(file, &mut kids, page, depth);
        if kids != PdfValue::Null {
            parent.insert("K".to_string(), kids);
        }
        changed
    }

    /// Visits one entry of a `/K`: an `/MCID`, an array, an element, or a
    /// reference to a mark or an object. An entry whose object is gone
    /// becomes null. `page` is the nearest `/Pg` above.
    fn visit(
        &mut self,
        file: &mut PdfFile,
        kid: &mut PdfValue,
        page: Option<ObjectRef>,
        depth: usize,
    ) -> bool {
        if depth > MAX_DEPTH {
            self.too_deep = true;
            return false;
        }
        match kid {
            PdfValue::Integer(_) => {
                let changed = as_mcid(kid).is_some_and(|mcid| self.page_owns(mcid, page));
                self.is_direct |= changed;
                changed
            }
            PdfValue::Array(kids) => {
                let mut changed = false;
                kids.retain_mut(|kid| {
                    let was_null = *kid == PdfValue::Null;
                    changed |= self.visit(file, kid, page, depth);
                    was_null || *kid != PdfValue::Null
                });
                changed
            }
            PdfValue::Reference(object_ref) => {
                let object_ref = *object_ref;
                if !self.visited.insert(object_ref) {
                    return false;
                }
                file.change_outside(object_ref, |file, object| {
                    let PdfObject::Value(value) = object else {
                        return false;
                    };
                    let mut changed = self.visit(file, value, page, depth + 1);
                    if self.owners.contains(&object_ref) {
                        changed = true;
                        if let PdfValue::Dictionary(element) = value {
                            self.silence(file, element, true);
                        }
                    }
                    if *value == PdfValue::Null {
                        *kid = PdfValue::Null;
                    }
                    changed
                })
                .unwrap_or(false)
            }
            PdfValue::Dictionary(entry) => {
                let page = match entry.get("Pg") {
                    Some(PdfValue::Reference(page)) => Some(*page),
                    _ => page,
                };
                if entry.contains_key("S") {
                    let around = std::mem::take(&mut self.is_direct);
                    let changed = self.visit_kids(file, entry, page, depth + 1);
                    let is_direct = std::mem::replace(&mut self.is_direct, around);
                    let page = page.and_then(|page| self.page_at.get(&page));
                    let says = page.is_some_and(|index| {
                        let needles = &self.pages[*index].needles;
                        needles.are_in_list(file, entry) || needles.are_in(file, entry.get("T"))
                    });
                    if changed || says {
                        self.silence(file, entry, is_direct || says);
                    }
                    changed
                } else {
                    let (changed, is_gone) = self.visit_mark(file, entry, page);
                    if is_gone {
                        *kid = PdfValue::Null;
                    }
                    self.is_direct |= changed;
                    changed
                }
            }
            _ => false,
        }
    }

    /// Whether a reference to a mark or an object is one to changed content,
    /// and whether the object it names is gone.
    fn visit_mark(
        &mut self,
        file: &PdfFile,
        entry: &mut PdfDictionary,
        page: Option<ObjectRef>,
    ) -> (bool, bool) {
        if let Some(PdfValue::Reference(target)) = entry.get("Obj") {
            let target = *target;
            let places = self.forms(target, page);
            if let Some((index, form)) = places.first() {
                let copy = self.pages[*index].forms[*form].copy;
                entry.insert("Obj".to_string(), PdfValue::Reference(copy));
                let is_changed =
                    |(index, form): &(usize, usize)| self.pages[*index].forms[*form].stream.changed;
                return (places.iter().any(is_changed), false);
            }
            let is_form = matches!(file.objects.get(&target), Some(PdfObject::Stream(_)));
            let left = page.and_then(|page| self.page_at.get(&page));
            let left = left.and_then(|index| self.pages[*index].annotations.as_ref());
            let is_gone = !is_form && left.is_some_and(|left| !left.contains(&target));
            return (is_gone, is_gone);
        }
        let Some(mcid) = entry.get("MCID").and_then(as_mcid) else {
            return (false, false);
        };
        let Some(PdfValue::Reference(stream)) = entry.get("Stm") else {
            return (self.page_owns(mcid, page), false);
        };
        let places = self.forms(*stream, page);
        if let Some((index, form)) = places.first() {
            let copy = self.pages[*index].forms[*form].copy;
            entry.insert("Stm".to_string(), PdfValue::Reference(copy));
        }
        let mut changed = false;
        for (index, form) in places {
            changed |= self.owns(index, form, mcid);
        }
        (changed, false)
    }

    /// The changed Forms with this original that `page` draws, or any page
    /// when the tree does not say which.
    fn forms(&self, original: ObjectRef, page: Option<ObjectRef>) -> Vec<(usize, usize)> {
        let places = self.form_at.get(&original);
        let places = places.map_or(&[][..], |at| &self.form_places[*at]);
        let places = places.iter().copied();
        let here =
            places.filter(|(index, _)| page.is_none_or(|page| self.pages[*index].page_ref == page));
        here.collect()
    }

    /// Whether `mcid` is changed content of `page`, or of any page when the
    /// tree does not say which. A number the page itself does not use can
    /// be that of a mark in a Form it draws: some producers count those
    /// along, and do not name the Form by `/Stm`.
    fn page_owns(&mut self, mcid: usize, page: Option<ObjectRef>) -> bool {
        let places = match page {
            Some(page) => match self.page_at.get(&page) {
                Some(index) => *index..*index + 1,
                None => return false,
            },
            None => 0..self.pages.len(),
        };
        let mut changed = false;
        for index in places {
            let page = self.pages[index];
            let forms = page.forms.len();
            changed |= self.owns(index, forms, mcid);
            if !page.page.defined.contains(&mcid) && spend(forms) {
                for form in 0..forms {
                    changed |= self.owns(index, form, mcid);
                }
            }
        }
        changed
    }

    /// Whether `mcid` is changed content of the stream at these indices of
    /// `found`. Notes that its element was met.
    fn owns(&mut self, index: usize, stream_index: usize, mcid: usize) -> bool {
        let page = self.pages[index];
        let form = page.forms.get(stream_index).map(|form| &form.stream);
        let changed = form.unwrap_or(&page.page).mcids.contains(&mcid);
        if changed {
            self.found[index][stream_index].mcids.insert(mcid);
        }
        changed
    }

    /// `/T` is a title someone gave the element, often its text. It goes when
    /// the element itself holds changed content, and from the elements around
    /// that one when it quotes what was removed.
    fn silence(&mut self, file: &PdfFile, element: &mut PdfDictionary, is_owner: bool) {
        detach(element, REPLACEMENT_TEXT, self.detached);
        let quotes = |title: &PdfValue| self.removed_text.is_quoted_by_value(file, title);
        if is_owner || element.get("T").is_some_and(quotes) {
            detach(element, &["T"], self.detached);
        }
    }
}

/// Takes the replacement text that `goes` picks off every structure element
/// in `value`.
fn silence_elements(
    value: &mut PdfValue,
    goes: &dyn Fn(&PdfValue) -> bool,
    detached: &mut Vec<PdfValue>,
) -> bool {
    match value {
        PdfValue::Array(items) => items.iter_mut().fold(false, |silenced, item| {
            silence_elements(item, goes, detached) || silenced
        }),
        PdfValue::Dictionary(entries) => {
            let is_element = matches!(entries.get("S"), Some(PdfValue::Name(_)))
                && (entries.contains_key("P")
                    || entries.get("Type").and_then(PdfValue::as_name) == Some("StructElem"));
            let mut silenced = false;
            for key in REPLACEMENT_TEXT {
                if is_element && entries.get(*key).is_some_and(goes) {
                    silenced |= detach(entries, &[key], detached);
                }
            }
            entries.values_mut().fold(silenced, |silenced, entry| {
                silence_elements(entry, goes, detached) || silenced
            })
        }
        _ => false,
    }
}
