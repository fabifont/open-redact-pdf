//! Content of the document that is not a glyph on a page: metadata,
//! attachments, and the other channels that can repeat a page's text.

mod marks;
mod navigation;
mod removed_text;
mod structure;

use std::collections::BTreeSet;

use crate::content::serialize_operations;
use crate::objects::{
    DictLocation, catalog_ref, dict_at, dict_at_mut, prune_unreachable_objects, push_direct_refs,
    remove_ref_from_array, write_page_resources_inline,
};
use crate::removed::{PageRemovals, RemovedContent};
use crate::text_ops::GlyphRemovalMap;
use marks::{ChangedStream, clean_stream, is_same_draw};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::Rect;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfStream,
    PdfValue, decode_stream, document::get_stream, flate_encode,
};
use removed_text::RemovedText;
use structure::{ChangedForm, PageChanges, clean_structure};

/// The entries of a property list or a structure element that stand for its
/// content: what to read out or copy instead (ISO 32000-1 14.9.3 to 14.9.5),
/// and `/Phoneme` of ISO 32000-2.
const REPLACEMENT_TEXT: &[&str] = &["ActualText", "Alt", "E", "Phoneme"];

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

/// Called for the page and for each rewritten Form, before
/// `rewrite_text_operations`. Marked content is cleaned at the end of the
/// page instead, in [`clean_page`]: only then is it known what the other
/// steps took out, and what is left inside the Forms it draws.
pub(crate) fn clean_marked_content(
    _file: &PdfFile,
    _resources: &PdfDictionary,
    _operations: &mut [Operation],
    _removals: &GlyphRemovalMap,
    _warnings: &mut Vec<String>,
) -> PdfResult<()> {
    Ok(())
}

/// Removes from a touched page what repeats the content the apply took out:
///
/// - the replacement text of marked content that changed, on the page and in
///   its Forms, and of the structure elements that own it;
/// - the text of annotations that lie on removed glyphs, when the plan keeps
///   them;
/// - `/Thumb`, a picture of the page as it was, and `/PieceInfo`, the
///   private copy of an authoring program.
///
/// Called at the end of each page. `original_operations` is the page's
/// content as it was before any step rewrote it.
pub(crate) fn clean_page(
    file: &mut PdfFile,
    page: &PageInfo,
    original_operations: &[Operation],
    removals: &PageRemovals,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    let mut detached = Vec::new();
    let forms = clean_forms(file, page, removals, &mut detached)?;
    let changed = clean_page_content(file, page, original_operations, &forms, &mut detached)?;
    if let Some(dictionary) = dict_at_mut(file, DictLocation::Object(page.page_ref)) {
        detach(dictionary, &["Thumb", "PieceInfo"], &mut detached);
    }
    let annotations = clean_annotations(file, page, removals, &mut detached)?;
    clean_structure(
        file,
        &PageChanges {
            page_ref: page.page_ref,
            page: &changed,
            forms: &forms,
            annotations: &annotations,
            removed_text: &RemovedText::of([removals]),
        },
        &mut detached,
        warnings,
    );
    drop_detached(file, &detached);
    Ok(())
}

/// Cleans the redacted copies. A Form nested in another is listed before it,
/// so whether an inner one changed is known when the outer one is compared.
fn clean_forms(
    file: &mut PdfFile,
    page: &PageInfo,
    removals: &PageRemovals,
    detached: &mut Vec<PdfValue>,
) -> PdfResult<Vec<ChangedForm>> {
    let mut copies = Vec::new();
    let mut forms: Vec<ChangedForm> = Vec::new();
    for form in &removals.forms {
        let parse = |form_ref| {
            let stream = get_stream(file, form_ref)?;
            Ok((
                stream.dict.clone(),
                parse_content_stream(&decode_stream(stream)?)?.operations,
            ))
        };
        let (_, before) = parse(form.original_ref)?;
        let (mut dict, mut after) = parse(form.copy_ref)?;
        let own = dict.get("Resources").map(|value| file.resolve_dict(value));
        let mut resources = own.transpose()?.unwrap_or(&page.resources).clone();
        let draws = resources.clone();
        let (stream, edited) = clean_stream(
            file,
            &before,
            &mut after,
            &mut resources,
            &|old, new| is_same_draw(file, &draws, &copies, old, new),
            detached,
        );
        let private = detach(&mut dict, &["PieceInfo"], detached);
        if edited {
            if dict.contains_key("Resources") {
                let resources = PdfValue::Dictionary(resources);
                detached.extend(dict.insert("Resources".to_string(), resources));
            }
            write_stream(file, form.copy_ref, dict, &after);
        } else if private {
            if let PdfObject::Stream(stream) = file.get_object_mut(form.copy_ref)? {
                stream.dict = dict;
            }
        }
        copies.push((form.copy_ref, stream.changed));
        let mut known = forms.iter_mut();
        match known.find(|known| known.original == form.original_ref) {
            // Two copies of one Form, for two places on the page.
            Some(known) => {
                known.stream.changed |= stream.changed;
                known.stream.mcids.extend(stream.mcids);
            }
            None => forms.push(ChangedForm {
                original: form.original_ref,
                copy: form.copy_ref,
                stream,
            }),
        }
    }
    Ok(forms)
}

fn clean_page_content(
    file: &mut PdfFile,
    page: &PageInfo,
    before: &[Operation],
    forms: &[ChangedForm],
    detached: &mut Vec<PdfValue>,
) -> PdfResult<ChangedStream> {
    let mut after = parse_page_contents(file, page)?.operations;
    let mut resources = page.resources.clone();
    let copies: Vec<_> = forms
        .iter()
        .map(|form| (form.copy, form.stream.changed))
        .collect();
    let (changed, edited) = clean_stream(
        file,
        before,
        &mut after,
        &mut resources,
        &|old, new| is_same_draw(file, &page.resources, &copies, old, new),
        detached,
    );
    if edited {
        let mut stale = BTreeSet::new();
        write_page_resources_inline(file, page.page_ref, resources, &mut stale)?;
        detached.extend(stale.into_iter().map(PdfValue::Reference));
        // The page's step wrote one stream; see `write_page_contents_without_removal`.
        if let [content_ref] = page.content_refs[..] {
            write_stream(file, content_ref, PdfDictionary::new(), &after);
        }
    }
    Ok(changed)
}

fn write_stream(
    file: &mut PdfFile,
    stream_ref: ObjectRef,
    mut dict: PdfDictionary,
    operations: &[Operation],
) {
    let serialized = serialize_operations(operations);
    for key in ["Length", "Filter", "DecodeParms"] {
        dict.remove(key);
    }
    let data = match flate_encode(&serialized) {
        Ok(compressed) => {
            dict.insert("Filter".to_string(), PdfValue::Name("FlateDecode".into()));
            compressed
        }
        Err(_) => serialized,
    };
    file.insert_object(stream_ref, PdfObject::Stream(PdfStream { dict, data }));
}

/// Cleans the annotations the page still has, and returns them.
///
/// An annotation on removed glyphs, kept because the plan says so, loses
/// `/Contents` and `/RC`: highlighting tools copy the text there. A pop-up
/// whose annotation was removed goes too, and a reply lets go of it, because
/// either would keep the removed one in the file (ISO 32000-1 12.5.6.2,
/// 12.5.6.14).
fn clean_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    removals: &PageRemovals,
    detached: &mut Vec<PdfValue>,
) -> PdfResult<BTreeSet<ObjectRef>> {
    let at = DictLocation::Object(page.page_ref);
    let entries = dict_at(file, at).and_then(|page| file.resolve(page.get("Annots")?).ok());
    let mut live = BTreeSet::new();
    for entry in entries.and_then(PdfValue::as_array).unwrap_or_default() {
        if let PdfValue::Reference(annotation_ref) = entry {
            live.insert(*annotation_ref);
        }
    }

    let page_transform = page.page_box.normalized_transform();
    let in_forms = removals.forms.iter().flat_map(|form| &form.stream.glyphs);
    let removed_glyphs: Vec<_> = removals.page.glyphs.iter().chain(in_forms).collect();
    for annotation_ref in live.clone() {
        let Some(annotation) = dict_at(file, DictLocation::Object(annotation_ref)) else {
            continue;
        };
        let points_at_removed = |key| match annotation.get(key) {
            Some(PdfValue::Reference(other)) => !live.contains(other),
            _ => false,
        };
        let subtype = annotation.get("Subtype").and_then(PdfValue::as_name);
        if subtype == Some("Popup") && points_at_removed("Parent") {
            remove_ref_from_array(file, at, "Annots", annotation_ref)?;
            live.remove(&annotation_ref);
            detached.push(PdfValue::Reference(annotation_ref));
            continue;
        }
        let orphan = points_at_removed("IRT");
        // One without a readable /Rect could be anywhere.
        let area = rect(file, annotation).map(|area| page_transform.transform_rect(area));
        let covered = removed_glyphs
            .iter()
            .any(|glyph| area.is_none_or(|area| glyph.selection.intersects_rect(&area)));
        if let Some(annotation) = dict_at_mut(file, DictLocation::Object(annotation_ref)) {
            if orphan {
                detach(annotation, &["IRT"], detached);
            }
            if covered {
                detach(annotation, &["Contents", "RC"], detached);
            }
        }
    }
    Ok(live)
}

fn rect(file: &PdfFile, annotation: &PdfDictionary) -> Option<Rect> {
    let corners = file.resolve(annotation.get("Rect")?).ok()?.as_array()?;
    let mut numbers = corners
        .iter()
        .map(|value| file.resolve(value).ok()?.as_number());
    let [x, y, right, top] = std::array::from_fn(|_| numbers.next().flatten());
    let (x, y) = (x?, y?);
    Some(
        Rect {
            x,
            y,
            width: right? - x,
            height: top? - y,
        }
        .normalize(),
    )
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
