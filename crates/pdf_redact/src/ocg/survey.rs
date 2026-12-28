//! What the hidden layers of a document cover: every content stream that is
//! drawn is looked at once, before anything is changed.

use std::collections::{BTreeMap, BTreeSet};

use super::membership::{Layers, as_reference};
use super::resolved;
use crate::content::drawn_stream;
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue,
    decode_stream,
};
use pdf_text::{Glyph, form_resources};

/// Forms in Forms, and masks and patterns in them.
const MAX_DEPTH: usize = 32;

/// How many streams are looked at, each once for every set of names it is
/// drawn with.
const MAX_VISITS: usize = 1 << 14;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    Stays,
    /// In a hidden layer, its marks included, or a `Do` of a hidden XObject.
    Hidden,
    /// The mark of content that is shown because a layer is hidden. The
    /// content stays and is not bound to that any more.
    Unbound,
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
    names: Vec<Vec<usize>>,
}

impl Plan<'_> {
    pub(super) fn hides(&self, index: usize) -> bool {
        self.fates.get(index) == Some(&Fate::Hidden)
    }
}

pub(super) struct Survey<'a> {
    file: &'a PdfFile,
    layers: &'a Layers,
    /// Forms, patterns, the groups of masks, and appearances of annotations.
    pub(super) streams: BTreeMap<ObjectRef, Plan<'a>>,
    visits: usize,
    /// The streams around the one that is looked at.
    drawing: Vec<ObjectRef>,
    /// What hidden content draws, with the page and name.
    pub(super) hidden_draws: Vec<(ObjectRef, usize, String)>,
    /// What is drawn anywhere else.
    pub(super) shown_draws: BTreeSet<ObjectRef>,
    page_index: usize,
}

type Scopes<'a> = Vec<&'a PdfDictionary>;

impl<'a> Survey<'a> {
    pub(super) fn new(file: &'a PdfFile, layers: &'a Layers) -> Self {
        Self {
            file,
            layers,
            streams: BTreeMap::new(),
            visits: 0,
            drawing: Vec::new(),
            hidden_draws: Vec::new(),
            shown_draws: BTreeSet::new(),
            page_index: 0,
        }
    }

    pub(super) fn page(&mut self, page_index: usize, page: &'a PageInfo) -> PdfResult<Plan<'a>> {
        self.page_index = page_index;
        let mut scopes: Scopes<'a> = vec![&page.resources];
        match parse_page_contents(self.file, page) {
            Ok(content) => self.content(&content.operations, &mut scopes, 0),
            Err(error) if self.are_named_in(&scopes) => Err(error),
            // Nothing hides any of it, and it need not have a target.
            Err(_) => Ok(Plan::default()),
        }
    }

    /// Looks at the appearances of an annotation. Whether it is hidden as a
    /// whole is the answer.
    pub(super) fn annotation(&mut self, annotation: &'a PdfDictionary) -> PdfResult<bool> {
        let file = self.file;
        if self.is_hidden(annotation) {
            return Ok(true);
        }
        let mut appearances = Vec::new();
        let states = resolved(file, annotation, "AP").and_then(PdfValue::as_dictionary);
        for state in states.into_iter().flat_map(|states| states.values()) {
            match file.resolve(state) {
                Ok(PdfValue::Dictionary(states)) => {
                    appearances.extend(states.values().filter_map(as_reference));
                }
                // A stream has no value.
                _ => appearances.extend(as_reference(state)),
            }
        }
        for appearance in &appearances {
            if let Some(PdfObject::Stream(stream)) = file.objects.get(appearance) {
                if self.is_hidden(&stream.dict) {
                    return Ok(true);
                }
            }
        }
        for appearance in appearances {
            self.shown_draws.insert(appearance);
            self.stream(appearance, &mut Vec::new(), 0)?;
        }
        Ok(false)
    }

    /// Looks at the streams that no page draws but that have names of their
    /// own: something can still come to draw them.
    pub(super) fn others(&mut self) -> PdfResult<()> {
        // What they draw is not shown for it.
        let shown = std::mem::take(&mut self.shown_draws);
        for (object_ref, object) in &self.file.objects {
            let PdfObject::Stream(stream) = object else {
                continue;
            };
            let own = form_resources(self.file, &stream.dict).ok().flatten();
            if own.is_some_and(|own| self.are_named_in(&[own]))
                && !self.streams.contains_key(object_ref)
            {
                self.stream(*object_ref, &mut Vec::new(), 0)?;
            }
        }
        self.shown_draws = shown;
        Ok(())
    }

    /// Whether `dict`, of an XObject or annotation, belongs to a hidden layer.
    pub(super) fn is_hidden(&self, dict: &PdfDictionary) -> bool {
        let layer = dict.get("OC");
        layer.is_some_and(|layer| self.layers.hide(self.file, layer))
    }

    /// Whether some of the names in reach are of layers that matter.
    fn are_named_in(&self, scopes: &[&PdfDictionary]) -> bool {
        scopes.iter().any(|resources| {
            let lists = resolved(self.file, resources, "Properties");
            let lists = lists.and_then(PdfValue::as_dictionary);
            lists.is_some_and(|lists| {
                let mut lists = lists.values();
                lists.any(|list| self.layers.decide_on(self.file, list))
            })
        })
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

    /// What a mark does to the content in it.
    fn mark(&self, operation: &Operation, scopes: &Scopes<'a>) -> Fate {
        let [PdfValue::Name(tag), PdfValue::Name(name)] = &operation.operands[..] else {
            return Fate::Stays;
        };
        let list = (tag == "OC").then(|| self.resource(scopes, "Properties", name));
        match list.flatten() {
            Some(list) if self.layers.hide(self.file, list) => Fate::Hidden,
            Some(list) if self.layers.decide_on(self.file, list) => Fate::Unbound,
            _ => Fate::Stays,
        }
    }

    fn content(
        &mut self,
        operations: &[Operation],
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<Plan<'a>> {
        let mut plan = Plan::default();
        let mut fates = Vec::with_capacity(operations.len());
        let mut open = Vec::new();
        let mut inside = false;
        for (index, operation) in operations.iter().enumerate() {
            let was_inside = inside;
            let mut fate = Fate::Stays;
            let mut draws = None;
            match operation.operator.as_str() {
                // A mark in a hidden one goes with it, and cannot show
                // anything again.
                "BMC" | "BDC" => {
                    if !inside && operation.operator == "BDC" {
                        fate = self.mark(operation, scopes);
                    }
                    open.push(fate);
                    inside |= fate == Fate::Hidden;
                }
                "EMC" => {
                    fate = open.pop().unwrap_or(Fate::Stays);
                    inside &= fate != Fate::Hidden;
                }
                "Do" => {
                    let name = operation.operands.first().and_then(PdfValue::as_name);
                    let entry = name.and_then(|name| self.resource(scopes, "XObject", name));
                    draws = entry.and_then(as_reference);
                    let object = draws.and_then(|drawn| self.file.objects.get(&drawn));
                    if let Some(PdfObject::Stream(stream)) = object {
                        if self.is_hidden(&stream.dict) {
                            fate = Fate::Hidden;
                        }
                    }
                    if let (Some(drawn), true) = (draws, inside || fate == Fate::Hidden) {
                        let name = name.unwrap_or_default().to_string();
                        self.hidden_draws.push((drawn, self.page_index, name));
                    }
                }
                _ => {}
            }
            if was_inside || inside {
                fate = Fate::Hidden;
            }
            fates.push(fate);
            // Whatever a hidden `gs` or `scn` sets stays set.
            if operation.operator == "Do" {
                if fate == Fate::Hidden {
                    continue;
                }
                self.shown_draws.extend(draws);
                plan.draws.extend(draws.map(|drawn| (index, drawn)));
            }
            if let Some(drawn) = drawn_stream(self.file, operation, scopes) {
                self.stream(drawn, scopes, depth + 1)?;
            }
        }
        if inside && depth > 0 {
            return Err(PdfError::Unsupported(
                "a hidden layer begins in a Form, pattern, mask or annotation and does not end \
                 there: viewers disagree about what it hides"
                    .to_string(),
            ));
        }
        if fates.iter().any(|fate| *fate != Fate::Stays) {
            plan.fates = fates;
        }
        Ok(plan)
    }

    fn stream(
        &mut self,
        stream_ref: ObjectRef,
        scopes: &mut Scopes<'a>,
        depth: usize,
    ) -> PdfResult<()> {
        // One that draws itself draws nothing the second time.
        if self.drawing.contains(&stream_ref) {
            return Ok(());
        }
        // The same names mean the same however often a dictionary is around it.
        let mut names: Vec<usize> = Vec::new();
        for resources in scopes.iter().rev() {
            let at = std::ptr::from_ref::<PdfDictionary>(resources).addr();
            if !names.contains(&at) {
                names.push(at);
            }
        }
        let known = self.streams.entry(stream_ref).or_default();
        if known.names.contains(&names) {
            return Ok(());
        }
        let is_first = known.names.is_empty();
        known.names.push(names);
        self.visits += 1;
        if depth > MAX_DEPTH || self.visits > MAX_VISITS {
            return Err(PdfError::Unsupported(
                "the Forms, masks and patterns of the document draw each other too often to \
                 look for hidden layers in them"
                    .to_string(),
            ));
        }
        let file = self.file;
        let Some(PdfObject::Stream(stream)) = file.objects.get(&stream_ref) else {
            return Ok(());
        };
        let own = form_resources(file, &stream.dict)?;
        scopes.extend(own);
        self.drawing.push(stream_ref);
        let content = decode_stream(stream).and_then(|data| parse_content_stream(&data));
        let plan = match content {
            Ok(content) => self.content(&content.operations, scopes, depth.max(1)),
            Err(error) if self.are_named_in(scopes) => Err(error),
            Err(_) => Ok(Plan::default()),
        };
        self.drawing.pop();
        let resources = scopes.last().copied();
        if own.is_some() {
            scopes.pop();
        }
        let plan = plan?;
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
