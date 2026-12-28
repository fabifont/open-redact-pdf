//! What the hidden layers of a document cover: every content stream that is
//! drawn is looked at once, before anything is changed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::membership::{Layers, as_reference};
use super::resolved;
use super::steps::{Reader, Step, Steps, image_parts, too_much};
use super::unused::{Use, unused_settings};
use crate::objects::reach;
use pdf_content::parse_page_contents;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
};
use pdf_text::{Glyph, form_resources};

/// Forms in Forms, and masks and patterns in them.
const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    Stays,
    /// In a hidden layer, its marks included, or a `Do` of a hidden XObject.
    Hidden,
    /// Hidden as well, and what it sets is not used by anything visible.
    Unused,
    /// The mark of content that is shown because a layer is hidden. The
    /// content stays and is not bound to that any more.
    Unbound,
}

impl Fate {
    pub(super) fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden | Self::Unused)
    }
}

/// What becomes of the operations of one content stream.
#[derive(Default)]
pub(super) struct Plan<'a> {
    /// One for each operation, or empty when all of them stay.
    pub(super) fates: Vec<Fate>,
    /// The Forms and images it goes on drawing, with the index of the `Do`,
    /// in that order.
    draws: Vec<(usize, ObjectRef)>,
    /// The resources in force in it where it was first met.
    pub(super) resources: Option<&'a PdfDictionary>,
    /// The sets of names it was looked at with.
    names: BTreeSet<Names>,
}

impl Plan<'_> {
    pub(super) fn hides(&self, index: usize) -> bool {
        self.fates.get(index).is_some_and(|fate| fate.is_hidden())
    }
}

/// Where the dictionaries are that a stream finds its names in, the
/// innermost first, and whether it is part of a glyph.
type Names = (Vec<usize>, bool);

type Scopes<'a> = Vec<&'a PdfDictionary>;

/// What a name stands for that a content stream uses.
#[derive(Default)]
struct Named {
    /// The objects that show it.
    objects: Vec<ObjectRef>,
    /// The one of them that is a content stream.
    stream: Option<ObjectRef>,
}

pub(super) struct Survey<'a> {
    file: &'a PdfFile,
    layers: &'a Layers,
    reader: Reader<'a>,
    /// Forms, patterns, the groups of masks, glyphs, and appearances of
    /// annotations.
    pub(super) streams: BTreeMap<ObjectRef, Plan<'a>>,
    /// The streams around the one that is looked at.
    drawing: Vec<ObjectRef>,
    in_glyph: bool,
    /// The Type3 fonts looked at, with the names around them.
    fonts: BTreeSet<(usize, Vec<usize>)>,
    /// Whether a `/Properties` names a layer that matters.
    named: RefCell<BTreeMap<usize, bool>>,
    /// The Forms, images, patterns, masks and graphics states that hidden
    /// content uses, itself or through others of them.
    hidden: BTreeSet<ObjectRef>,
    hidden_visits: BTreeSet<(ObjectRef, Vec<usize>)>,
    /// Those that anything else uses.
    shown: BTreeSet<ObjectRef>,
    /// The hidden appearances of annotations that show another one.
    pub(super) hidden_looks: BTreeSet<ObjectRef>,
    /// What content can use that nothing here can read.
    unread: BTreeSet<ObjectRef>,
}

impl<'a> Survey<'a> {
    pub(super) fn new(file: &'a PdfFile, layers: &'a Layers) -> Self {
        Self {
            file,
            layers,
            reader: Reader::new(file),
            streams: BTreeMap::new(),
            drawing: Vec::new(),
            in_glyph: false,
            fonts: BTreeSet::new(),
            named: RefCell::default(),
            hidden: BTreeSet::new(),
            hidden_visits: BTreeSet::new(),
            shown: BTreeSet::new(),
            hidden_looks: BTreeSet::new(),
            unread: BTreeSet::new(),
        }
    }

    pub(super) fn page(&mut self, page: &'a PageInfo) -> PdfResult<Plan<'a>> {
        let mut scopes: Scopes<'a> = vec![&page.resources];
        match parse_page_contents(self.file, page) {
            Ok(content) => self.content(&Steps::of(&content.operations), &mut scopes, 0),
            Err(error) if self.are_named_in(&scopes) => Err(error),
            // Nothing hides any of it, and it need not have a target.
            Err(_) => {
                self.may_use_all(&scopes);
                Ok(Plan::default())
            }
        }
    }

    /// Looks at the appearances of an annotation. Whether it is hidden as a
    /// whole is the answer: by its own layer, or by that of the appearance it
    /// shows. One it does not show, such as the look of a pressed button, says
    /// nothing about the annotation.
    pub(super) fn annotation(&mut self, annotation: &'a PdfDictionary) -> PdfResult<bool> {
        let file = self.file;
        let looks = resolved(file, annotation, "AP").and_then(PdfValue::as_dictionary);
        let in_force = looks.and_then(|looks| match resolved(file, looks, "N") {
            Some(PdfValue::Dictionary(states)) => {
                let state = resolved(file, annotation, "AS")?.as_name()?;
                states.get(state).and_then(as_reference)
            }
            // A stream has no value.
            _ => looks.get("N").and_then(as_reference),
        });
        let is_hidden = self.is_hidden(annotation)
            || in_force.is_some_and(|appearance| self.is_hidden_stream(appearance));
        let mut appearances = Vec::new();
        for look in looks.into_iter().flat_map(|looks| looks.values()) {
            match file.resolve(look) {
                Ok(PdfValue::Dictionary(states)) => {
                    appearances.extend(states.values().filter_map(as_reference));
                }
                _ => appearances.extend(as_reference(look)),
            }
        }
        for appearance in appearances {
            if is_hidden {
                self.hide(appearance, &mut Vec::new(), 0)?;
                continue;
            }
            self.shown.insert(appearance);
            if self.is_hidden_stream(appearance) {
                self.hidden_looks.insert(appearance);
            } else {
                self.stream(appearance, &mut Vec::new(), 0)?;
            }
        }
        if !is_hidden {
            // The icons of a button.
            reach(file, annotation.get("MK").into_iter(), &mut self.shown);
        }
        Ok(is_hidden)
    }

    /// Looks at what no page draws but something can still come to draw: the
    /// streams with names of their own, the Forms that have theirs from where
    /// they are listed, the XObjects of hidden layers, and the glyphs of Type3
    /// fonts.
    pub(super) fn others(&mut self, pages: &'a [PageInfo]) -> PdfResult<()> {
        let file = self.file;
        // What they draw is not shown for it.
        let shown = std::mem::take(&mut self.shown);
        let mut fonts = Vec::new();
        for (object_ref, object) in &file.objects {
            let stream = match object {
                PdfObject::Value(value) => {
                    type3_fonts(file, value, &mut fonts);
                    continue;
                }
                PdfObject::Stream(stream) => stream,
            };
            for value in stream.dict.values() {
                type3_fonts(file, value, &mut fonts);
            }
            if self.is_hidden(&stream.dict) {
                self.hide(*object_ref, &mut Vec::new(), 0)?;
                continue;
            }
            let own = form_resources(file, &stream.dict).ok().flatten();
            if own.is_some_and(|own| self.are_named_in(&[own]))
                && !self.streams.contains_key(object_ref)
            {
                self.stream(*object_ref, &mut Vec::new(), 0)?;
            }
        }
        let mut lists: Vec<&'a PdfDictionary> = pages.iter().map(|page| &*page.resources).collect();
        lists.extend(file.objects.values().filter_map(|object| match object {
            PdfObject::Stream(stream) => form_resources(file, &stream.dict).ok().flatten(),
            PdfObject::Value(_) => None,
        }));
        let mut seen = BTreeSet::new();
        for resources in lists {
            if !self.are_named_in(&[resources]) {
                continue;
            }
            let names = resolved(file, resources, "XObject").and_then(PdfValue::as_dictionary);
            let Some(names) = names.filter(|names| {
                // One list can be in many dictionaries, with other layers.
                let layers = resolved(file, resources, "Properties");
                let layers = layers.map(|layers| std::ptr::from_ref(layers).addr());
                seen.insert((address(names), layers))
            }) else {
                continue;
            };
            for listed in names.values().filter_map(as_reference) {
                if self.is_form(listed)
                    && !self.streams.contains_key(&listed)
                    && !self.hidden.contains(&listed)
                {
                    self.stream(listed, &mut vec![resources], 0)?;
                }
            }
        }
        for font in fonts {
            self.glyphs(font, &mut Vec::new(), 0)?;
        }
        self.shown = shown;
        Ok(())
    }

    /// Notes what a page outside the page tree can draw.
    pub(super) fn other_page(&mut self, page: &PdfDictionary) {
        let file = self.file;
        let parts = ["Contents", "Resources"].iter();
        reach(
            file,
            parts.filter_map(|key| page.get(*key)),
            &mut self.unread,
        );
        let annotations = resolved(file, page, "Annots").and_then(PdfValue::as_array);
        for annotation in annotations.into_iter().flatten() {
            if let Ok(annotation) = file.resolve_dict(annotation) {
                let looks = ["AP", "MK"].iter().filter_map(|key| annotation.get(*key));
                reach(file, looks, &mut self.unread);
            }
        }
    }

    /// What only hidden content uses, and whether some of the rest is only
    /// kept for content that cannot be read.
    pub(super) fn only_hidden(&self) -> (BTreeSet<ObjectRef>, bool) {
        let left = self.hidden.difference(&self.shown);
        // Nothing can come to draw an XObject of a hidden layer.
        let (kept, gone) = left
            .partition(|object| self.unread.contains(object) && !self.is_hidden_stream(**object));
        let kept: BTreeSet<ObjectRef> = kept;
        (gone, !kept.is_empty())
    }

    /// Whether `dict`, of an XObject or annotation, belongs to a hidden layer.
    fn is_hidden(&self, dict: &PdfDictionary) -> bool {
        let layer = dict.get("OC");
        layer.is_some_and(|layer| self.layers.hide(self.file, layer))
    }

    fn is_hidden_stream(&self, object_ref: ObjectRef) -> bool {
        matches!(self.file.objects.get(&object_ref),
            Some(PdfObject::Stream(stream)) if self.is_hidden(&stream.dict))
    }

    /// Whether some of the names in reach are of layers that matter.
    fn are_named_in(&self, scopes: &[&PdfDictionary]) -> bool {
        scopes.iter().any(|resources| {
            let lists = resolved(self.file, resources, "Properties");
            let lists = lists.and_then(PdfValue::as_dictionary);
            lists.is_some_and(|lists| {
                let mut named = self.named.borrow_mut();
                *named.entry(address(lists)).or_insert_with(|| {
                    let mut lists = lists.values();
                    lists.any(|list| self.layers.decide_on(self.file, list))
                })
            })
        })
    }

    /// Content that cannot be read can draw whatever it has a name for.
    fn may_use_all(&mut self, scopes: &[&PdfDictionary]) {
        for resources in scopes {
            reach(self.file, resources.values(), &mut self.unread);
        }
    }

    /// The entry of a resource, from the innermost scope that has one with
    /// something behind it.
    fn resource(&self, scopes: &Scopes<'a>, category: &str, name: &str) -> Option<&'a PdfValue> {
        let file = self.file;
        scopes.iter().rev().find_map(|resources| {
            let entry = file
                .resolve_dict(resources.get(category)?)
                .ok()?
                .get(name)?;
            let is_there = match entry {
                PdfValue::Reference(target) => !matches!(
                    file.objects.get(target),
                    None | Some(PdfObject::Value(PdfValue::Null))
                ),
                PdfValue::Null => false,
                _ => true,
            };
            is_there.then_some(entry)
        })
    }

    /// What `step` uses by a name.
    fn named(&self, scopes: &Scopes<'a>, step: &Step) -> Named {
        let file = self.file;
        let mut named = Named::default();
        let stream_of = |value: &PdfValue| {
            let at = as_reference(value)?;
            matches!(file.objects.get(&at), Some(PdfObject::Stream(_))).then_some(at)
        };
        match step {
            Step::Draw(name) => {
                let entry = self.resource(scopes, "XObject", name);
                let Some(drawn) = entry.and_then(stream_of) else {
                    return named;
                };
                named.objects.push(drawn);
                if self.is_form(drawn) {
                    named.stream = Some(drawn);
                } else {
                    named.objects.extend(image_parts(file, drawn));
                }
            }
            Step::Color {
                pattern: Some(name),
                ..
            } => {
                let entry = self.resource(scopes, "Pattern", name);
                named.objects.extend(entry.and_then(as_reference));
                named.stream = entry.and_then(stream_of);
            }
            Step::State(name) => {
                let entry = self.resource(scopes, "ExtGState", name);
                named.objects.extend(entry.and_then(as_reference));
                let mask = self.mask(entry).and_then(PdfValue::as_dictionary);
                named.stream = mask.and_then(|mask| stream_of(mask.get("G")?));
                named.objects.extend(named.stream);
            }
            _ => {}
        }
        named
    }

    /// The `/SMask` of a graphics state dictionary, `/None` included.
    fn mask(&self, state: Option<&'a PdfValue>) -> Option<&'a PdfValue> {
        resolved(self.file, self.file.resolve_dict(state?).ok()?, "SMask")
    }

    fn about(&self, scopes: &Scopes<'a>, step: &Step) -> Use {
        let named = self.named(scopes, step);
        let image = named.objects.first();
        let image = image.and_then(|image| match self.file.objects.get(image) {
            Some(PdfObject::Stream(image)) => resolved(self.file, &image.dict, "ImageMask"),
            _ => None,
        });
        Use {
            is_stream: named.stream.is_some(),
            is_stencil: matches!(image, Some(PdfValue::Bool(true))),
            sets_mask: matches!(step, Step::State(name)
                if self.mask(self.resource(scopes, "ExtGState", name)).is_some()),
        }
    }

    fn is_form(&self, object_ref: ObjectRef) -> bool {
        matches!(self.file.objects.get(&object_ref), Some(PdfObject::Stream(stream))
            if resolved(self.file, &stream.dict, "Subtype").and_then(PdfValue::as_name)
                == Some("Form"))
    }

    /// The Type3 font that `step` selects.
    fn type3(&self, scopes: &Scopes<'a>, step: &Step) -> Option<&'a PdfDictionary> {
        let file = self.file;
        let font = match step {
            Step::Font(name) => self.resource(scopes, "Font", name)?,
            Step::State(name) => {
                let state = self.resource(scopes, "ExtGState", name)?;
                let font = resolved(file, file.resolve_dict(state).ok()?, "Font")?;
                font.as_array()?.first()?
            }
            _ => return None,
        };
        let font = file.resolve_dict(font).ok()?;
        is_type3(file, font).then_some(font)
    }

    /// What becomes of each operation, or nothing when all of them stay.
    fn fates(&self, content: &Steps, scopes: &Scopes<'a>, depth: usize) -> PdfResult<Vec<Fate>> {
        let mut fates = Vec::new();
        let mut set = |from: usize, to: usize, fate: Fate| {
            fates.resize(content.count, Fate::Stays);
            fates[from..=to].fill(fate);
        };
        let mut open = Vec::new();
        // Where the hidden mark begins that is open. A mark in it goes with
        // it, and cannot show anything again.
        let mut hidden = None;
        for (index, step) in &content.steps {
            match step {
                Step::Layer(_) | Step::Mark => {
                    let mut fate = Fate::Stays;
                    if let (Step::Layer(name), None) = (step, hidden) {
                        fate = self.layer(scopes, name)?;
                    }
                    match fate {
                        Fate::Hidden => hidden = Some(*index),
                        Fate::Unbound => set(*index, *index, fate),
                        _ => {}
                    }
                    open.push(fate);
                }
                Step::End => match (open.pop(), hidden) {
                    (Some(Fate::Hidden), Some(from)) => {
                        set(from, *index, Fate::Hidden);
                        hidden = None;
                    }
                    (Some(Fate::Unbound), _) => set(*index, *index, Fate::Unbound),
                    _ => {}
                },
                Step::Draw(_) if hidden.is_none() => {
                    let drawn = self.named(scopes, step).objects;
                    if drawn
                        .first()
                        .is_some_and(|drawn| self.is_hidden_stream(*drawn))
                    {
                        set(*index, *index, Fate::Hidden);
                    }
                }
                _ => {}
            }
        }
        if let Some(from) = hidden {
            if depth > 0 {
                return Err(PdfError::Unsupported(
                    "a hidden layer begins in a Form, pattern, mask or annotation and does not \
                     end there: viewers disagree about what it hides"
                        .to_string(),
                ));
            }
            set(from, content.count - 1, Fate::Hidden);
        }
        Ok(fates)
    }

    /// What a mark does to the content in it.
    fn layer(&self, scopes: &Scopes<'a>, name: &str) -> PdfResult<Fate> {
        let list = self.resource(scopes, "Properties", name);
        Ok(match list {
            Some(list) if self.layers.hide(self.file, list) => Fate::Hidden,
            Some(list) if self.layers.decide_on(self.file, list) => Fate::Unbound,
            // Whose names a glyph uses that has none of its own depends on
            // the viewer.
            None if self.in_glyph => return Err(layer_in_glyph()),
            _ => Fate::Stays,
        })
    }

    fn content(
        &mut self,
        content: &Steps,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<Plan<'a>> {
        let mut plan = Plan {
            fates: self.fates(content, scopes, depth)?,
            ..Plan::default()
        };
        if !plan.fates.is_empty() {
            if self.in_glyph {
                return Err(layer_in_glyph());
            }
            let about = |step: &Step| self.about(scopes, step);
            let unused = unused_settings(content, &plan.fates, depth == 0, &about)?;
            for index in unused {
                plan.fates[index] = Fate::Unused;
            }
        }
        for (index, step) in &content.steps {
            let fate = plan.fates.get(*index).copied().unwrap_or(Fate::Stays);
            let named = self.named(scopes, step);
            if fate.is_hidden() {
                self.hide_named(&named, scopes, depth)?;
            }
            // A hidden `gs` or `scn` that something visible is drawn with is
            // as good as a visible one.
            if fate == Fate::Unused || fate == Fate::Hidden && matches!(step, Step::Draw(_)) {
                continue;
            }
            self.shown.extend(&named.objects);
            if let (
                Step::Color {
                    pattern: Some(name),
                    ..
                },
                None,
            ) = (step, named.stream)
            {
                // A shading can have a graphics state.
                let pattern = self.resource(scopes, "Pattern", name);
                reach(self.file, pattern.into_iter(), &mut self.shown);
            }
            if let (Step::Draw(_), Some(drawn)) = (step, named.objects.first()) {
                plan.draws.push((*index, *drawn));
            }
            if let Some(stream) = named.stream {
                self.stream(stream, scopes, depth + 1)?;
            }
            if let Some(font) = self.type3(scopes, step) {
                self.glyphs(font, scopes, depth + 1)?;
            }
        }
        Ok(plan)
    }

    /// Looks at the procedures that draw the glyphs of a Type3 font. Nothing
    /// rewrites those, and nothing reads their text, so a layer that matters
    /// is refused in them and in whatever they draw.
    fn glyphs(
        &mut self,
        font: &'a PdfDictionary,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<()> {
        let file = self.file;
        if !self.fonts.insert((address(font), names_of(scopes))) {
            return Ok(());
        }
        let own = form_resources(file, font)?;
        scopes.extend(own);
        let was_in_glyph = std::mem::replace(&mut self.in_glyph, true);
        let glyphs = resolved(file, font, "CharProcs").and_then(PdfValue::as_dictionary);
        for glyph in glyphs.into_iter().flat_map(|glyphs| glyphs.values()) {
            if let Some(glyph) = as_reference(glyph) {
                self.stream(glyph, scopes, depth)?;
            }
        }
        self.in_glyph = was_in_glyph;
        if own.is_some() {
            scopes.pop();
        }
        Ok(())
    }

    fn stream(
        &mut self,
        stream_ref: ObjectRef,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<()> {
        let file = self.file;
        let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
            return Ok(());
        };
        // One that draws itself draws nothing the second time.
        if self.drawing.contains(&stream_ref) {
            return Ok(());
        }
        let known = self.streams.entry(stream_ref).or_default();
        let names = (names_of(scopes), self.in_glyph);
        if known.names.contains(&names) {
            return Ok(());
        }
        let is_first = known.names.is_empty();
        known.names.insert(names);
        if depth > MAX_DEPTH {
            return Err(too_much());
        }
        let own = form_resources(file, &stream.dict)?;
        scopes.extend(own);
        self.drawing.push(stream_ref);
        let plan = match self.reader.visit(stream_ref, scopes.len())? {
            // It is the same wherever it is drawn.
            Ok(content) if !content.has_names && !is_first => None,
            Ok(content) => Some(self.content(&content, scopes, depth.max(1))?),
            Err(_) if self.in_glyph => return Err(layer_in_glyph()),
            Err(error) if self.are_named_in(scopes) => return Err(error),
            Err(_) => {
                self.may_use_all(scopes);
                Some(Plan::default())
            }
        };
        self.drawing.pop();
        let resources = scopes.last().copied();
        if own.is_some() {
            scopes.pop();
        }
        let Some(plan) = plan else {
            return Ok(());
        };
        let known = self.streams.entry(stream_ref).or_default();
        if is_first {
            (known.fates, known.draws) = (plan.fates, plan.draws);
            known.resources = resources;
        } else if known.fates != plan.fates {
            return Err(PdfError::Unsupported(
                "a Form without names of its own is drawn where its layer is hidden and where \
                 it is shown"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn hide_named(
        &mut self,
        named: &Named,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<()> {
        self.hidden.extend(&named.objects);
        match named.stream {
            Some(stream) => self.hide(stream, scopes, depth + 1),
            None => Ok(()),
        }
    }

    /// Notes a stream that hidden content draws and everything it draws.
    fn hide(
        &mut self,
        stream_ref: ObjectRef,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<()> {
        let file = self.file;
        let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
            return Ok(());
        };
        self.hidden.insert(stream_ref);
        // A pattern and an appearance have no subtype that says so.
        let subtype = resolved(file, &stream.dict, "Subtype").and_then(PdfValue::as_name);
        if subtype == Some("Image") {
            self.hidden.extend(image_parts(file, stream_ref));
            return Ok(());
        }
        if !self.hidden_visits.insert((stream_ref, names_of(scopes))) {
            return Ok(());
        }
        if depth > MAX_DEPTH {
            return Err(too_much());
        }
        let own = form_resources(file, &stream.dict).ok().flatten();
        scopes.extend(own);
        match self.reader.visit(stream_ref, scopes.len())? {
            Ok(content) => {
                for (_, step) in content.steps.iter().filter(|(_, step)| step.has_name()) {
                    let named = self.named(scopes, step);
                    self.hide_named(&named, scopes, depth)?;
                }
            }
            // It can draw all it has names for.
            Err(_) => {
                for key in ["XObject", "Pattern", "ExtGState"] {
                    let list = own.and_then(|own| resolved(file, own, key)?.as_dictionary());
                    let entries = list.into_iter().flat_map(|list| list.values());
                    self.hidden.extend(entries.filter_map(as_reference));
                }
            }
        }
        if own.is_some() {
            scopes.pop();
        }
        Ok(())
    }

    /// Whether hidden content draws `glyph` of a page with this `plan`.
    pub(super) fn hides_glyph(&self, plan: &Plan<'_>, glyph: &Glyph) -> bool {
        let mut plan = plan;
        for index in glyph.invocation.iter() {
            if plan.hides(*index) {
                return true;
            }
            let at = plan.draws.partition_point(|(at, _)| at < index);
            let form = plan.draws.get(at).filter(|(at, _)| at == index);
            match form.and_then(|(_, form)| self.streams.get(form)) {
                Some(form) => plan = form,
                None => return false,
            }
        }
        plan.hides(glyph.operation_index)
    }

    /// The changed streams that a page draws through its Forms.
    pub(super) fn changed_forms(&self, plan: &Plan<'_>) -> BTreeSet<ObjectRef> {
        let mut met = BTreeSet::new();
        let mut queue: Vec<ObjectRef> = plan.draws.iter().map(|(_, drawn)| *drawn).collect();
        while let Some(form) = queue.pop() {
            let Some(plan) = self.streams.get(&form) else {
                continue;
            };
            if met.insert(form) {
                queue.extend(plan.draws.iter().map(|(_, drawn)| *drawn));
            }
        }
        met.retain(|form| !self.streams[form].fates.is_empty());
        met
    }
}

fn address(dict: &PdfDictionary) -> usize {
    std::ptr::from_ref(dict).addr()
}

/// The same names mean the same however often a dictionary is around it.
fn names_of(scopes: &Scopes<'_>) -> Vec<usize> {
    let mut names: Vec<usize> = Vec::new();
    for resources in scopes.iter().rev() {
        let at = address(resources);
        if !names.contains(&at) {
            names.push(at);
        }
    }
    names
}

fn layer_in_glyph() -> PdfError {
    PdfError::Unsupported(
        "a Type3 font with Optional Content in its glyphs or with glyphs that cannot be read, in \
         a document with hidden layers"
            .to_string(),
    )
}

fn is_type3(file: &PdfFile, dict: &PdfDictionary) -> bool {
    resolved(file, dict, "Subtype").and_then(PdfValue::as_name) == Some("Type3")
}

/// Finds the Type3 fonts in `value`, which need not be objects of their own.
fn type3_fonts<'a>(file: &PdfFile, value: &'a PdfValue, found: &mut Vec<&'a PdfDictionary>) {
    match value {
        PdfValue::Array(items) => {
            for item in items {
                type3_fonts(file, item, found);
            }
        }
        PdfValue::Dictionary(dict) => {
            if is_type3(file, dict) {
                found.push(dict);
            }
            for value in dict.values() {
                type3_fonts(file, value, found);
            }
        }
        _ => {}
    }
}
