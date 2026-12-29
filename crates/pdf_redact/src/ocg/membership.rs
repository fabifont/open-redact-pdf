//! Which layers a document hides, and what that makes of the content that
//! names them.

use std::collections::BTreeSet;

use super::{optional_content, resolved};
use crate::objects::LeadingTo;
use pdf_objects::limits::spend;
use pdf_objects::{ObjectRef, PageInfo, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// How many steps a visibility expression may take. Its arrays can be shared,
/// so a short one can be endless.
const MAX_STEPS: usize = 1 << 9;
const MAX_DEPTH: usize = 32;

/// The layers a document hides when it is opened.
///
/// Viewers do not agree on what the screen shows. All go by the default
/// configuration. A group whose `/Usage` has `/ViewState /OFF` is hidden by
/// pdf.js always, by others when `/AS` asks for it (8.11.4.4), and by poppler
/// and Ghostscript never. Content counts as hidden when one of the two
/// readings hides it, because then a reader may not have seen it. What only
/// a printer leaves out is seen, and can be targeted.
#[derive(Default)]
pub(crate) struct Layers {
    /// The groups the default configuration turns off.
    off: BTreeSet<ObjectRef>,
    /// Those and the ones their `/Usage` hides on the screen.
    off_on_screen: BTreeSet<ObjectRef>,
    /// Some membership dictionary hides content though no group is off.
    has_hiding_membership: bool,
    /// What leads to one of `off_on_screen`, in the file they are from.
    leading: LeadingTo,
}

impl Layers {
    pub(crate) fn hidden_in(file: &PdfFile) -> Self {
        let mut layers = Self::default();
        let Some(properties) = optional_content(file) else {
            return layers;
        };
        let refs = |dict: &PdfDictionary, key: &str| -> BTreeSet<ObjectRef> {
            let entries = resolved(file, dict, key).and_then(PdfValue::as_array);
            let entries = entries.into_iter().flatten();
            entries.filter_map(as_reference).collect()
        };
        let groups = refs(properties, "OCGs");
        let has_groups = !groups.is_empty();
        if let Some(config) = resolved(file, properties, "D").and_then(PdfValue::as_dictionary) {
            let base_state = resolved(file, config, "BaseState").and_then(PdfValue::as_name);
            // `/Unchanged` leaves the states to whoever opened the document
            // before, which nobody did.
            if matches!(base_state, Some("OFF" | "Unchanged")) {
                layers.off.clone_from(&groups);
                for group in refs(config, "ON") {
                    layers.off.remove(&group);
                }
            }
            // Last, so that it wins over `/ON`.
            layers.off.extend(refs(config, "OFF"));
        }
        layers.off_on_screen.clone_from(&layers.off);
        layers
            .off_on_screen
            .extend(groups.into_iter().filter(|group| {
                let view = file.get_dictionary(*group).ok();
                let view = view.and_then(|group| resolved(file, group, "Usage")?.as_dictionary());
                let view = view.and_then(|usage| resolved(file, usage, "View")?.as_dictionary());
                let state = view.and_then(|view| resolved(file, view, "ViewState")?.as_name());
                state == Some("OFF")
            }));
        // Without a group, viewers do not look at marks at all.
        layers.has_hiding_membership = has_groups
            && each_membership(file, &mut |dict| {
                hides(file, dict, &layers.off) || hides(file, dict, &layers.off_on_screen)
            });
        if !layers.has_hiding_membership {
            layers.leading = LeadingTo::new(file, layers.off_on_screen.iter().copied());
        }
        layers
    }

    /// Whether there is anything to refuse or to take out.
    pub(crate) fn hide_something(&self) -> bool {
        !self.off_on_screen.is_empty() || self.has_hiding_membership
    }

    /// Whether `values`, from the file the layers are from, lead to a layer
    /// that hides something.
    pub(crate) fn are_reached_from<'v>(&self, values: impl Iterator<Item = &'v PdfValue>) -> bool {
        self.has_hiding_membership || self.leading.is_reached_from(values)
    }

    /// The same for a page, which has to be there as long as the layers are.
    pub(crate) fn are_reached_from_page(&self, page: &PageInfo) -> bool {
        self.has_hiding_membership || self.leading.is_reached_from_page(page)
    }

    pub(super) fn groups(&self) -> &BTreeSet<ObjectRef> {
        &self.off_on_screen
    }

    /// Whether content is hidden that `value` stands for: the property list
    /// of an `/OC` mark, or the `/OC` entry of an XObject or annotation.
    pub(crate) fn hide(&self, file: &PdfFile, value: &PdfValue) -> bool {
        is_off(file, value, &self.off) || is_off(file, value, &self.off_on_screen)
    }

    /// Whether the content is hidden, or would be if all layers were shown.
    /// Then it cannot go on naming what it names.
    pub(crate) fn decide_on(&self, file: &PdfFile, value: &PdfValue) -> bool {
        self.hide(file, value) || is_off(file, value, &BTreeSet::new())
    }
}

/// Whether the content of `value` is hidden while the groups `off` are off.
fn is_off(file: &PdfFile, value: &PdfValue, off: &BTreeSet<ObjectRef>) -> bool {
    if as_reference(value).is_some_and(|group| off.contains(&group)) {
        return true;
    }
    let Ok(Some(dict)) = file.resolve(value).map(PdfValue::as_dictionary) else {
        return false;
    };
    hides(file, dict, off)
}

fn hides(file: &PdfFile, dict: &PdfDictionary, off: &BTreeSet<ObjectRef>) -> bool {
    is_membership(file, dict) && !shows(file, dict, off)
}

pub(super) fn as_reference(value: &PdfValue) -> Option<ObjectRef> {
    match value {
        PdfValue::Reference(object_ref) => Some(*object_ref),
        _ => None,
    }
}

fn is_membership(file: &PdfFile, dict: &PdfDictionary) -> bool {
    resolved(file, dict, "Type").and_then(PdfValue::as_name) == Some("OCMD")
}

/// Whether a membership dictionary shows its content while the groups `off`
/// are off (8.11.2.2). `/VE` counts before `/OCGs` and `/P`.
///
/// One without groups has no effect by the standard. poppler and pdf.js hide
/// its content unless `/P` is `/AllOn` or `/AllOff`, so it counts as hidden.
fn shows(file: &PdfFile, dict: &PdfDictionary, off: &BTreeSet<ObjectRef>) -> bool {
    if let Some(expression @ PdfValue::Array(_)) = resolved(file, dict, "VE") {
        return evaluate(file, expression, off, 0, &mut 0).unwrap_or(false);
    }
    let groups: Vec<ObjectRef> = match (dict.get("OCGs"), resolved(file, dict, "OCGs")) {
        (_, Some(PdfValue::Array(groups))) => groups.iter().filter_map(as_reference).collect(),
        (Some(group), Some(PdfValue::Dictionary(_))) => as_reference(group).into_iter().collect(),
        _ => Vec::new(),
    };
    // Any number of marks can name a membership with any number of groups.
    if !spend(groups.len()) {
        return false;
    }
    // Null, or gone from the file: the entry counts as if it were not there.
    let exists = |group: &ObjectRef| matches!(file.get_value(*group), Ok(PdfValue::Dictionary(_)));
    let mut are_on = groups
        .iter()
        .filter(|group| exists(group))
        .map(|group| !off.contains(group));
    match resolved(file, dict, "P").and_then(PdfValue::as_name) {
        Some("AllOn") => are_on.all(|on| on),
        Some("AnyOff") => are_on.any(|on| !on),
        Some("AllOff") => are_on.all(|on| !on),
        _ => are_on.any(|on| on),
    }
}

/// `None` for an expression that takes too long. That one hides its content:
/// it is nothing a reader can be said to have seen.
fn evaluate(
    file: &PdfFile,
    value: &PdfValue,
    off: &BTreeSet<ObjectRef>,
    depth: usize,
    steps: &mut usize,
) -> Option<bool> {
    *steps += 1;
    if depth > MAX_DEPTH || *steps > MAX_STEPS || !spend(1) {
        return None;
    }
    let Ok(PdfValue::Array(items)) = file.resolve(value) else {
        return Some(as_reference(value).is_none_or(|group| !off.contains(&group)));
    };
    let [operator, operands @ ..] = &items[..] else {
        return Some(true);
    };
    if operands.is_empty() {
        return Some(true);
    }
    let mut operands = operands
        .iter()
        .map(|operand| evaluate(file, operand, off, depth + 1, steps));
    match file.resolve(operator).ok().and_then(PdfValue::as_name) {
        Some("Not") => operands.next().unwrap_or(Some(true)).map(|on| !on),
        Some("Or") => operands.try_fold(false, |any, on| Some(any || on?)),
        _ => operands.try_fold(true, |all, on| Some(all && on?)),
    }
}

/// Asks `visit` about the membership dictionaries of the file until it says
/// yes, and returns whether it did.
fn each_membership(file: &PdfFile, visit: &mut dyn FnMut(&PdfDictionary) -> bool) -> bool {
    fn walk(
        file: &PdfFile,
        value: &PdfValue,
        visit: &mut dyn FnMut(&PdfDictionary) -> bool,
    ) -> bool {
        match value {
            PdfValue::Array(items) => items.iter().any(|item| walk(file, item, visit)),
            PdfValue::Dictionary(entries) => in_dictionary(file, entries, visit),
            _ => false,
        }
    }
    fn in_dictionary(
        file: &PdfFile,
        entries: &PdfDictionary,
        visit: &mut dyn FnMut(&PdfDictionary) -> bool,
    ) -> bool {
        (is_membership(file, entries) && visit(entries))
            || entries.values().any(|entry| walk(file, entry, visit))
    }
    file.objects.values().any(|object| match object {
        PdfObject::Value(value) => walk(file, value, visit),
        PdfObject::Stream(stream) => in_dictionary(file, &stream.dict, visit),
    })
}
