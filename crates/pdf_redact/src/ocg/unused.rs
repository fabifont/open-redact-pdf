//! Which settings of a hidden section nothing visible is drawn with.
//!
//! A pattern or a soft mask that hidden content sets stays set, and its own
//! content stays in the file with it. So whether it is needed has to be known.

use super::steps::{Step, Steps};
use super::survey::Fate;
use pdf_objects::{PdfError, PdfResult};

/// What a step uses by a name.
#[derive(Default)]
pub(super) struct Use {
    /// A Form, a tiling pattern or the group of a mask.
    pub(super) is_stream: bool,
    /// An image that is painted in the current colour.
    pub(super) is_stencil: bool,
    /// A graphics state that says what the soft mask is, or that there is none.
    pub(super) sets_mask: bool,
}

/// The steps of the hidden settings in force.
#[derive(Clone, Default)]
struct State {
    /// Of the fill and of the stroke, the space and the colour in it.
    colors: [(Option<usize>, Option<usize>); 2],
    /// The last `gs`, as an index into the list of all.
    states: Option<usize>,
    mask: Option<usize>,
    /// `Tr`, unless the caller of a Form decides it.
    mode: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Needed {
    No,
    /// Something that is drawn could use it.
    Perhaps,
    Yes,
}

struct Settings {
    /// By step.
    needed: Vec<Needed>,
    /// Each hidden `gs`, with the one in force before it.
    states: Vec<(usize, Option<usize>)>,
    /// Which of them, and all before them, are marked as needed.
    are_marked: Vec<bool>,
}

impl Settings {
    fn need(&mut self, step: Option<usize>, how: Needed) {
        if let Some(step) = step {
            self.needed[step] = self.needed[step].max(how);
        }
    }

    fn need_color(&mut self, state: &State, strokes: bool, how: Needed) {
        let (space, color) = state.colors[usize::from(strokes)];
        self.need(space, how);
        self.need(color, how);
    }

    /// For anything that is painted.
    fn need_state(&mut self, state: &State) {
        self.need(state.mask, Needed::Yes);
        let mut at = state.states;
        while let Some(last) = at.filter(|at| !self.are_marked[*at]) {
            self.are_marked[last] = true;
            let (step, before) = self.states[last];
            // For its mask only when that is in force.
            self.need(Some(step), Needed::Perhaps);
            at = before;
        }
    }
}

/// The indices of the hidden operations that set a colour or a graphics state
/// for nothing.
///
/// Refuses content of which nobody can say whether it is drawn: a pattern that
/// a Form after the hidden section may take over from it, and a soft mask that
/// something visible is drawn with. poppler and pdf.js draw the group of that
/// one where it is set, so there it is hidden and masks everything away.
/// Ghostscript goes by the standard. It is refused as well when only other
/// settings of the same `gs` are needed, because it stays with them.
pub(super) fn unused_settings(
    content: &Steps,
    fates: &[Fate],
    is_page: bool,
    about: &dyn Fn(&Step) -> Use,
) -> PdfResult<Vec<usize>> {
    let is_setting = |step: &Step| {
        matches!(
            step,
            Step::Space { .. } | Step::Color { .. } | Step::Device { .. } | Step::State(_)
        )
    };
    let steps = &content.steps;
    let is_hidden = |index: usize| fates[index].is_hidden();
    let mut hidden = steps.iter().filter(|(index, _)| is_hidden(*index));
    if !hidden.any(|(_, step)| is_setting(step)) {
        return Ok(Vec::new());
    }
    let mut settings = Settings {
        needed: vec![Needed::No; steps.len()],
        states: Vec::new(),
        are_marked: Vec::new(),
    };
    let mut state = State {
        mode: is_page.then_some(0),
        ..State::default()
    };
    let mut saved = Vec::new();
    for (at, (index, step)) in steps.iter().enumerate() {
        let is_hidden = is_hidden(*index);
        let set = is_hidden.then_some(at);
        match step {
            Step::Save => saved.push(state.clone()),
            Step::Restore => state = saved.pop().unwrap_or(state),
            Step::Mode(mode) => state.mode = Some(*mode),
            Step::Space { strokes } => state.colors[usize::from(*strokes)] = (set, None),
            // It has its space with it.
            Step::Device { strokes } => state.colors[usize::from(*strokes)] = (None, set),
            Step::Color { strokes, .. } => {
                let colors = &mut state.colors[usize::from(*strokes)];
                colors.1 = set;
                if !is_hidden {
                    let space = colors.0;
                    settings.need(space, Needed::Yes);
                }
            }
            Step::State(_) => {
                if about(step).sets_mask {
                    state.mask = set;
                }
                if is_hidden {
                    settings.states.push((at, state.states));
                    settings.are_marked.push(false);
                    state.states = Some(settings.states.len() - 1);
                }
            }
            _ if is_hidden => {}
            Step::Paint { fills, strokes } => {
                for (is_used, strokes) in [(*fills, false), (*strokes, true)] {
                    if is_used {
                        settings.need_color(&state, strokes, Needed::Yes);
                    }
                }
                settings.need_state(&state);
            }
            Step::Text => {
                // The glyphs of a Type3 font are filled whatever `Tr` is.
                let (fill, stroke) = match state.mode.map(|mode| mode % 4) {
                    Some(0) => (Needed::Yes, Needed::No),
                    Some(1) => (Needed::Perhaps, Needed::Yes),
                    Some(2) => (Needed::Yes, Needed::Yes),
                    Some(_) => (Needed::Perhaps, Needed::No),
                    None => (Needed::Yes, Needed::Perhaps),
                };
                settings.need_color(&state, false, fill);
                settings.need_color(&state, true, stroke);
                settings.need_state(&state);
            }
            Step::Draw(_) | Step::Image => {
                let drawn = about(step);
                if drawn.is_stream || *step == Step::Image {
                    settings.need_color(&state, false, Needed::Perhaps);
                    settings.need_color(&state, true, Needed::Perhaps);
                } else if drawn.is_stencil {
                    settings.need_color(&state, false, Needed::Yes);
                }
                settings.need_state(&state);
            }
            Step::Shade => settings.need_state(&state),
            Step::Layer(_) | Step::Mark | Step::End | Step::Font(_) => {}
        }
    }
    let mut unused = Vec::new();
    for ((index, step), needed) in steps.iter().zip(settings.needed) {
        if !is_hidden(*index) || !is_setting(step) {
            continue;
        }
        match needed {
            Needed::No => unused.push(*index),
            how if about(step).is_stream
                && (how == Needed::Perhaps || matches!(step, Step::State(_))) =>
            {
                return Err(PdfError::Unsupported(
                    "a hidden layer sets a pattern or a soft mask that something visible may be \
                     drawn with"
                        .to_string(),
                ));
            }
            _ => {}
        }
    }
    Ok(unused)
}

#[cfg(test)]
mod tests {
    use super::{Use, unused_settings};
    use crate::ocg::steps::{Step, Steps};
    use crate::ocg::survey::Fate;
    use pdf_content::parse_content_stream;

    /// The operations between `«` and `»` that are not needed. `/P`, `/G` and
    /// `/X` lead to streams, `/G` and `/None` set the mask.
    fn unused(content: &str) -> Option<String> {
        let (mut operations, mut fates) = (Vec::new(), Vec::new());
        for (part, piece) in content.split(['«', '»']).enumerate() {
            let parsed = parse_content_stream(piece.as_bytes()).expect("parses");
            let fate = [Fate::Stays, Fate::Hidden][part % 2];
            fates.extend(parsed.operations.iter().map(|_| fate));
            operations.extend(parsed.operations);
        }
        let about = |step: &Step| match step {
            Step::Draw(name) | Step::State(name) => Use {
                is_stream: matches!(&**name, "X" | "G"),
                is_stencil: name == "Stencil",
                sets_mask: matches!(&**name, "G" | "None"),
            },
            Step::Color { pattern, .. } => Use {
                is_stream: pattern.is_some(),
                ..Use::default()
            },
            _ => Use::default(),
        };
        let unused = unused_settings(&Steps::of(&operations), &fates, true, &about).ok()?;
        let operators = unused.iter().map(|index| &*operations[*index].operator);
        Some(operators.collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn only_what_something_visible_is_drawn_with_is_needed() {
        for (content, expected) in [
            ("« /Pattern cs /P scn 0 0 5 5 re f »", Some("cs scn")),
            ("« /Pattern cs /P scn » 0 0 5 5 re f", Some("")),
            ("« /Pattern cs /P scn » 0 0 5 5 re S", Some("cs scn")),
            ("« /Pattern CS /P SCN » 0 0 5 5 re S", Some("")),
            ("« /Pattern CS /P SCN » (a) Tj", Some("CS SCN")),
            ("« /Pattern CS /P SCN » 1 Tr (a) Tj", Some("")),
            ("« /Pattern cs /P scn » 3 Tr (a) Tj", None),
            ("« /Pattern cs /P scn » 1 g 0 0 5 5 re f", Some("cs scn")),
            ("« /Pattern cs /P scn » /P2 scn 0 0 5 5 re f", Some("scn")),
            ("q « /Pattern cs /P scn » Q 0 0 5 5 re f", Some("cs scn")),
            ("« /Pattern cs /P scn q » 1 g Q 0 0 5 5 re f", Some("")),
            ("« /Pattern cs /P scn » /Image Do", Some("cs scn")),
            ("« /Pattern cs /P scn » /Stencil Do", Some("")),
            ("« /Pattern cs /P scn » /X Do", None),
            ("« 1 0 0 rg » /X Do", Some("")),
            ("« 1 0 0 rg 0 1 0 rg » 0 0 5 5 re f", Some("rg")),
            ("« /G gs 0 0 5 5 re f »", Some("gs")),
            ("« /G gs » 0 0 5 5 re f", None),
            ("« /G gs » /Other gs sh", None),
            ("q « /G gs » Q sh", Some("gs")),
            ("« /Other gs /Other gs » sh", Some("")),
            ("« /G gs » q Q", Some("gs")),
            // Something else of it could matter, and the mask is over.
            ("« /G gs » /None gs 0 0 5 5 re f", None),
        ] {
            assert_eq!(unused(content).as_deref(), expected, "{content}");
        }
    }
}
