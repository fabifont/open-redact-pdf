//! Visual reading order: glyphs clustered into lines, lines ordered down
//! the page, word breaks inferred from gaps.

use crate::text::{ExtractedPageText, Glyph, TextItem};
use pdf_graphics::{Quad, Rect, sort_indices};
use pdf_objects::limits::spend;

/// Fraction of the smaller glyph height that an inter-glyph gap must exceed
/// to count as a word break. Measured against poppler on a real-document
/// corpus: the usable plateau is 0.08 to 0.18, with word joining above 0.20.
const WORD_GAP_HEIGHT_RATIO: f64 = 0.12;

/// The widest gap, in glyph heights, that letter spacing is read into: a
/// glyph height is 0.8 em, and headings are spaced by half an em at most.
const TRACKING_HEIGHT_RATIO: f64 = 1.0;

/// The same for search, which tries both readings. It reaches the letters of
/// a form that has a box for each one.
const MAYBE_TRACKING_HEIGHT_RATIO: f64 = 1.5;

/// How much further than the tracking the pen may move, in glyph heights,
/// inside a letter-spaced word. The other gaps of the run can be kerned below
/// it, and a word adds a word space, 0.3 at least, to the tracking.
const TRACKING_SLACK_HEIGHT_RATIO: f64 = 0.2;

/// The most that kerning takes from a gap, in glyph heights (0.16 em).
const KERN_HEIGHT_RATIO: f64 = 0.2;

/// Up to this many glyph heights (0.2 em) a gap is narrower than the word
/// space of any usual font, and tracking of a heading as often as not.
const NARROW_GAP_HEIGHT_RATIO: f64 = 0.25;

/// The widest gap between two glyphs standing alone that may be tracking
/// when there is no third one to compare with: up to the size of a word
/// space.
const LONE_PAIR_HEIGHT_RATIO: f64 = 0.5;

/// How far, in glyph heights, an accent may be from the place it has on a
/// lower-case letter. TeX raises it by a quarter em over a capital.
const ACCENT_SHIFT_HEIGHT_RATIO: f64 = 0.6;

/// An item as the interpreter produces it: one show operator's text and
/// geometry, plus the half-open range of `glyphs` that operator drew.
/// Where those glyphs land in the visual text is not knowable until every
/// glyph on the page has been placed, so the byte range that turns this
/// into a [`TextItem`] is resolved during assembly.
pub(crate) struct PendingTextItem {
    pub(crate) text: String,
    pub(crate) bbox: Rect,
    pub(crate) quad: Option<Quad>,
    pub(crate) glyph_start: usize,
    pub(crate) glyph_end: usize,
}

impl ExtractedPageText {
    /// Assembles a page from the interpreter's output, computing the
    /// visual-order display artefacts exactly once. Extraction and search
    /// then read the same two arrays, so what a caller reads back and what
    /// a query matches against agree by construction rather than by two
    /// code paths happening to stay in step. Item byte ranges are resolved
    /// here for the same reason: they point into the string built two lines
    /// above them, not into a string a second pass rebuilt.
    pub(crate) fn assemble(
        page_index: usize,
        content_order_text: String,
        items: Vec<PendingTextItem>,
        glyphs: Vec<Glyph>,
    ) -> Self {
        let VisualDisplay {
            display_chars,
            display_to_glyph,
            maybe_space,
            glyph_lines,
            line_dirs,
        } = build_visual_display(&glyphs);
        let byte_prefix = display_byte_prefix(&display_chars);
        let glyph_to_display = invert_display_to_glyph(&display_to_glyph, glyphs.len());
        let items = items
            .into_iter()
            .map(|item| resolve_item_bytes(item, &glyph_to_display, &byte_prefix))
            .collect();
        Self {
            page_index,
            text: display_chars.iter().collect(),
            content_order_text,
            items,
            glyphs,
            display_chars,
            display_to_glyph,
            maybe_space,
            glyph_lines,
            line_dirs,
        }
    }
}

/// Byte offset of every display character, plus a final entry holding the
/// total byte length. Built once per page so resolving an item's range is
/// two lookups rather than a walk from the start of the string.
fn display_byte_prefix(display_chars: &[char]) -> Vec<usize> {
    let mut prefix = Vec::with_capacity(display_chars.len() + 1);
    let mut offset = 0usize;
    prefix.push(offset);
    for character in display_chars {
        offset += character.len_utf8();
        prefix.push(offset);
    }
    prefix
}

/// Inverse of `display_to_glyph`: for each glyph, the display position it
/// occupies, or `None` for a glyph the visual pass left out (invisible
/// glyphs, which are kept for redaction but never shown). Every glyph is
/// emitted at most once, so the inverse is a plain scatter.
fn invert_display_to_glyph(
    display_to_glyph: &[Option<usize>],
    glyph_count: usize,
) -> Vec<Option<usize>> {
    let mut glyph_to_display = vec![None; glyph_count];
    for (display_index, glyph_index) in display_to_glyph.iter().enumerate() {
        if let Some(glyph_index) = glyph_index {
            if let Some(slot) = glyph_to_display.get_mut(*glyph_index) {
                *slot = Some(display_index);
            }
        }
    }
    glyph_to_display
}

/// Turns one show operator's glyph range into a byte range of the visual
/// text: the span from the first to the last display position any of its
/// glyphs occupies. Visual ordering can move a run's glyphs apart, so the
/// span is the smallest one containing all of them rather than a run of
/// exactly the item's own characters.
fn resolve_item_bytes(
    item: PendingTextItem,
    glyph_to_display: &[Option<usize>],
    byte_prefix: &[usize],
) -> TextItem {
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for glyph_index in item.glyph_start..item.glyph_end {
        let Some(Some(display_index)) = glyph_to_display.get(glyph_index).copied() else {
            continue;
        };
        first = Some(first.map_or(display_index, |current: usize| current.min(display_index)));
        last = Some(last.map_or(display_index, |current: usize| current.max(display_index)));
    }
    // An item exists only because at least one visible glyph produced a
    // character, and every visible glyph is placed in the visual display,
    // so both ends are always found in practice. The empty range keeps a
    // hypothetical gap slicing cleanly instead of panicking.
    let (byte_start, byte_end) = match (first, last) {
        (Some(first), Some(last)) => (
            byte_prefix.get(first).copied().unwrap_or(0),
            byte_prefix.get(last + 1).copied().unwrap_or(0),
        ),
        _ => (0, 0),
    };
    TextItem {
        text: item.text,
        bbox: item.bbox,
        quad: item.quad,
        byte_start,
        byte_end,
    }
}

/// One visual-order pass over a page. The line arrays are numbered against
/// the display arrays produced in the same pass, so a consumer reading a
/// glyph's line and a consumer reading the display string are talking about
/// the same line; recomputing either separately is what would let them
/// drift.
struct VisualDisplay {
    display_chars: Vec<char>,
    display_to_glyph: Vec<Option<usize>>,
    maybe_space: Vec<bool>,
    glyph_lines: Vec<Option<u32>>,
    line_dirs: Vec<(f64, f64)>,
}

fn build_visual_display(glyphs: &[Glyph]) -> VisualDisplay {
    let accents = attach_accents(glyphs);
    let mut lines = build_visual_lines(glyphs, &accents);
    for line in &mut lines {
        let dir = line.dir;
        sort_indices(&mut line.indices, &mut |left, right| {
            let start = |index: usize| glyph_along_extent(&glyphs[index], dir).0;
            in_order(start(left), start(right))
        });
    }
    // Lines are ordered against each other in one common frame. A line's
    // own perpendicular coordinate is meaningless outside its own writing
    // direction (for upright text it is a y, for a quarter-turn run it is
    // a signed x), so comparing them directly would splice a vertical
    // margin label into the middle of the horizontal reading flow at a
    // position decided by an unrelated axis.
    let frame = dominant_line_direction(&lines);
    let mut ranked: Vec<(f64, LineCluster)> = lines
        .into_iter()
        .map(|line| (average_line_perp(glyphs, &line, frame), line))
        .collect();
    ranked.sort_by(|(left, _), (right, _)| in_order(*right, *left));
    let lines: Vec<LineCluster> = ranked.into_iter().map(|(_, line)| line).collect();

    // Recorded after the cross-line sort, so a line index means the same
    // thing to a glyph consumer and to a reader of the display string.
    let line_dirs = lines.iter().map(|line| line.dir).collect::<Vec<_>>();
    let mut glyph_lines = vec![None; glyphs.len()];

    let mut display_chars = Vec::new();
    let mut display_to_glyph = Vec::new();
    let mut maybe_space = Vec::new();
    let mut emit = |character: char, glyph_index: Option<usize>, maybe: bool| {
        display_chars.push(character);
        display_to_glyph.push(glyph_index);
        maybe_space.push(maybe);
    };
    for (line_index, line) in lines.iter().enumerate() {
        if line_index > 0 {
            emit('\n', None, false);
        }
        let mut gaps = word_gaps(glyphs, line).into_iter();
        for (position, glyph_index) in line.indices.iter().enumerate() {
            let marks = accents.marks_of(*glyph_index);
            let gap = gaps.next().unwrap_or(WordGap::None);
            let joined = gap == WordGap::MaybeTracking;
            let character = match glyphs[*glyph_index].text {
                // What an accent stands on when it replaces the dot.
                'ı' if !marks.is_empty() => 'i',
                'ȷ' if !marks.is_empty() => 'j',
                other => other,
            };
            let doubtful = if character.is_whitespace() {
                leaves_no_gap(glyphs, line, position)
            } else {
                joined && marks.is_empty()
            };
            emit(character, Some(*glyph_index), doubtful);
            glyph_lines[*glyph_index] = Some(line_index as u32);
            for (position, accent) in marks.iter().enumerate() {
                let mark = combining_mark(glyphs[*accent].text).unwrap_or(glyphs[*accent].text);
                emit(mark, Some(*accent), joined && position + 1 == marks.len());
                glyph_lines[*accent] = Some(line_index as u32);
            }
            match gap {
                WordGap::None | WordGap::MaybeTracking => {}
                WordGap::Space => emit(' ', None, false),
                WordGap::MaybeSpace => emit(' ', None, true),
            }
        }
    }
    VisualDisplay {
        display_chars,
        display_to_glyph,
        maybe_space,
        glyph_lines,
        line_dirs,
    }
}

/// What the gap between two neighbours of a line reads as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordGap {
    None,
    Space,
    /// Shown as a space, but it can be letter spacing.
    MaybeSpace,
    /// Shown as nothing, because it looks like letter spacing. It can be a
    /// space.
    MaybeTracking,
}

/// Whether the space glyph at `position` of a line shows no gap, because the
/// glyphs around it are as close as two letters. Ghostscript writes `VA T`
/// with a `Tc` and a `Tw` that take the whole space back.
fn leaves_no_gap(glyphs: &[Glyph], line: &LineCluster, position: usize) -> bool {
    let glyph_at = |position: usize| {
        let glyph = &glyphs[*line.indices.get(position)?];
        (!glyph.text.is_whitespace()).then_some(glyph)
    };
    let (Some(left), Some(right)) = (glyph_at(position.wrapping_sub(1)), glyph_at(position + 1))
    else {
        return false;
    };
    PairGap::new(left, right, line.dir).shown <= WORD_GAP_HEIGHT_RATIO
}

/// The distances between two neighbours of a line, in glyph heights. The
/// height is the one across the line, whichever way the line runs.
struct PairGap {
    /// From the end of the one to the start of the other.
    shown: f64,
    /// The same without character spacing: from where the pen was left.
    moved: f64,
    /// From start to start and from centre to centre.
    pitches: [f64; 2],
    /// Two characters of one glyph.
    same_glyph: bool,
    /// The first glyph has a width. Otherwise its advance is in the gap too,
    /// and the gap says little.
    has_width: bool,
}

impl PairGap {
    fn new(left: &Glyph, right: &Glyph, dir: (f64, f64)) -> Self {
        let height = glyph_height(left, dir)
            .min(glyph_height(right, dir))
            .max(1.0);
        let one = glyph_along_extent(left, dir);
        let other = glyph_along_extent(right, dir);
        let shown = (other.0 - one.1) / height;
        Self {
            shown,
            moved: shown - left.trailing_gap / height,
            pitches: [
                (other.0 - one.0) / height,
                (other.0 + other.1 - one.0 - one.1) / (2.0 * height),
            ],
            same_glyph: one == other && one.0 < one.1,
            has_width: left.width_units > 0.0,
        }
    }

    fn is_wide(&self) -> bool {
        self.moved > WORD_GAP_HEIGHT_RATIO
    }
}

/// Reads the gap after each glyph of a line but the last.
///
/// A gap is measured from where the pen was left, so character spacing (`Tc`)
/// is not part of it. A producer can also space letters by moving the pen
/// itself, as Chromium does for CSS `letter-spacing`, and then nearly every
/// glyph stands alone. In a run of such glyphs the common gap is the tracking
/// and a word starts where the pen moved further than that. The run is also
/// measured by the distance between the starts and between the centres of its
/// glyphs, because the boxes of a form have equal pitches and not equal gaps.
/// A kerned pair (`VA`, `To`) can be as close as in ordinary text and still
/// belongs to its run.
///
/// The other way round, Ghostscript writes a word space as the `Tc` of a pair
/// of glyphs. Character spacing that the pairs around it do not have is a gap.
///
/// Single letters that really are words look the same (`1 2 3`), so the
/// result says where it is not sure, and search tries both.
fn word_gaps(glyphs: &[Glyph], line: &LineCluster) -> Vec<WordGap> {
    // Pair `k` lies between the glyphs `k` and `k + 1` of the line.
    let pairs = line
        .indices
        .windows(2)
        .map(|pair| PairGap::new(&glyphs[pair[0]], &glyphs[pair[1]], line.dir))
        .collect::<Vec<_>>();
    let character = |index: usize| glyphs[line.indices[index]].text;
    let is_space = |index: usize| character(index).is_whitespace();
    let mut gaps = (0..pairs.len())
        .map(|index| {
            let pair = &pairs[index];
            if pair.is_wide() {
                return WordGap::Space;
            }
            // Character spacing that shows.
            if !pair.has_width
                || pair.shown <= KERN_HEIGHT_RATIO
                || is_space(index)
                || is_space(index + 1)
            {
                return WordGap::None;
            }
            // Two such gaps are around a word of one letter, more are tracking.
            // So is one that the pen moves on from (`of` in tracked text).
            let is_similar = |other: &&PairGap| other.shown > pair.shown / 2.0;
            let before = pairs[..index].iter().rev().take_while(is_similar);
            let after = pairs[index..].iter().take_while(is_similar);
            let mut similar = 0;
            let mut moved_on = false;
            for other in before.take(3).chain(after.take(3)) {
                similar += 1;
                moved_on |= other.is_wide() && other.shown - other.moved > pair.shown / 2.0;
            }
            if similar <= 2 && similar < pairs.len() && !moved_on {
                WordGap::MaybeSpace
            } else {
                WordGap::MaybeTracking
            }
        })
        .collect::<Vec<_>>();

    let runs = spaced_runs(&pairs, |pair| is_space(pair) || is_space(pair + 1));
    for run in runs {
        let members = || run.clone().filter(|pair| !pairs[*pair].same_glyph);
        // A producer that writes a space glyph between spaced words leaves
        // no word of ordinary width to the gaps.
        let writes_spaces = run.clone().skip(1).any(is_space);
        // A formula is set with a space around each sign.
        let formula = run
            .clone()
            .skip(1)
            .any(|pair| "+<=>*/|±·×÷∈−∗∼≈≠≤≥⋅".contains(character(pair)));

        // Two thirds of the gaps are the tracking or more: words have three
        // letters and more, and kerned pairs are fewer still.
        let count = |is_counted: &dyn Fn(f64) -> bool| {
            members()
                .filter(|pair| is_counted(pairs[*pair].moved))
                .count()
        };
        let below = count(&|_| true).saturating_sub(1) / 3;
        // Halving a range instead of sorting: a sort is a kilobyte of the
        // bundle, and a thousandth of a glyph height is exact enough.
        let (mut low, mut regular) = (-KERN_HEIGHT_RATIO, MAYBE_TRACKING_HEIGHT_RATIO);
        for _ in 0..11 {
            let middle = (low + regular) / 2.0;
            if count(&|gap| gap <= middle) > below {
                regular = middle;
            } else {
                low = middle;
            }
        }
        let widest_letter_gap = regular
            + if writes_spaces {
                2.0 * TRACKING_SLACK_HEIGHT_RATIO
            } else {
                TRACKING_SLACK_HEIGHT_RATIO
            };
        // The least pitch but one, as in a short run the second can be the
        // word gap.
        let rank = usize::from(run.len() > 4);
        let mut least = [[f64::INFINITY; 2]; 2];
        let mut least_wide = f64::INFINITY;
        for pair in members() {
            for (least, pitch) in least.iter_mut().zip(pairs[pair].pitches) {
                if pitch < least[0] {
                    *least = [pitch, least[0]];
                } else {
                    least[1] = least[1].min(pitch);
                }
            }
            if pairs[pair].is_wide() {
                least_wide = least_wide.min(pairs[pair].moved);
            }
        }

        // Kerning is for some pairs. Where most pairs are far closer than the
        // wide ones, they are ordinary words with narrow spaces.
        let wide = count(&|gap| gap >= least_wide);
        let far = count(&|gap| gap < least_wide - KERN_HEIGHT_RATIO / 2.0);
        let is_tracking = |pair: usize| {
            let pair = &pairs[pair];
            wide >= far
                && (writes_spaces && !pair.has_width
                    || pair.moved <= widest_letter_gap
                    || (0..2).any(|kind| {
                        pair.pitches[kind] <= least[kind][rank] + WORD_GAP_HEIGHT_RATIO
                    }))
        };
        let several = members().filter(|pair| is_tracking(*pair)).count() > 1;
        let widest = if writes_spaces {
            MAYBE_TRACKING_HEIGHT_RATIO
        } else {
            TRACKING_HEIGHT_RATIO
        };
        for pair in members() {
            let width = pairs[pair].moved;
            let is_wide = pairs[pair].is_wide();
            if is_tracking(pair) && (several || width <= LONE_PAIR_HEIGHT_RATIO) {
                if several && !formula && width <= widest {
                    gaps[pair] = WordGap::MaybeTracking;
                } else if is_wide {
                    gaps[pair] = WordGap::MaybeSpace;
                }
            } else if is_wide && width <= widest_letter_gap + WORD_GAP_HEIGHT_RATIO / 2.0 {
                gaps[pair] = WordGap::MaybeSpace;
            }
        }
    }
    for (pair, gap) in pairs.iter().zip(&mut gaps) {
        if *gap == WordGap::Space && pair.moved <= NARROW_GAP_HEIGHT_RATIO {
            *gap = WordGap::MaybeSpace;
        }
    }
    gaps
}

/// The runs of neighbouring pairs that can be letter-spaced text: wide gaps,
/// and between and beside them gaps that kerning can have made of the same.
fn spaced_runs(
    pairs: &[PairGap],
    beside_space: impl Fn(usize) -> bool,
) -> Vec<std::ops::Range<usize>> {
    let spaced = |pair: &PairGap| pair.is_wide() && pair.moved <= MAYBE_TRACKING_HEIGHT_RATIO;
    let mut member = pairs.iter().map(spaced).collect::<Vec<_>>();
    let mut start = 0;
    while start < pairs.len() {
        let mut end = start;
        while end < pairs.len() && !pairs[end].is_wide() {
            end += 1;
        }
        // The close pairs `start..end`, and the narrower gap beside them.
        let beside = [start.wrapping_sub(1), end]
            .iter()
            .filter_map(|pair| pairs.get(*pair).filter(|pair| spaced(pair)))
            .map(|pair| pair.moved)
            .fold(f64::INFINITY, f64::min);
        let kerned = pairs[start..end]
            .iter()
            .all(|pair| pair.same_glyph || pair.moved >= beside - KERN_HEIGHT_RATIO);
        member[start..end].fill(kerned);
        start = end + 1;
    }

    // A glyph at the end of a run that touches its other neighbour belongs to
    // a word that is not spaced.
    let touches = |pair: usize| {
        pairs.get(pair).is_some_and(|pair| !pair.is_wide()) && !member[pair] && !beside_space(pair)
    };
    let mut runs = Vec::new();
    let mut end = 0;
    while end < pairs.len() {
        let mut first = end;
        while end < pairs.len() && member[end] {
            end += 1;
        }
        let mut last = end;
        end = last.max(first + 1);
        if first < last && touches(first.wrapping_sub(1)) {
            first += 1;
        }
        if first < last && touches(last) {
            last -= 1;
        }
        if first < last {
            runs.push(first..last);
        }
    }
    runs
}

/// The accents a page draws over or under a letter as glyphs of their own:
/// for each glyph, the glyph of the letter it stands on.
#[derive(Debug, Default)]
struct Accents(Vec<Option<usize>>);

/// How far apart in drawing order an accent and its letter may be: a letter
/// can have two.
const ACCENT_REACH: usize = 2;

impl Accents {
    fn is_accent(&self, glyph_index: usize) -> bool {
        self.0.get(glyph_index).copied().flatten().is_some()
    }

    fn marks_of(&self, base: usize) -> Vec<usize> {
        (base.saturating_sub(ACCENT_REACH)..=base + ACCENT_REACH)
            .filter(|index| self.0.get(*index) == Some(&Some(base)))
            .collect()
    }
}

/// Finds the letter each accent stands on. TeX draws `é` as an acute accent,
/// a move back and an `e`; others draw a combining mark after the letter,
/// with no width. Such an accent is no character of its own to a reader, and
/// one raised over a capital would even make a line of its own.
fn attach_accents(glyphs: &[Glyph]) -> Accents {
    let base_of = |index: usize| -> Option<usize> {
        let accent = &glyphs[index];
        if !accent.visible || !accent.has_text {
            return None;
        }
        combining_mark(accent.text)?;
        let dir = glyph_baseline_dir(accent);
        let (along, perp) = glyph_axis_coords(accent, dir);
        let extent = glyph_along_extent(accent, dir);
        let accent_height = glyph_height(accent, dir);
        let centre_offset = |base_index: usize| -> Option<f64> {
            let base = glyphs.get(base_index)?;
            let base_dir = glyph_baseline_dir(base);
            let (start, end) = glyph_along_extent(base, dir);
            let height = glyph_height(base, dir).min(accent_height);
            let slack = height * 0.02;
            let (base_along, base_perp) = glyph_axis_coords(base, dir);
            let stands_on = base.visible
                && base.has_text
                && base.text.is_alphabetic()
                && dir.0 * base_dir.0 + dir.1 * base_dir.1 > 0.999
                && (start - slack..=end + slack).contains(&along)
                && (perp - base_perp).abs() <= height * ACCENT_SHIFT_HEIGHT_RATIO;
            stands_on.then(|| (base_along - along).abs())
        };
        // An accent without a width says nothing about its centre, and is
        // drawn after its letter.
        let has_width = extent.1 - extent.0 > accent_height * 0.05;
        let mut nearest: Option<(usize, f64)> = None;
        for distance in 1..=ACCENT_REACH {
            for base in [index.checked_sub(distance), Some(index + distance)] {
                let Some(base) = base else { continue };
                let Some(offset) = centre_offset(base) else {
                    continue;
                };
                if nearest.is_none_or(|(_, least)| has_width && offset < least) {
                    nearest = Some((base, offset));
                }
            }
        }
        nearest.map(|(base, _)| base)
    };
    Accents((0..glyphs.len()).map(base_of).collect())
}

/// The combining mark for an accent, given as that or as a character of its
/// own.
fn combining_mark(character: char) -> Option<char> {
    Some(match character {
        '\u{300}'..='\u{36F}' => character,
        '`' | 'ˋ' => '\u{300}',
        '´' | 'ˊ' => '\u{301}',
        '^' | 'ˆ' => '\u{302}',
        '~' | '˜' => '\u{303}',
        '¯' | 'ˉ' => '\u{304}',
        '˘' => '\u{306}',
        '˙' => '\u{307}',
        '¨' => '\u{308}',
        '˚' => '\u{30A}',
        '˝' => '\u{30B}',
        'ˇ' => '\u{30C}',
        '¸' => '\u{327}',
        '˛' => '\u{328}',
        _ => return None,
    })
}

/// Per-line aggregates maintained during the greedy grouping pass.
/// `dir` is the writing direction of the glyph that seeded the line, so
/// glyphs on a different writing axis can never join it. `anchor_perp`
/// is the perpendicular coordinate of that same first glyph and never
/// changes, because using a fixed reference instead of a running mean prevents
/// accumulated drift letting near-boundary glyphs from adjacent rows
/// creep in. `height_ref` is the maximum glyph bbox height seen so far;
/// updates are O(1) on each join.
struct LineCluster {
    indices: Vec<usize>,
    dir: (f64, f64),
    anchor_perp: f64,
    height_ref: f64,
}

fn build_visual_lines(glyphs: &[Glyph], accents: &Accents) -> Vec<LineCluster> {
    let mut indices = (0..glyphs.len())
        .filter(|i| glyphs[*i].visible && glyphs[*i].has_text && !accents.is_accent(*i))
        .collect::<Vec<_>>();
    // Deterministic sort: primary perpendicular coordinate descending,
    // secondary along-baseline start ascending, with no threshold-based
    // bucketing. A tolerant bucket (e.g. 1.5 pt) produced an intransitive
    // comparator: two close-but-distinct lines would interleave in the
    // sorted output, scrambling their characters once per-line sorting
    // ran. Both keys are derived from the glyph alone, so the comparator
    // stays a total order even when the page mixes writing directions.
    // For horizontal text they are exactly the bbox y-centre and bbox.x.
    // Line grouping itself is handled by the anchor-based check below,
    // which tolerates intra-line jitter from subscripts or baseline
    // adjustments via the proportional `height_ref * 0.10` window.
    sort_indices(&mut indices, &mut |left, right| {
        let (left_perp, left_along) = glyph_sort_key(&glyphs[left]);
        let (right_perp, right_along) = glyph_sort_key(&glyphs[right]);
        in_order(right_perp, left_perp).then_with(|| in_order(left_along, right_along))
    });

    let mut clusters: Vec<LineCluster> = Vec::new();
    let mut rows: Vec<Rows> = Vec::new();
    for glyph_index in indices {
        let glyph = &glyphs[glyph_index];
        let glyph_dir = glyph_baseline_dir(glyph);
        let glyph_height = glyph_height(glyph, glyph_dir);

        // The first line that takes it. Pages have few writing directions.
        if !spend(rows.len()) {
            break;
        }
        let fits = |line: &usize| {
            let cluster = &clusters[*line];
            let last_along = cluster
                .indices
                .last()
                .map(|i| glyph_along_extent(&glyphs[*i], cluster.dir).0);
            spend(1) && glyph_fits_line(cluster, glyph, glyph_dir, last_along)
        };
        let target = rows
            .iter()
            .filter_map(|rows| rows.near(glyph, glyph_height).find(fits))
            .min();

        let line = target.unwrap_or(clusters.len());
        let same_dir = rows.iter().position(|rows| rows.dir == glyph_dir);
        match clusters.get_mut(line) {
            Some(cluster) => {
                cluster.indices.push(glyph_index);
                if glyph_height > cluster.height_ref {
                    cluster.height_ref = glyph_height;
                    let dir = cluster.dir;
                    if let Some(rows) = rows.iter_mut().find(|rows| rows.dir == dir) {
                        rows.height = rows.height.max(glyph_height);
                    }
                }
            }
            None => {
                let cluster = LineCluster {
                    indices: vec![glyph_index],
                    dir: glyph_dir,
                    anchor_perp: glyph_axis_coords(glyph, glyph_dir).1,
                    // Floor at 1pt to keep the tolerance non-degenerate when
                    // the first glyph happens to be zero-height (defensive
                    // only; real glyphs always have positive bbox height).
                    height_ref: glyph_height.max(1.0),
                };
                let at = same_dir.unwrap_or_else(|| {
                    rows.push(Rows::along(glyph_dir));
                    rows.len() - 1
                });
                rows[at].add(line, &cluster);
                clusters.push(cluster);
            }
        }
    }
    clusters
}

/// The lines written along exactly one direction, in the order they were
/// begun. The glyphs come from the top down, so that is the order of the
/// anchors as well, and the few lines a glyph can belong to are found without
/// asking all of them.
struct Rows {
    dir: (f64, f64),
    /// The anchor of each line and its index.
    lines: Vec<(f64, usize)>,
    /// The largest `height_ref` among them.
    height: f64,
    /// False once an anchor is not a number, or not where it should be.
    is_sorted: bool,
}

impl Rows {
    fn along(dir: (f64, f64)) -> Self {
        Self {
            dir,
            lines: Vec::new(),
            height: 0.0,
            is_sorted: true,
        }
    }

    fn add(&mut self, line: usize, cluster: &LineCluster) {
        let anchor = cluster.anchor_perp;
        let above = self.lines.last().map_or(f64::INFINITY, |(last, _)| *last);
        self.is_sorted &= anchor <= above;
        self.height = self.height.max(cluster.height_ref);
        self.lines.push((anchor, line));
    }

    /// Those whose anchor is near enough for the glyph, by the tolerance of
    /// [`glyph_fits_line`] for the highest line.
    fn near(&self, glyph: &Glyph, glyph_height: f64) -> impl Iterator<Item = usize> + '_ {
        let perp = glyph_axis_coords(glyph, self.dir).1;
        let reach = self.height.max(glyph_height) * 0.10;
        let range = if self.is_sorted && (perp + reach).is_finite() {
            let from = self
                .lines
                .partition_point(|(anchor, _)| *anchor > perp + reach);
            let to = self
                .lines
                .partition_point(|(anchor, _)| *anchor >= perp - reach);
            from..to
        } else {
            0..self.lines.len()
        };
        self.lines[range].iter().map(|(_, line)| *line)
    }
}

/// The order of two numbers, in which one that is not a number has a place
/// too: a sort may panic when the order it is given is none.
fn in_order(left: f64, right: f64) -> std::cmp::Ordering {
    // Adding zero makes the two zeros equal.
    (left + 0.0).total_cmp(&(right + 0.0))
}

/// Perpendicular distance below which two glyphs are on the same row by
/// definition. No layout separates two rows by a millionth of a point,
/// and page-space coordinates cannot carry more residue than that: a
/// 14400 pt maximum page dimension against a 1e-16 relative epsilon,
/// a few matrix operations deep, is on the order of 1e-11 pt. Both
/// failure directions are therefore harmless, which is what makes a
/// fixed epsilon defensible here and not in the ordering key.
const SAME_ROW_PERP_EPSILON: f64 = 1e-6;

/// Anchor-based line membership check, expressed in the line's own axes.
/// A glyph fits the line iff it is written along the same axis, its
/// perpendicular coordinate is within `height_ref * 0.10` of the line's
/// fixed anchor, AND, when it sits on a *measurably* different
/// perpendicular coordinate, its along-baseline start does not fall
/// behind the most-recently placed glyph's. The `1e-6` epsilon on the
/// tolerance test keeps rows exactly at the boundary distance on the
/// split side.
fn glyph_fits_line(
    cluster: &LineCluster,
    glyph: &Glyph,
    glyph_dir: (f64, f64),
    last_along_start: Option<f64>,
) -> bool {
    // Same writing axis. The dot product of two unit vectors exceeds
    // 0.999 only for directions within ~2.6 degrees of each other, so a
    // glyph rotated away from the line, or running backwards along the
    // same axis, starts a line of its own.
    if cluster.dir.0 * glyph_dir.0 + cluster.dir.1 * glyph_dir.1 <= 0.999 {
        return false;
    }
    let glyph_height = glyph_height(glyph, glyph_dir);
    let new_height_ref = cluster.height_ref.max(glyph_height);
    let perp_tolerance = new_height_ref * 0.10;
    let perp_distance = (glyph_axis_coords(glyph, cluster.dir).1 - cluster.anchor_perp).abs();
    if perp_distance + 1e-6 >= perp_tolerance {
        return false;
    }
    // Monotonicity guard. Two rows can sit closer than the tolerance
    // above, and then the only thing that separates them is that the
    // second row restarts: a glyph whose along-baseline start falls
    // behind the most-recently placed glyph's belongs to a different
    // row. Compare the *start* of each glyph's extent (not its end)
    // because aggressive TJ-array kerning in compressed text blocks
    // makes successive glyph boxes overlap heavily; the start of the
    // most-recently appended glyph is a reliable "line watermark".
    //
    // The guard only applies to a glyph that is measurably off the
    // line's anchor, because it reads the feeder order as if it were
    // the along-baseline order, and that only holds between glyphs the
    // feeder could actually order. Glyphs whose perpendicular
    // coordinates agree to within floating-point residue, which covers
    // every glyph of an off-axis line where the projections mix x and y, are fed
    // in an order decided by that residue, and rejecting them here is
    // what shredded an angled line into one cluster per glyph. Their
    // order is not this function's problem: it is settled by sorting
    // each finished line along its own baseline.
    if perp_distance > SAME_ROW_PERP_EPSILON {
        if let Some(last_along) = last_along_start {
            let kerning_slack = 1.0;
            if glyph_along_extent(glyph, cluster.dir).0 + kerning_slack < last_along {
                return false;
            }
        }
    }
    true
}

/// Mean perpendicular coordinate of the line's glyphs, measured in
/// `frame` rather than in the line's own direction, so that lines written
/// on different axes are comparable numbers.
fn average_line_perp(glyphs: &[Glyph], line: &LineCluster, frame: (f64, f64)) -> f64 {
    let total = line
        .indices
        .iter()
        .map(|glyph_index| glyph_axis_coords(&glyphs[*glyph_index], frame).1)
        .sum::<f64>();
    total / line.indices.len().max(1) as f64
}

/// The direction the page is mostly written in: the direction carrying
/// the most glyphs *in total*, not the direction of the single longest
/// line. A rotated watermark or a vertical margin stamp is routinely
/// longer than any one body line while being a small fraction of the
/// page, and letting it pick the frame ranks every body line by its
/// centre x instead of its y, so the page reads in order of line width.
/// Directions are bucketed with the same tolerance line membership uses,
/// so two lines of one paragraph cannot land in different buckets over a
/// last-bit difference. The first bucket to reach the maximum wins, which
/// makes the choice stable. A page with no glyphs yields the page's own
/// axes, and so does any page written entirely upright, which makes the
/// cross-line ordering reduce to "topmost first" exactly as it does for
/// horizontal-only documents.
fn dominant_line_direction(lines: &[LineCluster]) -> (f64, f64) {
    let mut weights: Vec<((f64, f64), usize)> = Vec::new();
    for line in lines {
        let bucket = weights
            .iter_mut()
            .find(|(dir, _)| dir.0 * line.dir.0 + dir.1 * line.dir.1 > 0.999);
        match bucket {
            Some((_, weight)) => *weight += line.indices.len(),
            None => weights.push((line.dir, line.indices.len())),
        }
    }
    weights
        .iter()
        .min_by_key(|(_, weight)| std::cmp::Reverse(*weight))
        .map(|(dir, _)| *dir)
        .unwrap_or((1.0, 0.0))
}

/// Feeder-sort key for the grouping pass: the glyph's perpendicular
/// coordinate and the start of its along-baseline extent, both measured
/// in the glyph's *own* writing direction. Deriving both from a single
/// glyph keeps the comparator transitive on pages that mix directions.
fn glyph_sort_key(glyph: &Glyph) -> (f64, f64) {
    let dir = glyph_baseline_dir(glyph);
    (
        glyph_axis_coords(glyph, dir).1,
        glyph_along_extent(glyph, dir).0,
    )
}

/// Unit vector along the glyph's advance direction in page space. Derived
/// from the glyph quad's first edge, so it stays correct for rotated and
/// skewed text where the axis-aligned bounding rect does not. A glyph
/// whose advance is zero has no edge to measure and falls back to the
/// horizontal axis; on a rotated line such a glyph lands on a line of its
/// own, which is the pre-existing behaviour for every rotated glyph.
fn glyph_baseline_dir(glyph: &Glyph) -> (f64, f64) {
    let [start, advance_corner, _, _] = glyph.quad.points;
    let (dx, dy) = (advance_corner.x - start.x, advance_corner.y - start.y);
    let length = dx.hypot(dy);
    if length <= 1e-9 {
        (1.0, 0.0)
    } else {
        (dx / length, dy / length)
    }
}

/// Glyph centre projected onto the line's own axes: distance along the
/// baseline, and distance perpendicular to it. The centre is taken from
/// the bounding rect, which is the same point as the quad's centre: a
/// glyph quad is a parallelogram, so its bounding rect is centred on it.
/// For `dir = (1.0, 0.0)` this returns exactly (centre x, centre y).
fn glyph_axis_coords(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let centre_x = glyph.bbox.x + glyph.bbox.width / 2.0;
    let centre_y = glyph.bbox.y + glyph.bbox.height / 2.0;
    (
        centre_x * dir.0 + centre_y * dir.1,
        -centre_x * dir.1 + centre_y * dir.0,
    )
}

/// The glyph's extent along `dir`, as (start, end), measured on the edge
/// that runs in the writing direction. The box of a slanted glyph leans over
/// its neighbour, and that is not where the pen was. For `dir = (1.0, 0.0)`
/// and an upright glyph this returns exactly (bbox.x, bbox.max_x()).
pub(crate) fn glyph_along_extent(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let [first, second, _, _] = glyph.quad.points;
    let first = first.x * dir.0 + first.y * dir.1;
    let second = second.x * dir.0 + second.y * dir.1;
    (first.min(second), first.max(second))
}

/// The glyph's extent perpendicular to `dir`, as (start, end), signed the
/// same way as [`glyph_axis_coords`]'s second component so the two can be
/// mixed in one frame. Taken from the quad rather than the bounding rect,
/// so a rotated glyph reports the height it actually has across its own
/// line instead of the inflated axis-aligned one. For `dir = (1.0, 0.0)`
/// this returns exactly (bbox.y, bbox.max_y()).
pub(crate) fn glyph_perp_extent(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    for point in glyph.quad.points {
        let perp = -point.x * dir.1 + point.y * dir.0;
        start = start.min(perp);
        end = end.max(perp);
    }
    (start, end)
}

/// How high the glyph is across a line written along `dir`. Its bounding rect
/// says that only for upright text: on a quarter turn the height of the rect
/// is the advance.
fn glyph_height(glyph: &Glyph, dir: (f64, f64)) -> f64 {
    let (start, end) = glyph_perp_extent(glyph, dir);
    end - start
}

#[cfg(test)]
mod tests {
    use super::{
        Accents, WORD_GAP_HEIGHT_RATIO, build_visual_lines, glyph_along_extent, glyph_axis_coords,
        glyph_baseline_dir,
    };
    use crate::search::search_page_text;
    use crate::test_glyphs::{
        make_glyph, make_glyph_with_height, make_rotated_glyph, make_transformed_glyph, page_of,
    };
    use crate::text::{ExtractedPageText, Glyph};
    use pdf_graphics::Matrix;

    #[test]
    fn angled_lines_group_and_read_correctly_at_every_angle() {
        // The clustering keys are constant along a line only in exact
        // arithmetic. At any angle that is not a multiple of 90 degrees
        // the projections mix x and y, so they carry residue, the feeder
        // sort orders glyphs of one line by that residue, and a
        // restart-guard that trusts the feeder order rejects every glyph
        // from its own line. Each of these angles produced one cluster
        // per glyph, and no search hit at all, before the guard was
        // restricted to glyphs that are measurably off the line.
        for degrees in [
            -45.0, -1.0, -0.35, -0.1, 0.0, 0.35, 1.0, 5.0, 15.0, 45.0, 60.0, 89.0, 90.0, 180.0,
            270.0,
        ] {
            let radians: f64 = degrees * std::f64::consts::PI / 180.0;
            // Five decimals is what a producer writes into a Tm operand.
            let round = |value: f64| (value * 1e5).round() / 1e5;
            let (cos, sin) = (round(radians.cos()), round(radians.sin()));
            let text_to_page = Matrix {
                a: cos,
                b: sin,
                c: -sin,
                d: cos,
                e: 200.0,
                f: 300.0,
            };
            let glyphs = "Angled"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(character, index as f64 * 9.5, text_to_page)
                })
                .collect::<Vec<_>>();
            let page = page_of("Angled", glyphs);
            assert_eq!(
                build_visual_lines(&page.glyphs, &Accents::default()).len(),
                1,
                "{degrees} degrees: the line must stay in one cluster"
            );
            assert_eq!(
                page.text, "Angled",
                "{degrees} degrees: wrong reading order"
            );
        }
    }

    #[test]
    fn nearly_coincident_rows_are_split_by_the_restart_guard() {
        // Two rows 0.5pt apart with 12pt boxes: the anchor tolerance is
        // 1.2pt, so the perpendicular test alone merges them and only the
        // restart guard separates them. This is the case the guard exists
        // for, and it stays armed because the rows are measurably apart.
        // The lower row is the shorter one so that every one of its
        // glyphs starts behind the upper row's last glyph; a glyph at or
        // past that watermark is allowed to join, which is long-standing
        // behaviour of this guard and not what the test is about.
        let mut glyphs = Vec::new();
        for (index, character) in "ABCD".chars().enumerate() {
            glyphs.push(make_glyph_with_height(
                character,
                10.0 + index as f64 * 10.0,
                694.0,
                12.0,
            ));
        }
        for (index, character) in "EF".chars().enumerate() {
            glyphs.push(make_glyph_with_height(
                character,
                10.0 + index as f64 * 10.0,
                693.5,
                12.0,
            ));
        }
        let page = page_of("ABCDEF", glyphs);
        assert_eq!(
            build_visual_lines(&page.glyphs, &Accents::default()).len(),
            2,
            "a row that restarts must not join the row above it"
        );
        assert_eq!(page.text, "ABCD\nEF");
    }

    #[test]
    fn a_vertical_run_does_not_split_the_horizontal_reading_flow() {
        // Two upright lines and a quarter-turn label that sits above both
        // of them at x = 500. Measured in its own frame the label's
        // perpendicular coordinate is +500, which falls between the two
        // upright lines' y coordinates and splices the label between
        // them. Measured in the page's dominant frame it is the label's
        // y, which puts it where it actually is: above both. Which
        // direction wins the frame is pinned separately, by
        // `a_long_rotated_stamp_does_not_reframe_the_whole_page`.
        let upright = |text: &str, x: f64, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(character, index as f64 * 9.5, Matrix::translate(x, y))
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha", 60.0, 700.0);
        glyphs.extend(upright("Bravo", 60.0, 300.0));
        glyphs.extend(
            "Vert"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(270).multiply(Matrix::translate(500.0, 760.0)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let label_dir = glyph_baseline_dir(&glyphs[glyphs.len() - 1]);
        assert_eq!(label_dir, (0.0, -1.0), "the label must read downwards");
        assert_eq!(
            glyph_axis_coords(&glyphs[glyphs.len() - 1], label_dir).1,
            506.0,
            "and its own-frame perpendicular coordinate must sit between the two upright lines"
        );

        let page = page_of("AlphaBravoVert", glyphs);
        assert_eq!(page.text, "Vert\nAlpha\nBravo");
    }

    #[test]
    fn a_long_rotated_stamp_does_not_reframe_the_whole_page() {
        // Three upright body lines and a quarter-turn margin stamp that is
        // longer than any single one of them but shorter than all of them
        // together. Choosing the page frame from the largest single line
        // hands it to the stamp, and then every body line is ranked by its
        // centre x, so the page reads in order of increasing line width
        // instead of top to bottom. Weighing the directions by total
        // glyphs keeps the page upright, 31 glyphs to 17.
        let upright = |text: &str, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::translate(60.0, y),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha one", 760.0);
        glyphs.extend(upright("Bravo two", 740.0));
        glyphs.extend(upright("Charlie three", 720.0));
        glyphs.extend(
            "CONFIDENTIAL COPY"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(270).multiply(Matrix::translate(520.0, 290.0)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let lines = build_visual_lines(&glyphs, &Accents::default());
        assert_eq!(lines.len(), 4, "three body lines and one stamp");
        assert_eq!(
            lines.iter().map(|line| line.indices.len()).max(),
            Some(17),
            "the stamp must be the single longest line for this test to bite"
        );

        let page = page_of("", glyphs);
        assert_eq!(
            page.text, "Alpha one\nBravo two\nCharlie three\nCONFIDENTIAL COPY",
            "the body must read top to bottom regardless of the stamp"
        );
    }

    #[test]
    fn horizontal_glyph_axes_reduce_to_the_page_axes() {
        // The direction-aware helpers must be exact no-ops on upright
        // text: the projections are what the clustering pass used to read
        // straight off the bounding rect, so any drift here would move
        // every horizontal line in the corpus.
        let glyph = make_glyph('a', 12.0, 100.0);
        let dir = glyph_baseline_dir(&glyph);
        assert_eq!(dir, (1.0, 0.0), "an upright glyph advances along +x");
        let (along, perp) = glyph_axis_coords(&glyph, dir);
        assert_eq!(along, glyph.bbox.x + glyph.bbox.width / 2.0);
        assert_eq!(
            perp,
            glyph.bbox.y + glyph.bbox.height / 2.0,
            "perpendicular coordinate must equal the old y-centre"
        );
        let (start, end) = glyph_along_extent(&glyph, dir);
        assert_eq!(start, glyph.bbox.x, "extent start must equal bbox.x");
        assert_eq!(end, glyph.bbox.max_x(), "extent end must equal bbox.max_x");
    }

    #[test]
    fn quarter_turn_glyph_reports_its_own_baseline_direction() {
        let glyph = make_rotated_glyph('a', 40.0, 100.0);
        let dir = glyph_baseline_dir(&glyph);
        assert_eq!(dir, (0.0, 1.0), "a quarter-turn glyph advances along +y");
        let (start, end) = glyph_along_extent(&glyph, dir);
        assert_eq!((start, end), (100.0, 109.5), "extent runs up the page");
        let (_, perp) = glyph_axis_coords(&glyph, dir);
        assert_eq!(
            perp, -46.0,
            "perpendicular coordinate is the negated column"
        );
    }

    #[test]
    fn rotated_glyphs_share_one_visual_line_in_reading_order() {
        // Three glyphs advancing up the page at a fixed column. Clustering
        // on bounding rects put each one on its own line, in reverse, so
        // "Rot" could not match and "toR" could.
        let glyphs = "Rot"
            .chars()
            .enumerate()
            .map(|(index, character)| {
                make_rotated_glyph(character, 40.0, 100.0 + index as f64 * 9.5)
            })
            .collect::<Vec<_>>();
        let page = page_of("Rot", glyphs);
        assert_eq!(
            search_page_text(&page, "Rot").len(),
            1,
            "the rotated glyphs must form one line in reading order"
        );
        assert!(
            search_page_text(&page, "toR").is_empty(),
            "reversed reading order must not match"
        );
    }

    #[test]
    fn glyphs_on_different_writing_axes_never_share_a_line() {
        // A horizontal glyph and a quarter-turn glyph whose centres land
        // on the same perpendicular coordinate. Without the writing-axis
        // check they would merge into one nonsense line.
        let rotated = make_rotated_glyph('B', 40.0, 100.0);
        let (_, rotated_perp) = glyph_axis_coords(&rotated, glyph_baseline_dir(&rotated));
        let horizontal = make_glyph('A', 10.0, rotated_perp - 6.0);
        let (_, horizontal_perp) = glyph_axis_coords(&horizontal, (1.0, 0.0));
        assert_eq!(
            horizontal_perp, rotated_perp,
            "the two glyphs must be perpendicular-coincident for this test to bite"
        );
        let page = page_of("AB", vec![horizontal, rotated]);
        let lines = build_visual_lines(&page.glyphs, &Accents::default());
        assert_eq!(lines.len(), 2, "different writing axes must not merge");
    }

    /// Three upright body lines and one quarter-turn margin stamp: the
    /// smallest page on which the three orderings that matter here all
    /// disagree. The stamp's own perpendicular coordinate is a negated x,
    /// so the clustering feeder sorts it below every body line and creates
    /// its cluster last, while the cross-line sort ranks it by its y in
    /// the page frame and emits it first. 31 upright glyphs against 17
    /// stamp glyphs keeps the page frame horizontal.
    fn mixed_direction_glyphs() -> Vec<Glyph> {
        let upright = |text: &str, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::translate(60.0, y),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha one", 760.0);
        glyphs.extend(upright("Bravo two", 740.0));
        glyphs.extend(upright("Charlie three", 720.0));
        glyphs.extend(
            "CONFIDENTIAL COPY"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(90).multiply(Matrix::translate(50.0, 700.0)),
                    )
                }),
        );
        glyphs
    }

    #[test]
    fn rotated_page_records_one_visual_line_with_its_own_direction() {
        // Three glyphs advancing up the page at a fixed column.
        let glyphs = "Rot"
            .chars()
            .enumerate()
            .map(|(index, character)| {
                make_rotated_glyph(character, 40.0, 100.0 + index as f64 * 9.5)
            })
            .collect::<Vec<_>>();
        let page = page_of("Rot", glyphs);
        assert_eq!(
            page.glyph_lines,
            vec![Some(0), Some(0), Some(0)],
            "a quarter-turn run is one visual line"
        );
        assert_eq!(
            page.line_dirs,
            vec![(0.0, 1.0)],
            "the line direction runs up the page"
        );

        // The page above cannot tell own-direction from page-frame: with a
        // single line the dominant direction *is* that line's direction, so
        // reporting the frame for every line would pass. A mixed page can:
        // its frame is horizontal, and exactly one of its lines is not.
        let page = page_of("", mixed_direction_glyphs());
        let vertical = page
            .line_dirs
            .iter()
            .filter(|(dx, _dy)| dx.abs() < 0.5)
            .count();
        assert_eq!(
            vertical, 1,
            "the stamp must report its own axis, got {:?}",
            page.line_dirs
        );
    }

    #[test]
    fn line_indices_follow_display_order_not_cluster_order() {
        let glyphs = mixed_direction_glyphs();
        let clusters = build_visual_lines(&glyphs, &Accents::default());
        assert_eq!(clusters.len(), 4, "three body lines and one stamp");
        assert_eq!(
            clusters[3].dir,
            (0.0, 1.0),
            "the stamp must cluster last for this test to bite: recording the \
             index before the cross-line sort would number it 3"
        );

        let page = page_of("", glyphs);
        assert_eq!(
            page.glyph_lines[page.glyphs.len() - 1],
            Some(0),
            "but the stamp is the first line the display string emits"
        );

        // Oracle rather than a hand-written vector: a glyph's recorded line
        // is the number of line breaks that precede it in the display
        // string. That is the whole contract, and it assumes nothing about
        // angles, line counts, or which internal pass produced the order.
        let mut line_breaks = 0u32;
        for (position, character) in page.display_chars.iter().enumerate() {
            if *character == '\n' {
                line_breaks += 1;
                continue;
            }
            let Some(glyph_index) = page.display_to_glyph[position] else {
                continue;
            };
            assert_eq!(
                page.glyph_lines[glyph_index],
                Some(line_breaks),
                "display position {position} ({character:?}) reports the wrong line"
            );
        }
        assert_eq!(line_breaks, 3, "four lines means three breaks");
    }

    #[test]
    fn horizontal_rows_report_their_display_line() {
        // A smoke test for the common case, and nothing more: on a page
        // whose lines share one writing direction the clustering feeder
        // already visits them top down, so cluster order and display order
        // agree by accident and this would still pass if the line index
        // were recorded before the cross-line sort. The invariant itself
        // is pinned by `line_indices_follow_display_order_not_cluster_order`.
        let mut glyphs = "cd"
            .chars()
            .enumerate()
            .map(|(index, character)| make_glyph(character, index as f64 * 10.0, 0.0))
            .collect::<Vec<_>>();
        glyphs.extend(
            "ab".chars()
                .enumerate()
                .map(|(index, character)| make_glyph(character, index as f64 * 10.0, 40.0)),
        );
        let page = page_of("cdab", glyphs);
        assert_eq!(page.text, "ab\ncd", "the upper row reads first");
        assert_eq!(
            page.glyph_lines,
            vec![Some(1), Some(1), Some(0), Some(0)],
            "each glyph reports the display line it was emitted on"
        );
        assert_eq!(
            page.line_dirs,
            vec![(1.0, 0.0), (1.0, 0.0)],
            "both rows are horizontal"
        );
    }

    #[test]
    fn invisible_glyphs_join_no_visual_line() {
        // Invisible glyphs are kept for redaction but excluded from the
        // visual pass, so they have no line to report.
        let mut hidden = make_glyph('x', 30.0, 0.0);
        hidden.visible = false;
        let page = page_of(
            "abx",
            vec![
                make_glyph('a', 0.0, 0.0),
                make_glyph('b', 10.0, 0.0),
                hidden,
            ],
        );
        assert_eq!(page.text, "ab", "an invisible glyph is not displayed");
        assert_eq!(
            page.glyph_lines,
            vec![Some(0), Some(0), None],
            "the excluded glyph has no visual line"
        );
    }

    #[test]
    fn glyph_helper_uses_a_realistic_intra_word_advance() {
        // Guards the whole search-index test suite: the helper lays glyphs
        // at pitch 10.0, so its advance must leave a gap far below any
        // word-break threshold. A gap of 2.0 injects a space between every
        // letter once the threshold drops below 0.167 of the glyph height.
        let first = make_glyph_with_height('a', 0.0, 0.0, 12.0);
        let second = make_glyph_with_height('b', 10.0, 0.0, 12.0);
        let gap = second.bbox.x - first.bbox.max_x();
        assert!(
            gap < 12.0 * WORD_GAP_HEIGHT_RATIO,
            "intra-word gap {gap} must stay under the word-break threshold"
        );
    }

    #[test]
    fn word_gap_threshold_splits_wide_gaps_and_keeps_tight_ones() {
        // Glyph height is 12.0, so the threshold is 12.0 * 0.12 = 1.44.
        // A 0.6pt gap is intra-word; a 3.0pt gap is a word break.
        let tight = page_of(
            "ab",
            vec![
                make_glyph_with_height('a', 0.0, 0.0, 12.0),
                make_glyph_with_height('b', 10.1, 0.0, 12.0),
            ],
        );
        assert_eq!(tight.text, "ab", "tight gap must not split");

        // The content stream drew two glyphs and no space, so the two
        // fields must disagree here: the inferred break belongs to the
        // visual string only, and the content-order string is what a
        // caller asking for `TextOrder::ContentStream` gets back.
        let wide = page_of(
            "ab",
            vec![
                make_glyph_with_height('a', 0.0, 0.0, 12.0),
                make_glyph_with_height('b', 12.5, 0.0, 12.0),
            ],
        );
        assert_eq!(wide.text, "a b", "wide gap must split");
        assert_eq!(
            wide.content_order_text, "ab",
            "an inferred word break must not leak into the content-stream string"
        );
    }

    #[test]
    fn word_gap_ratio_stays_inside_the_measured_plateau() {
        // The pair above pins behaviour at one gap each side of the current
        // ratio, which any value in a wide range would satisfy. The ratio
        // itself was not chosen from those two glyphs: it comes from
        // sweeping the real-document differential corpus against poppler,
        // where every gate stays green from 0.08 to 0.18 and words start
        // joining above 0.20. Assert the plateau directly so a tuning pass
        // that walks the ratio out of the measured band fails here rather
        // than only on a corpus this repository cannot commit.
        assert!(
            (0.08..=0.18).contains(&WORD_GAP_HEIGHT_RATIO),
            "word gap ratio {WORD_GAP_HEIGHT_RATIO} left the measured 0.08 to 0.18 plateau"
        );
    }

    /// Glyphs of 9.5 x 12 with the given gap before each.
    fn page_with_gaps(glyphs: &[(char, f64)]) -> ExtractedPageText {
        let mut pen = 0.0;
        let glyphs = glyphs
            .iter()
            .map(|(character, gap)| {
                let glyph = make_glyph(*character, pen + gap, 0.0);
                pen += gap + 9.5;
                glyph
            })
            .collect();
        page_of("", glyphs)
    }

    #[test]
    fn a_word_gap_is_measured_from_the_common_gap_of_a_spaced_run() {
        for (glyphs, expected, what) in [
            (
                &[('a', 0.0), ('b', 3.0), ('c', 3.0), ('d', 7.0), ('e', 3.0)][..],
                "abc de",
                "a wider gap is the word",
            ),
            (
                &[('a', 0.0), ('b', 3.0)],
                "a b",
                "two glyphs do not make a rule",
            ),
            (
                &[('a', 0.0), ('b', 3.0), ('c', 3.0), ('d', 0.0)],
                "a b cd",
                "a word that is not spaced ends the run",
            ),
            (
                &[('a', 0.0), ('=', 3.0), ('b', 3.0), ('+', 3.0), ('c', 3.0)],
                "a = b + c",
                "a formula keeps its spaces",
            ),
            (
                &[('1', 0.0), ('2', 20.0), ('3', 20.0)],
                "1 2 3",
                "columns are too far apart",
            ),
            (
                &[('a', 0.0), ('b', 3.0), (' ', 3.0), ('c', 3.0), ('d', 6.5)],
                "ab cd",
                "space glyphs leave no word to a gap of ordinary width",
            ),
            (
                &[('a', 0.0), ('b', 3.0), (' ', 3.0), ('c', 3.0), ('d', 14.0)],
                "ab c d",
                "a column starts beside words with space glyphs too",
            ),
            (
                &[('T', 0.0), ('o', 1.0), ('t', 3.0), ('a', 1.0), ('l', 3.0)],
                "Total",
                "a kerned pair belongs to its spaced word",
            ),
            (
                &[('a', 0.0), ('b', 0.0), ('c', 0.0), ('d', 2.4), ('e', 0.0)],
                "abc de",
                "a narrow space between words that are not spaced is a space",
            ),
        ] {
            assert_eq!(page_with_gaps(glyphs).text, expected, "{what}");
        }
    }

    #[test]
    fn letter_spacing_reads_the_same_at_every_angle() {
        // Glyphs of 9.5 x 12: 3 between the letters, 1 where they are kerned,
        // 8 between the words.
        for degrees in [0.0_f64, 30.0, 90.0, 135.0, 180.0, 270.0] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let text_to_page = Matrix {
                a: cos,
                b: sin,
                c: -sin,
                d: cos,
                e: 300.0,
                f: 300.0,
            };
            let mut along = 0.0;
            let glyphs = [
                ('V', 1.0),
                ('A', 3.0),
                ('L', 3.0),
                ('E', 8.0),
                ('T', 1.0),
                ('o', 0.0),
            ]
            .map(|(character, gap)| {
                let glyph = make_transformed_glyph(character, along, text_to_page);
                along += 9.5 + gap;
                glyph
            });
            let page = page_of("", glyphs.to_vec());
            assert_eq!(page.text, "VALE To", "{degrees} degrees");
        }
    }

    #[test]
    fn a_combining_mark_without_a_width_stands_on_the_letter_before_it() {
        let mut mark = make_glyph('\u{301}', 19.5, 0.0);
        mark.bbox.x -= 0.01;
        mark.bbox.width = 0.01;
        mark.quad = mark.bbox.to_quad();
        let page = page_of(
            "",
            vec![
                make_glyph('f', 0.0, 0.0),
                make_glyph('e', 10.0, 0.0),
                mark,
                make_glyph('s', 19.5, 0.0),
            ],
        );
        assert_eq!(page.text, "fe\u{301}s");
        assert_eq!(page.display_to_glyph, [Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(search_page_text(&page, "f\u{E9}s").len(), 1);
    }

    #[test]
    fn an_accent_beside_a_letter_is_a_character_of_its_own() {
        let page = page_of(
            "",
            vec![
                make_glyph('x', 0.0, 0.0),
                make_glyph('^', 9.5, 0.0),
                make_glyph('2', 19.0, 0.0),
            ],
        );
        assert_eq!(page.text, "x^2");
    }

    #[test]
    fn sub_pt_rows_are_not_merged_by_line_grouper() {
        // Three rows of 6pt Helvetica (bbox.height ≈ 4.8) sitting only
        // 0.5pt apart in y. The previous heuristic capped y-tolerance at
        // 1.0pt and merged all three into a single visual line. The
        // anchor-based check (height_ref * 0.10 = 0.48pt for 6pt glyphs)
        // keeps each row on its own line, so search for "AB" finds zero
        // matches (no adjacency) but each single-letter search hits once.
        let h = 4.8_f64;
        // bbox.y = baseline - 6 * 0.12 = baseline - 0.72
        let row_a_y = 700.0 - 0.72;
        let row_b_y = 699.5 - 0.72;
        let row_c_y = 699.0 - 0.72;
        let glyphs = vec![
            make_glyph_with_height('A', 72.0, row_a_y, h),
            make_glyph_with_height('B', 72.0, row_b_y, h),
            make_glyph_with_height('C', 72.0, row_c_y, h),
        ];
        let page = page_of("ABC", glyphs);
        let matches_ab = search_page_text(&page, "AB");
        assert!(
            matches_ab.is_empty(),
            "rows A and B must be on separate lines (no 'AB' adjacency); got {:?}",
            matches_ab
        );
        for needle in ["A", "B", "C"] {
            let hits = search_page_text(&page, needle);
            assert_eq!(
                hits.len(),
                1,
                "row {needle} must yield exactly one match; got {hits:?}"
            );
        }
    }

    #[test]
    fn mixed_font_same_baseline_glyphs_merge_into_one_line() {
        // 10pt 'H' and 8pt 'W' on the same baseline. Their y-centres
        // differ by 0.56pt (10pt centre = baseline + 2.8, 8pt centre =
        // baseline + 2.24). With height_ref = 8.0 (10pt bbox.height)
        // the tolerance is 0.80pt, so the 8pt glyph merges into the
        // 10pt-anchored line. The two letters appear consecutively in
        // the visual display string so "HW" matches once.
        let glyphs = vec![
            // 10pt: bbox.y = baseline - 1.2 = -1.2, height = 8.0,
            // centre = -1.2 + 4.0 = 2.8 (baseline = 0).
            make_glyph_with_height('H', 10.0, -1.2, 8.0),
            // 8pt: bbox.y = baseline - 0.96 = -0.96, height = 6.4,
            // centre = -0.96 + 3.2 = 2.24. Place W flush against H's
            // right edge (gap 0) so no synthetic space is injected
            // between them in the display string.
            make_glyph_with_height('W', 18.0, -0.96, 6.4),
        ];
        let page = page_of("HW", glyphs);
        let matches = search_page_text(&page, "HW");
        assert_eq!(
            matches.len(),
            1,
            "10pt + 8pt same-baseline glyphs must share a visual line; got {matches:?}"
        );
    }
}
