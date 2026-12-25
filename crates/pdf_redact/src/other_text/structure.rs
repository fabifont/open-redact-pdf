//! The structure tree (ISO 32000-1 14.7): the elements that own something
//! an apply took out of a page, and the objects the tree keeps in the file.

use std::collections::BTreeSet;

use super::marks::{ChangedStream, as_mcid};
use super::navigation::tree_pairs;
use super::removed_text::RemovedText;
use super::{REPLACEMENT_TEXT, detach};
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// Deeper than any document nests its headings, lists and tables.
const MAX_DEPTH: usize = 128;

/// A Form the page draws, with what differs in its redacted copy.
pub(super) struct ChangedForm {
    pub(super) original: ObjectRef,
    pub(super) copy: ObjectRef,
    pub(super) stream: ChangedStream,
}

/// What one page's part of the apply means to the tree.
pub(super) struct PageChanges<'a> {
    pub(super) page_ref: ObjectRef,
    pub(super) page: &'a ChangedStream,
    pub(super) forms: &'a [ChangedForm],
    /// The annotations the page still has.
    pub(super) annotations: &'a BTreeSet<ObjectRef>,
    pub(super) removed_text: &'a RemovedText,
}

/// Takes the replacement text off every element that owns changed content,
/// and off its ancestors, whose text stands for their whole content
/// (14.9.3, 14.9.4). Points `/MCR` and `/OBJR` entries at the redacted copy
/// of a Form, and drops the `/OBJR` of an annotation that is gone.
///
/// Changed content that no element can be found for makes the tree
/// unreadable; then every element loses its replacement text.
pub(super) fn clean_structure(
    file: &mut PdfFile,
    changes: &PageChanges<'_>,
    detached: &mut Vec<PdfValue>,
    warnings: &mut Vec<String>,
) {
    let Some(root_ref) = root(file) else { return };
    let mut cleaner = Cleaner {
        changes,
        owners: BTreeSet::new(),
        found: vec![BTreeSet::new(); changes.forms.len() + 1],
        visited: BTreeSet::from([root_ref]),
        too_deep: false,
        detached,
    };
    cleaner.ask_parent_tree(file, root_ref);
    // Out of the map while it is walked, like every element below it.
    if let Some(mut object) = file.objects.remove(&root_ref) {
        if let PdfObject::Value(PdfValue::Dictionary(root)) = &mut object {
            cleaner.visit_kids(file, root, None, 0);
        }
        file.objects.insert(root_ref, object);
    }
    // Owners the walk did not come across, with their ancestors.
    let mut queue: Vec<ObjectRef> = cleaner.owners.iter().copied().collect();
    while let Some(element_ref) = queue.pop() {
        if !cleaner.visited.insert(element_ref) {
            continue;
        }
        if let Some(PdfObject::Value(PdfValue::Dictionary(element))) =
            file.objects.get_mut(&element_ref)
        {
            cleaner.silence(element);
            if let Some(PdfValue::Reference(parent)) = element.get("P") {
                queue.push(*parent);
            }
        }
    }

    let forms = changes.forms.iter().map(|form| &form.stream);
    let complete = forms
        .chain([changes.page])
        .zip(&cleaner.found)
        .all(|(stream, found)| stream.mcids.iter().all(|mcid| found.contains(mcid)));
    if cleaner.too_deep || !complete {
        let mut silenced = false;
        for object in file.objects.values_mut() {
            if let PdfObject::Value(value) = object {
                silenced |= silence_elements(value, detached);
            }
        }
        if silenced {
            warnings.push(
                "the structure tree does not say which element owns some of the removed \
                 content; the replacement text of every element was removed"
                    .to_string(),
            );
        }
    }
}

fn root(file: &PdfFile) -> Option<ObjectRef> {
    let catalog = file.resolve_dict(file.trailer.get("Root")?).ok()?;
    match catalog.get("StructTreeRoot")? {
        PdfValue::Reference(root_ref) => Some(*root_ref),
        _ => None,
    }
}

struct Cleaner<'a, 'b> {
    changes: &'a PageChanges<'a>,
    /// The elements the parent tree names for changed content.
    owners: BTreeSet<ObjectRef>,
    /// The changed `/MCID`s that were looked up with an answer: one set for
    /// each of `changes.forms`, then one for the page.
    found: Vec<BTreeSet<usize>>,
    visited: BTreeSet<ObjectRef>,
    too_deep: bool,
    detached: &'b mut Vec<PdfValue>,
}

impl Cleaner<'_, '_> {
    /// Looks changed content up in the `/ParentTree` (14.7.4.4). The walk
    /// from the root answers the same question; a file where the two
    /// disagree has the elements of both cleaned.
    ///
    /// A stream without `/StructParents`, and a mark the tree has no element
    /// for, have no owner. That is an answer: tagged pages placed in another
    /// document as Forms are like that.
    fn ask_parent_tree(&mut self, file: &PdfFile, root_ref: ObjectRef) {
        let changes = self.changes;
        let tree = file
            .get_dictionary(root_ref)
            .ok()
            .and_then(|root| root.get("ParentTree"));
        let pairs = tree.map_or_else(Vec::new, |tree| tree_pairs(file, tree, "Nums"));
        let forms = changes.forms.iter();
        let streams = forms
            .map(|form| (form.original, &form.stream))
            .chain([(changes.page_ref, changes.page)]);
        for ((stream_ref, changed), found) in streams.zip(&mut self.found) {
            let holder = match file.objects.get(&stream_ref) {
                Some(PdfObject::Value(PdfValue::Dictionary(page))) => page,
                Some(PdfObject::Stream(stream)) => &stream.dict,
                _ => continue,
            };
            let parents = match holder.get("StructParents") {
                None => &[],
                Some(key) => {
                    let key = file.resolve(key).ok().and_then(PdfValue::as_integer);
                    let entry = pairs
                        .iter()
                        .find(|(number, _)| key.is_some() && number.as_integer() == key);
                    let array = entry.and_then(|(_, value)| file.resolve(value).ok()?.as_array());
                    let Some(array) = array else { continue };
                    array
                }
            };
            for mcid in &changed.mcids {
                found.insert(*mcid);
                if let Some(PdfValue::Reference(owner)) = parents.get(*mcid) {
                    self.owners.insert(*owner);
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
        let changes = self.changes;
        match kid {
            PdfValue::Integer(_) => {
                as_mcid(kid).is_some_and(|mcid| self.owns(changes.forms.len(), mcid, page))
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
                let Some(mut object) = file.objects.remove(&object_ref) else {
                    return false;
                };
                let mut changed = false;
                if let PdfObject::Value(value) = &mut object {
                    changed = self.visit(file, value, page, depth + 1);
                    if self.owners.contains(&object_ref) {
                        changed = true;
                        if let PdfValue::Dictionary(element) = value {
                            self.silence(element);
                        }
                    }
                    if *value == PdfValue::Null {
                        *kid = PdfValue::Null;
                    }
                }
                file.objects.insert(object_ref, object);
                changed
            }
            PdfValue::Dictionary(entry) => {
                let page = match entry.get("Pg") {
                    Some(PdfValue::Reference(page)) => Some(*page),
                    _ => page,
                };
                if entry.contains_key("S") {
                    let changed = self.visit_kids(file, entry, page, depth + 1);
                    if changed {
                        self.silence(entry);
                    }
                    changed
                } else if let Some(PdfValue::Reference(target)) = entry.get("Obj") {
                    let target = *target;
                    if let Some(index) = self.form(target, page) {
                        let form = &changes.forms[index];
                        entry.insert("Obj".to_string(), PdfValue::Reference(form.copy));
                        return form.stream.changed;
                    }
                    let is_form = matches!(file.objects.get(&target), Some(PdfObject::Stream(_)));
                    let gone = self.is_here(page)
                        && page.is_some()
                        && !is_form
                        && !changes.annotations.contains(&target);
                    if gone {
                        *kid = PdfValue::Null;
                    }
                    gone
                } else if let Some(mcid) = entry.get("MCID").and_then(as_mcid) {
                    match entry.get("Stm") {
                        Some(PdfValue::Reference(stream)) => {
                            let Some(index) = self.form(*stream, page) else {
                                return false;
                            };
                            let copy = changes.forms[index].copy;
                            entry.insert("Stm".to_string(), PdfValue::Reference(copy));
                            self.owns(index, mcid, page)
                        }
                        _ => self.owns(changes.forms.len(), mcid, page),
                    }
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Whether content on `page` can be content of the page the apply is at.
    fn is_here(&self, page: Option<ObjectRef>) -> bool {
        page.is_none_or(|page| page == self.changes.page_ref)
    }

    /// The position in `changes.forms` of a Form that `page` draws.
    fn form(&self, original: ObjectRef, page: Option<ObjectRef>) -> Option<usize> {
        let mut forms = self.changes.forms.iter();
        let index = forms.position(|form| form.original == original)?;
        self.is_here(page).then_some(index)
    }

    /// Whether `mcid` is changed content of the stream `index`, a position
    /// in `changes.forms`, or their number for the page itself.
    fn owns(&mut self, index: usize, mcid: usize, page: Option<ObjectRef>) -> bool {
        let forms = self.changes.forms;
        let stream = forms
            .get(index)
            .map_or(self.changes.page, |form| &form.stream);
        let changed = self.is_here(page) && stream.mcids.contains(&mcid);
        if changed {
            self.found[index].insert(mcid);
        }
        changed
    }

    /// `/T` is a title someone gave the element, often its text. It goes
    /// only when it quotes what was removed.
    fn silence(&mut self, element: &mut PdfDictionary) {
        detach(element, REPLACEMENT_TEXT, self.detached);
        if let Some(PdfValue::String(title)) = element.get("T") {
            if self.changes.removed_text.is_quoted_by_string(title) {
                element.remove("T");
            }
        }
    }
}

/// Takes the replacement text off every structure element in `value`.
fn silence_elements(value: &mut PdfValue, detached: &mut Vec<PdfValue>) -> bool {
    match value {
        PdfValue::Array(items) => items.iter_mut().fold(false, |silenced, item| {
            silence_elements(item, detached) || silenced
        }),
        PdfValue::Dictionary(entries) => {
            let is_element = matches!(entries.get("S"), Some(PdfValue::Name(_)))
                && (entries.contains_key("P")
                    || entries.get("Type").and_then(PdfValue::as_name) == Some("StructElem"));
            let silenced = is_element && detach(entries, REPLACEMENT_TEXT, detached);
            entries.values_mut().fold(silenced, |silenced, entry| {
                silence_elements(entry, detached) || silenced
            })
        }
        _ => false,
    }
}
