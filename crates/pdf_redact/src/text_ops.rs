//! Text-showing operators: which glyph bytes go, and what is written in
//! their place.

use std::collections::{BTreeMap, BTreeSet};

use crate::removed::StreamRemovals;
use pdf_content::Operation;
use pdf_objects::{PdfError, PdfResult, PdfString, PdfValue};
use pdf_targets::{NormalizedPageTarget, RedactionMode, targets_select_glyph};
use pdf_text::{Glyph, GlyphLocation};

/// The bytes to remove, by the index of the operation that shows them.
pub(crate) type GlyphRemovalMap = BTreeMap<usize, Vec<GlyphByteRef>>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlyphByteRef {
    pub(crate) operand_index: usize,
    pub(crate) element_index: Option<usize>,
    pub(crate) byte_start: usize,
    pub(crate) byte_end: usize,
    pub(crate) advance_units: f64,
}

/// Which of one content stream's glyphs the targets remove.
pub(crate) fn collect_glyph_removals(
    glyphs: &[Glyph],
    targets: &[&NormalizedPageTarget],
    min_glyph_overlap: f64,
) -> StreamRemovals {
    let mut removed = Vec::new();
    let mut output: GlyphRemovalMap = BTreeMap::new();
    for glyph in glyphs {
        if targets_select_glyph(
            targets,
            &glyph.selection,
            glyph.ink_fills_selection(),
            min_glyph_overlap,
        ) {
            removed.push(glyph.clone());
            let entry = output.entry(glyph.operation_index).or_default();
            match glyph.location {
                GlyphLocation::Direct {
                    operand_index,
                    byte_start,
                    byte_end,
                } => entry.push(GlyphByteRef {
                    operand_index,
                    element_index: None,
                    byte_start,
                    byte_end,
                    advance_units: glyph.advance_units,
                }),
                GlyphLocation::Array {
                    operand_index,
                    element_index,
                    byte_start,
                    byte_end,
                } => entry.push(GlyphByteRef {
                    operand_index,
                    element_index: Some(element_index),
                    byte_start,
                    byte_end,
                    advance_units: glyph.advance_units,
                }),
            }
        }
    }
    StreamRemovals {
        glyphs: removed,
        removals: output,
    }
}

/// One removed code: where its bytes end and how far it moved the pen.
#[derive(Debug, Clone, Copy)]
struct RemovedCode {
    byte_end: usize,
    advance_units: f64,
}

/// The removed codes of one string, by the index of their first byte. A
/// code that shows several characters, or is drawn in two places, is here
/// once.
type RemovedCodes = BTreeMap<usize, RemovedCode>;

/// Removes the bytes `removals` names and returns how many went. The keys
/// index `operations` as extraction walked them, so this has to be the
/// first step that may change how many operations there are.
///
/// Outside strip mode a number in a `TJ` array takes the place of what went,
/// so all other text stays where it was.
pub(crate) fn rewrite_text_operations(
    operations: &mut Vec<Operation>,
    removals: &GlyphRemovalMap,
    mode: RedactionMode,
    _warnings: &mut Vec<String>,
) -> PdfResult<usize> {
    let mut removed = 0usize;
    // Into a new list, because an operation can become several.
    let before = std::mem::take(operations);
    operations.reserve(before.len());
    for (index, mut operation) in before.into_iter().enumerate() {
        let refs = removals.get(&index).map_or(&[][..], Vec::as_slice);
        let Some(first) = refs.first() else {
            operations.push(operation);
            continue;
        };
        let mut codes = BTreeMap::<Option<usize>, RemovedCodes>::new();
        for entry in refs {
            codes.entry(entry.element_index).or_default().insert(
                entry.byte_start,
                RemovedCode {
                    byte_end: entry.byte_end,
                    advance_units: entry.advance_units,
                },
            );
        }
        removed += codes
            .values()
            .flatten()
            .map(|(start, code)| code.byte_end - start)
            .sum::<usize>();

        if mode == RedactionMode::Strip {
            strip_codes(&mut operation, first.operand_index, &codes);
            operations.push(operation);
            continue;
        }
        if refs.iter().any(|entry| !entry.advance_units.is_finite()) {
            return Err(PdfError::Unsupported(
                "removing text of font size 0 that has character or word spacing: \
                 no TJ adjustment can hold its place"
                    .to_string(),
            ));
        }
        let shown = operation.operands.get(first.operand_index);
        operations.extend(replacement_operations(&operation, shown, &codes));
    }
    Ok(removed)
}

/// `operation` without `codes`, as operators that leave the text state and
/// the pen as it did. `'` is `T*` and `Tj`, and `"` sets both spacings
/// before that (ISO 32000-1 9.4.3).
fn replacement_operations(
    operation: &Operation,
    shown: Option<&PdfValue>,
    codes: &BTreeMap<Option<usize>, RemovedCodes>,
) -> Vec<Operation> {
    let make = |operator: &str, operands: Vec<PdfValue>| Operation {
        operator: operator.to_string(),
        operands,
    };
    let mut output = Vec::new();
    if let ("\"", [word_spacing, character_spacing, ..]) =
        (operation.operator.as_str(), &operation.operands[..])
    {
        output.push(make("Tw", vec![word_spacing.clone()]));
        output.push(make("Tc", vec![character_spacing.clone()]));
    }
    if matches!(operation.operator.as_str(), "'" | "\"") {
        output.push(make("T*", Vec::new()));
    }

    let mut array = Vec::new();
    let none = RemovedCodes::new();
    match shown {
        Some(PdfValue::String(string)) => {
            push_compensated(&mut array, string, codes.get(&None).unwrap_or(&none));
        }
        Some(PdfValue::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                match (item, codes.get(&Some(index))) {
                    (PdfValue::String(string), Some(codes)) => {
                        push_compensated(&mut array, string, codes);
                    }
                    _ => push_item(&mut array, item.clone()),
                }
            }
        }
        _ => {}
    }
    output.push(make("TJ", vec![PdfValue::Array(array)]));
    output
}

/// Appends `string` without `codes`, and a number for each gap.
fn push_compensated(array: &mut Vec<PdfValue>, string: &PdfString, codes: &RemovedCodes) {
    let mut position = 0;
    for (&start, code) in codes {
        push_kept(array, &string.0[position..start]);
        push_item(array, PdfValue::Number(-code.advance_units));
        position = code.byte_end;
    }
    push_kept(array, &string.0[position..]);
}

fn push_kept(array: &mut Vec<PdfValue>, bytes: &[u8]) {
    if !bytes.is_empty() {
        array.push(PdfValue::String(PdfString(bytes.to_vec())));
    }
}

/// Appends `item`, and adds it to the last one when both are numbers. One
/// number per gap: a number for each removed glyph would tell its width,
/// and with it what the letter was.
fn push_item(array: &mut Vec<PdfValue>, item: PdfValue) {
    if let (Some(last), Some(number)) = (array.last_mut(), item.as_number()) {
        if let Some(before) = last.as_number() {
            *last = PdfValue::Number(before + number);
            return;
        }
    }
    array.push(item);
}

/// Takes the bytes of `codes` out of the string or array at `operand_index`
/// and lets the rest close up.
fn strip_codes(
    operation: &mut Operation,
    operand_index: usize,
    codes: &BTreeMap<Option<usize>, RemovedCodes>,
) {
    let Some(shown) = operation.operands.get_mut(operand_index) else {
        return;
    };
    for (element_index, codes) in codes {
        let value = match (&mut *shown, element_index) {
            (PdfValue::Array(items), Some(index)) => items.get_mut(*index),
            (value, None) => Some(value),
            _ => None,
        };
        if let Some(PdfValue::String(string)) = value {
            for (&start, code) in codes.iter().rev() {
                string.0.drain(start..code.byte_end);
            }
        }
    }
}

pub(crate) fn count_removed_glyphs(removals: &GlyphRemovalMap) -> usize {
    removals
        .values()
        .map(|entries| {
            entries
                .iter()
                .map(|r| (r.operand_index, r.element_index, r.byte_start, r.byte_end))
                .collect::<BTreeSet<_>>()
                .len()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{GlyphByteRef, GlyphRemovalMap, rewrite_text_operations};
    use pdf_content::parse_content_stream;
    use pdf_targets::RedactionMode;
    use std::time::{Duration, Instant};

    /// `'` becomes two operations and `"` four. Done one at a time in the
    /// middle of the list, these take minutes.
    #[test]
    fn many_operations_that_become_several_are_rewritten_in_one_pass() {
        let lines = 100_000;
        let content = "(ab) ' 1 2 (ab) \" (kept) Tj ".repeat(lines);
        let mut operations = parse_content_stream(content.as_bytes())
            .expect("parses")
            .operations;
        let removal = |operand_index| GlyphByteRef {
            operand_index,
            element_index: None,
            byte_start: 0,
            byte_end: 1,
            advance_units: 500.0,
        };
        let removals: GlyphRemovalMap = (0..lines)
            .flat_map(|line| {
                [
                    (3 * line, vec![removal(0)]),
                    (3 * line + 1, vec![removal(2)]),
                ]
            })
            .collect();
        let started = Instant::now();
        let removed = rewrite_text_operations(
            &mut operations,
            &removals,
            RedactionMode::Erase,
            &mut vec![],
        )
        .expect("rewrites");
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(removed, 2 * lines);
        assert_eq!(operations.len(), 7 * lines);
        for line in operations.chunks(7) {
            let operators: Vec<_> = line.iter().map(|entry| entry.operator.as_str()).collect();
            assert_eq!(operators, ["T*", "TJ", "Tw", "Tc", "T*", "TJ", "Tj"]);
        }
    }
}
