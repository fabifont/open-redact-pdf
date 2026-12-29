//! Marked content (ISO 32000-1 14.6) whose content an apply changed.
//!
//! The streams are compared before and after the page's steps, so it does
//! not matter which step took something out: a glyph, a path, an image, or
//! anything inside a Form that is drawn there.

use std::collections::{BTreeMap, BTreeSet};

use super::removed_text::RemovedText;
use super::{REPLACEMENT_TEXT, detach};
use crate::borrowed_names::{BorrowedNames, Named};
use crate::needles::{Needles, is_layer};
use pdf_content::Operation;
use pdf_graphics::set_of;
use pdf_objects::limits::{Limit, charge, dictionary_memory, spend};
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfValue};

/// What the apply changed in the marked content of one stream.
#[derive(Default)]
pub(crate) struct ChangedStream {
    /// Whether anything at all is different, marked or not.
    pub(super) changed: bool,
    /// The `/MCID`s of the changed marked content.
    pub(super) mcids: BTreeSet<usize>,
    /// Every `/MCID` the stream uses.
    pub(super) defined: BTreeSet<usize>,
    /// The named property lists with replacement text that the stream used and
    /// does not use any more. Others can share those.
    pub(super) dropped_lists: PdfDictionary,
}

/// Compares `before` with `after` and takes the replacement text out of the
/// property lists of the marked content that changed, in `after` and in
/// `resources`. Says whether it edited `after` or `resources`.
///
/// `draws_the_same` answers for a `Do` whether what it draws now, by its new
/// name, is what it drew by its old one. `in_reach` are the resources that
/// lead to the Forms which can use the lists as well.
#[allow(clippy::too_many_arguments)]
pub(super) fn clean_stream(
    file: &PdfFile,
    before: &[Operation],
    after: &mut [Operation],
    resources: &mut PdfDictionary,
    draws_the_same: &dyn Fn(&str, &str) -> bool,
    removed_text: &RemovedText,
    needles: &Needles,
    borrowed: &BorrowedNames,
    in_reach: &[&PdfDictionary],
    detached: &mut Vec<PdfValue>,
) -> (ChangedStream, bool) {
    let (changed, marks) = changed_marks(before, after, draws_the_same);
    let lists = named_lists(file, resources);
    let of_marks = |indices: &mut dyn Iterator<Item = usize>| {
        indices
            .filter_map(|index| {
                let list = property_list(file, &lists, &after[index])?;
                as_mcid(file.resolve(list.get("MCID")?).ok()?)
            })
            .collect()
    };
    let mut result = ChangedStream {
        changed,
        mcids: of_marks(&mut marks.iter().copied()),
        defined: of_marks(&mut (0..after.len()).filter(|index| after[*index].operator == "BDC")),
        dropped_lists: PdfDictionary::new(),
    };
    let mut speaking = set_of(marks.iter().copied());
    if changed {
        // Nothing says what an empty mark stood for but its own text.
        let quotes = |index: usize| {
            spoken_list(file, &lists, &after[index]).is_some_and(|list| {
                let mut texts = REPLACEMENT_TEXT.iter().filter_map(|key| list.get(*key));
                texts.any(|text| removed_text.is_quoted_by_value(file, text))
            })
        };
        let empty = empty_marks(after).into_iter();
        let gone = empty.filter(|(index, around)| {
            around.is_some_and(|around| marks.contains(&around)) || quotes(*index)
        });
        let gone: Vec<usize> = gone.map(|(index, _)| index).collect();
        speaking.extend(gone);
    }
    // Any number of marks can use one list.
    let mut known: BTreeMap<*const PdfDictionary, bool> = BTreeMap::new();
    for (index, operation) in after.iter().enumerate() {
        if !matches!(operation.operator.as_str(), "BDC" | "DP") {
            continue;
        }
        if let Some(list) = spoken_list(file, &lists, operation) {
            let answer = known.entry(std::ptr::from_ref(list));
            if *answer.or_insert_with(|| needles.are_in_mark(file, list)) {
                speaking.insert(index);
            }
        }
    }
    let silenced = silence_marks(
        file,
        after,
        speaking,
        resources,
        removed_text,
        needles,
        detached,
    );
    let (mut dropped, is_dropped) =
        drop_unused_lists(file, after, resources, borrowed, in_reach, detached);
    let edited = silenced || is_dropped;
    // The others are for content of another page.
    let used = used_lists(before);
    dropped.retain(|name, _| used.contains(name.as_str()));
    result.dropped_lists = dropped;
    (result, edited)
}

/// The marked content of `operations` with a dropped operation in it, before
/// they are dropped: takes the replacement text out of the property lists, and
/// returns the `/MCID`s of this marked content and of all. `dropped` has one
/// entry for each operation, or none. Named lists stay in the resources.
pub(super) fn clean_dropped(
    file: &PdfFile,
    operations: &mut [Operation],
    dropped: &[bool],
    resources: &PdfDictionary,
    removed_text: &RemovedText,
    detached: &mut Vec<PdfValue>,
) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let dropped = |index: usize| dropped.get(index).copied().unwrap_or(false);
    let mut open: Vec<(usize, bool)> = Vec::new();
    let mut found = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "BMC" | "BDC" => open.push((index, dropped(index))),
            "EMC" => close(&mut open, &mut found),
            _ if dropped(index) => {
                if let Some((_, inner)) = open.last_mut() {
                    *inner = true;
                }
            }
            _ => {}
        }
    }
    while !open.is_empty() {
        close(&mut open, &mut found);
    }
    let lists = named_lists(file, resources);
    let mcid = |operation: &Operation| {
        let list = property_list(file, &lists, operation)?;
        as_mcid(file.resolve(list.get("MCID")?).ok()?)
    };
    let mcids = found
        .iter()
        .filter_map(|index| mcid(&operations[*index]))
        .collect();
    let marks = operations.iter().filter(|mark| mark.operator == "BDC");
    let defined = marks.filter_map(mcid).collect();
    let found = found.into_iter().collect();
    let needles = Needles::default();
    silence_marks(
        file,
        operations,
        found,
        resources,
        removed_text,
        &needles,
        detached,
    );
    (mcids, defined)
}

fn named_lists(file: &PdfFile, resources: &PdfDictionary) -> PdfDictionary {
    let lists = resources.get("Properties");
    let lists = lists.and_then(|value| file.resolve_dict(value).ok());
    // The call fails when it cannot be paid for, whatever this answers.
    let lists = lists.filter(|lists| spend(dictionary_memory(lists) / 32));
    lists.cloned().unwrap_or_default()
}

/// The property list of a `BDC` or `DP`, inline or by its name in `lists`.
fn property_list<'a>(
    file: &'a PdfFile,
    lists: &'a PdfDictionary,
    operation: &'a Operation,
) -> Option<&'a PdfDictionary> {
    match operation.operands.get(1)? {
        PdfValue::Dictionary(list) => Some(list),
        PdfValue::Name(name) => file.resolve_dict(lists.get(name)?).ok(),
        _ => None,
    }
}

/// The same, unless it is the layer that the content belongs to. A mark with
/// anything else in its place is in no layer any more.
fn spoken_list<'a>(
    file: &'a PdfFile,
    lists: &'a PdfDictionary,
    operation: &'a Operation,
) -> Option<&'a PdfDictionary> {
    let is_named = matches!(operation.operands.get(1), Some(PdfValue::Name(_)));
    if is_named && operation.operands[0].as_name() == Some("OC") {
        return None;
    }
    property_list(file, lists, operation)
}

/// Takes the replacement text out of the property lists of the operations
/// `indices`, and any other string in them that quotes what was removed.
fn silence_marks(
    file: &PdfFile,
    operations: &mut [Operation],
    indices: BTreeSet<usize>,
    resources: &PdfDictionary,
    removed_text: &RemovedText,
    needles: &Needles,
    detached: &mut Vec<PdfValue>,
) -> bool {
    let lists = named_lists(file, resources);
    let mut edited = false;
    for index in indices {
        let Some(list) = spoken_list(file, &lists, &operations[index]) else {
            continue; // BMC, or a layer
        };
        // Any number of marks can use one list, and each gets its own.
        if charge(Limit::Memory, dictionary_memory(list)).is_err() {
            break;
        }
        let mut list = list.clone();
        let quotes = |value: &PdfValue| {
            removed_text.is_quoted_by_value(file, value) || needles.are_in_entry(file, value)
        };
        // The name of a layer is not about the content.
        let is_layer = is_layer(file, &list);
        let quoting = list.iter().filter(|(_, value)| !is_layer && quotes(value));
        let quoting: Vec<String> = quoting.map(|(key, _)| key.clone()).collect();
        let quoting: Vec<&str> = quoting.iter().map(String::as_str).collect();
        let quoted = detach(&mut list, &quoting, detached);
        if detach(&mut list, REPLACEMENT_TEXT, detached) || quoted {
            // A list written in the content stream cannot hold a reference
            // (14.6.2).
            remove_where(&mut list, &|value| holds_reference(value));
            operations[index].operands[1] = PdfValue::Dictionary(list);
            edited = true;
        }
    }

    edited
}

/// Takes the named property lists with replacement text that no mark of
/// `operations`, the whole content the names belong to, uses any more out of
/// `resources`, and returns them, with whether any was taken out. One whose
/// name other content borrows stays, and is among those returned.
pub(super) fn drop_unused_lists(
    file: &PdfFile,
    operations: &[Operation],
    resources: &mut PdfDictionary,
    borrowed: &BorrowedNames,
    in_reach: &[&PdfDictionary],
    detached: &mut Vec<PdfValue>,
) -> (PdfDictionary, bool) {
    let mut kept = named_lists(file, resources);
    let mut dropped = PdfDictionary::new();
    let used = used_lists(operations);
    for (name, value) in &kept {
        let speaks = file.resolve_dict(value).is_ok_and(|list| {
            !is_layer(file, list) && REPLACEMENT_TEXT.iter().any(|key| list.contains_key(*key))
        });
        if speaks && !used.contains(name.as_str()) {
            dropped.insert(name.clone(), value.clone());
        }
    }
    if dropped.is_empty() {
        return (dropped, false);
    }
    let count = kept.len();
    let by_forms = borrowed.by_forms_in(file, in_reach);
    let kind = Named::Properties;
    kept.retain(|name, _| {
        !dropped.contains_key(name)
            || borrowed.has(file, kind, name)
            || borrowed.is_in(&by_forms, kind, name)
    });
    let is_dropped = kept.len() < count;
    if is_dropped {
        detached.extend(resources.insert("Properties".to_string(), PdfValue::Dictionary(kept)));
    }
    (dropped, is_dropped)
}

/// The names of the property lists that marks and points use.
fn used_lists(operations: &[Operation]) -> BTreeSet<&str> {
    let marks = operations.iter();
    let marks = marks.filter(|entry| matches!(entry.operator.as_str(), "BDC" | "DP"));
    let names = marks.filter_map(|entry| entry.operands.get(1).and_then(PdfValue::as_name));
    names.collect()
}

/// The marks with a property list that cover nothing painted: every `DP`,
/// and a `BDC` with nothing between it and its `EMC`. Each comes with the
/// mark right around it.
fn empty_marks(operations: &[Operation]) -> Vec<(usize, Option<usize>)> {
    let mut found = Vec::new();
    // Where each open mark is, and whether something is painted in it.
    let mut open: Vec<(usize, bool)> = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "BMC" | "BDC" => open.push((index, false)),
            "DP" => found.push((index, open.last().map(|(around, _)| *around))),
            "EMC" => {
                let Some((opened, painted)) = open.pop() else {
                    continue;
                };
                if let Some((_, outer)) = open.last_mut() {
                    *outer |= painted;
                }
                if !painted {
                    found.push((opened, open.last().map(|(around, _)| *around)));
                }
            }
            "Tj" | "TJ" | "'" | "\"" | "Do" | "BI" | "sh" | "S" | "s" | "f" | "F" | "f*" | "B"
            | "B*" | "b" | "b*" => {
                if let Some((_, painted)) = open.last_mut() {
                    *painted = true;
                }
            }
            _ => {}
        }
    }
    found
}

/// Whether the streams differ, and the indices in `after` of the operations
/// that open marked content with a difference in it.
fn changed_marks(
    before: &[Operation],
    after: &[Operation],
    draws_the_same: &dyn Fn(&str, &str) -> bool,
) -> (bool, Vec<usize>) {
    // A `Q` or `EMC` that ends nothing does nothing, and redact mode leaves
    // it out.
    let (stray_old, stray_new) = (stray_ends(before), stray_ends(after));
    let mut old = mark_indices(before, &stray_old);
    let new = mark_indices(after, &stray_new);
    // Redact mode closes the marks a stream leaves open. In `before` they
    // end where the stream does.
    let left_open = open_marks(before);
    if new.len() == old.len() + left_open {
        old.resize(new.len(), before.len());
    }
    let opens = |index: &usize| after[*index].operator != "EMC";
    let aligned = old.len() == new.len()
        && old.iter().zip(&new).all(|(a, b)| match before.get(*a) {
            Some(mark) => mark.operator == after[*b].operator,
            None => after[*b].operator == "EMC",
        });
    if !aligned {
        // No step adds or drops a mark. Should one, nothing is known about
        // any of them.
        return (true, new.into_iter().filter(opens).collect());
    }

    let mut changed = false;
    let mut found = Vec::new();
    let mut open: Vec<(usize, bool)> = Vec::new();
    let (mut old_start, mut new_start) = (0, 0);
    let ends = old.iter().copied().chain([before.len()]);
    for (old_end, new_end) in ends.zip(new.iter().copied().chain([after.len()])) {
        let mut a = (old_start.min(old_end)..old_end)
            .filter(|index| !stray_old.contains(index))
            .map(|index| &before[index]);
        let mut b = (new_start..new_end)
            .filter(|index| !stray_new.contains(index))
            .map(|index| &after[index]);
        // Where the stream ended, a path and a text object may be closed too.
        let closes =
            |entry: &Operation| old_end == before.len() && matches!(&*entry.operator, "n" | "ET");
        let same = loop {
            match (a.next(), b.next()) {
                (Some(a), Some(b)) if is_same_operation(a, b, draws_the_same) => {}
                (None, Some(b)) if closes(b) => {}
                (None, None) => break true,
                _ => break false,
            }
        };
        if !same {
            changed = true;
            if let Some((_, inner)) = open.last_mut() {
                *inner = true;
            }
        }
        // A mark that is never closed ends with the stream.
        while new_end == after.len() && open.len() > 1 {
            close(&mut open, &mut found);
        }
        if let Some(operation) = after.get(new_end) {
            if operation.operator == "EMC" {
                close(&mut open, &mut found);
            } else {
                open.push((new_end, false));
            }
        }
        (old_start, new_start) = (old_end + 1, new_end + 1);
    }
    close(&mut open, &mut found);
    (changed, found)
}

fn close(open: &mut Vec<(usize, bool)>, found: &mut Vec<usize>) {
    if let Some((index, true)) = open.pop() {
        found.push(index);
        if let Some((_, outer)) = open.last_mut() {
            *outer = true;
        }
    }
}

/// How many marks are still open at the end.
fn open_marks(operations: &[Operation]) -> usize {
    operations
        .iter()
        .fold(0usize, |open, entry| match &*entry.operator {
            "BMC" | "BDC" => open + 1,
            "EMC" => open.saturating_sub(1),
            _ => open,
        })
}

/// The indices of each `Q` and `EMC` that ends nothing.
fn stray_ends(operations: &[Operation]) -> BTreeSet<usize> {
    let (mut saves, mut marks) = (0usize, 0usize);
    let mut stray = BTreeSet::new();
    for (index, operation) in operations.iter().enumerate() {
        let open = match &*operation.operator {
            "q" | "Q" => &mut saves,
            "BMC" | "BDC" | "EMC" => &mut marks,
            _ => continue,
        };
        if !matches!(&*operation.operator, "Q" | "EMC") {
            *open += 1;
        } else if *open == 0 {
            stray.insert(index);
        } else {
            *open -= 1;
        }
    }
    stray
}

fn mark_indices(operations: &[Operation], stray: &BTreeSet<usize>) -> Vec<usize> {
    let is_mark = |operation: &Operation| matches!(&*operation.operator, "BMC" | "BDC" | "EMC");
    (0..operations.len())
        .filter(|index| is_mark(&operations[*index]) && !stray.contains(index))
        .collect()
}

fn is_same_operation(
    before: &Operation,
    after: &Operation,
    draws_the_same: &dyn Fn(&str, &str) -> bool,
) -> bool {
    if before.operator != after.operator {
        return false;
    }
    match (before.operands.as_slice(), after.operands.as_slice()) {
        ([PdfValue::Name(old)], [PdfValue::Name(new)]) if after.operator == "Do" => {
            draws_the_same(old, new)
        }
        (old, new) => old.len() == new.len() && old.iter().zip(new).all(|(a, b)| is_same(a, b)),
    }
}

/// Equal but for the decimals that writing a content stream drops.
fn is_same(before: &PdfValue, after: &PdfValue) -> bool {
    match (before, after) {
        (PdfValue::Array(a), PdfValue::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_same(a, b))
        }
        _ => match (before.as_number(), after.as_number()) {
            (Some(a), Some(b)) => (a - b).abs() <= 1e-3 + 1e-6 * a.abs(),
            _ => before == after,
        },
    }
}

pub(super) fn as_mcid(value: &PdfValue) -> Option<usize> {
    usize::try_from(value.as_integer()?).ok()
}

fn remove_where(list: &mut PdfDictionary, test: &dyn Fn(&PdfValue) -> bool) {
    let keys = list.iter().filter(|(_, value)| test(value));
    let keys: Vec<String> = keys.map(|(key, _)| key.clone()).collect();
    for key in keys {
        list.remove(&key);
    }
}

fn holds_reference(value: &PdfValue) -> bool {
    match value {
        PdfValue::Reference(_) => true,
        PdfValue::Array(items) => items.iter().any(holds_reference),
        PdfValue::Dictionary(entries) => entries.values().any(holds_reference),
        _ => false,
    }
}

/// Whether `new`, looked up in `resources`, draws what `old` drew before the
/// apply. `forms` says of each redacted copy of a Form whether it differs
/// from its original. An object numbered above `last_object_before` was made
/// by the apply: a partly covered image keeps its name and gets one.
pub(super) fn is_same_draw(
    file: &PdfFile,
    resources: &PdfDictionary,
    forms: &[(ObjectRef, bool)],
    last_object_before: u32,
    old: &str,
    new: &str,
) -> bool {
    let xobjects = resources
        .get("XObject")
        .and_then(|value| file.resolve_dict(value).ok());
    let Some(PdfValue::Reference(object_ref)) = xobjects.and_then(|names| names.get(new)) else {
        return old == new;
    };
    // One for each placement of a Form that lost something.
    if !spend(forms.len() / 8) {
        return false;
    }
    match forms.iter().find(|(copy, _)| copy == object_ref) {
        Some((_, changed)) => !changed,
        None => old == new && object_ref.object_number <= last_object_before,
    }
}

#[cfg(test)]
mod tests {
    use super::changed_marks;
    use pdf_content::parse_content_stream;

    fn marks(before: &str, after: &str) -> (bool, Vec<usize>) {
        let parse = |text: &str| parse_content_stream(text.as_bytes()).unwrap().operations;
        changed_marks(&parse(before), &parse(after), &|old, new| old == new)
    }

    #[test]
    fn a_difference_marks_every_enclosing_mark_and_no_other() {
        let page = |word: &str| {
            format!("/A BMC /B BMC (x) Tj EMC /C BMC ({word}) Tj EMC EMC /D BMC (y) Tj EMC")
        };
        assert_eq!(marks(&page("Nora"), &page("")), (true, vec![4, 0]));
        assert_eq!(marks(&page("Nora"), &page("Nora")), (false, vec![]));
    }

    #[test]
    fn a_mark_without_an_end_reaches_to_the_end_of_the_stream() {
        let (_, found) = marks("/A BMC /B BMC (x) Tj", "/A BMC /B BMC () Tj");
        assert_eq!(found, [1, 0]);
    }

    #[test]
    fn a_wrapped_page_and_rounded_numbers_are_no_difference_inside_a_mark() {
        let (changed, found) = marks(
            "/A BMC 1.00004 0 0 1 0 0 cm EMC",
            "q /A BMC 1 0 0 1 0 0 cm EMC Q",
        );
        assert!(changed && found.is_empty());
    }

    #[test]
    fn a_balanced_stream_is_no_difference_inside_a_mark() {
        let before = "EMC /A BMC (x) Tj Q EMC EMC /B BMC BT /C BMC (y) Tj";
        let balanced = |last: &str| {
            format!(
                "q /A BMC (x) Tj EMC /B BMC BT /C BMC ({last}) Tj ET EMC EMC Q q 0 0 5 5 re f Q"
            )
        };
        assert_eq!(marks(before, &balanced("y")), (true, vec![]));
        assert_eq!(marks(before, &balanced("")).1, [6, 4]);
        assert_eq!(marks(before, before), (false, vec![]));
        // Erase mode keeps them.
        assert_eq!(marks(before, &before.replace("(x)", "()")).1, [1]);
    }

    #[test]
    fn a_path_replaced_by_nothing_is_a_difference() {
        let (_, found) = marks("/A BMC 0 0 5 5 re f EMC", "/A BMC 0 0 5 5 re n EMC");
        assert_eq!(found, [0]);
    }

    #[test]
    fn marks_that_do_not_line_up_all_count_as_changed() {
        assert_eq!(marks("/A BMC EMC", "/A BMC EMC /B BMC EMC").1, [0, 2]);
    }
}
