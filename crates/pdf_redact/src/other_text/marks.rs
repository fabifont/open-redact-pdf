//! Marked content (ISO 32000-1 14.6) whose content an apply changed.
//!
//! The streams are compared before and after the page's steps, so it does
//! not matter which step took something out: a glyph, a path, an image, or
//! anything inside a Form that is drawn there.

use std::collections::BTreeSet;

use super::{REPLACEMENT_TEXT, detach};
use pdf_content::Operation;
use pdf_objects::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfValue};

/// What the apply changed in the marked content of one stream.
#[derive(Default)]
pub(super) struct ChangedStream {
    /// Whether anything at all is different, marked or not.
    pub(super) changed: bool,
    /// The `/MCID`s of the changed marked content.
    pub(super) mcids: BTreeSet<usize>,
}

/// Compares `before` with `after` and takes the replacement text out of the
/// property lists of the marked content that changed, in `after` and in
/// `resources`. Says whether it edited `after` or `resources`.
///
/// `draws_the_same` answers for a `Do` whether what it draws now, by its new
/// name, is what it drew by its old one.
pub(super) fn clean_stream(
    file: &PdfFile,
    before: &[Operation],
    after: &mut [Operation],
    resources: &mut PdfDictionary,
    draws_the_same: &dyn Fn(&str, &str) -> bool,
    detached: &mut Vec<PdfValue>,
) -> (ChangedStream, bool) {
    let (changed, marks) = changed_marks(before, after, draws_the_same);
    let mut result = ChangedStream {
        changed,
        mcids: BTreeSet::new(),
    };
    let lists: PdfDictionary = resources
        .get("Properties")
        .and_then(|value| file.resolve_dict(value).ok())
        .cloned()
        .unwrap_or_default();
    let mut edited = false;
    for index in marks {
        let Some(operand) = after[index].operands.get_mut(1) else {
            continue; // BMC
        };
        let mut list = match operand {
            PdfValue::Dictionary(list) => list.clone(),
            PdfValue::Name(name) => match lists.get(name).map(|value| file.resolve_dict(value)) {
                Some(Ok(list)) => list.clone(),
                _ => continue,
            },
            _ => continue,
        };
        let mcid = list.get("MCID").and_then(|value| file.resolve(value).ok());
        result.mcids.extend(mcid.and_then(as_mcid));
        if detach(&mut list, REPLACEMENT_TEXT, detached) {
            // A list written in the content stream cannot hold a reference
            // (14.6.2).
            remove_where(&mut list, &|value| holds_reference(value));
            *operand = PdfValue::Dictionary(list);
            edited = true;
        }
    }

    // A named list that a cleaned mark no longer uses still has the text.
    let mut kept = lists.clone();
    for (name, value) in &lists {
        let speaks = file
            .resolve_dict(value)
            .is_ok_and(|list| REPLACEMENT_TEXT.iter().any(|key| list.contains_key(*key)));
        let is_used = |operation: &Operation| {
            matches!(operation.operator.as_str(), "BDC" | "DP")
                && operation.operands.get(1).and_then(PdfValue::as_name) == Some(name)
        };
        if speaks && !after.iter().any(is_used) {
            detach(&mut kept, &[name], detached);
        }
    }
    if kept.len() != lists.len() {
        detached.extend(resources.insert("Properties".to_string(), PdfValue::Dictionary(kept)));
        edited = true;
    }
    (result, edited)
}

/// Whether the streams differ, and the indices in `after` of the operations
/// that open marked content with a difference in it.
fn changed_marks(
    before: &[Operation],
    after: &[Operation],
    draws_the_same: &dyn Fn(&str, &str) -> bool,
) -> (bool, Vec<usize>) {
    let (old, new) = (mark_indices(before), mark_indices(after));
    let opens = |index: &usize| after[*index].operator != "EMC";
    let aligned = old.len() == new.len()
        && old
            .iter()
            .zip(&new)
            .all(|(a, b)| before[*a].operator == after[*b].operator);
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
        let (a, b) = (&before[old_start..old_end], &after[new_start..new_end]);
        let same = a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(a, b)| is_same_operation(a, b, draws_the_same));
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

fn mark_indices(operations: &[Operation]) -> Vec<usize> {
    let is_mark = |operation: &Operation| matches!(&*operation.operator, "BMC" | "BDC" | "EMC");
    (0..operations.len())
        .filter(|index| is_mark(&operations[*index]))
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
/// from its original.
pub(super) fn is_same_draw(
    file: &PdfFile,
    resources: &PdfDictionary,
    forms: &[(ObjectRef, bool)],
    old: &str,
    new: &str,
) -> bool {
    let xobjects = resources
        .get("XObject")
        .and_then(|value| file.resolve_dict(value).ok());
    let Some(PdfValue::Reference(object_ref)) = xobjects.and_then(|names| names.get(new)) else {
        return old == new;
    };
    if let Some((_, changed)) = forms.iter().find(|(copy, _)| copy == object_ref) {
        return !changed;
    }
    // A partly covered image keeps its name and gets a new object, numbered
    // after every object the file came with.
    let size = file.trailer.get("Size").and_then(PdfValue::as_integer);
    let is_masked_copy = size.is_some_and(|size| i64::from(object_ref.object_number) >= size)
        && matches!(file.objects.get(object_ref), Some(PdfObject::Stream(stream))
            if stream.dict.get("Subtype").and_then(PdfValue::as_name) == Some("Image"));
    old == new && !is_masked_copy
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
    fn a_path_replaced_by_nothing_is_a_difference() {
        let (_, found) = marks("/A BMC 0 0 5 5 re f EMC", "/A BMC 0 0 5 5 re n EMC");
        assert_eq!(found, [0]);
    }

    #[test]
    fn marks_that_do_not_line_up_all_count_as_changed() {
        assert_eq!(marks("/A BMC EMC", "/A BMC EMC /B BMC EMC").1, [0, 2]);
    }
}
