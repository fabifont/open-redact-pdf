//! What each target of the plan removed, for a caller to compare with what
//! its own viewer shows under the box.

use crate::needles::{Needles, Prose};
use crate::redact::TargetReport;
use pdf_graphics::Point;
use pdf_targets::{NormalizedPageTarget, targets_select_glyph};
use pdf_text::{ExtractedPageText, Glyph, GlyphLocation};

/// Adds one to a count of each target in `plan_indices`.
pub(crate) fn credit(
    reports: &mut [TargetReport],
    plan_indices: impl IntoIterator<Item = usize>,
    count: fn(&mut TargetReport) -> &mut usize,
) {
    for plan_index in plan_indices {
        if let Some(report) = reports.get_mut(plan_index) {
            *count(report) += 1;
        }
    }
}

/// Fills in the glyphs and the text the targets of one page remove from it
/// and from the Forms it draws. A glyph under two targets counts for both.
///
/// The text is in reading order, with a space or a line break where the
/// display has one or something that stays is in between. Invisible text,
/// which the display does not have, comes last.
///
/// Returns the removed runs of text that the page does not show any more.
pub(crate) fn report_text(
    page: &ExtractedPageText,
    targets: &[&NormalizedPageTarget],
    min_glyph_overlap: f64,
    reports: &mut [TargetReport],
) -> Needles {
    let (mut gone, mut left) = (Prose::default(), Prose::default());
    let add_to = |prose: &mut Prose, glyph: &Glyph| {
        let [start, end, _, top] = glyph.quad.points;
        // The quad is 0.8 em high.
        let em = (top.x - start.x).hypot(top.y - start.y) / 0.8;
        if glyph.has_text {
            prose.push(glyph.text.encode_utf8(&mut [0; 4]), start, end, em);
        }
    };
    // Pairs of a glyph and a target that removes it, in the order of the
    // glyphs.
    let mut removed: Vec<(usize, usize)> = Vec::new();
    for (index, glyph) in page.glyphs.iter().enumerate() {
        let select = |targets: &[&NormalizedPageTarget], min_glyph_overlap: f64| {
            targets_select_glyph(
                targets,
                &glyph.selection,
                glyph.ink_fills_selection(),
                min_glyph_overlap,
            )
        };
        if !select(targets, min_glyph_overlap) {
            gone.end_run();
            add_to(&mut left, glyph);
            continue;
        }
        add_to(&mut gone, glyph);
        let before = removed.len();
        // Two targets can each cover too little of a glyph and enough of it
        // together. Then both removed it.
        for least in [min_glyph_overlap, 0.0] {
            for target in targets {
                if select(&[*target], least) {
                    removed.push((index, target.plan_index));
                }
            }
            if removed.len() > before {
                break;
            }
        }
    }

    let mut lines: Vec<Line> = reports.iter().map(|_| Line::default()).collect();
    for (index, plan_index) in &removed {
        // One code can be several glyphs, by its characters or by the places
        // it is drawn at.
        let line = &mut lines[*plan_index];
        let is_new = line
            .last_glyph
            .is_none_or(|last| !is_same_code(&page.glyphs[last], &page.glyphs[*index]));
        reports[*plan_index].glyphs_removed += usize::from(is_new);
        if line.last_glyph.is_some_and(|last| last + 1 < *index) {
            line.taken.end_run();
        }
        add_to(&mut line.taken, &page.glyphs[*index]);
        line.last_glyph = Some(*index);
    }

    let targets_of = |glyph: usize| {
        let from = removed.partition_point(|(index, _)| *index < glyph);
        removed[from..]
            .iter()
            .take_while(move |(index, _)| *index == glyph)
            .map(|(_, plan_index)| *plan_index)
    };
    let mut last_break = 0;
    for (position, character) in page.display_chars.iter().enumerate() {
        if *character == '\n' {
            last_break = position;
        }
        let glyph = page.display_to_glyph[position];
        for plan_index in glyph.into_iter().flat_map(targets_of) {
            let line = &mut lines[plan_index];
            match line.last_position {
                Some(last) if last < last_break => line.text.push('\n'),
                Some(last) if last + 1 < position => line.text.push(' '),
                _ => {}
            }
            line.text.push(*character);
            line.last_position = Some(position);
        }
    }

    for (index, plan_index) in &removed {
        let glyph = &page.glyphs[*index];
        if glyph.visible || !glyph.has_text {
            continue;
        }
        let line = &mut lines[*plan_index];
        let [start, end, _, top] = glyph.quad.points;
        let distance = |a: Point, b: Point| (a.x - b.x).hypot(a.y - b.y);
        let gap = line
            .pen
            .map(|pen| distance(pen, start) / distance(start, top));
        match gap {
            Some(gap) if gap <= 0.25 => {}
            Some(gap) if gap <= 3.0 => line.text.push(' '),
            _ => line.text.push('\n'),
        }
        line.text.push(glyph.text);
        line.pen = Some(end);
    }
    let by_target = lines.iter().filter(|_| targets.len() > 1);
    let needles = Needles::new(&gone, by_target.map(|line| &line.taken), &left);
    for (report, line) in reports.iter_mut().zip(lines) {
        report.removed_text.push_str(line.text.trim());
    }
    needles
}

/// The text of one target while it is put together.
#[derive(Default)]
struct Line {
    text: String,
    last_glyph: Option<usize>,
    last_position: Option<usize>,
    pen: Option<Point>,
    /// The same text in the order it is drawn, for the needles.
    taken: Prose,
}

fn is_same_code(a: &Glyph, b: &Glyph) -> bool {
    let place = |location: &GlyphLocation| match *location {
        GlyphLocation::Direct { byte_start, .. } => (None, byte_start),
        GlyphLocation::Array {
            element_index,
            byte_start,
            ..
        } => (Some(element_index), byte_start),
    };
    a.operation_index == b.operation_index
        && place(&a.location) == place(&b.location)
        && a.invocation == b.invocation
}
