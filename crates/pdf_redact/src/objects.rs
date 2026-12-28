//! The object graph: what a rewrite displaced, what still reaches it, and
//! the sweep that drops the rest.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::annotations::{fields_without_widgets, remove_xfa};
use crate::ocg::allow_all_pages;
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::set_of;
use pdf_objects::limits::{Limit, charge, spend};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, SharedDictionary, decode_stream,
};
use pdf_text::form_resources;

/// What the per-page work displaced, gathered while the pages are
/// rewritten and swept once after the last one.
///
/// No step deletes an object itself, because another page can use it too.
/// It names here what must not stay in the file on its account.
#[derive(Default)]
pub(crate) struct Displaced {
    /// The content streams the rewritten pages had.
    pub(crate) content_removals: Vec<ObjectRef>,
    /// Images and Forms that a page no longer draws, or draws a copy of.
    pub(crate) originals: Vec<DisplacedOriginal>,
    /// Annotations taken off a page, behind the page.
    pub(crate) annotations: Vec<(ObjectRef, ObjectRef)>,
    /// Whether a form field widget is among them.
    pub(crate) form_values: bool,
    /// Property lists with replacement text of removed content.
    pub(crate) lists: Vec<ObjectRef>,
    /// The indices of the rewritten pages.
    pub(crate) touched: Vec<usize>,
}

/// One image or Form a page was redacted away from, recorded so the sweep's
/// outcome can be reported against the names the caller knows.
pub(crate) struct DisplacedOriginal {
    pub(crate) page_index: usize,
    /// The page resource names that reached the original.
    pub(crate) names: String,
    pub(crate) original_ref: ObjectRef,
    pub(crate) kind: DisplacedKind,
    /// The redacted copy of a Form.
    pub(crate) copy_ref: Option<ObjectRef>,
}

/// What kind of object was displaced, which decides what a surviving one
/// still discloses: unmasked pixels for an image, unredacted operations
/// for a Form.
pub(crate) enum DisplacedKind {
    Image,
    Form,
    /// A Form nested inside the one the page named. It answers to no
    /// page resource name of its own, so it is reported by object
    /// number, under the name of the outer Form that reached it.
    NestedForm,
    /// The cell of a tiling pattern or the group of a soft mask, with a
    /// picture in it.
    PaintSource,
}

impl Displaced {
    /// Drops every object the document does not reach, displaced by this
    /// apply or left behind by an earlier revision of the file: the writer
    /// emits whatever `file.objects` holds.
    ///
    /// That is not enough for a displaced object. A resource dictionary
    /// shared with other pages can still name an image none of them draws,
    /// a form field its removed widget, a structure element the Form that
    /// held its content. So each displaced object that is still reached is
    /// looked for in what the pages draw. If no page draws it, whatever
    /// names it lets go of it. If one does, it stays, and the report says
    /// so: a caller who does not know the content is still there cannot
    /// decide what to do about it.
    pub(crate) fn sweep(
        self,
        file: &mut PdfFile,
        pages: &mut [PageInfo],
        warnings: &mut Vec<String>,
    ) -> PdfResult<()> {
        // Those of one page follow each other.
        for taken in self.annotations.chunk_by(|a, b| a.0 == b.0) {
            let of_page = set_of(taken.iter().map(|(_, taken)| *taken));
            for page in &mut *pages {
                if page.page_ref == taken[0].0 {
                    page.annotation_refs
                        .retain(|listed| !of_page.contains(listed));
                }
            }
        }
        if self.form_values {
            remove_xfa(file, warnings)?;
        }
        prune_unreachable_objects(file, None);

        let mut candidates = self.content_removals.clone();
        candidates.extend(self.originals.iter().map(|original| original.original_ref));
        candidates.extend(self.annotations.iter().map(|(_, annotation)| *annotation));
        candidates.extend(&self.lists);
        // A copy of what was removed can also be in something the resources of
        // the page name and no page draws.
        let mut idle = Vec::new();
        for index in &self.touched {
            idle.extend(idle_objects(file, &pages[*index])?);
        }
        if !idle.is_empty() {
            // Whether another page draws them is a question to all pages.
            allow_all_pages(file);
            candidates.append(&mut idle);
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates.retain(|candidate| file.objects.contains_key(candidate));
        if !candidates.is_empty() {
            let used = DrawnObjects::of(file, pages, &candidates);
            let mut dead = BTreeSet::new();
            for candidate in candidates {
                if !used.contains(candidate) {
                    dead.insert(candidate);
                }
            }
            fields_without_widgets(file, &mut dead, warnings);
            unlink_objects(file, pages, dead, &self.originals);
            prune_unreachable_objects(file, None);
        }

        report_surviving_originals(file, &self.originals, warnings);
        let stays = |content: &ObjectRef| file.objects.contains_key(content);
        if self.content_removals.iter().any(stays) {
            warnings.push(
                "the original content of a redacted page is also drawn by another page and is \
                 not removed from the file"
                    .to_string(),
            );
        }
        let left = self.annotations.iter();
        let left = left.filter(|(_, annotation)| file.objects.contains_key(annotation));
        let left = set_of(left.map(|(page_ref, _)| *page_ref));
        for (page_index, page) in pages.iter().enumerate() {
            if left.contains(&page.page_ref) {
                warnings.push(format!(
                    "page {page_index}: a removed annotation is also shown on another page and \
                     is not removed from the file"
                ));
            }
        }
        Ok(())
    }
}

/// Reports every displaced image and Form that is still in the file, because
/// a page draws it at a place that was not redacted.
fn report_surviving_originals(
    file: &PdfFile,
    displaced: &[DisplacedOriginal],
    warnings: &mut Vec<String>,
) {
    let mut reported: BTreeSet<ObjectRef> = BTreeSet::new();
    for entry in displaced {
        let original_ref = entry.original_ref;
        if !file.objects.contains_key(&original_ref) || !reported.insert(original_ref) {
            continue;
        }
        let what = match entry.kind {
            DisplacedKind::Image => {
                format!("image(s) {}: original image object", entry.names)
            }
            DisplacedKind::Form => {
                format!("Form XObject(s) {}: original Form object", entry.names)
            }
            DisplacedKind::PaintSource => format!(
                "{}: a picture in it ({} {} R)",
                entry.names, original_ref.object_number, original_ref.generation
            ),
            DisplacedKind::NestedForm => format!(
                "Form XObject(s) {}: a nested Form original ({} {} R)",
                entry.names, original_ref.object_number, original_ref.generation
            ),
        };
        warnings.push(format!(
            "page {}: {what} remains referenced by content that was not redacted and is not \
             removed from the file",
            entry.page_index
        ));
    }
}

/// The XObjects, the cells of patterns, the groups of soft masks and the
/// property lists that the resources of `page` name and its content does not
/// use.
fn idle_objects(file: &PdfFile, page: &PageInfo) -> PdfResult<Vec<ObjectRef>> {
    let mut named = Vec::new();
    for category in ["XObject", "Pattern", "Properties"] {
        for value in entries_of(file, &page.resources, category) {
            push_direct_refs(value, &mut named);
        }
    }
    for state in entries_of(file, &page.resources, "ExtGState") {
        let mask = file
            .resolve_dict(state)
            .ok()
            .and_then(|state| state.get("SMask"));
        let mask = mask.and_then(|mask| file.resolve_dict(mask).ok()?.get("G"));
        mask.into_iter()
            .for_each(|group| push_direct_refs(group, &mut named));
    }
    named.retain(|object_ref| file.objects.contains_key(object_ref));
    if named.is_empty() {
        return Ok(named);
    }
    charge(Limit::Steps, named.len())?;
    let mut used = DrawnObjects::none(file);
    used.add_page(page, &named, &mut Vec::new());
    used.use_named();
    named.retain(|object_ref| !used.contains(*object_ref));
    Ok(named)
}

/// The values of one category of a resource dictionary.
fn entries_of<'a>(
    file: &'a PdfFile,
    resources: &'a PdfDictionary,
    category: &str,
) -> impl Iterator<Item = &'a PdfValue> {
    let entries = resources.get(category);
    let entries = entries.and_then(|entries| file.resolve_dict(entries).ok());
    entries.into_iter().flat_map(|entries| entries.values())
}

/// The objects the pages of a document use to draw themselves.
///
/// A resource dictionary often names far more than a page draws, so of the
/// `/XObject` entries only those a `Do` operator asks for count, and of the
/// patterns, graphics states and property lists those with a name that some
/// content uses. For everything else the answer errs on the side of "used":
/// what a font or an annotation's appearance reaches is taken whole, and so are
/// the resources of content that cannot be read.
struct DrawnObjects<'a> {
    file: &'a PdfFile,
    /// Objects used with everything they reach.
    whole: BTreeSet<ObjectRef>,
    /// Objects used themselves, whatever their dictionaries name.
    drawn: BTreeSet<ObjectRef>,
    /// Forms walked so far, with the names in force where they are drawn:
    /// those decide what a name means that the Form does not define itself.
    walked: BTreeSet<(ObjectRef, usize)>,
    /// Every set of names met, as its text, with its number.
    scopes: BTreeMap<String, usize>,
    /// How many names `scopes` holds.
    names_held: usize,
    /// Whether some content was not followed, so that `drawn` can lack
    /// something.
    is_incomplete: bool,
    /// The categories of [`BY_NAME`] in the resources met, with the names of
    /// them that any content uses. Who uses which is not kept: the same name
    /// in two dictionaries is a pattern too much that stays, at worst.
    named: Vec<&'a PdfDictionary>,
    used_names: BTreeSet<String>,
}

/// The categories of resources that an operator names, but for `/XObject`.
const BY_NAME: [&str; 3] = ["Pattern", "ExtGState", "Properties"];

/// What each `/XObject` name draws where a content stream runs: its own
/// entries, and those of its callers it does not hide.
pub(crate) type XObjectNames = BTreeMap<String, ObjectRef>;

/// The names in force and the number they have in `DrawnObjects::scopes`.
#[derive(Clone)]
struct Scope {
    names: Rc<XObjectNames>,
    number: usize,
}

/// What the resources of a page lead to, and the names in them once a page
/// that has them was read.
struct PageResources {
    lead_to_a_candidate: bool,
    scope: Option<Scope>,
}

impl PageResources {
    fn of(file: &PdfFile, resources: &PdfDictionary, candidates: &[ObjectRef]) -> Self {
        let mut near = BTreeSet::new();
        reach(file, resources.values(), &mut near);
        Self {
            lead_to_a_candidate: candidates.iter().any(|candidate| near.contains(candidate)),
            scope: None,
        }
    }
}

impl<'a> DrawnObjects<'a> {
    fn none(file: &'a PdfFile) -> Self {
        Self {
            file,
            whole: BTreeSet::new(),
            drawn: BTreeSet::new(),
            walked: BTreeSet::new(),
            scopes: BTreeMap::new(),
            names_held: 0,
            is_incomplete: false,
            named: Vec::new(),
            used_names: BTreeSet::new(),
        }
    }

    /// Finds which of `candidates` are used; about other objects the result
    /// says nothing.
    fn of(file: &'a PdfFile, pages: &'a [PageInfo], candidates: &[ObjectRef]) -> Self {
        let mut found = Self::none(file);
        // Thousands of pages can share the resources of the whole document.
        let mut read: Vec<(*const PdfDictionary, PageResources)> = Vec::new();
        for page in pages {
            found.add_page(page, candidates, &mut read);
        }
        // Appearances that a script can give to a button by their name.
        let catalog = catalog_ref(file).and_then(|catalog| file.get_dictionary(catalog));
        let names = catalog.ok().and_then(|catalog| catalog.get("Names"));
        let names = names.and_then(|names| file.resolve_dict(names).ok());
        found.use_whole(names.and_then(|names| names.get("AP")).into_iter());
        // Pages outside the page tree, such as the templates of a form.
        let in_tree = set_of(pages.iter().map(|page| page.page_ref));
        for (object_ref, object) in &file.objects {
            let PdfObject::Value(PdfValue::Dictionary(dictionary)) = object else {
                continue;
            };
            let kind = dictionary.get("Type").and_then(PdfValue::as_name);
            if matches!(kind, Some("Page" | "Template")) && !in_tree.contains(object_ref) {
                found.use_whole(
                    ["Contents", "Resources", "Annots"]
                        .iter()
                        .filter_map(|key| dictionary.get(*key)),
                );
            }
        }
        found.use_named();
        found
    }

    /// What one page uses. `read` has the resources of the pages before it.
    fn add_page(
        &mut self,
        page: &'a PageInfo,
        candidates: &[ObjectRef],
        read: &mut Vec<(*const PdfDictionary, PageResources)>,
    ) {
        let file = self.file;
        self.drawn.extend(&page.content_refs);
        for annotation in &page.annotation_refs {
            self.drawn.insert(*annotation);
            if let Ok(annotation) = file.get_dictionary(*annotation) {
                self.use_whole(["AP", "MK"].iter().filter_map(|key| annotation.get(*key)));
            }
        }
        // Most pages cannot reach a candidate at all, and their content
        // need not be read.
        let key = std::ptr::from_ref::<PdfDictionary>(&page.resources);
        let at = read.binary_search_by_key(&key, |(key, _)| *key);
        let at = at.unwrap_or_else(|at| {
            let found = PageResources::of(file, &page.resources, candidates);
            read.insert(at, (key, found));
            at
        });
        let resources = &mut read[at].1;
        if !resources.lead_to_a_candidate {
            return;
        }
        match parse_page_contents(file, page) {
            Ok(parsed) => {
                let scope = resources.scope.get_or_insert_with(|| {
                    self.use_resources(&page.resources);
                    self.scope(names_with(file, &page.resources, &XObjectNames::new()))
                });
                self.walk(&parsed.operations, scope, 0);
            }
            Err(_) => reach(file, page.resources.values(), &mut self.whole),
        }
    }

    /// Uses the patterns, graphics states and property lists that some content
    /// names. Called when all of it was read.
    fn use_named(&mut self) {
        for entries in std::mem::take(&mut self.named) {
            // Content that was not read can use any of them.
            let used = entries
                .iter()
                .filter(|(name, _)| self.is_incomplete || self.used_names.contains(*name));
            let used: Vec<&PdfValue> = used.map(|(_, value)| value).collect();
            self.use_whole(used.into_iter());
        }
    }

    fn contains(&self, object_ref: ObjectRef) -> bool {
        self.drawn.contains(&object_ref) || self.whole.contains(&object_ref)
    }

    fn use_whole<'v>(&mut self, values: impl Iterator<Item = &'v PdfValue>) {
        reach(self.file, values, &mut self.whole);
    }

    fn use_resources(&mut self, resources: &'a PdfDictionary) {
        for (category, value) in resources {
            if BY_NAME.contains(&category.as_str()) {
                self.named.extend(self.file.resolve_dict(value).ok());
            } else if category != "XObject" {
                self.use_whole([value].into_iter());
            }
        }
    }

    fn scope(&mut self, names: XObjectNames) -> Scope {
        // The call fails when they are used up, whatever this answers.
        let _ = spend(16 * names.len());
        let text = names_as_text(&names);
        let next = self.scopes.len();
        let number = *self.scopes.entry(text).or_insert(next);
        if number == next {
            self.names_held += names.len() + 1;
        }
        Scope {
            names: Rc::new(names),
            number,
        }
    }

    /// Follows the `Do` operators of one content stream, `depth` Forms deep.
    fn walk<'o>(
        &mut self,
        operations: impl IntoIterator<Item = &'o Operation>,
        scope: &Scope,
        depth: usize,
    ) {
        for operation in operations {
            if operation.operator != "Do" {
                let name = match operation.operator.as_str() {
                    "gs" | "scn" | "SCN" | "BDC" | "DP" => operation.operands.last(),
                    _ => None,
                };
                if let Some(name) = name.and_then(PdfValue::as_name) {
                    if !self.used_names.contains(name) {
                        self.used_names.insert(name.to_string());
                    }
                }
                continue;
            }
            let Some(object_ref) = operation
                .operands
                .first()
                .and_then(PdfValue::as_name)
                .and_then(|name| scope.names.get(name))
            else {
                continue;
            };
            let file = self.file;
            let Some(PdfObject::Stream(stream)) = file.objects.get(object_ref) else {
                continue;
            };
            self.drawn.insert(*object_ref);
            if self.walked.insert((*object_ref, scope.number)) {
                self.draw(stream, scope, depth);
            }
        }
    }

    fn draw(&mut self, stream: &'a PdfStream, caller: &Scope, depth: usize) {
        /// Beyond these the content is not followed but taken whole. Forms
        /// that each hide a name of their callers can make as many scopes as
        /// there are ways through them.
        const MAX_DEPTH: usize = 32;
        const MAX_NAMES: usize = 1 << 20;
        let dict = &stream.dict;
        self.use_whole(
            dict.iter()
                .filter(|(key, _)| *key != "Resources")
                .map(|(_, value)| value),
        );
        let subtype = dict
            .get("Subtype")
            .and_then(|value| self.file.resolve(value).ok());
        if subtype.and_then(PdfValue::as_name) != Some("Form") {
            return;
        }
        let content = decode_stream(stream).and_then(|data| parse_content_stream(&data));
        match (content, form_resources(self.file, dict)) {
            (Ok(content), Ok(own)) if depth < MAX_DEPTH && self.names_held < MAX_NAMES => {
                let scope = match own {
                    Some(own) => {
                        self.use_resources(own);
                        let entries = own.get("XObject");
                        let entries = entries.and_then(|value| self.file.resolve_dict(value).ok());
                        if entries.is_none_or(PdfDictionary::is_empty) {
                            // The names of the caller, which can be as many
                            // as the page draws Forms.
                            caller.clone()
                        } else {
                            self.scope(names_with(self.file, own, &caller.names))
                        }
                    }
                    // The caller's, which count already.
                    None => caller.clone(),
                };
                self.walk(&content.operations, &scope, depth + 1);
            }
            _ => {
                self.is_incomplete = true;
                self.use_whole(dict.get("Resources").into_iter());
                let in_force: Vec<PdfValue> = caller
                    .names
                    .values()
                    .map(|object_ref| PdfValue::Reference(*object_ref))
                    .collect();
                self.use_whole(in_force.iter());
            }
        }
    }
}

/// A text that only equal sets of names have in common.
pub(crate) fn names_as_text(names: &XObjectNames) -> String {
    let mut text = String::new();
    for (name, object) in names {
        text += &format!(
            "{}:{name}{} {} ",
            name.len(),
            object.object_number,
            object.generation
        );
    }
    text
}

/// The names in force in a stream that has `resources` and is drawn where
/// `callers` are. An entry with nothing behind it hides none of them.
pub(crate) fn names_with(
    file: &PdfFile,
    resources: &PdfDictionary,
    callers: &XObjectNames,
) -> XObjectNames {
    let entries = resources
        .get("XObject")
        .and_then(|value| file.resolve_dict(value).ok());
    if !spend(4 * (callers.len() + entries.map_or(0, PdfDictionary::len))) {
        return XObjectNames::new();
    }
    let mut names = callers.clone();
    for (name, value) in entries.into_iter().flatten() {
        if let PdfValue::Reference(object_ref) = value
            && matches!(file.objects.get(object_ref), Some(PdfObject::Stream(_)))
        {
            names.insert(name.clone(), *object_ref);
        }
    }
    names
}

/// The XObjects a content stream draws, itself or through the Forms it
/// draws. `names` are those in force in it, its callers' included. `None`
/// when some of its content cannot be followed.
pub(crate) fn drawn_objects<'o>(
    file: &PdfFile,
    operations: impl IntoIterator<Item = &'o Operation>,
    names: XObjectNames,
) -> Option<BTreeSet<ObjectRef>> {
    let mut found = DrawnObjects::none(file);
    let scope = found.scope(names);
    found.walk(operations, &scope, 0);
    (!found.is_incomplete).then_some(found.drawn)
}

/// Removes every reference to the objects in `dead`, in the file and in the
/// resources held in `pages`: the dictionary entry goes, or the array
/// element. A reference to nothing would do (ISO 32000-1 7.3.10), but a
/// reader could then not tell a removed object from a damaged file.
///
/// A structure element that names a dead Form of `originals` as the stream
/// its content is in (`/Stm`, 14.7.4.3) is pointed at the redacted copy.
pub(crate) fn unlink_objects(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    mut dead: BTreeSet<ObjectRef>,
    originals: &[DisplacedOriginal],
) {
    // Every round goes over all objects, and a chain of elements that each
    // stand for the next one empties one in a round.
    while spend(8 * file.objects.len()) {
        let mut emptied = Vec::new();
        file.objects.change_each(|object_ref, object| match object {
            PdfObject::Value(value) => {
                if !dead.contains(&object_ref) && !keep_without(value, &dead, originals) {
                    emptied.push(object_ref);
                }
            }
            PdfObject::Stream(stream) => unlink_in(&mut stream.dict, &dead, originals),
        });
        if emptied.is_empty() {
            break;
        }
        dead.extend(emptied);
    }
    unlink_in(&mut file.trailer, &dead, originals);
    // Pages that shared one dictionary go on sharing it: with thousands of
    // pages and images, a copy for each page takes gigabytes.
    let mut unlinked: Vec<(SharedDictionary, SharedDictionary)> = Vec::new();
    for page in pages {
        let old = page.resources.clone();
        let at = |(known, _): &(SharedDictionary, _)| std::ptr::from_ref::<PdfDictionary>(known);
        let key = std::ptr::from_ref::<PdfDictionary>(&old);
        let index = unlinked
            .binary_search_by_key(&key, at)
            .unwrap_or_else(|index| {
                let mut new = PdfDictionary::clone(&old);
                unlink_in(&mut new, &dead, originals);
                let new = if new == *old { old.clone() } else { new.into() };
                unlinked.insert(index, (old, new));
                index
            });
        page.resources = unlinked[index].1.clone();
    }
}

fn unlink_in(
    dictionary: &mut PdfDictionary,
    dead: &BTreeSet<ObjectRef>,
    originals: &[DisplacedOriginal],
) {
    let mut emptied = Vec::new();
    for (key, value) in &mut *dictionary {
        match (key.as_str(), &mut *value) {
            ("Stm", PdfValue::Reference(target)) if dead.contains(target) => {
                let copy = originals
                    .iter()
                    .filter(|original| original.original_ref == *target)
                    .find_map(|original| original.copy_ref);
                *target = copy.unwrap_or(*target);
            }
            // Elements of these arrays go in pairs.
            ("Nums" | "Names", PdfValue::Array(items)) => {
                for item in items {
                    if !keep_without(item, dead, originals) {
                        *item = PdfValue::Null;
                    }
                }
            }
            _ => {}
        }
        if !keep_without(value, dead, originals) {
            emptied.push(key.clone());
        }
    }
    for key in emptied {
        dictionary.remove(&key);
    }
}

/// Removes the dead references inside `value`. False when nothing is left
/// of it: it is such a reference itself, or stands for a dead object in the
/// structure tree (`/OBJR`, 14.7.4.3).
fn keep_without(
    value: &mut PdfValue,
    dead: &BTreeSet<ObjectRef>,
    originals: &[DisplacedOriginal],
) -> bool {
    match value {
        PdfValue::Reference(object_ref) => !dead.contains(object_ref),
        PdfValue::Array(items) => {
            items.retain_mut(|item| keep_without(item, dead, originals));
            true
        }
        PdfValue::Dictionary(dictionary) => {
            let names_an_object = dictionary.contains_key("Obj");
            unlink_in(dictionary, dead, originals);
            !names_an_object || dictionary.contains_key("Obj")
        }
        _ => true,
    }
}

/// Recursively collects all ObjectRefs reachable from a PdfValue tree.
///
/// `skip` names dictionary keys the walk does not descend through, which
/// is how a caller collecting one structure's own objects stops at the
/// entries that point back out at the document (see
/// [`SIGNATURE_OUTWARD_KEYS`]). An empty list walks everything.
pub(crate) fn collect_reachable_refs(
    file: &PdfFile,
    value: &PdfValue,
    refs: &mut Vec<ObjectRef>,
    visited: &mut BTreeSet<ObjectRef>,
    skip: &[&str],
) {
    fn entries<'v>(dictionary: &'v PdfDictionary, skip: &[&str], queue: &mut Vec<&'v PdfValue>) {
        for (key, value) in dictionary.iter().rev() {
            if !skip.contains(&key.as_str()) {
                queue.push(value);
            }
        }
    }
    // Not recursive: a file can chain as many objects as it has.
    let mut queue = vec![value];
    while let Some(value) = queue.pop() {
        match value {
            PdfValue::Reference(object_ref) => {
                // The call fails when the steps are used up.
                if !spend(1) {
                    return;
                }
                if !visited.insert(*object_ref) {
                    continue;
                }
                refs.push(*object_ref);
                match file.objects.get(object_ref) {
                    Some(PdfObject::Value(value)) => queue.push(value),
                    Some(PdfObject::Stream(stream)) => {
                        entries(&stream.dict, skip, &mut queue);
                    }
                    None => {}
                }
            }
            PdfValue::Array(items) => queue.extend(items.iter().rev()),
            PdfValue::Dictionary(dictionary) => entries(dictionary, skip, &mut queue),
            _ => {}
        }
    }
}

/// Where a dictionary this pass rewrites actually lives: an object of
/// its own, or inline under a key of one. `/AcroForm` and `/Perms` are
/// both legal either way, and a rewrite that handled only one of the two
/// would silently do nothing on the other.
#[derive(Clone, Copy)]
pub(crate) enum DictLocation {
    Object(ObjectRef),
    Inline(ObjectRef, &'static str),
}

pub(crate) fn dict_at(file: &PdfFile, at: DictLocation) -> Option<&PdfDictionary> {
    match at {
        DictLocation::Object(object_ref) => file.get_dictionary(object_ref).ok(),
        DictLocation::Inline(object_ref, key) => file
            .get_dictionary(object_ref)
            .ok()?
            .get(key)?
            .as_dictionary(),
    }
}

pub(crate) fn dict_at_mut(file: &mut PdfFile, at: DictLocation) -> Option<&mut PdfDictionary> {
    let (object_ref, key) = match at {
        DictLocation::Object(object_ref) => (object_ref, None),
        DictLocation::Inline(object_ref, key) => (object_ref, Some(key)),
    };
    let PdfObject::Value(PdfValue::Dictionary(dictionary)) =
        file.get_object_mut(object_ref).ok()?
    else {
        return None;
    };
    match key {
        None => Some(dictionary),
        Some(key) => match dictionary.get_mut(key)? {
            PdfValue::Dictionary(inner) => Some(inner),
            _ => None,
        },
    }
}

/// Drops every reference to `target` from the array at `key`, following
/// one level of indirection so a list that is an object of its own is
/// rewritten in place rather than left pointing at a deleted object.
/// A direct array that empties has its key removed; an indirect one is
/// left as an empty array, because the object may be shared and the
/// dictionaries that name it must keep naming something.
///
/// Returns how many entries remain, or `None` when there was no array
/// there to rewrite.
pub(crate) fn remove_ref_from_array(
    file: &mut PdfFile,
    at: DictLocation,
    key: &str,
    target: ObjectRef,
) -> PdfResult<Option<usize>> {
    remove_refs_from_array(file, at, key, &|entry| entry == target)
}

/// The same for every reference `is_target` picks, in one pass.
pub(crate) fn remove_refs_from_array(
    file: &mut PdfFile,
    at: DictLocation,
    key: &str,
    is_target: &dyn Fn(ObjectRef) -> bool,
) -> PdfResult<Option<usize>> {
    let (array_ref, entries) = {
        let Some(dictionary) = dict_at(file, at) else {
            return Ok(None);
        };
        match dictionary.get(key) {
            Some(PdfValue::Array(entries)) => (None, entries.clone()),
            Some(PdfValue::Reference(array_ref)) => {
                let array_ref = *array_ref;
                match file.get_value(array_ref) {
                    Ok(PdfValue::Array(entries)) => (Some(array_ref), entries.clone()),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }
    };
    charge(Limit::Steps, entries.len() / 4)?;
    let kept: Vec<PdfValue> = entries
        .into_iter()
        .filter(|entry| !matches!(entry, PdfValue::Reference(entry_ref) if is_target(*entry_ref)))
        .collect();
    let remaining = kept.len();
    match array_ref {
        Some(array_ref) => {
            if let PdfObject::Value(value) = file.get_object_mut(array_ref)? {
                *value = PdfValue::Array(kept);
            }
        }
        None => {
            if let Some(dictionary) = dict_at_mut(file, at) {
                if remaining == 0 {
                    dictionary.remove(key);
                } else {
                    dictionary.insert(key.to_string(), PdfValue::Array(kept));
                }
            }
        }
    }
    Ok(Some(remaining))
}

/// Deletes the objects the document can no longer reach, by walking forward
/// from the trailer: those among `candidates`, or all of them.
///
/// Asking instead whether anything still points at an object has a blind
/// spot: a form field's `/Kids` and its widget's `/Parent` point at each
/// other, so once both are unlinked from the form and from the page they
/// keep each other alive, with the value of the field or the PKCS#7 blob of
/// a signature hanging off the pair.
///
/// Reachability from the trailer has no such blind spot, and it keeps
/// the same promise about shared objects: a `/DR` resource dictionary,
/// a `/DA` font, or an `/AP` stream that another annotation still names
/// is still reachable, so it survives.
pub(crate) fn prune_unreachable_objects(
    file: &mut PdfFile,
    candidates: Option<&BTreeSet<ObjectRef>>,
) {
    let mut reachable: BTreeSet<ObjectRef> = BTreeSet::new();
    reach(file, file.trailer.values(), &mut reachable);
    let mut dropped = Vec::new();
    for object_ref in file.objects.keys() {
        if !reachable.contains(object_ref)
            && candidates.is_none_or(|candidates| candidates.contains(object_ref))
        {
            dropped.push(*object_ref);
        }
    }
    for object_ref in dropped {
        file.objects.remove(&object_ref);
    }
}

/// Adds to `reached` every object `values` lead to. What is in `reached`
/// already is not followed again.
pub(crate) fn reach<'v>(
    file: &PdfFile,
    values: impl Iterator<Item = &'v PdfValue>,
    reached: &mut BTreeSet<ObjectRef>,
) {
    let mut queue: Vec<ObjectRef> = Vec::new();
    for value in values {
        push_direct_refs(value, &mut queue);
    }
    while let Some(object_ref) = queue.pop() {
        if !reached.insert(object_ref) {
            continue;
        }
        if !spend(1) {
            return;
        }
        match file.objects.get(&object_ref) {
            Some(PdfObject::Value(value)) => push_direct_refs(value, &mut queue),
            Some(PdfObject::Stream(stream)) => {
                for value in stream.dict.values() {
                    push_direct_refs(value, &mut queue);
                }
            }
            None => {}
        }
    }
}

pub(crate) fn push_direct_refs(value: &PdfValue, queue: &mut Vec<ObjectRef>) {
    match value {
        PdfValue::Reference(object_ref) => queue.push(*object_ref),
        PdfValue::Array(items) => {
            for item in items {
                push_direct_refs(item, queue);
            }
        }
        PdfValue::Dictionary(dictionary) => {
            for value in dictionary.values() {
                push_direct_refs(value, queue);
            }
        }
        _ => {}
    }
}

/// Leaves in the dictionary of a redacted copy only what ISO 32000-1 says an
/// image (table 89) or a Form (table 95) is drawn with. The rest can show or
/// describe the original once more: other versions of an image (`/Alternates`),
/// the file or picture a stream stands for (`/Ref`, `/OPI`), metadata, private
/// data (`/PieceInfo`), and what programs add on their own, such as the title
/// and author of an included document in pdfTeX's `/PTEX.InfoDict`.
pub(crate) fn drop_retellings(dict: &mut PdfDictionary) {
    const DRAWN_WITH: &[&str] = &[
        "Type",
        "Subtype",
        "Length",
        "Filter",
        "DecodeParms",
        "Name",
        "OC",
        "StructParent",
        // An image.
        "Width",
        "Height",
        "ColorSpace",
        "BitsPerComponent",
        "Intent",
        "ImageMask",
        "Mask",
        "Decode",
        "Interpolate",
        "SMask",
        "SMaskInData",
        "Matte",
        // A Form.
        "FormType",
        "BBox",
        "Matrix",
        "Resources",
        "Group",
        "StructParents",
    ];
    dict.retain(|key, _| DRAWN_WITH.contains(&key.as_str()));
}

pub(crate) fn catalog_ref(file: &PdfFile) -> PdfResult<ObjectRef> {
    match file.trailer.get("Root") {
        Some(PdfValue::Reference(object_ref)) => Ok(*object_ref),
        _ => Err(PdfError::Corrupt("trailer Root is missing".to_string())),
    }
}

pub(crate) fn remove_catalog_key(
    file: &mut PdfFile,
    catalog_ref: ObjectRef,
    key: &str,
) -> PdfResult<()> {
    if let PdfObject::Value(PdfValue::Dictionary(catalog)) = file.get_object_mut(catalog_ref)? {
        catalog.remove(key);
    }
    Ok(())
}

/// Writes `resources` into the page object as a direct dictionary. What it
/// replaces is left to the sweep, because another page can share it.
pub(crate) fn write_page_resources_inline(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    resources: PdfDictionary,
) -> PdfResult<()> {
    match file.get_object_mut(page_ref)? {
        PdfObject::Value(PdfValue::Dictionary(page_dict)) => {
            page_dict.insert("Resources".to_string(), PdfValue::Dictionary(resources));
            Ok(())
        }
        _ => Err(PdfError::Corrupt(format!(
            "page {} {} is not a dictionary",
            page_ref.object_number, page_ref.generation
        ))),
    }
}
