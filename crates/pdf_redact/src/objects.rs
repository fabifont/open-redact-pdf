//! The object graph: what a rewrite displaced, what still reaches it, and
//! the sweeps that drop the rest.

use std::collections::BTreeSet;

use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
};

/// What the per-page work displaced, gathered while the pages are
/// rewritten and swept once after the last one.
#[derive(Default)]
pub(crate) struct Displaced {
    /// Collect object refs to remove AFTER the loop so shared objects (e.g. a
    /// logo XObject used on every page) remain available while processing all
    /// pages.
    pub(crate) xobject_removals: Vec<(PdfDictionary, Vec<String>)>,
    pub(crate) content_removals: Vec<ObjectRef>,
    /// Everything a copy-on-write rewrite displaced on at least one page,
    /// whatever kind it is: original Image XObjects, the alpha streams
    /// they pointed at, original Form XObjects (outer and nested), and
    /// every resource dictionary a rewrite cloned past, on a page or
    /// inside a Form. After all per-page work finishes we re-check
    /// whether any live reference still reaches each of them and drop the
    /// unreachable ones from `file.objects`. This prevents the writer
    /// from emitting an original as a dangling indirect object, whether
    /// it dangles on its own or behind a resource dictionary nothing
    /// reads any more: unmasked pixels for an image, unredacted
    /// operations for a Form.
    pub(crate) cowed_originals: BTreeSet<ObjectRef>,
    /// Every original a copy-on-write rewrite replaced, with the page and
    /// names that reached it, so the sweep's outcome can be reported per
    /// object.
    pub(crate) originals: Vec<DisplacedOriginal>,
    /// The Forms of the page being rewritten that got a copy, by name.
    pub(crate) redacted_form_names: BTreeSet<String>,
}

impl Displaced {
    pub(crate) fn sweep(
        self,
        file: &mut PdfFile,
        _pages: &mut [PageInfo],
        warnings: &mut Vec<String>,
    ) -> PdfResult<()> {
        // Now remove deferred objects — no page will need them again
        for (resources, names) in &self.xobject_removals {
            remove_neutralized_xobjects(file, resources, names)?;
        }
        let mut removed_refs = BTreeSet::new();
        for old_ref in self.content_removals {
            if removed_refs.insert(old_ref) {
                file.objects.remove(&old_ref);
            }
        }

        // Drop every original a copy-on-write rewrite replaced, image or
        // Form, that no live page, Form or resource dictionary reaches any
        // more. Without this the writer would emit each original alongside
        // its copy, leaving the redacted pixels or the redacted operations
        // recoverable from the saved bytes.
        if !self.cowed_originals.is_empty() {
            prune_unreferenced_objects(file, &self.cowed_originals);
        }
        report_surviving_originals(file, &self.originals, warnings);
        Ok(())
    }
}

/// One copy-on-write replacement this apply made, recorded so the
/// sweep's outcome can be reported against the names the caller knows.
pub(crate) struct DisplacedOriginal {
    pub(crate) page_index: usize,
    /// The page resource names that reached the original.
    pub(crate) names: String,
    pub(crate) original_ref: ObjectRef,
    pub(crate) kind: DisplacedKind,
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
}

/// Report every copy-on-write replacement whose ORIGINAL object survived
/// the sweep, because something the apply did not rewrite still names
/// it: another page that draws the same object, or a `/Resources`
/// dictionary shared with, or inherited from, an ancestor `/Pages` node.
///
/// The sweep is deliberately conservative here. Rewriting or dropping an
/// ancestor's resources would need proof that no other page still reads
/// them, which needs cross-page content analysis this engine does not
/// do, and getting it wrong breaks a page that never asked to be
/// redacted. So the original stays in the file, and the caller is told
/// rather than left to assume it went away: a redaction consumer who
/// does not know the original content is still there cannot decide what
/// to do about it.
pub(crate) fn report_surviving_originals(
    file: &PdfFile,
    displaced: &[DisplacedOriginal],
    warnings: &mut Vec<String>,
) {
    let mut reported: BTreeSet<ObjectRef> = BTreeSet::new();
    for entry in displaced {
        if !file.objects.contains_key(&entry.original_ref) {
            continue;
        }
        if !reported.insert(entry.original_ref) {
            continue;
        }
        let DisplacedOriginal {
            page_index, names, ..
        } = entry;
        warnings.push(match entry.kind {
            DisplacedKind::Image => format!(
                "page {page_index}: image(s) {names}: original image object remains \
                 referenced by shared or inherited resources and is not removed from the file"
            ),
            DisplacedKind::Form => format!(
                "page {page_index}: Form XObject(s) {names}: original Form object remains \
                 referenced by shared or inherited resources and is not removed from the file"
            ),
            DisplacedKind::NestedForm => format!(
                "page {page_index}: Form XObject(s) {names}: a nested Form original \
                 ({} {} R) remains referenced by shared or inherited resources and is not \
                 removed from the file",
                entry.original_ref.object_number, entry.original_ref.generation
            ),
        });
    }
}

/// Remove every entry of `candidates` from `file.objects` that no
/// remaining live indirect object references. Reachability is computed
/// over sweeps of `file.objects` plus the trailer.
///
/// Run to a fixpoint rather than in one pass, because one candidate can
/// be reachable only through another: an image's alpha is reached
/// through the image's own dictionary. Whether that reference is live
/// depends on whether the referring image itself survives, and a single
/// pass cannot answer both questions at once. Counting a reference from
/// a dead image would keep a replaced alpha alive; ignoring a reference
/// from a live one would drop the alpha of an image another page still
/// draws.
pub(crate) fn prune_unreferenced_objects(file: &mut PdfFile, candidates: &BTreeSet<ObjectRef>) {
    let mut dead: BTreeSet<ObjectRef> = BTreeSet::new();
    loop {
        let mut still_referenced: BTreeSet<ObjectRef> = BTreeSet::new();
        for (object_ref, object) in &file.objects {
            if dead.contains(object_ref) {
                continue;
            }
            // Collected per object so a self-reference can be discarded:
            // an object pointing at itself is not something else
            // pointing at it.
            let mut from_this: BTreeSet<ObjectRef> = BTreeSet::new();
            match object {
                PdfObject::Value(value) => {
                    collect_referenced_into(value, candidates, &mut from_this)
                }
                PdfObject::Stream(stream) => {
                    for value in stream.dict.values() {
                        collect_referenced_into(value, candidates, &mut from_this);
                    }
                }
            }
            from_this.remove(object_ref);
            still_referenced.append(&mut from_this);
        }
        for value in file.trailer.values() {
            collect_referenced_into(value, candidates, &mut still_referenced);
        }
        let newly_dead: Vec<ObjectRef> = candidates
            .iter()
            .filter(|candidate| !dead.contains(candidate) && !still_referenced.contains(candidate))
            .copied()
            .collect();
        if newly_dead.is_empty() {
            break;
        }
        dead.extend(newly_dead);
    }
    for candidate in &dead {
        file.objects.remove(candidate);
    }
}

fn collect_referenced_into(
    value: &PdfValue,
    candidates: &BTreeSet<ObjectRef>,
    out: &mut BTreeSet<ObjectRef>,
) {
    match value {
        PdfValue::Reference(target) => {
            if candidates.contains(target) {
                out.insert(*target);
            }
        }
        PdfValue::Array(items) => {
            for item in items {
                collect_referenced_into(item, candidates, out);
            }
        }
        PdfValue::Dictionary(dict) => {
            for v in dict.values() {
                collect_referenced_into(v, candidates, out);
            }
        }
        _ => {}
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
    match value {
        PdfValue::Reference(object_ref) => {
            if visited.insert(*object_ref) {
                refs.push(*object_ref);
                if let Ok(object) = file.get_object(*object_ref) {
                    match object.clone() {
                        PdfObject::Value(v) => {
                            collect_reachable_refs(file, &v, refs, visited, skip);
                        }
                        PdfObject::Stream(s) => {
                            collect_dictionary_refs(file, &s.dict, refs, visited, skip);
                        }
                    }
                }
            }
        }
        PdfValue::Array(items) => {
            for item in items {
                collect_reachable_refs(file, item, refs, visited, skip);
            }
        }
        PdfValue::Dictionary(dict) => collect_dictionary_refs(file, dict, refs, visited, skip),
        _ => {}
    }
}

fn collect_dictionary_refs(
    file: &PdfFile,
    dictionary: &PdfDictionary,
    refs: &mut Vec<ObjectRef>,
    visited: &mut BTreeSet<ObjectRef>,
    skip: &[&str],
) {
    for (key, value) in dictionary {
        if skip.contains(&key.as_str()) {
            continue;
        }
        collect_reachable_refs(file, value, refs, visited, skip);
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
    let kept: Vec<PdfValue> = entries
        .into_iter()
        .filter(|entry| !matches!(entry, PdfValue::Reference(entry_ref) if *entry_ref == target))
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

/// Deletes every candidate the document can no longer reach, by walking
/// forward from the trailer.
///
/// [`prune_unreferenced_objects`] asks the opposite question (does
/// anything still point at this candidate) and that question has one
/// blind spot this pass walks straight into: a signature field's `/Kids`
/// and its widget's `/Parent` point at each other, so once both are
/// unlinked from the form and from the page they keep each other alive
/// and no fixpoint over "is anyone pointing at it" ever includes either.
/// The saved file would then still carry the PKCS#7 blob hanging off the
/// pair, which is the one outcome the strip exists to prevent.
///
/// Reachability from the trailer has no such blind spot, and it keeps
/// the same promise about shared objects: a `/DR` resource dictionary,
/// a `/DA` font, or an `/AP` stream that another annotation still names
/// is still reachable, so it survives. It also correctly ignores an
/// object that is itself already unreachable, which the reverse question
/// would have counted as a live referrer.
/// Without `candidates` every object is one.
pub(crate) fn prune_unreachable_objects(
    file: &mut PdfFile,
    candidates: Option<&BTreeSet<ObjectRef>>,
) {
    let mut reachable: BTreeSet<ObjectRef> = BTreeSet::new();
    let mut queue: Vec<ObjectRef> = Vec::new();
    for value in file.trailer.values() {
        push_direct_refs(value, &mut queue);
    }
    while let Some(object_ref) = queue.pop() {
        if !reachable.insert(object_ref) {
            continue;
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
    let all = || file.objects.keys().copied().collect();
    for candidate in candidates.cloned().unwrap_or_else(all) {
        if !reachable.contains(&candidate) {
            file.objects.remove(&candidate);
        }
    }
}

fn push_direct_refs(value: &PdfValue, queue: &mut Vec<ObjectRef>) {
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

/// Write `resources` into the page object as a direct dictionary,
/// recording an indirect `/Resources` object the write displaces.
///
/// The page now carries its own copy, so the object it used to point at
/// is stranded, and a stranded `/Resources` still names every resource
/// dictionary it held. Left in the file that keeps an original image
/// reachable, and the writer emits every object it holds whether or not
/// anything reads it. Recording the ref only proposes it to the sweep,
/// which drops what nothing references, so a `/Resources` object another
/// page or an ancestor `/Pages` node still names survives untouched.
pub(crate) fn write_page_resources_inline(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    resources: PdfDictionary,
    stale: &mut BTreeSet<ObjectRef>,
) -> PdfResult<()> {
    match file.get_object_mut(page_ref)? {
        PdfObject::Value(PdfValue::Dictionary(page_dict)) => {
            if let Some(PdfValue::Reference(resources_ref)) = page_dict.get("Resources") {
                stale.insert(*resources_ref);
            }
            page_dict.insert("Resources".to_string(), PdfValue::Dictionary(resources));
            Ok(())
        }
        _ => Err(PdfError::Corrupt(format!(
            "page {} {} is not a dictionary",
            page_ref.object_number, page_ref.generation
        ))),
    }
}

pub(crate) fn remove_neutralized_xobjects(
    file: &mut PdfFile,
    resources: &PdfDictionary,
    neutralized_names: &[String],
) -> PdfResult<()> {
    if neutralized_names.is_empty() {
        return Ok(());
    }
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(());
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    let refs_to_remove: Vec<ObjectRef> = neutralized_names
        .iter()
        .filter_map(|name| match xobjects.get(name) {
            Some(PdfValue::Reference(object_ref)) => Some(*object_ref),
            _ => None,
        })
        .collect();
    for obj_ref in refs_to_remove {
        file.objects.remove(&obj_ref);
    }
    Ok(())
}
