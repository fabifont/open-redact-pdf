//! Takes the content of hidden layers out of a document.

use std::collections::{BTreeMap, BTreeSet};

use super::membership::{Layers, as_reference};
use super::reduce::{Reduced, needs_codes, reduce};
use super::survey::{Plan, Survey};
use super::{resolved, show_all_layers};
use crate::annotations::unlist_annotations;
use crate::borrowed_names::BorrowedNames;
use crate::content::{serialize_operations, set_flate_data, write_page_contents_without_removal};
use crate::objects::{Displaced, prune_unreachable_objects, unlink_objects};
use crate::other_text::{StrippedForm, StrippedLayers, each_dictionary, glyphs_of_stream};
use crate::text_ops::{GlyphByteRef, GlyphRemovalMap};
use pdf_content::{parse_content_stream, parse_page_contents};
use pdf_graphics::set_of;
use pdf_objects::limits::{Limit, allow_pages, charge, dictionary_memory, for_step, keep};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
    decode_stream, document::get_stream, serialize_value,
};
use pdf_text::{Glyph, analyze_page_text};

/// What the sanitizing pass did, for the check of the output.
#[derive(Default)]
pub(crate) struct Stripped {
    pub(crate) layers: Layers,
    /// For each page and Form whose content it wrote, by the object, the
    /// index every operation had in the original.
    pub(crate) origins: BTreeMap<ObjectRef, Vec<u32>>,
}

/// The new content of a stream: as bytes, because the operations of all pages
/// at once would take several times as much.
struct NewContent {
    bytes: Vec<u8>,
    origins: Vec<u32>,
}

impl NewContent {
    fn of(reduced: Reduced) -> PdfResult<Self> {
        let bytes = serialize_operations(&reduced.operations)?;
        let origins = reduced.origins;
        // The numbers are there until the output is checked.
        keep(origins.len() * size_of::<u32>());
        charge(Limit::Memory, bytes.len())?;
        Ok(Self { bytes, origins })
    }
}

/// A page with something to write.
struct PageWork {
    index: usize,
    content: Option<NewContent>,
    mcids: MarkedContent,
    forms: Vec<StrippedForm>,
}

/// The same for a stream that something draws.
#[derive(Default)]
struct StreamWork {
    /// Whether some page draws it by a `Do`, itself or through other Forms.
    is_on_a_page: bool,
    /// Whether the codes of its hidden text matter, and what they are.
    needs_codes: bool,
    codes: Option<GlyphRemovalMap>,
    content: Option<NewContent>,
    mcids: MarkedContent,
}

/// The `/MCID`s whose content changed, and all.
type MarkedContent = (BTreeSet<usize>, BTreeSet<usize>);

/// Opt-in version of [`super::reject_hidden_optional_content`]: takes out what
/// the hidden layers of the document cover, wherever it is drawn, and shows
/// all layers then, so the output does not say that something is hidden.
///
/// That is the content between the marks, on a page (whose streams are one
/// content), in its Forms, patterns and masks and in the appearances of
/// annotations, and the XObjects and annotations that name a hidden layer
/// themselves (ISO 32000-1 8.11.3). What the marks enclose is reduced to what
/// the content after it needs, see [`reduce`].
pub(crate) fn sanitize_hidden_optional_content(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    borrowed: &BorrowedNames,
    displaced: &mut Displaced,
    warnings: &mut Vec<String>,
) -> PdfResult<Stripped> {
    let layers = Layers::hidden_in(file);
    if !layers.hide_something() {
        return Ok(Stripped::default());
    }
    // All pages are read, and not only those with targets. A long document has
    // more of them, but also more content.
    allow_all_pages(file);
    for_step(|| take_layers_out(file, pages, layers, borrowed, displaced, warnings))
}

/// Allows the steps of a pass over all pages.
pub(crate) fn allow_all_pages(file: &PdfFile) {
    allow_pages(stored_content(file) / BYTES_PER_PAGE);
}

/// How many bytes of streams count as one more page that the plan has targets
/// on, when all pages are read. The text of a book takes five steps for each
/// byte of its compressed content, and this allows 38.
const BYTES_PER_PAGE: usize = 1 << 20;

/// The size of the streams as they are in the file, without the images.
fn stored_content(file: &PdfFile) -> usize {
    let sizes = file.objects.values().map(|object| match object {
        PdfObject::Stream(stream)
            if stream.dict.get("Subtype").and_then(PdfValue::as_name) != Some("Image") =>
        {
            stream.data.len()
        }
        _ => 0,
    });
    sizes.sum()
}

fn take_layers_out(
    file: &mut PdfFile,
    pages: &mut [PageInfo],
    layers: Layers,
    borrowed: &BorrowedNames,
    displaced: &mut Displaced,
    warnings: &mut Vec<String>,
) -> PdfResult<Stripped> {
    let mut stripped = Stripped::default();
    // What an earlier revision left behind is no reason to refuse anything.
    prune_unreachable_objects(file, None);

    let mut survey = Survey::new(file, &layers);
    let mut plans = Vec::new();
    let mut hidden_annotations = Vec::new();
    look_at_other_pages(file, pages, &layers, &mut survey)?;
    for page in &*pages {
        plans.push(survey.page(page)?);
        let mut hidden = BTreeSet::new();
        for annotation in &page.annotation_refs {
            if let Ok(dict) = file.get_dictionary(*annotation) {
                if survey.annotation(dict)? {
                    hidden.insert(*annotation);
                }
            }
        }
        hidden_annotations.push(hidden);
    }
    survey.others(pages)?;

    let mut texts = StrippedLayers::default();
    let mut work = Vec::new();
    // By their numbers.
    let changed = survey.streams.iter();
    let changed = changed.filter(|(_, plan)| !plan.fates.is_empty());
    let mut streams: BTreeMap<ObjectRef, StreamWork> = BTreeMap::new();
    for (stream, plan) in changed {
        let content = parse_content_stream(&decode_stream(get_stream(file, *stream)?)?)?;
        let needs_codes = needs_codes(&content.operations, &plan.fates)?;
        streams.insert(
            *stream,
            StreamWork {
                needs_codes,
                ..StreamWork::default()
            },
        );
    }
    for (index, (page, plan)) in pages.iter().zip(&plans).enumerate() {
        let forms = survey.changed_forms(plan);
        if plan.fates.is_empty() && forms.is_empty() {
            continue;
        }
        let reads = |form: &ObjectRef| streams.get(form).is_some_and(|work| work.needs_codes);
        // The page need not have a target, so text that cannot be read is no
        // reason to refuse the apply unless its width is needed.
        match analyze_page_text(file, index, page) {
            Ok(text) => {
                let glyphs = text.glyphs.iter();
                texts.note_text(glyphs.filter(|glyph| survey.hides_glyph(plan, glyph)));
                // Once for all Forms: many pages can draw as many of them.
                let mut hidden: BTreeMap<ObjectRef, Vec<&Glyph>> = BTreeMap::new();
                for glyph in &text.glyphs {
                    let form = glyph.source_form.filter(reads);
                    let form = form.filter(|form| {
                        let plan = &survey.streams[form];
                        plan.hides(glyph.operation_index)
                    });
                    if let Some(form) = form {
                        hidden.entry(form).or_default().push(glyph);
                    }
                }
                for (form, glyphs) in hidden {
                    if let Some(work) = streams.get_mut(&form) {
                        note_codes(&mut work.codes, &glyphs)?;
                    }
                }
            }
            Err(error) if forms.iter().any(reads) => return Err(error),
            Err(_) => {}
        }
        for form in &forms {
            if let Some(work) = streams.get_mut(form) {
                work.is_on_a_page = true;
            }
        }
        work.push((index, forms));
    }

    let nothing = PdfDictionary::new();
    for (stream, work) in &mut streams {
        let plan = &survey.streams[stream];
        let content = decode_stream(get_stream(file, *stream)?)?;
        let mut operations = parse_content_stream(&content)?.operations;
        let resources = plan.resources.unwrap_or(&nothing);
        let dropped = hidden_flags(plan);
        work.mcids = texts.clean_marks(file, &mut operations, &dropped, resources);
        // One that no page draws by a `Do` is read by itself.
        if work.needs_codes && !work.is_on_a_page {
            // Any number of streams can share one dictionary.
            charge(Limit::Steps, dictionary_memory(resources) / 32)?;
            let glyphs = glyphs_of_stream(file, *stream, resources.clone())?;
            note_codes(&mut work.codes, &hidden_glyphs(&glyphs, plan))?;
        }
        let codes = work.codes.take().unwrap_or_default();
        work.content = Some(NewContent::of(reduce(operations, &plan.fates, &codes)?)?);
    }
    let mut pages_to_write = Vec::new();
    for (index, forms) in work {
        let (page, plan) = (&pages[index], &plans[index]);
        let mut operations = parse_page_contents(file, page)?.operations;
        let dropped = hidden_flags(plan);
        let mcids = texts.clean_marks(file, &mut operations, &dropped, &page.resources);
        let content = if plan.fates.is_empty() {
            None
        } else {
            let mut codes = None;
            if needs_codes(&operations, &plan.fates)? {
                let text = analyze_page_text(file, index, page)?;
                note_codes(&mut codes, &hidden_glyphs(&text.glyphs, plan))?;
            }
            let codes = codes.unwrap_or_default();
            Some(NewContent::of(reduce(operations, &plan.fates, &codes)?)?)
        };
        let forms = forms.into_iter().map(|form| {
            let (changed, defined) = streams[&form].mcids.clone();
            StrippedForm {
                form,
                changed,
                defined,
            }
        });
        pages_to_write.push(PageWork {
            index,
            content,
            mcids,
            forms: forms.collect(),
        });
    }

    let (gone, is_some_kept) = survey.only_hidden();
    let hidden_looks = std::mem::take(&mut survey.hidden_looks);
    if is_some_kept {
        warnings.push(
            "something only a hidden layer draws stays in the file, because a page that cannot be \
             read, or one outside the page tree, has a name for it"
                .to_string(),
        );
    }

    for (stream_ref, work) in streams {
        let (PdfObject::Stream(stream), Some(content)) =
            (file.get_object_mut(stream_ref)?, work.content)
        else {
            continue;
        };
        stream.dict.remove("Length");
        stream.dict.remove("DecodeParms");
        set_flate_data(stream, content.bytes);
        stripped.origins.insert(stream_ref, content.origins);
    }
    for (index, hidden) in hidden_annotations.into_iter().enumerate() {
        take_annotations(file, &mut pages[index], hidden, displaced)?;
    }
    for page in pages_to_write {
        let index = page.index;
        if let Some(content) = page.content {
            // A new stream, because another page can draw the old ones.
            let old = std::mem::take(&mut pages[index].content_refs);
            displaced.content_removals.extend(old);
            write_page_contents_without_removal(file, pages, index, content.bytes)?;
            let page_ref = pages[index].page_ref;
            stripped.origins.insert(page_ref, content.origins);
        }
        let page_info = &mut pages[index];
        texts.finish_page(file, page_info, page.mcids, page.forms, borrowed)?;
    }
    texts.finish(file, warnings);
    empty_appearances(file, &hidden_looks);
    unlink_objects(file, pages, gone, &[]);
    forget_layers(file, pages, &layers);
    show_all_layers(file, &layers)?;
    stripped.layers = layers;
    Ok(stripped)
}

fn hidden_flags(plan: &Plan<'_>) -> Vec<bool> {
    (0..plan.fates.len())
        .map(|index| plan.hides(index))
        .collect()
}

fn hidden_glyphs<'g>(glyphs: &'g [Glyph], plan: &Plan<'_>) -> Vec<&'g Glyph> {
    let glyphs = glyphs.iter().filter(|glyph| glyph.source_form.is_none());
    let hidden = glyphs.filter(|glyph| plan.hides(glyph.operation_index));
    hidden.collect()
}

/// Notes the codes of the hidden `glyphs` of one stream, at each place that
/// draws it.
///
/// A Form takes font and spacings from its caller, so they can be of another
/// width at another place. The number that takes their place in the Form is
/// the same everywhere, and cannot be right then.
fn note_codes(known: &mut Option<GlyphRemovalMap>, glyphs: &[&Glyph]) -> PdfResult<()> {
    for place in glyphs.chunk_by(|a, b| a.invocation == b.invocation) {
        let mut codes = GlyphRemovalMap::new();
        for glyph in place {
            let codes = codes.entry(glyph.operation_index).or_default();
            codes.push(GlyphByteRef::of(glyph));
        }
        if known
            .as_ref()
            .is_some_and(|known| !are_as_wide(known, &codes))
        {
            return Err(PdfError::Unsupported(
                "text goes on after the text of a hidden layer in a Form that is drawn with \
                 different fonts or spacings"
                    .to_string(),
            ));
        }
        known.get_or_insert(codes);
    }
    Ok(())
}

/// Whether each operation shows as many codes, each as wide. Another font can
/// make two codes of the same four bytes, or four.
fn are_as_wide(known: &GlyphRemovalMap, codes: &GlyphRemovalMap) -> bool {
    let is_like =
        |((at, old), (new_at, new)): ((&usize, &Vec<GlyphByteRef>), (&usize, &Vec<_>))| {
            let mut pairs = old.iter().zip(new);
            at == new_at
                && old.len() == new.len()
                && pairs.all(|(old, new): (_, &GlyphByteRef)| {
                    (old.advance_units - new.advance_units).abs() <= 1e-3
                })
        };
    known.len() == codes.len() && known.iter().zip(codes).all(is_like)
}

/// An appearance that belongs to a hidden layer, of an annotation that does not
/// show it now, is an empty one from now on. The annotation still names it: a
/// check box has its states from there.
fn empty_appearances(file: &mut PdfFile, streams: &BTreeSet<ObjectRef>) {
    for stream in streams {
        if let Some(PdfObject::Stream(stream)) = file.objects.get_mut(stream) {
            let is_kept = |key: &str| matches!(key, "Type" | "Subtype" | "BBox" | "Matrix");
            stream.dict.retain(|key, _| is_kept(key));
            stream.data = Vec::new().into();
        }
    }
}

/// A page outside the page tree, such as the template of a form (12.7.6), is
/// not among `pages`, so nothing would take its hidden content out.
fn look_at_other_pages(
    file: &PdfFile,
    pages: &[PageInfo],
    layers: &Layers,
    survey: &mut Survey<'_>,
) -> PdfResult<()> {
    let known = set_of(pages.iter().map(|page| page.page_ref));
    for (object_ref, object) in &file.objects {
        let PdfObject::Value(PdfValue::Dictionary(page)) = object else {
            continue;
        };
        let kind = page.get("Type").and_then(PdfValue::as_name);
        if !matches!(kind, Some("Page" | "Template")) || known.contains(object_ref) {
            continue;
        }
        survey.other_page(page);
        if layers.are_reached_from(page.get("Resources").into_iter()) {
            return Err(PdfError::Unsupported(
                "a page outside the page tree, such as a template, has a hidden layer".to_string(),
            ));
        }
    }
    Ok(())
}

/// Takes the `hidden` annotations off a page, each with its pop-up.
fn take_annotations(
    file: &mut PdfFile,
    page: &mut PageInfo,
    mut hidden: BTreeSet<ObjectRef>,
    displaced: &mut Displaced,
) -> PdfResult<()> {
    if hidden.is_empty() {
        return Ok(());
    }
    let mut popups = Vec::new();
    for annotation in &page.annotation_refs {
        let Ok(dict) = file.get_dictionary(*annotation) else {
            continue;
        };
        let refers = |key: &str| dict.get(key).and_then(as_reference);
        if hidden.contains(annotation) {
            popups.extend(refers("Popup"));
            let subtype = resolved(file, dict, "Subtype").and_then(PdfValue::as_name);
            displaced.form_values |= subtype == Some("Widget");
        } else if refers("Parent").is_some_and(|note| hidden.contains(&note))
            && resolved(file, dict, "Subtype").and_then(PdfValue::as_name) == Some("Popup")
        {
            popups.push(*annotation);
        }
    }
    hidden.extend(popups);
    unlist_annotations(file, page, &hidden)?;
    page.annotation_refs
        .retain(|annotation| !hidden.contains(annotation));
    let hidden = hidden.into_iter();
    displaced
        .annotations
        .extend(hidden.map(|annotation| (page.page_ref, annotation)));
    Ok(())
}

/// Lets go of everything that names a layer that was hidden: no mark uses
/// the names in `/Properties` any more, and no `Do` those of its XObjects.
/// What was shown because a layer is hidden loses its `/OC`.
fn forget_layers(file: &mut PdfFile, pages: &mut [PageInfo], layers: &Layers) {
    let mut found = Bound::default();
    for (object_ref, object) in &file.objects {
        let dict = match object {
            PdfObject::Value(PdfValue::Dictionary(dict)) => {
                let value = PdfValue::Reference(*object_ref);
                if layers.decide_on(file, &value) {
                    found.refs.insert(*object_ref);
                }
                dict
            }
            PdfObject::Value(value) => {
                found.look_into(file, layers, value);
                continue;
            }
            PdfObject::Stream(stream) => {
                let layer = stream.dict.get("OC");
                if layer.is_some_and(|layer| layers.hide(file, layer)) {
                    found.xobjects.insert(*object_ref);
                }
                &stream.dict
            }
        };
        found.look_at(file, layers, dict);
    }
    for page in &*pages {
        found.look_at(file, layers, &page.resources);
    }
    each_dictionary(file, &mut |dict| found.cut_from(dict));
    for list in &found.lists {
        if let Some(PdfObject::Value(PdfValue::Dictionary(entries))) = file.objects.get_mut(list) {
            entries.retain(|_, value| !found.goes(value));
        }
    }
    for page in pages {
        // The resources can be shared by many pages.
        if found.is_in(&page.resources) {
            found.cut_from(&mut page.resources);
        }
    }
}

/// What names a layer that was hidden.
#[derive(Default)]
struct Bound {
    /// The groups and membership dictionaries.
    refs: BTreeSet<ObjectRef>,
    /// Membership dictionaries that are no objects, as they are written.
    direct: BTreeSet<String>,
    /// The XObjects in hidden layers.
    xobjects: BTreeSet<ObjectRef>,
    /// `/Properties` and `/XObject` dictionaries that are objects.
    lists: BTreeSet<ObjectRef>,
}

const LISTS: [&str; 2] = ["Properties", "XObject"];

impl Bound {
    /// Finds the lists and the direct membership dictionaries in `dict`.
    fn look_at(&mut self, file: &PdfFile, layers: &Layers, dict: &PdfDictionary) {
        let lists = LISTS.iter().filter_map(|key| dict.get(*key));
        self.lists.extend(lists.filter_map(as_reference));
        for value in dict.values() {
            self.look_into(file, layers, value);
        }
    }

    fn look_into(&mut self, file: &PdfFile, layers: &Layers, value: &PdfValue) {
        match value {
            PdfValue::Dictionary(dict) => {
                if layers.decide_on(file, value) {
                    self.direct.insert(serialize_value(value));
                }
                self.look_at(file, layers, dict);
            }
            PdfValue::Array(items) => {
                for item in items {
                    self.look_into(file, layers, item);
                }
            }
            _ => {}
        }
    }

    fn goes(&self, value: &PdfValue) -> bool {
        match value {
            PdfValue::Reference(at) => self.refs.contains(at) || self.xobjects.contains(at),
            PdfValue::Dictionary(_) if self.direct.is_empty() => false,
            PdfValue::Dictionary(_) => self.direct.contains(&serialize_value(value)),
            _ => false,
        }
    }

    fn is_in(&self, resources: &PdfDictionary) -> bool {
        LISTS.iter().any(|key| {
            let entries = resources.get(*key).and_then(PdfValue::as_dictionary);
            entries.is_some_and(|entries| entries.values().any(|value| self.goes(value)))
        })
    }

    fn cut_from(&self, dict: &mut PdfDictionary) {
        for key in LISTS {
            if let Some(PdfValue::Dictionary(entries)) = dict.get_mut(key) {
                entries.retain(|_, value| !self.goes(value));
            }
        }
        if dict.get("OC").is_some_and(|layer| self.goes(layer)) {
            dict.remove("OC");
        }
    }
}
