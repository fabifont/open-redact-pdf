//! Takes the content of hidden layers out of a document.

use std::collections::{BTreeMap, BTreeSet};

use super::membership::{Layers, as_reference};
use super::reduce::{Reduced, reduce};
use super::survey::{Plan, Survey};
use super::{resolved, show_all_layers};
use crate::annotations::unlist_annotations;
use crate::content::{serialize_operations, set_flate_data, write_page_contents_without_removal};
use crate::objects::{Displaced, DisplacedKind, DisplacedOriginal, prune_unreachable_objects};
use crate::other_text::{StrippedForm, StrippedLayers, each_dictionary, glyphs_of_stream};
use crate::text_ops::{GlyphByteRef, GlyphRemovalMap};
use pdf_content::{parse_content_stream, parse_page_contents};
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

impl From<Reduced> for NewContent {
    fn from(reduced: Reduced) -> Self {
        Self {
            bytes: serialize_operations(&reduced.operations),
            origins: reduced.origins,
        }
    }
}

/// A page with something to write.
struct PageWork {
    index: usize,
    content: Option<NewContent>,
    mcids: MarkedContent,
    forms: Vec<StrippedForm>,
}

/// The same for a stream that pages draw.
struct StreamWork {
    stream: ObjectRef,
    /// The pages that draw it.
    pages: Vec<usize>,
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
    displaced: &mut Displaced,
    warnings: &mut Vec<String>,
) -> PdfResult<Stripped> {
    let layers = Layers::hidden_in(file);
    let mut stripped = Stripped::default();
    if !layers.hide_something() {
        return Ok(stripped);
    }
    // What an earlier revision left behind is no reason to refuse anything.
    prune_unreachable_objects(file, None);
    refuse_layers_in_glyphs(file)?;
    refuse_layers_in_other_pages(file, pages, &layers)?;

    let mut survey = Survey::new(file, &layers);
    let mut plans = Vec::new();
    let mut hidden_annotations = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        plans.push(survey.page(index, page)?);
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
    survey.others()?;

    let mut texts = StrippedLayers::default();
    let mut work = Vec::new();
    // In the order of their numbers.
    let changed = survey.streams.iter();
    let changed = changed.filter(|(_, plan)| !plan.fates.is_empty());
    let mut streams: Vec<StreamWork> = changed
        .map(|(stream, _)| StreamWork {
            stream: *stream,
            pages: Vec::new(),
            content: None,
            mcids: Default::default(),
        })
        .collect();
    for (index, (page, plan)) in pages.iter().zip(&plans).enumerate() {
        let forms = survey.changed_forms(plan);
        if plan.fates.is_empty() && forms.is_empty() {
            continue;
        }
        // The page need not have a target, so text that cannot be read is no
        // reason to refuse the apply unless its width is needed.
        if let Ok(text) = analyze_page_text(file, index, page) {
            let glyphs = text.glyphs.iter();
            texts.note_text(glyphs.filter(|glyph| survey.hides_glyph(plan, glyph)));
        }
        for form in &mut streams {
            if forms.contains(&form.stream) {
                form.pages.push(index);
            }
        }
        work.push((index, forms));
    }

    for work in &mut streams {
        let plan = &survey.streams[&work.stream];
        let stream = get_stream(file, work.stream)?;
        let mut operations = parse_content_stream(&decode_stream(stream)?)?.operations;
        let nothing = PdfDictionary::new();
        let resources = plan.resources.unwrap_or(&nothing);
        let dropped = hidden_flags(plan);
        work.mcids = texts.clean_marks(file, &mut operations, &dropped, resources);
        let read = || {
            let mut codes = None;
            for index in &work.pages {
                let text = analyze_page_text(file, *index, &pages[*index])?;
                note_codes(&mut codes, &text.glyphs, plan, Some(work.stream))?;
            }
            // One that no page draws by a `Do` is read by itself.
            if work.pages.is_empty() {
                let glyphs = glyphs_of_stream(file, work.stream, resources.clone())?;
                note_codes(&mut codes, &glyphs, plan, None)?;
            }
            Ok(codes.unwrap_or_default())
        };
        work.content = Some(reduce(operations, &plan.fates, &read)?.into());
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
            let read = || {
                let text = analyze_page_text(file, index, page)?;
                let mut codes = None;
                note_codes(&mut codes, &text.glyphs, plan, None)?;
                Ok(codes.unwrap_or_default())
            };
            Some(reduce(operations, &plan.fates, &read)?.into())
        };
        let forms = streams.iter().filter(|work| forms.contains(&work.stream));
        let forms = forms.map(|work| StrippedForm {
            form: work.stream,
            changed: work.mcids.0.clone(),
            defined: work.mcids.1.clone(),
        });
        pages_to_write.push(PageWork {
            index,
            content,
            mcids,
            forms: forms.collect(),
        });
    }

    // Only what nothing else draws has to leave the file.
    let Survey {
        hidden_draws,
        shown_draws,
        ..
    } = survey;
    for (object_ref, page_index, names) in hidden_draws {
        if shown_draws.contains(&object_ref) {
            continue;
        }
        let subtype = file.get_object(object_ref).ok().and_then(|object| {
            let PdfObject::Stream(stream) = object else {
                return None;
            };
            resolved(file, &stream.dict, "Subtype")?.as_name()
        });
        let kind = match subtype {
            Some("Form") => DisplacedKind::Form,
            _ => DisplacedKind::Image,
        };
        displaced.originals.push(DisplacedOriginal {
            page_index,
            names,
            original_ref: object_ref,
            kind,
            copy_ref: None,
        });
    }

    for work in streams {
        let (PdfObject::Stream(stream), Some(content)) =
            (file.get_object_mut(work.stream)?, work.content)
        else {
            continue;
        };
        stream.dict.remove("Length");
        stream.dict.remove("DecodeParms");
        set_flate_data(stream, content.bytes);
        stripped.origins.insert(work.stream, content.origins);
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
        texts.finish_page(file, &mut pages[index], page.mcids, page.forms)?;
    }
    texts.finish(file, warnings);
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

/// Finds the hidden codes of one stream, at each place that draws it.
///
/// A Form takes font and spacings from its caller, so they can be of another
/// width at another place. The number that takes their place in the Form is
/// the same everywhere, and cannot be right then.
fn note_codes(
    known: &mut Option<GlyphRemovalMap>,
    glyphs: &[Glyph],
    plan: &Plan<'_>,
    form: Option<ObjectRef>,
) -> PdfResult<()> {
    let hidden = glyphs
        .iter()
        .filter(|glyph| glyph.source_form == form && plan.hides(glyph.operation_index));
    let hidden: Vec<&Glyph> = hidden.collect();
    for place in hidden.chunk_by(|a, b| a.invocation == b.invocation) {
        let mut codes = GlyphRemovalMap::new();
        for glyph in place {
            let codes = codes.entry(glyph.operation_index).or_default();
            codes.push(GlyphByteRef::of(glyph));
        }
        let is_like = |known: &GlyphRemovalMap| {
            let mut pairs = known.values().flatten().zip(codes.values().flatten());
            pairs.all(|(old, new)| (old.advance_units - new.advance_units).abs() <= 1e-3)
        };
        if known.as_ref().is_some_and(|known| !is_like(known)) {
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

/// The glyphs of a Type3 font are content streams with resources as well.
/// Nothing here rewrites them, and nothing reads their text.
fn refuse_layers_in_glyphs(file: &PdfFile) -> PdfResult<()> {
    for object in file.objects.values() {
        let PdfObject::Value(PdfValue::Dictionary(font)) = object else {
            continue;
        };
        if resolved(file, font, "Subtype").and_then(PdfValue::as_name) != Some("Type3") {
            continue;
        }
        let glyphs = resolved(file, font, "CharProcs").and_then(PdfValue::as_dictionary);
        for glyph in glyphs.into_iter().flat_map(|glyphs| glyphs.values()) {
            let Some(Ok(PdfObject::Stream(stream))) =
                as_reference(glyph).map(|glyph| file.get_object(glyph))
            else {
                continue;
            };
            let content = decode_stream(stream).and_then(|data| parse_content_stream(&data));
            let has_layer = content.is_ok_and(|content| {
                content.operations.iter().any(|operation| {
                    operation.operator == "BDC"
                        && operation.operands.first().and_then(PdfValue::as_name) == Some("OC")
                })
            });
            if has_layer {
                return Err(PdfError::Unsupported(
                    "a Type3 font with Optional Content in its glyphs, in a document with \
                     hidden layers"
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// A page outside the page tree, such as the template of a form (12.7.6), is
/// not among `pages`, so nothing would take its hidden content out.
fn refuse_layers_in_other_pages(
    file: &PdfFile,
    pages: &[PageInfo],
    layers: &Layers,
) -> PdfResult<()> {
    let known: BTreeSet<ObjectRef> = pages.iter().map(|page| page.page_ref).collect();
    for (object_ref, object) in &file.objects {
        let PdfObject::Value(PdfValue::Dictionary(page)) = object else {
            continue;
        };
        let kind = page.get("Type").and_then(PdfValue::as_name);
        if matches!(kind, Some("Page" | "Template"))
            && !known.contains(object_ref)
            && layers.are_reached_from(file, page.get("Resources").into_iter())
        {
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
