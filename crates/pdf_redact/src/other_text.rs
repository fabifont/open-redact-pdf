//! Content of the document that is not a glyph on a page: metadata,
//! attachments, and the other channels that can repeat a page's text.

mod marks;
mod navigation;
mod paint_source;
mod removed_text;
mod structure;

use std::collections::BTreeSet;

use crate::borrowed_names::BorrowedNames;
use crate::content::serialize_operations;
use crate::needles::{Needles, REPLACEMENT_TEXT};
use crate::objects::{
    DictLocation, catalog_ref, dict_at, dict_at_mut, prune_unreachable_objects, reach,
    remove_ref_from_array, write_page_resources_inline,
};
use crate::removed::{PageRemovals, RemovedContent};
use marks::{ChangedStream, clean_stream, is_same_draw};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_graphics::{Rect, set_of};
use pdf_objects::document::pages_below;
use pdf_objects::limits::{Limit, charge, dictionary_memory, memory_of, spend};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue,
    decode_stream, document::get_stream, flate_encode,
};
use pdf_targets::NormalizedPageTarget;
use pdf_text::Glyph;
use removed_text::RemovedText;
use structure::{ChangedForm, clean_structure};

pub(crate) use paint_source::{
    glyphs_of_content, glyphs_of_stream, look_into_pattern, refuse_text_behind_paint,
    settle_paint_sources,
};
pub(crate) use removed_text::{fold, text_string};
pub(crate) use structure::PageChanges;

/// Removes `/Info`, the document's `/PieceInfo` and every XMP stream, the
/// document's and those of single pages, images, Forms and fonts.
pub(crate) fn strip_metadata(file: &mut PdfFile) -> PdfResult<()> {
    let mut detached: Vec<PdfValue> = file.trailer.remove("Info").into_iter().collect();
    // The catalog's is metadata whatever it says it is. Elsewhere the key
    // can be the name of a resource.
    if let Some(catalog) = dict_at_mut(file, DictLocation::Object(catalog_ref(file)?)) {
        detach(catalog, &["Metadata", "PieceInfo"], &mut detached);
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

/// Reads the resources of the pages again, after a step that changed them in
/// the file: a page can name metadata, attached files or destinations there.
/// Pages that share theirs go on sharing them. Nothing is compared: thousands of
/// pages can have one long dictionary.
pub(crate) fn reread_resources(file: &PdfFile, pages: &mut [PageInfo]) -> PdfResult<()> {
    let catalog = file.get_dictionary(catalog_ref(file)?)?;
    let Some(PdfValue::Reference(root)) = catalog.get("Pages") else {
        return Ok(());
    };
    let (written, _) = pages_below(file, *root)?;
    for (page, written) in pages.iter_mut().zip(written) {
        if page.page_ref == written.page_ref {
            page.resources = written.resources;
        }
    }
    Ok(())
}

/// Removes from a touched page what repeats the content the apply took out:
///
/// - the replacement text of marked content that changed, in the content of the
///   page and in the redacted copies of its Forms, and any string of another
///   mark there that says a removed run of text the page does not show any
///   more. A Form that no target touches is left as it is, and a warning says
///   when such a string is in one;
/// - the text of annotations that lie on removed glyphs, when the plan keeps
///   them;
/// - `/Thumb`, a picture of the page as it was, and `/PieceInfo`, the
///   private copy of an authoring program.
///
/// Called at the end of each page. `original_operations` is the page's
/// content as it was before any step rewrote it. The structure elements that
/// own the content are cleaned in [`clean_navigation`], once for all pages.
pub(crate) fn clean_page(
    file: &mut PdfFile,
    page: &mut PageInfo,
    original_operations: &[Operation],
    targets: &[&NormalizedPageTarget],
    removals: &PageRemovals,
    borrowed: &BorrowedNames,
) -> PdfResult<()> {
    let mut detached = Vec::new();
    let removed_text = RemovedText::of([removals]);
    let forms = clean_forms(file, page, removals, &removed_text, borrowed, &mut detached)?;
    let changed = clean_page_content(
        file,
        page,
        original_operations,
        removals,
        &forms,
        &removed_text,
        borrowed,
        &mut detached,
    )?;
    drop_page_extras(file, page.page_ref, &["Thumb", "PieceInfo"], &mut detached);
    let annotations = clean_annotations(file, page, targets, removals, &mut detached)?;
    // Another apply goes by this list.
    page.annotation_refs
        .retain(|annotation| annotations.contains(annotation));
    let changes = PageChanges {
        page_ref: page.page_ref,
        page: changed,
        forms,
        annotations: Some(annotations),
        detached,
        needles: removals.needles.clone(),
        text: removed_text,
    };
    if removals.changes.set(changes).is_err() {
        unreachable!("a page is cleaned once");
    }
    Ok(())
}

fn drop_page_extras(
    file: &mut PdfFile,
    page_ref: ObjectRef,
    keys: &[&str],
    detached: &mut Vec<PdfValue>,
) {
    if let Some(page) = dict_at_mut(file, DictLocation::Object(page_ref)) {
        detach(page, keys, detached);
    }
}

/// What the hidden layers taken out of the pages leave behind, see
/// [`crate::ocg::sanitize_hidden_optional_content`]. That happens before any
/// target is looked at, so [`clean_page`] does not see the difference.
#[derive(Default)]
pub(crate) struct StrippedLayers {
    pages: Vec<PageChanges>,
    text: RemovedText,
    detached: Vec<PdfValue>,
}

/// A Form that lost hidden content, with the `/MCID`s of the marks it lost it
/// from and all it uses.
pub(crate) struct StrippedForm {
    pub(crate) form: ObjectRef,
    pub(crate) changed: BTreeSet<usize>,
    pub(crate) defined: BTreeSet<usize>,
}

impl StrippedLayers {
    /// Notes the hidden text of a page. Called for all pages before the first
    /// mark is cleaned.
    pub(crate) fn note_text<'a>(&mut self, glyphs: impl IntoIterator<Item = &'a Glyph>) {
        self.text.add(glyphs);
    }

    /// Cleans the marks of a content stream whose `dropped` operations are
    /// about to go. Returns the `/MCID`s of those that lose something, and of
    /// all.
    pub(crate) fn clean_marks(
        &mut self,
        file: &PdfFile,
        operations: &mut [Operation],
        dropped: &[bool],
        resources: &PdfDictionary,
    ) -> (BTreeSet<usize>, BTreeSet<usize>) {
        marks::clean_dropped(
            file,
            operations,
            dropped,
            resources,
            &self.text,
            &mut self.detached,
        )
    }

    /// Called when the content of `page` and of its Forms is written.
    pub(crate) fn finish_page(
        &mut self,
        file: &mut PdfFile,
        page: &mut PageInfo,
        (mcids, defined): (BTreeSet<usize>, BTreeSet<usize>),
        forms: Vec<StrippedForm>,
        borrowed: &BorrowedNames,
    ) -> PdfResult<()> {
        let stream = |mcids, defined| ChangedStream {
            changed: true,
            mcids,
            defined,
            dropped_lists: PdfDictionary::new(),
        };
        let forms = forms.into_iter().map(|form| ChangedForm {
            original: form.form,
            copy: form.form,
            stream: stream(form.changed, form.defined),
        });
        self.pages.push(PageChanges {
            page_ref: page.page_ref,
            page: stream(mcids, defined),
            forms: forms.collect(),
            annotations: None,
            detached: Vec::new(),
            needles: Needles::default(),
            text: RemovedText::default(),
        });
        let left = parse_page_contents(file, page)?.operations;
        let detached = &mut self.detached;
        let mut resources = PdfDictionary::clone(&page.resources);
        let (_, is_dropped) = marks::drop_unused_lists(
            file,
            &left,
            &mut resources,
            borrowed,
            &[&page.resources],
            detached,
        );
        if is_dropped {
            page.resources = resources.clone().into();
            write_page_resources_inline(file, page.page_ref, resources)?;
        }
        // An authoring program keeps its layers there.
        drop_page_extras(file, page.page_ref, &["PieceInfo"], &mut self.detached);
        Ok(())
    }

    /// Cleans the structure elements that own the content that went.
    pub(crate) fn finish(mut self, file: &mut PdfFile, warnings: &mut Vec<String>) {
        if self.pages.is_empty() {
            return;
        }
        let pages: Vec<_> = self.pages.iter().collect();
        clean_structure(file, &pages, &self.text, &mut self.detached, warnings);
        drop_detached(file, &self.detached);
    }
}

/// Cleans the redacted copies. A Form nested in another is listed before it,
/// so whether an inner one changed is known when the outer one is compared.
fn clean_forms(
    file: &mut PdfFile,
    page: &PageInfo,
    removals: &PageRemovals,
    removed_text: &RemovedText,
    borrowed: &BorrowedNames,
    detached: &mut Vec<PdfValue>,
) -> PdfResult<Vec<ChangedForm>> {
    let mut copies = Vec::new();
    let mut forms: Vec<ChangedForm> = Vec::new();
    let last_object_before = removals.forms.last_object_before;
    for form in removals.forms.iter() {
        let parse =
            |stream| PdfResult::Ok(parse_content_stream(&decode_stream(stream)?)?.operations);
        let before = parse(get_stream(file, form.original_ref)?)?;
        let copy = get_stream(file, form.copy_ref)?;
        let mut after = parse(copy)?;
        charge(Limit::Steps, dictionary_memory(&copy.dict) / 32)?;
        let mut dict = copy.dict.clone();
        let own = dict.get("Resources").map(|value| file.resolve_dict(value));
        let own = own.transpose()?;
        let draws = own.unwrap_or(&page.resources);
        // The lists are all that changes. A page can draw a Form ten thousand
        // times, and then its own resources name as many copies of it.
        let mut lists = PdfDictionary::new();
        if let Some(properties) = draws.get("Properties") {
            charge(Limit::Steps, memory_of(properties) / 32)?;
            lists.insert("Properties".to_string(), properties.clone());
        }
        charge(Limit::Steps, (copies.len() + forms.len()) / 8)?;
        let (stream, edited) = clean_stream(
            file,
            &before,
            &mut after,
            &mut lists,
            &|old, new| is_same_draw(file, draws, &copies, last_object_before, old, new),
            removed_text,
            &removals.needles,
            borrowed,
            &[draws, &page.resources],
            detached,
        );
        let edited_resources = own.filter(|_| edited).map(|own| {
            let mut resources = own.clone();
            resources.append(&mut lists);
            resources
        });
        let private = detach(&mut dict, &["PieceInfo"], detached);
        if edited {
            if let Some(resources) = edited_resources {
                let resources = PdfValue::Dictionary(resources);
                detached.extend(dict.insert("Resources".to_string(), resources));
            }
            write_stream(file, form.copy_ref, dict, &after)?;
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
                known.stream.defined.extend(stream.defined);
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

#[allow(clippy::too_many_arguments)]
fn clean_page_content(
    file: &mut PdfFile,
    page: &mut PageInfo,
    before: &[Operation],
    removals: &PageRemovals,
    forms: &[ChangedForm],
    removed_text: &RemovedText,
    borrowed: &BorrowedNames,
    detached: &mut Vec<PdfValue>,
) -> PdfResult<ChangedStream> {
    let mut after = parse_page_contents(file, page)?.operations;
    let mut resources = PdfDictionary::clone(&page.resources);
    let copies: Vec<_> = forms
        .iter()
        .map(|form| (form.copy, form.stream.changed))
        .collect();
    let last_object_before = removals.forms.last_object_before;
    let (changed, edited) = clean_stream(
        file,
        before,
        &mut after,
        &mut resources,
        &|old, new| {
            let resources = &page.resources;
            is_same_draw(file, resources, &copies, last_object_before, old, new)
        },
        removed_text,
        &removals.needles,
        borrowed,
        &[&page.resources],
        detached,
    );
    if edited {
        page.resources = resources.clone().into();
        write_page_resources_inline(file, page.page_ref, resources)?;
        // The page's step wrote one stream; see `write_page_contents_without_removal`.
        if let [content_ref] = page.content_refs[..] {
            write_stream(file, content_ref, PdfDictionary::new(), &after)?;
        }
    }
    Ok(changed)
}

fn write_stream(
    file: &mut PdfFile,
    stream_ref: ObjectRef,
    mut dict: PdfDictionary,
    operations: &[Operation],
) -> PdfResult<()> {
    let serialized = serialize_operations(operations)?;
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
    let data = data.into();
    file.insert_object(stream_ref, PdfObject::Stream(PdfStream { dict, data }));
    Ok(())
}

/// Cleans the annotations the page still has, and returns them.
///
/// An annotation on removed glyphs, kept because the plan says so, loses
/// `/Contents`, `/RC` and `/Subj`: highlighting tools copy the text there. So
/// does one under a target whose comment says removed text. A
/// pop-up whose annotation was removed goes too, and a reply lets go of it,
/// because either would keep the removed one in the file (ISO 32000-1
/// 12.5.6.2, 12.5.6.14).
fn clean_annotations(
    file: &mut PdfFile,
    page: &PageInfo,
    targets: &[&NormalizedPageTarget],
    removals: &PageRemovals,
    detached: &mut Vec<PdfValue>,
) -> PdfResult<BTreeSet<ObjectRef>> {
    let at = DictLocation::Object(page.page_ref);
    let entries = dict_at(file, at).and_then(|page| file.resolve(page.get("Annots")?).ok());
    // The page can list what is none, itself among it.
    let known = set_of(page.annotation_refs.iter().copied());
    let mut live = BTreeSet::new();
    for entry in entries.and_then(PdfValue::as_array).unwrap_or_default() {
        if let PdfValue::Reference(annotation_ref) = entry {
            if known.contains(annotation_ref) {
                live.insert(*annotation_ref);
            }
        }
    }

    // Whose pop-up it is can be said by /Popup alone.
    let popups = live.iter().filter_map(|annotation_ref| {
        match dict_at(file, DictLocation::Object(*annotation_ref))?.get("Popup")? {
            PdfValue::Reference(popup_ref) => Some(*popup_ref),
            _ => None,
        }
    });
    let popups = set_of(popups);

    let page_transform = page.page_box.normalized_transform();
    let in_forms = removals.forms.iter().flat_map(|form| &form.stream.glyphs);
    let removed_glyphs = GlyphMap::new(removals.page.glyphs.iter().chain(in_forms));
    for annotation_ref in live.clone() {
        let Some(annotation) = dict_at(file, DictLocation::Object(annotation_ref)) else {
            continue;
        };
        let points_at_removed = |key| match annotation.get(key) {
            Some(PdfValue::Reference(other)) => !live.contains(other),
            _ => false,
        };
        let subtype = annotation.get("Subtype").and_then(PdfValue::as_name);
        let is_ownerless = !annotation.contains_key("Parent") && !popups.contains(&annotation_ref);
        if subtype == Some("Popup") && (points_at_removed("Parent") || is_ownerless) {
            remove_ref_from_array(file, at, "Annots", annotation_ref)?;
            live.remove(&annotation_ref);
            detached.push(PdfValue::Reference(annotation_ref));
            continue;
        }
        let orphan = points_at_removed("IRT");
        // One without a readable /Rect could be anywhere.
        let area = rect(file, annotation).map(|area| page_transform.transform_rect(area));
        let covered = removed_glyphs.any_in(area)
            || (removals.needles.are_in_comment(file, annotation)
                && area.is_some_and(|area| {
                    let mut targets = targets.iter();
                    targets.any(|target| target.intersects_rect(&area))
                }));
        if let Some(annotation) = dict_at_mut(file, DictLocation::Object(annotation_ref)) {
            if orphan {
                detach(annotation, &["IRT"], detached);
            }
            if covered {
                detach(annotation, &["Contents", "RC", "Subj"], detached);
            }
        }
    }
    Ok(live)
}

/// Glyphs by the squares of the page they are in, so that one of thousands of
/// annotations is compared with those near it and not with all that a page
/// lost.
struct GlyphMap<'a> {
    /// Several squares share a list: [`GlyphMap::list_of`].
    lists: Vec<Vec<&'a Glyph>>,
    /// Those in too many squares.
    large: Vec<&'a Glyph>,
    all: Vec<&'a Glyph>,
}

impl<'a> GlyphMap<'a> {
    /// The side of a square, in points.
    const SIDE: f64 = 16.0;
    const MOST_SQUARES: i64 = 64;
    const LISTS: usize = 4096;

    fn list_of((x, y): (i32, i32)) -> usize {
        // 64 squares each way are more than a page of A3 has.
        ((x & 63) * 64 + (y & 63)) as usize
    }

    fn new(glyphs: impl Iterator<Item = &'a Glyph>) -> Self {
        let mut map = Self {
            lists: vec![Vec::new(); Self::LISTS],
            large: Vec::new(),
            all: glyphs.collect(),
        };
        for glyph in &map.all {
            match Self::squares_of(&glyph.selection.bounding_rect()) {
                Some(squares) => {
                    for square in squares {
                        map.lists[Self::list_of(square)].push(glyph);
                    }
                }
                None => map.large.push(glyph),
            }
        }
        map
    }

    /// The squares `area` touches, or `None` when they are too many to look
    /// at one by one.
    fn squares_of(area: &Rect) -> Option<impl Iterator<Item = (i32, i32)> + use<>> {
        // `as` stops at the ends of the range, which then is too long.
        let square = |at: f64| (at / Self::SIDE).floor() as i32;
        let (left, right) = (square(area.x), square(area.max_x()));
        let (lower, upper) = (square(area.y), square(area.max_y()));
        let count = |from: i32, to: i32| i64::from(to) - i64::from(from) + 1;
        let is_small = area.x.is_finite()
            && area.y.is_finite()
            && count(left, right).saturating_mul(count(lower, upper)) <= Self::MOST_SQUARES;
        is_small.then(|| (left..=right).flat_map(move |x| (lower..=upper).map(move |y| (x, y))))
    }

    /// Whether one of them is in `area`, or anywhere when that is `None`.
    fn any_in(&self, area: Option<Rect>) -> bool {
        let Some(area) = area else {
            return !self.all.is_empty();
        };
        let meets = |glyph: &&Glyph| !spend(1) || glyph.selection.intersects_rect(&area);
        match Self::squares_of(&area.normalize()) {
            Some(mut squares) => {
                self.large.iter().any(meets)
                    || squares.any(|square| self.lists[Self::list_of(square)].iter().any(meets))
            }
            None => self.all.iter().any(meets),
        }
    }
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

/// What is left to do for the whole document. First the structure elements
/// that own the content [`clean_page`] found changed, with everything it cut
/// out. Then the text about the pages: outline titles, destination names,
/// page labels and thread titles. `strip_navigation` removes it; without, a
/// warning says which of them quote removed text, and never what they say.
///
/// Called once, after the last page and before the displaced objects are
/// swept.
pub(crate) fn clean_navigation(
    file: &mut PdfFile,
    strip_navigation: bool,
    removed: &RemovedContent,
    warnings: &mut Vec<String>,
) -> PdfResult<()> {
    let changes = removed.values().filter_map(|page| page.changes.get());
    let changes: Vec<&PageChanges> = changes.collect();
    let text = RemovedText::all(changes.iter().map(|page| &page.text));
    let mut detached = Vec::new();
    clean_structure(file, &changes, &text, &mut detached, warnings);
    if strip_navigation {
        navigation::remove_navigation(file, &mut detached)?;
    }
    let cut = changes.iter().flat_map(|page| &page.detached);
    drop_detached(file, cut.chain(&detached));
    if !strip_navigation && !text.is_empty() {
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

/// Whether a property list with the replacement text of content that was
/// removed is still in the resources of another page or Form. That one can use
/// it for content of its own, so it stays, like an original image or Form in
/// the same place. What the text says is not asked: the name behind initials,
/// or the description of a picture, has no letter in common with them.
///
/// It stays as well when nobody uses it: whose it is cannot be said, and the
/// resources that list it are not this page's alone. Called after the sweep.
pub(crate) fn warn_of_dropped_lists(
    file: &PdfFile,
    removed: &RemovedContent,
    warnings: &mut Vec<String>,
) {
    if keeps_a_dropped_list(file, removed) {
        warnings.push(
            "replacement text of removed content is still in a property list of shared or \
             inherited resources and is not removed from the file"
                .to_string(),
        );
    }
}

fn keeps_a_dropped_list(file: &PdfFile, removed: &RemovedContent) -> bool {
    let changes = removed.values().filter_map(|page| page.changes.get());
    let streams = changes.flat_map(PageChanges::streams);
    let dropped: Vec<_> = streams.flat_map(|stream| &stream.dropped_lists).collect();
    if dropped.is_empty() {
        return false;
    }

    let mut seen = BTreeSet::new();
    let mut queue: Vec<&PdfValue> = file.trailer.values().collect();
    while let Some(value) = queue.pop() {
        match value {
            PdfValue::Reference(object_ref) if seen.insert(*object_ref) => {
                match file.objects.get(object_ref) {
                    Some(PdfObject::Value(value)) => queue.push(value),
                    Some(PdfObject::Stream(stream)) => queue.extend(stream.dict.values()),
                    None => {}
                }
            }
            PdfValue::Array(items) => queue.extend(items),
            PdfValue::Dictionary(entries) => {
                if dropped
                    .iter()
                    .any(|(name, list)| entries.get(*name) == Some(*list))
                {
                    return true;
                }
                queue.extend(entries.values());
            }
            _ => {}
        }
    }
    false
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
pub(crate) fn each_dictionary(file: &mut PdfFile, visit: &mut dyn FnMut(&mut PdfDictionary)) {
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
    file.objects.change_each(|_, object| match object {
        PdfObject::Value(value) => walk(value, visit),
        PdfObject::Stream(stream) => {
            visit(&mut stream.dict);
            stream
                .dict
                .values_mut()
                .for_each(|entry| walk(entry, visit));
        }
    });
}

/// Deletes what only the `detached` values led to. An object the document
/// still reaches some other way is shared, and stays.
fn drop_detached<'a>(file: &mut PdfFile, detached: impl IntoIterator<Item = &'a PdfValue>) {
    let mut candidates = BTreeSet::new();
    reach(file, detached.into_iter(), &mut candidates);
    if candidates.is_empty() {
        return;
    }
    prune_unreachable_objects(file, Some(&candidates));
}

#[cfg(test)]
mod tests {
    use super::look_into_pattern;
    use pdf_objects::{PdfDictionary, PdfError, PdfFile, XrefForm};

    #[test]
    fn an_unanswerable_pattern_is_refused_by_name() {
        let file = PdfFile {
            version: "1.7".to_string(),
            objects: Default::default(),
            trailer: Default::default(),
            max_object_number: 0,
            xref_form: XrefForm::Classic,
        };
        match look_into_pattern(&file, &PdfDictionary::new(), "P1") {
            Err(PdfError::Unsupported(message)) => assert!(message.contains("/P1")),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}
