//! Content of the document that is not a glyph on a page: metadata,
//! attachments, and the other channels that can repeat a page's text.

mod navigation;
mod removed_text;

use std::collections::BTreeSet;

use crate::objects::{
    DictLocation, catalog_ref, dict_at, dict_at_mut, prune_unreachable_objects, push_direct_refs,
};
use crate::removed::{PageRemovals, RemovedContent};
use crate::text_ops::GlyphRemovalMap;
use pdf_content::Operation;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue,
};
use removed_text::RemovedText;

/// Removes `/Info` and every XMP stream, the document's and those of single
/// pages, images, Forms and fonts.
pub(crate) fn strip_metadata(file: &mut PdfFile) -> PdfResult<()> {
    let mut detached: Vec<PdfValue> = file.trailer.remove("Info").into_iter().collect();
    // The catalog's is metadata whatever it says it is. Elsewhere the key
    // can be the name of a resource.
    if let Some(catalog) = dict_at_mut(file, DictLocation::Object(catalog_ref(file)?)) {
        detach(catalog, &["Metadata"], &mut detached);
    }
    let is_xmp = |stream: &PdfStream| {
        let name = |key| stream.dict.get(key).and_then(PdfValue::as_name);
        name("Type") == Some("Metadata") || name("Subtype") == Some("XML")
    };
    let mut streams = BTreeSet::new();
    for (object_ref, object) in &file.objects {
        if matches!(object, PdfObject::Stream(stream) if is_xmp(stream)) {
            streams.insert(*object_ref);
        }
    }
    if !streams.is_empty() {
        each_dictionary(file, &mut |dictionary| {
            if matches!(dictionary.get("Metadata"),
                Some(PdfValue::Reference(object_ref)) if streams.contains(object_ref))
            {
                detach(dictionary, &["Metadata"], &mut detached);
            }
        });
    }
    // One that nothing uses any more is still in the file.
    detached.extend(streams.into_iter().map(PdfValue::Reference));
    drop_detached(file, &detached);
    Ok(())
}

/// Removes the attached files: the `/EmbeddedFiles` name tree, the
/// `/Collection` that presents it, and the `/AF` lists of associated files
/// (ISO 32000-2 14.13), which name the same files. The other name trees stay.
///
/// A file that something else still uses, in practice a file attachment
/// annotation, stays as well.
pub(crate) fn strip_attachments(file: &mut PdfFile) -> PdfResult<()> {
    let root_ref = catalog_ref(file)?;
    let mut detached = Vec::new();
    remove_name_tree(file, root_ref, "EmbeddedFiles", &mut detached);
    if let Some(catalog) = dict_at_mut(file, DictLocation::Object(root_ref)) {
        detach(catalog, &["Collection", "AF"], &mut detached);
    }

    // Elsewhere `AF` can be the name of a resource, so the value decides.
    let is_file = |value: &PdfValue, files: &BTreeSet<ObjectRef>| match value {
        PdfValue::Reference(object_ref) => files.contains(object_ref),
        PdfValue::Dictionary(entries) => entries.contains_key("EF"),
        _ => false,
    };
    let is_list = |value: &PdfValue, files: &BTreeSet<ObjectRef>| match value {
        PdfValue::Array(items) => items.iter().any(|item| is_file(item, files)),
        other => is_file(other, files),
    };
    let mut files = BTreeSet::new();
    // Twice: the files first, then the lists that are objects of their own.
    for _ in 0..2 {
        let found: Vec<ObjectRef> = file
            .objects
            .iter()
            .filter(
                |(_, object)| matches!(object, PdfObject::Value(value) if is_list(value, &files)),
            )
            .map(|(object_ref, _)| *object_ref)
            .collect();
        files.extend(found);
    }
    if !files.is_empty() {
        each_dictionary(file, &mut |dictionary| {
            if dictionary
                .get("AF")
                .is_some_and(|value| is_list(value, &files))
            {
                detach(dictionary, &["AF"], &mut detached);
            }
        });
    }
    detached.extend(files.into_iter().map(PdfValue::Reference));
    drop_detached(file, &detached);
    Ok(())
}

/// Cleans the marked-content properties that can repeat a removed glyph:
/// `/ActualText`, `/Alt` and `/E` on the `BDC` operators enclosing it.
/// Nothing is cleaned yet.
///
/// Called for the page and for each rewritten Form, before
/// `rewrite_text_operations`, because the keys of `removals` index
/// `operations` as extraction walked them and later steps may move them.
/// `resources` are those of the same content stream.
pub(crate) fn clean_marked_content(
    _file: &PdfFile,
    _resources: &PdfDictionary,
    _operations: &mut [Operation],
    _removals: &GlyphRemovalMap,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// Cleans what a touched page carries outside its content stream: the
/// structure elements that own a removed glyph, and the page `/Thumb`.
/// Nothing is cleaned yet.
///
/// Called at the end of each page. `original_operations` is the page's
/// content as it was before any step rewrote it, which is what the byte
/// ranges in `removals.page` index; `removals.forms` has the Forms.
pub(crate) fn clean_page(
    _file: &mut PdfFile,
    _page: &PageInfo,
    _original_operations: &[Operation],
    _removals: &PageRemovals,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// The document-level text about the pages: outline titles, destination
/// names and page labels. `strip_navigation` removes it; without, a warning
/// says which of them quote removed text, and never what they say.
///
/// Called once, after the last page and before the displaced objects are
/// swept.
pub(crate) fn clean_navigation(
    file: &mut PdfFile,
    strip_navigation: bool,
    removed: &RemovedContent,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    if strip_navigation {
        let mut detached = Vec::new();
        navigation::remove_navigation(file, &mut detached)?;
        drop_detached(file, &detached);
        return Ok(());
    }
    let text = RemovedText::of(removed.values());
    if !text.is_empty() {
        let kinds = navigation::quoting_navigation(file, &text)?;
        if !kinds.is_empty() {
            warnings.push(format!(
                "removed text is still quoted in the document's {}; set stripNavigation to \
                 remove them",
                kinds.join(", ")
            ));
        }
    }
    Ok(())
}

/// Takes `keys` out of `dictionary` and hands their values to `detached`.
/// Says whether there were any.
fn detach(dictionary: &mut PdfDictionary, keys: &[&str], detached: &mut Vec<PdfValue>) -> bool {
    let before = detached.len();
    detached.extend(keys.iter().filter_map(|key| dictionary.remove(*key)));
    detached.len() > before
}

/// Takes one tree out of the catalog's `/Names`, and `/Names` itself when
/// nothing else is in it.
fn remove_name_tree(
    file: &mut PdfFile,
    root_ref: ObjectRef,
    tree: &str,
    detached: &mut Vec<PdfValue>,
) {
    let catalog = DictLocation::Object(root_ref);
    let names = match dict_at(file, catalog).and_then(|catalog| catalog.get("Names")) {
        Some(PdfValue::Reference(names_ref)) => DictLocation::Object(*names_ref),
        Some(_) => DictLocation::Inline(root_ref, "Names"),
        None => return,
    };
    let Some(trees) = dict_at_mut(file, names) else {
        return;
    };
    if detach(trees, &[tree], detached) && trees.is_empty() {
        if let Some(catalog) = dict_at_mut(file, catalog) {
            detach(catalog, &["Names"], detached);
        }
    }
}

/// Every dictionary of the file, nested ones and those of streams included.
fn each_dictionary(file: &mut PdfFile, visit: &mut dyn FnMut(&mut PdfDictionary)) {
    fn walk(value: &mut PdfValue, visit: &mut dyn FnMut(&mut PdfDictionary)) {
        match value {
            PdfValue::Array(items) => items.iter_mut().for_each(|item| walk(item, visit)),
            PdfValue::Dictionary(entries) => {
                visit(entries);
                entries.values_mut().for_each(|entry| walk(entry, visit));
            }
            _ => {}
        }
    }
    for object in file.objects.values_mut() {
        match object {
            PdfObject::Value(value) => walk(value, visit),
            PdfObject::Stream(stream) => {
                visit(&mut stream.dict);
                stream
                    .dict
                    .values_mut()
                    .for_each(|entry| walk(entry, visit));
            }
        }
    }
}

/// Deletes what only the `detached` values led to. An object the document
/// still reaches some other way is shared, and stays.
fn drop_detached(file: &mut PdfFile, detached: &[PdfValue]) {
    let mut queue = Vec::new();
    for value in detached {
        push_direct_refs(value, &mut queue);
    }
    if queue.is_empty() {
        return;
    }
    let mut candidates = BTreeSet::new();
    while let Some(object_ref) = queue.pop() {
        if !candidates.insert(object_ref) {
            continue;
        }
        match file.objects.get(&object_ref) {
            Some(PdfObject::Value(value)) => push_direct_refs(value, &mut queue),
            Some(PdfObject::Stream(stream)) => stream
                .dict
                .values()
                .for_each(|value| push_direct_refs(value, &mut queue)),
            None => {}
        }
    }
    prune_unreachable_objects(file, &candidates);
}

/// A paint whose appearance comes from a content stream of its own.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // The vector step does not ask yet.
pub(crate) enum PaintSource<'a> {
    /// A tiling pattern, by its name in `/Resources /Pattern`.
    TilingPattern(&'a str),
    /// The soft mask of a graphics state, by its name in
    /// `/Resources /ExtGState`.
    SoftMask(&'a str),
}

/// Whether the content stream behind `source` shows text, following nested
/// Forms. `Ok(true)` and any error both mean the caller must refuse;
/// only `Ok(false)` allows it to cut or drop the paint.
///
/// This stub cannot look, so it refuses every question.
#[allow(dead_code)] // The vector step does not ask yet.
pub(crate) fn paint_source_contains_text(
    _file: &PdfFile,
    _resources: &PdfDictionary,
    source: PaintSource<'_>,
) -> PdfResult<bool> {
    let what = match source {
        PaintSource::TilingPattern(name) => format!("tiling pattern /{name}"),
        PaintSource::SoftMask(name) => format!("soft mask of graphics state /{name}"),
    };
    Err(PdfError::Unsupported(format!(
        "{what} intersects a redaction target and cannot be checked for text"
    )))
}

#[cfg(test)]
mod tests {
    use super::{PaintSource, paint_source_contains_text};
    use pdf_objects::{PdfDictionary, PdfError, PdfFile, XrefForm};

    #[test]
    fn an_unanswerable_paint_source_is_refused_by_name() {
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: Default::default(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        for (source, name) in [
            (PaintSource::TilingPattern("P1"), "/P1"),
            (PaintSource::SoftMask("GS1"), "/GS1"),
        ] {
            match paint_source_contains_text(&file, &PdfDictionary::new(), source) {
                Err(PdfError::Unsupported(message)) => assert!(message.contains(name)),
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
    }
}
