//! Outline titles (ISO 32000-1 12.3.3), destination names (12.3.2.3), page
//! labels (12.4.2) and the titles of article threads (12.4.3): text about
//! the pages that is kept beside them.

use std::collections::BTreeSet;

use super::each_dictionary;
use super::removed_text::RemovedText;
use crate::objects::{DictLocation, catalog_ref, dict_at, dict_at_mut};
use pdf_objects::limits::{Limit, charge, memory_of, spend};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfString, PdfValue, decode_name,
};

/// The kinds of navigation text that quote removed text, for a warning that
/// must not say what they quote.
pub(super) fn quoting_navigation(
    file: &PdfFile,
    removed: &RemovedText,
) -> PdfResult<Vec<&'static str>> {
    let catalog = file.get_dictionary(catalog_ref(file)?)?;
    let quotes = |value: &PdfValue| removed.is_quoted_by_value(file, value);
    let mut kinds = Vec::new();
    if outline_items(file, catalog)
        .iter()
        .filter_map(|item| dict_at(file, DictLocation::Object(*item)))
        .any(|item| item.get("Title").is_some_and(quotes))
    {
        kinds.push("outline titles");
    }
    if named_destinations(file, catalog)
        .keys()
        .any(|name| removed.is_quoted_by(name))
    {
        kinds.push("destination names");
    }
    if catalog.get("PageLabels").is_some_and(|labels| {
        tree_pairs(file, labels, "Nums").iter().any(|(_, label)| {
            file.resolve_dict(label)
                .is_ok_and(|label| label.get("P").is_some_and(quotes))
        })
    }) {
        kinds.push("page labels");
    }
    if threads(file, catalog)
        .filter_map(|thread| file.resolve_dict(thread.get("I")?).ok())
        .any(|about| about.values().any(quotes))
    {
        kinds.push("thread titles");
    }
    Ok(kinds)
}

/// Removes the outline, the destination names, the page labels and what is
/// said about article threads. Links and actions that used a name get the
/// destination itself, so they still work, and so do the threads.
pub(super) fn remove_navigation(file: &mut PdfFile, detached: &mut Vec<PdfValue>) -> PdfResult<()> {
    let root_ref = catalog_ref(file)?;
    let catalog = file.get_dictionary(root_ref)?;
    let destinations = named_destinations(file, catalog);
    let threads: Vec<ObjectRef> = thread_refs(file, catalog).collect();
    // A link can still lead to an item, by `/PA`.
    for item in outline_items(file, catalog) {
        if let Some(item) = dict_at_mut(file, DictLocation::Object(item)) {
            super::detach(item, &["Title"], detached);
        }
    }
    for thread in threads {
        if let Some(thread) = dict_at_mut(file, DictLocation::Object(thread)) {
            super::detach(thread, &["I"], detached);
        }
    }

    let Some(catalog) = dict_at_mut(file, DictLocation::Object(root_ref)) else {
        return Ok(());
    };
    super::detach(catalog, &["Outlines", "Dests", "PageLabels"], detached);
    // It would open the panel of an outline that is gone.
    if catalog.get("PageMode").and_then(PdfValue::as_name) == Some("UseOutlines") {
        catalog.remove("PageMode");
    }
    super::remove_name_tree(file, root_ref, "Dests", detached);

    // A name can be a string object of its own.
    let mut names: Vec<(ObjectRef, String)> = Vec::new();
    for (object_ref, object) in &file.objects {
        if let PdfObject::Value(value) = object {
            names.extend(destination_name(value).map(|name| (*object_ref, name)));
        }
    }
    let name_at = |object_ref: &ObjectRef| {
        let index = names.binary_search_by_key(object_ref, |(name_ref, _)| *name_ref);
        index.ok().map(|index| names[index].1.clone())
    };
    let mut is_paid = Ok(());
    each_dictionary(file, &mut |dictionary| {
        let is_go_to = dictionary.get("S").and_then(PdfValue::as_name) == Some("GoTo");
        for key in ["Dest", "D"] {
            if key == "D" && !is_go_to {
                continue;
            }
            let name = match dictionary.get(key) {
                Some(PdfValue::Reference(object_ref)) => name_at(object_ref),
                Some(value) => destination_name(value),
                None => None,
            };
            if let Some(name) = name {
                detached.extend(dictionary.remove(key));
                if let Some(destination @ PdfValue::Array(_)) = destinations.get(&name) {
                    // Any number of links can use one name.
                    is_paid = charge(Limit::Steps, 1)
                        .and_then(|()| charge(Limit::Memory, memory_of(destination)));
                    if is_paid.is_ok() {
                        dictionary.insert(key.to_string(), destination.clone());
                    }
                }
            }
        }
    });
    is_paid
}

/// The name a destination is given by, when it is not given by itself. Of one
/// longer than any name the beginning will do: it is there to be compared, and
/// each byte takes four. Many places can give the same one, so it is paid for;
/// when it cannot be, there is none, and the call fails.
fn destination_name(value: &PdfValue) -> Option<String> {
    const LONGEST: usize = 1 << 16;
    let paid = |length: usize| charge(Limit::Memory, length).ok();
    match value {
        PdfValue::Name(name) => paid(name.len()).map(|()| name.clone()),
        PdfValue::String(PdfString(bytes)) => {
            let bytes = &bytes[..bytes.len().min(LONGEST)];
            paid(4 * bytes.len()).map(|()| decode_name(bytes))
        }
        _ => None,
    }
}

/// Every named destination, from the catalog's `/Dests` and from the name
/// tree, with the array it stands for: a page, how it is shown, and at most
/// four numbers (12.3.2.2). A name whose destination cannot be read, or is
/// something else, is listed with null.
fn named_destinations(file: &PdfFile, catalog: &PdfDictionary) -> PdfDictionary {
    let mut found: Vec<(String, &PdfValue)> = Vec::new();
    if let Some(Ok(old)) = catalog.get("Dests").map(|value| file.resolve_dict(value)) {
        found.extend(old.iter().map(|(name, value)| (name.clone(), value)));
    }
    let names = catalog.get("Names").map(|value| file.resolve_dict(value));
    if let Some(tree) = names.and_then(|names| names.ok()?.get("Dests")) {
        for (name, value) in tree_pairs(file, tree, "Names") {
            let name = file.resolve(name).ok().and_then(destination_name);
            found.extend(name.map(|name| (name, value)));
        }
    }
    let mut destinations = PdfDictionary::new();
    for (name, value) in found {
        let destination = match file.resolve(value) {
            Ok(PdfValue::Dictionary(entry)) => entry.get("D").map(|value| file.resolve(value)),
            other => Some(other),
        };
        let destination = match destination {
            Some(Ok(array @ PdfValue::Array(parts)))
                if is_destination(parts) && charge(Limit::Memory, memory_of(array)).is_ok() =>
            {
                array.clone()
            }
            _ => PdfValue::Null,
        };
        destinations.insert(name, destination);
    }
    destinations
}

/// Whether an array can be a destination. A longer one, or one that has a
/// dictionary with a name in it, would be copied into every link that uses it,
/// and the names in the copies replaced again.
fn is_destination(parts: &[PdfValue]) -> bool {
    parts.len() <= 6
        && parts.iter().all(|part| {
            matches!(
                part,
                PdfValue::Reference(_)
                    | PdfValue::Name(_)
                    | PdfValue::Integer(_)
                    | PdfValue::Number(_)
                    | PdfValue::Null
            )
        })
}

/// Every item of the outline. An item has a parent and neighbours that point
/// at it, so it is always an object of its own; the outline itself need not
/// be.
fn outline_items(file: &PdfFile, catalog: &PdfDictionary) -> Vec<ObjectRef> {
    let mut items = Vec::new();
    let mut visited: BTreeSet<ObjectRef> = BTreeSet::new();
    let outline = catalog.get("Outlines");
    let outline = outline.and_then(|outline| file.resolve_dict(outline).ok());
    let mut queue = vec![outline.and_then(|outline| outline.get("First"))];
    while let Some(next) = queue.pop() {
        let Some(PdfValue::Reference(item_ref)) = next else {
            continue;
        };
        if !visited.insert(*item_ref) {
            continue;
        }
        if let Some(item) = dict_at(file, DictLocation::Object(*item_ref)) {
            items.push(*item_ref);
            queue.extend([item.get("First"), item.get("Next")]);
        }
    }
    items
}

fn thread_refs<'a>(
    file: &'a PdfFile,
    catalog: &'a PdfDictionary,
) -> impl Iterator<Item = ObjectRef> + 'a {
    let threads = catalog.get("Threads");
    let threads = threads.and_then(|threads| file.resolve(threads).ok()?.as_array());
    let threads = threads.into_iter().flatten();
    threads.filter_map(|thread| match thread {
        PdfValue::Reference(thread_ref) => Some(*thread_ref),
        _ => None,
    })
}

fn threads<'a>(
    file: &'a PdfFile,
    catalog: &'a PdfDictionary,
) -> impl Iterator<Item = &'a PdfDictionary> + 'a {
    let threads = thread_refs(file, catalog);
    threads.filter_map(|thread| dict_at(file, DictLocation::Object(thread)))
}

/// The pairs of a name tree (`leaves` is `Names`) or a number tree (`Nums`).
/// When a limit is passed they are not all there, and the call fails.
pub(super) fn tree_pairs<'a>(
    file: &'a PdfFile,
    tree: &'a PdfValue,
    leaves: &str,
) -> Vec<(&'a PdfValue, &'a PdfValue)> {
    let mut pairs = Vec::new();
    let mut nodes = vec![tree];
    let mut visited = BTreeSet::new();
    // A node, or one of its arrays. Each can be named again, also from inside
    // itself.
    let mut is_new = |value: &PdfValue| match value {
        PdfValue::Reference(object_ref) => visited.insert(*object_ref),
        _ => true,
    };
    while let Some(node) = nodes.pop() {
        if !spend(1) {
            break;
        }
        let Some(node) = is_new(node).then(|| file.resolve_dict(node).ok()).flatten() else {
            continue;
        };
        let mut array = |name| {
            let array = node.get(name).filter(|array| is_new(array));
            let array = array.and_then(|array| file.resolve(array).ok()?.as_array());
            array.unwrap_or_default()
        };
        let (entries, kids) = (array(leaves), array("Kids"));
        let memory = (entries.len() + kids.len()) * size_of::<&PdfValue>();
        if charge(Limit::Memory, 2 * memory).is_err() {
            break;
        }
        pairs.extend(entries.chunks_exact(2).map(|pair| (&pair[0], &pair[1])));
        nodes.extend(kids);
    }
    pairs
}
