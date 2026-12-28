//! Takes the hidden sections out of a content stream and leaves the rest as
//! it is drawn.
//!
//! A hidden section paints nothing, but its operators count (ISO 32000-1
//! 8.11.3.2): fonts, matrices and clips it sets stay set, and text moves the
//! pen. So what can matter to the content after it stays, and only that.

use super::survey::Fate;
use crate::text_ops::{GlyphRemovalMap, replacement_operations};
use pdf_content::{Operation, PaintOperator};
use pdf_objects::{PdfError, PdfResult, PdfValue};

pub(super) struct Reduced {
    pub(super) operations: Vec<Operation>,
    /// The index each of them had before, in rising order.
    pub(super) origins: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Keep,
    Drop,
    /// The end of a path that only clips: `n` in place of its paint.
    EndPath,
    /// Shows hidden text. The argument says whether text that stays goes on
    /// where it ends.
    Text {
        moves_on: bool,
    },
    /// The same in a text object that is hidden as a whole.
    LoneText,
    /// `TD` there.
    Leading,
}

/// Whether visible text goes on after some of the hidden text, so that
/// [`reduce`] needs the codes of it.
pub(super) fn needs_codes(operations: &[Operation], fates: &[Fate]) -> PdfResult<bool> {
    let actions = plan(operations, fates)?;
    let mut actions = actions.iter();
    Ok(actions.any(|action| *action == Action::Text { moves_on: true }))
}

fn plan(operations: &[Operation], fates: &[Fate]) -> PdfResult<Vec<Action>> {
    let mut actions = vec![Action::Keep; operations.len()];
    for (index, fate) in fates.iter().enumerate() {
        let goes = match fate {
            Fate::Stays => false,
            Fate::Hidden => !is_state(&operations[index]),
            Fate::Unused | Fate::Unbound => true,
        };
        if goes {
            actions[index] = Action::Drop;
        }
    }
    let hidden = |index: usize| fates[index].is_hidden();
    plan_text(operations, &hidden, &mut actions);
    plan_paths(operations, &hidden, &mut actions);
    drop_closed_blocks(operations, &hidden, &mut actions);
    refuse_clipping_text(operations, &actions)?;
    find_moves(operations, &mut actions);
    Ok(actions)
}

/// `codes` are those of the hidden text, when [`needs_codes`] says so.
pub(super) fn reduce(
    operations: Vec<Operation>,
    fates: &[Fate],
    codes: &GlyphRemovalMap,
) -> PdfResult<Reduced> {
    let actions = plan(&operations, fates)?;
    let mut reduced = Reduced {
        operations: Vec::with_capacity(operations.len()),
        origins: Vec::with_capacity(operations.len()),
    };
    for (index, (operation, action)) in operations.into_iter().zip(actions).enumerate() {
        match action {
            Action::Drop => {}
            Action::Keep => reduced.operations.push(operation),
            Action::EndPath => reduced.operations.push(make("n", Vec::new())),
            Action::Leading => {
                let down = operation.operands.get(1).and_then(PdfValue::as_number);
                let leading = PdfValue::Number(-down.unwrap_or(0.0));
                reduced.operations.push(make("TL", vec![leading]));
            }
            Action::LoneText => {
                let spacings = replacement_operations(&operation, None, &Default::default());
                let spacings = spacings.into_iter().filter(|new| {
                    let operator = new.operator.as_str();
                    matches!(operator, "Tw" | "Tc")
                });
                reduced.operations.extend(spacings);
            }
            Action::Text { moves_on } => {
                let operations = text_moves(&operation, index, moves_on.then_some(codes))?;
                reduced.operations.extend(operations);
            }
        }
        reduced
            .origins
            .resize(reduced.operations.len(), index as u32);
    }
    Ok(reduced)
}

fn make(operator: &str, operands: Vec<PdfValue>) -> Operation {
    Operation {
        operator: operator.to_string(),
        operands,
    }
}

fn is_construction(operator: &str) -> bool {
    matches!(operator, "m" | "l" | "c" | "v" | "y" | "h" | "re")
}

/// Whether a hidden operation can matter to what comes after it.
fn is_state(operation: &Operation) -> bool {
    let operator = operation.operator.as_str();
    is_construction(operator)
        || is_show(operation)
        || PaintOperator::from_operator(operator).is_some()
        || matches!(
            operator,
            "q" | "Q"
                | "cm"
                | "gs"
                | "w"
                | "J"
                | "j"
                | "M"
                | "d"
                | "ri"
                | "i"
                | "BT"
                | "ET"
                | "Tf"
                | "Tm"
                | "Td"
                | "TD"
                | "T*"
                | "Tc"
                | "Tw"
                | "TL"
                | "Ts"
                | "Tz"
                | "Tr"
                | "W"
                | "W*"
                | "rg"
                | "RG"
                | "g"
                | "G"
                | "k"
                | "K"
                | "cs"
                | "CS"
                | "sc"
                | "SC"
                | "scn"
                | "SCN"
                | "BX"
                | "EX"
        )
}

fn is_show(operation: &Operation) -> bool {
    matches!(operation.operator.as_str(), "Tj" | "TJ" | "'" | "\"")
}

/// Hidden text goes. A text object that is hidden from `BT` to `ET` places
/// nothing for others, so of that one only the settings stay.
fn plan_text(operations: &[Operation], hidden: &dyn Fn(usize) -> bool, actions: &mut [Action]) {
    let mut start = None;
    for (index, operation) in operations.iter().enumerate() {
        if hidden(index) && is_show(operation) {
            actions[index] = Action::Text { moves_on: false };
        }
        if !hidden(index) {
            start = None;
        } else if operation.operator == "BT" {
            start = Some(index);
        } else if operation.operator == "ET" {
            for at in start.take().into_iter().flat_map(|start| start..=index) {
                actions[at] = match operations[at].operator.as_str() {
                    "BT" | "ET" | "Tm" | "Td" | "T*" => Action::Drop,
                    "TD" => Action::Leading,
                    _ if is_show(&operations[at]) => Action::LoneText,
                    _ => continue,
                };
            }
        }
    }
}

/// A path goes when its paint is hidden, unless it clips what comes after
/// it. One whose paint is shown stays whole, wherever it began.
fn plan_paths(operations: &[Operation], hidden: &dyn Fn(usize) -> bool, actions: &mut [Action]) {
    let mut path: Vec<usize> = Vec::new();
    let mut clips = false;
    for (index, operation) in operations.iter().enumerate() {
        let operator = operation.operator.as_str();
        if is_construction(operator) || matches!(operator, "W" | "W*") {
            path.push(index);
            clips |= !is_construction(operator);
        } else if PaintOperator::from_operator(operator).is_some() {
            if hidden(index) && clips {
                actions[index] = Action::EndPath;
            } else if hidden(index) {
                for at in path.iter().chain([&index]) {
                    actions[*at] = Action::Drop;
                }
            }
            path.clear();
            clips = false;
        }
    }
    // Never painted, by a page that ends too early.
    for at in path {
        if hidden(at) {
            actions[at] = Action::Drop;
        }
    }
}

/// `q ... Q` that is hidden as a whole leaves nothing behind.
fn drop_closed_blocks(
    operations: &[Operation],
    hidden: &dyn Fn(usize) -> bool,
    actions: &mut [Action],
) {
    let mut saved: Vec<Option<usize>> = Vec::new();
    // The outermost blocks found so far.
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut last_shown = None;
    let (mut in_text, mut in_path) = (false, false);
    for (index, operation) in operations.iter().enumerate() {
        if !hidden(index) {
            last_shown = Some(index);
        }
        match operation.operator.as_str() {
            "BT" => in_text = true,
            "ET" => in_text = false,
            // Neither is legal in a text object or a path, and there it does
            // not restore everything in every viewer.
            "q" => saved.push((hidden(index) && !in_text && !in_path).then_some(index)),
            "Q" => {
                let Some(start) = saved.pop().flatten() else {
                    continue;
                };
                if last_shown < Some(start) && !in_text && !in_path {
                    while blocks.last().is_some_and(|(inner, _)| *inner > start) {
                        blocks.pop();
                    }
                    blocks.push((start, index));
                }
            }
            operator if is_construction(operator) => in_path = true,
            operator if PaintOperator::from_operator(operator).is_some() => in_path = false,
            _ => {}
        }
    }
    for (start, end) in blocks {
        actions[start..=end].fill(Action::Drop);
    }
}

/// Text can add its outlines to the clip (`Tr` 4 to 7, 9.3.6), and then it
/// cannot go without uncovering something.
fn refuse_clipping_text(operations: &[Operation], actions: &[Action]) -> PdfResult<()> {
    let mut mode = 0;
    let mut saved = Vec::new();
    for (operation, action) in operations.iter().zip(actions) {
        match operation.operator.as_str() {
            "q" => saved.push(mode),
            "Q" => mode = saved.pop().unwrap_or(mode),
            "Tr" => {
                let operand = operation.operands.first();
                mode = operand.and_then(PdfValue::as_integer).unwrap_or(0);
            }
            _ if mode >= 4 && matches!(action, Action::Text { .. } | Action::LoneText) => {
                return Err(PdfError::Unsupported(
                    "the text of a hidden layer clips what is drawn after it".to_string(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Finds the hidden text that text on the same line comes after. The width of
/// any other is nobody's business.
fn find_moves(operations: &[Operation], actions: &mut [Action]) {
    let mut is_needed = false;
    for (operation, action) in operations.iter().zip(actions).rev() {
        let operator = operation.operator.as_str();
        match action {
            Action::Text { moves_on } => {
                *moves_on = is_needed;
                is_needed &= matches!(operator, "Tj" | "TJ");
            }
            Action::Keep => match operator {
                "Tj" | "TJ" => is_needed = true,
                "BT" | "ET" | "Tm" | "Td" | "TD" | "T*" | "'" | "\"" => is_needed = false,
                _ => {}
            },
            _ => {}
        }
    }
}

/// What the hidden `operation` does besides showing its text. It moves the
/// pen by its `codes`, when they are given.
fn text_moves(
    operation: &Operation,
    index: usize,
    codes: Option<&GlyphRemovalMap>,
) -> PdfResult<Vec<Operation>> {
    let shown = codes.and_then(|_| operation.operands.last());
    let refs = codes.and_then(|codes| codes.get(&index));
    let refs = refs.map_or(&[][..], Vec::as_slice);
    let mut moves = replacement_operations(operation, shown, &crate::text_ops::by_element(refs));
    // The array comes last.
    let Some(PdfValue::Array(items)) = moves.last().and_then(|last| last.operands.first()) else {
        return Ok(moves);
    };
    let is_move = |item: &PdfValue| item.as_number().is_some_and(f64::is_finite);
    if !items.iter().all(is_move) {
        return Err(PdfError::Unsupported(
            "text goes on after the text of a hidden layer whose width is not known".to_string(),
        ));
    }
    if items.is_empty() {
        moves.pop();
    }
    Ok(moves)
}

#[cfg(test)]
mod tests {
    use super::{Reduced, reduce};
    use crate::ocg::survey::Fate;
    use crate::text_ops::GlyphByteRef;
    use pdf_content::{Operation, parse_content_stream};

    /// Reduces `content`, in which what stands between `«` and `»` is
    /// hidden. Each character of a string is 500 units wide.
    fn reduced(content: &str) -> Result<String, String> {
        let (mut operations, mut fates) = (Vec::new(), Vec::new());
        for (part, piece) in content.split(['«', '»']).enumerate() {
            let parsed = parse_content_stream(piece.as_bytes()).expect("parses");
            let fate = [Fate::Stays, Fate::Hidden][part % 2];
            fates.extend(parsed.operations.iter().map(|_| fate));
            operations.extend(parsed.operations);
        }
        let mut codes = std::collections::BTreeMap::new();
        for (index, operation) in operations.iter().enumerate() {
            for (operand_index, operand) in operation.operands.iter().enumerate() {
                if let pdf_objects::PdfValue::String(string) = operand {
                    let refs = (0..string.0.len()).map(|at| GlyphByteRef {
                        operand_index,
                        element_index: None,
                        byte_start: at,
                        byte_end: at + 1,
                        advance_units: 500.0,
                    });
                    codes.insert(index, refs.collect());
                }
            }
        }
        let Reduced {
            operations,
            origins,
        } = reduce(operations, &fates, &codes).map_err(|error| error.to_string())?;
        assert_eq!(origins.len(), operations.len());
        let write = |operation: &Operation| {
            let bytes = crate::content::serialize_operations(std::slice::from_ref(operation))
                .expect("short");
            String::from_utf8(bytes).expect("ASCII").trim().to_string()
        };
        Ok(operations.iter().map(write).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn what_a_hidden_section_sets_stays_set() {
        for (content, left) in [
            // Nothing of it matters.
            ("« 1 0 0 rg 0 0 5 5 re f » g", "1 0 0 rg g"),
            ("« q 1 0 0 rg 0 0 5 5 re f Q /X Do »", ""),
            ("« q q 1 w Q 0 0 5 5 re W n Q » q", "q"),
            ("« BT 5 6 Td 1 2 TD (ab) Tj T* ET »", "-2 TL"),
            ("« BT 3 4 (ab) \" ET »", "3 Tw 4 Tc"),
            // A block or path that is not hidden as a whole.
            ("q « 5 w Q » q « 6 w » Q", "q 5 w Q q 6 w Q"),
            ("« q 5 w » 0 0 5 5 re f « Q »", "q 5 w 0 0 5 5 re f Q"),
            ("1 1 m « 2 2 l » S", "1 1 m 2 2 l S"),
            ("1 1 m « 2 2 l S » 1 w", "1 w"),
            ("« 0 0 5 5 re W* f »", "0 0 5 5 re W* n"),
            ("« 1 1 m »", ""),
            // The pen.
            ("BT « (ab) Tj » (c) Tj ET", "BT [-1000] TJ (c) Tj ET"),
            ("BT « (ab) Tj 1 0 Td » (c) Tj ET", "BT 1 0 Td (c) Tj ET"),
            ("BT « (ab) ' » (c) Tj ET", "BT T* [-1000] TJ (c) Tj ET"),
            ("BT (c) Tj « (ab) Tj » ET", "BT (c) Tj ET"),
            (
                "BT (c) Tj « ET BT (ab) Tj » (c) Tj ET",
                "BT (c) Tj ET BT [-1000] TJ (c) Tj ET",
            ),
            ("BT « [-9] TJ » (c) Tj ET", "BT [-9] TJ (c) Tj ET"),
        ] {
            assert_eq!(reduced(content).as_deref(), Ok(left), "{content}");
        }
    }

    #[test]
    fn hidden_text_that_clips_is_refused() {
        assert!(reduced("BT « 7 Tr (ab) Tj » ET").is_err());
        assert!(reduced("« q BT 7 Tr (ab) Tj ET Q »").is_ok());
        assert!(reduced("« BT q 7 Tr Q (ab) Tj ET »").is_ok());
    }
}
