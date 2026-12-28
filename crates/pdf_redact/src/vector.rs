//! Vector paint that meets a redaction target.
//!
//! A path keeps its paint outside the targets and loses what it paints and
//! what it says about its shape inside them.

mod cut;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use crate::content::{matrix_from_operands, operand_number};
use crate::other_text::pattern_shows_text;
use crate::redact::TargetReport;
use crate::target_report::credit;
use cut::{Blade, Pen, Segment, Stroke, bounds};
use pdf_content::{Operation, operations_memory};
use pdf_graphics::{Matrix, Point, Quad, Rect, StateStack};
use pdf_objects::limits::{Limit, charge, charge_values, page_scope, spend};
use pdf_objects::{PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue};
use pdf_targets::NormalizedPageTarget;

/// From this share of its bounding box on, a shape that is no rectangle goes
/// whole. A letter drawn as an outline is such a shape, and what sticks out
/// of the target could still tell which letter it was.
const WHOLE_SHAPE_SHARE: f64 = 0.25;

/// From this share of the shape around it on, a hole makes that shape a frame
/// and is no letter. Then only what targets cover of the frame counts.
const FRAME_SHARE: f64 = 0.75;

/// What a target leaves of the width of a thick line is kept from this many
/// points on.
const NARROWEST_BAND: f64 = 0.5;

/// Cuts the targets out of the paths of one content stream, and returns how
/// many painted paths lost all or part of their paint.
///
/// `scopes` are the resources a name is looked up in: those of the page and
/// of each Form on the way here, the stream's own last. `state` is the one
/// the stream starts with, for a Form that of its `Do`. Each such path
/// counts in `reports` for the targets that took something of it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn neutralize_vector_operations<'a>(
    file: &'a PdfFile,
    scopes: &[&'a PdfDictionary],
    operations: &mut Vec<Operation>,
    targets: &[&NormalizedPageTarget],
    page_transform: Matrix,
    state: PaintState<'a>,
    warnings: &mut Vec<String>,
    reports: &mut [TargetReport],
) -> PdfResult<usize> {
    let targets: Vec<(usize, Quad)> = targets
        .iter()
        .flat_map(|target| target.quads.iter().map(|quad| (target.plan_index, *quad)))
        .collect();
    let mut walk = PaintWalk::new(state);
    let textless = RefCell::default();
    let mut path = Path::default();
    let mut changed = 0usize;
    let mut reaches_outside = 0usize;
    // The operations of a changed path, and what the last one becomes.
    let mut rewrites: Vec<(Vec<usize>, Vec<Operation>)> = Vec::new();

    // A path that nothing paints before the stream ends is dropped by the
    // reader, but its shape is in the file.
    let end = operation("n", &[]);
    for (index, operation) in operations.iter().chain([&end]).enumerate() {
        walk.step(file, scopes, operation)?;
        if !path.build(operation)? {
            continue;
        }
        path.operations.push(index);
        if !matches!(
            operation.operator.as_str(),
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n"
        ) {
            continue;
        }
        let mut path = std::mem::take(&mut path);
        path.operations.retain(|index| *index < operations.len());
        let job = PaintJob {
            file,
            state: &walk.state,
            operator: &operation.operator,
            page_transform,
            targets: &targets,
            textless: &textless,
        };
        if let Some(outcome) = job.redact(&path)? {
            if operation.operator != "n" {
                changed += 1;
                credit(reports, outcome.met_by, |report| &mut report.paths_removed);
            }
            charge(Limit::Memory, operations_memory(&outcome.operations))?;
            reaches_outside += usize::from(outcome.reaches_outside);
            rewrites.push((path.operations, outcome.operations));
        }
    }

    if !rewrites.is_empty() {
        // Each changed path is written where its last operator was. A page
        // can have millions of operations, so nothing is kept for the others
        // and the new list does not grow step by step.
        let mut count = operations.len();
        for (indices, new) in &rewrites {
            count += new.len();
            count -= indices.len();
        }
        let mut rewrites = rewrites.into_iter().peekable();
        let mut position = 0;
        let old = std::mem::replace(operations, Vec::with_capacity(count));
        for (index, operation) in old.into_iter().enumerate() {
            // The paths come one after the other.
            let Some((indices, _)) = rewrites.peek() else {
                operations.push(operation);
                continue;
            };
            if indices[position] != index {
                operations.push(operation);
                continue;
            }
            position += 1;
            if position == indices.len() {
                position = 0;
                operations.extend(rewrites.next().into_iter().flat_map(|(_, new)| new));
            }
        }
    }
    if reaches_outside > 0 {
        warnings.push(format!(
            "{reaches_outside} drawn path(s) lost a whole shape that a target covers only in part"
        ));
    }
    Ok(changed)
}

/// Where a pattern comes from: its name, and the resources to look the name
/// up in, which inside a Form can be those of a caller.
type Source<'a> = Option<(&'a PdfDictionary, Rc<str>)>;

/// The graphics state a path is painted in, as far as it decides what the
/// paint covers. A Form starts with the state at its `Do` (ISO 32000-1
/// 8.10.1).
///
/// A page can save it 65,536 times, so what has a length is shared.
#[derive(Debug, Clone)]
pub(crate) struct PaintState<'a> {
    pub(crate) ctm: Matrix,
    line_width: f64,
    has_caps: bool,
    has_miter_joins: bool,
    miter_limit: f64,
    /// The dash array and phase, unless the line is solid.
    dash: Option<(Rc<[PdfValue]>, f64)>,
    fill_pattern: Source<'a>,
    stroke_pattern: Source<'a>,
}

impl PaintState<'_> {
    pub(crate) fn new(ctm: Matrix) -> Self {
        Self {
            ctm,
            line_width: 1.0,
            has_caps: false,
            has_miter_joins: true,
            miter_limit: 10.0,
            dash: None,
            fill_pattern: None,
            stroke_pattern: None,
        }
    }

    fn set_dash(&mut self, array: Option<&PdfValue>, phase: Option<&PdfValue>) {
        let Some(array) = array.and_then(PdfValue::as_array) else {
            return;
        };
        let is_dashed = array
            .iter()
            .any(|length| length.as_number().is_some_and(|length| length > 0.0));
        let phase = phase.and_then(PdfValue::as_number).unwrap_or(0.0);
        self.dash = is_dashed.then(|| (Rc::from(array), phase));
    }
}

/// Follows a content stream and keeps the [`PaintState`] current.
pub(crate) struct PaintWalk<'a> {
    pub(crate) state: PaintState<'a>,
    saved: StateStack<PaintState<'a>>,
}

impl<'a> PaintWalk<'a> {
    pub(crate) fn new(state: PaintState<'a>) -> Self {
        Self {
            state,
            saved: StateStack::new(),
        }
    }

    pub(crate) fn step(
        &mut self,
        file: &PdfFile,
        scopes: &[&'a PdfDictionary],
        operation: &Operation,
    ) -> PdfResult<()> {
        let state = &mut self.state;
        let number = || operation.operands.first().and_then(PdfValue::as_number);
        let named = |category: &str| {
            let name = operation.operands.last()?.as_name()?;
            // As in extraction, a name the stream does not define itself can
            // be one of its callers'. One that nobody defines is left to
            // whoever needs what is behind it.
            let defines =
                |scope: &&&PdfDictionary| named_resource(file, scope, category, name).is_some();
            let scope = scopes.iter().rev().find(defines).or(scopes.last())?;
            Some((*scope, Rc::from(name)))
        };
        match operation.operator.as_str() {
            "q" => self.saved.push(state.clone()),
            "Q" => {
                if let Some(saved) = self.saved.pop() {
                    self.state = saved;
                }
            }
            "cm" => state.ctm = matrix_from_operands(&operation.operands)?.multiply(state.ctm),
            "w" => state.line_width = operand_number(operation, 0)?,
            "J" => state.has_caps = number().is_some_and(|cap| cap != 0.0),
            "j" => state.has_miter_joins = number().is_none_or(|join| join == 0.0),
            "M" => state.miter_limit = number().unwrap_or(state.miter_limit),
            "d" => state.set_dash(operation.operands.first(), operation.operands.get(1)),
            "g" | "rg" | "k" | "cs" | "sc" => state.fill_pattern = None,
            "G" | "RG" | "K" | "CS" | "SC" => state.stroke_pattern = None,
            "scn" => state.fill_pattern = named("Pattern"),
            "SCN" => state.stroke_pattern = named("Pattern"),
            "gs" => {
                let Some((resources, name)) = named("ExtGState") else {
                    return Ok(());
                };
                let Some(entries) = named_resource(file, resources, "ExtGState", &name) else {
                    return Ok(());
                };
                let entry = |key: &str| entries.get(key).and_then(|value| file.resolve(value).ok());
                let number = |key: &str| entry(key).and_then(PdfValue::as_number);
                if let Some(width) = number("LW") {
                    state.line_width = width;
                }
                if let Some(cap) = number("LC") {
                    state.has_caps = cap != 0.0;
                }
                if let Some(join) = number("LJ") {
                    state.has_miter_joins = join == 0.0;
                }
                if let Some(limit) = number("ML") {
                    state.miter_limit = limit;
                }
                if let Some([array, phase]) = entry("D").and_then(PdfValue::as_array) {
                    state.set_dash(file.resolve(array).ok(), file.resolve(phase).ok());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The dictionary of a named resource, whether it stands alone or belongs
/// to a stream.
fn named_resource<'a>(
    file: &'a PdfFile,
    resources: &'a PdfDictionary,
    category: &str,
    name: &str,
) -> Option<&'a PdfDictionary> {
    let value = file
        .resolve_dict(resources.get(category)?)
        .ok()?
        .get(name)?;
    if let PdfValue::Reference(object_ref) = value {
        if let Ok(pdf_objects::PdfObject::Stream(stream)) = file.get_object(*object_ref) {
            return Some(&stream.dict);
        }
    }
    file.resolve_dict(value).ok()
}

#[derive(Debug, Clone)]
struct Subpath {
    start: Point,
    segments: Vec<Segment>,
    closed: bool,
    /// The operands of the `re` that drew it.
    rectangle: Option<[f64; 4]>,
}

impl Subpath {
    fn new(start: Point) -> Self {
        Self {
            start,
            segments: Vec::new(),
            closed: false,
            rectangle: None,
        }
    }

    fn on_grid(mut segments: Vec<Segment>, closed: bool, grid: f64) -> Option<Self> {
        for segment in &mut segments {
            for point in &mut segment.points {
                point.x = (point.x * grid).round() / grid;
                point.y = (point.y * grid).round() / grid;
            }
        }
        Some(Self {
            start: segments.first()?.start(),
            segments,
            closed,
            rectangle: None,
        })
    }

    fn end(&self) -> Point {
        match self.segments.last() {
            Some(last) if !self.closed => last.end(),
            _ => self.start,
        }
    }

    /// The segments with the one that closes the outline spelled out.
    fn outline(&self) -> Vec<Segment> {
        let mut outline = self.segments.clone();
        if let Some(last) = outline.last().map(Segment::end) {
            if last != self.start {
                outline.push(Segment::line(last, self.start));
            }
        }
        outline
    }

    /// What a pen follows. Segments without a length only count when there
    /// is nothing else: they are dots.
    fn line(&self) -> Vec<Segment> {
        let line = if self.closed {
            self.outline()
        } else {
            self.segments.clone()
        };
        let has_length = |segment: &Segment| segment.points.iter().any(|p| *p != segment.start());
        if line.iter().any(has_length) {
            line.into_iter().filter(has_length).collect()
        } else {
            line.into_iter().take(1).collect()
        }
    }

    /// Whether every side runs along an axis, and how many there are.
    fn upright_sides(outline: &[Segment]) -> Option<usize> {
        let mut sides = 0;
        for segment in outline {
            let (from, to) = (segment.start(), segment.end());
            if segment.is_curve || (from.x != to.x && from.y != to.y) {
                return None;
            }
            sides += usize::from(from != to);
        }
        Some(sides)
    }

    fn is_rectangle(&self) -> bool {
        self.rectangle.is_some()
            || Self::upright_sides(&self.outline()).is_some_and(|sides| sides <= 4)
    }

    fn write(&self, output: &mut Vec<Operation>) {
        if let Some(rectangle) = self.rectangle {
            output.push(operation("re", &rectangle));
            return;
        }
        let Some(last) = self.segments.len().checked_sub(1) else {
            return;
        };
        output.push(operation("m", &[self.start.x, self.start.y]));
        for (index, segment) in self.segments.iter().enumerate() {
            let [_, b, c, d] = segment.points;
            if segment.is_curve {
                output.push(operation("c", &[b.x, b.y, c.x, c.y, d.x, d.y]));
            } else if !(self.closed && index == last && index > 0 && d == self.start) {
                output.push(operation("l", &[d.x, d.y]));
            }
        }
        if self.closed {
            output.push(operation("h", &[]));
        }
    }
}

fn operation(operator: &str, operands: &[f64]) -> Operation {
    Operation {
        operator: operator.to_string(),
        operands: operands.iter().copied().map(PdfValue::Number).collect(),
    }
}

/// The current path, in user space. When the matrix changes while a path is
/// built, which is not legal, renderers draw all of it with the matrix at
/// the paint.
#[derive(Debug, Default)]
struct Path {
    subpaths: Vec<Subpath>,
    /// Its operators, from the first construction to the paint.
    operations: Vec<usize>,
    /// The clipping operator that waits for the paint.
    clip: Option<&'static str>,
}

impl Path {
    /// Takes one operator in. Returns whether it belongs to the path.
    fn build(&mut self, operation: &Operation) -> PdfResult<bool> {
        let operator = operation.operator.as_str();
        let count = match operator {
            "m" | "l" => 2,
            "v" | "y" | "re" => 4,
            "c" => 6,
            "h" => {
                if let Some(last) = self.subpaths.last_mut() {
                    if last.segments.is_empty() {
                        last.segments.push(Segment::line(last.start, last.start));
                    }
                    last.closed = true;
                }
                return Ok(true);
            }
            "W" | "W*" => {
                self.clip = Some(if operator == "W" { "W" } else { "W*" });
                return Ok(true);
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => return Ok(true),
            _ => return Ok(false),
        };
        // Renderers read the operands an operator needs from the end.
        let numbers = operation
            .operands
            .iter()
            .skip(operation.operands.len().saturating_sub(count))
            .map(|operand| operand.as_number().filter(|number| number.is_finite()))
            .collect::<Option<Vec<f64>>>()
            .filter(|numbers| numbers.len() == count)
            .ok_or_else(|| PdfError::Corrupt("path operand is not numeric".to_string()))?;
        let point = |index: usize| Point::new(numbers[2 * index], numbers[2 * index + 1]);
        if operator == "m" {
            self.subpaths.push(Subpath::new(point(0)));
            return Ok(true);
        }
        if operator == "re" {
            let [x, y, width, height] = [numbers[0], numbers[1], numbers[2], numbers[3]];
            let corners = [
                Point::new(x, y),
                Point::new(x + width, y),
                Point::new(x + width, y + height),
                Point::new(x, y + height),
            ];
            self.subpaths.push(Subpath {
                start: corners[0],
                segments: corners
                    .windows(2)
                    .map(|side| Segment::line(side[0], side[1]))
                    .collect(),
                closed: true,
                rectangle: Some([x, y, width, height]),
            });
            return Ok(true);
        }
        // A line that starts nowhere starts at its first point. After a
        // closed subpath a new one begins where that one did.
        let current = self.subpaths.last().map_or(point(0), Subpath::end);
        if self.subpaths.last().is_none_or(|last| last.closed) {
            self.subpaths.push(Subpath::new(current));
        }
        let segment = match operator {
            "l" => Segment::line(current, point(0)),
            "c" => Segment::curve([current, point(0), point(1), point(2)]),
            // The omitted control point is the current point in `v` and the
            // end point in `y`.
            "v" => Segment::curve([current, current, point(0), point(1)]),
            _ => Segment::curve([current, point(0), point(1), point(1)]),
        };
        if let Some(last) = self.subpaths.last_mut() {
            last.segments.push(segment);
        }
        Ok(true)
    }
}

struct PaintJob<'a> {
    file: &'a PdfFile,
    state: &'a PaintState<'a>,
    operator: &'a str,
    page_transform: Matrix,
    /// Each with the plan index of its target.
    targets: &'a [(usize, Quad)],
    /// The patterns found to show no text. Many paths can use one, and its
    /// cell can be long.
    textless: &'a RefCell<BTreeSet<(*const PdfDictionary, String)>>,
}

impl PaintJob<'_> {
    /// What to write in place of the path and its paint, or `None` when it
    /// stays as it is.
    fn redact(&self, path: &Path) -> PdfResult<Option<Outcome>> {
        let fills = !matches!(self.operator, "S" | "s" | "n");
        let strokes = matches!(self.operator, "S" | "s" | "B" | "B*" | "b" | "b*");
        let even_odd = self.operator.ends_with('*');
        // The path, and the copy that is worked on.
        let _scope = page_scope();
        let segments = path.subpaths.iter().map(|part| part.segments.len());
        let segments = segments.sum::<usize>();
        let memory = segments * size_of::<Segment>() + path.subpaths.len() * size_of::<Subpath>();
        charge(Limit::Memory, memory.saturating_mul(2))?;
        let mut subpaths: Vec<Subpath> = path
            .subpaths
            .iter()
            .filter(|subpath| !subpath.segments.is_empty())
            .cloned()
            .collect();
        if matches!(self.operator, "s" | "b" | "b*") {
            if let Some(last) = subpaths.last_mut() {
                last.closed = true;
            }
        }

        let matrix = self.state.ctm.multiply(self.page_transform);
        let scale = matrix.a.hypot(matrix.b).hypot(matrix.c.hypot(matrix.d));
        let pen = Pen {
            half: 0.5 * self.state.line_width.abs(),
            has_caps: self.state.has_caps,
            miter_limit: self.state.has_miter_joins.then_some(self.state.miter_limit),
            // `scale` counts both axes.
            narrowest: NARROWEST_BAND * std::f64::consts::SQRT_2 / scale,
        };
        // Everything the path can paint lies in this box.
        let reach = if strokes {
            pen.half * scale * pen.miter_limit.unwrap_or(0.0).max(std::f64::consts::SQRT_2)
        } else {
            0.0
        };
        let mut area: Option<Rect> = None;
        for subpath in &subpaths {
            if let Some(more) = bounds(&subpath.segments) {
                area = Some(area.map_or(more, |area| area.union(&more)));
            }
        }
        let Some(area) = area else {
            return Ok(None);
        };
        let area = matrix.transform_rect(area);
        let area = Rect {
            x: area.x - reach,
            y: area.y - reach,
            width: area.width + 2.0 * reach,
            height: area.height + 2.0 * reach,
        };
        if !(area.width + area.height + area.max_x() + area.max_y()).is_finite() {
            return Err(PdfError::Corrupt(
                "path coordinates are out of range".to_string(),
            ));
        }
        let (near_by, near): (Vec<usize>, Vec<Quad>) = self
            .targets
            .iter()
            .filter(|(_, target)| target.bounding_rect().intersects(&area))
            .copied()
            .unzip();
        if near.is_empty() {
            return Ok(None);
        }
        // Each segment is held against each target near the path. Its lines,
        // its areas and what is left of them are lists of segments again.
        charge(Limit::Steps, segments.saturating_mul(near.len()))?;
        charge(Limit::Memory, memory.saturating_mul(4))?;
        let blades = Blades::new(&near, matrix, scale);
        // Without an inverse matrix the path is a line or a dot on the page,
        // and nothing can be cut out of it.
        let all_gone = near.iter().any(|target| {
            let (_, target) = Blade::pair(target, Matrix::identity());
            area.to_quad()
                .points
                .iter()
                .all(|point| target.holds(*point))
        }) || blades.tight.is_empty();

        let outlines: Vec<Vec<Segment>> = subpaths.iter().map(Subpath::outline).collect();
        let mut in_fill = vec![all_gone; subpaths.len()];
        let mut met_by: BTreeSet<usize> = BTreeSet::new();
        if blades.tight.is_empty() {
            met_by.extend(&near_by);
        }
        if !strokes || fills || path.clip.is_some() {
            for (blade, target) in blades.tight.iter().zip(&near_by) {
                let mut turns = 0;
                let mut met_here = false;
                for (outline, met) in outlines.iter().zip(&mut in_fill) {
                    let (has_edge, around) = blade.probe(outline);
                    met_here |= has_edge;
                    *met |= has_edge;
                    turns += around;
                }
                if met_here || (turns != 0 && !(even_odd && turns % 2 == 0)) {
                    met_by.insert(*target);
                }
            }
        }
        let fill_met = all_gone || !met_by.is_empty();
        if self.operator == "n" && path.clip.is_none() {
            // It paints nothing, but its shape is in the file.
            return Ok(fill_met.then(Outcome::default));
        }
        let fill_met = fills && fill_met;
        let dashed = self.state.dash.is_some();
        let lines: Vec<Vec<Segment>> = subpaths.iter().map(Subpath::line).collect();
        let in_stroke: Vec<bool> = subpaths
            .iter()
            .zip(&lines)
            .map(|(subpath, line)| {
                strokes
                    && (all_gone
                        || pen
                            .cut(line, subpath.closed, dashed, &blades.tight)
                            .is_some())
            })
            .collect();
        let stroke_met = in_stroke.contains(&true);
        // Clipping to a rectangle says no more than that something was
        // drawn there. Any other outline can be that of a letter.
        let in_clip: Vec<bool> = subpaths
            .iter()
            .zip(&in_fill)
            .map(|(subpath, met)| path.clip.is_some() && *met && !subpath.is_rectangle())
            .collect();
        if !fill_met && !stroke_met && !in_clip.contains(&true) {
            return Ok(None);
        }
        self.refuse_text(fill_met, stroke_met)?;
        if !fill_met && !in_clip.contains(&true) {
            met_by.clear();
        }
        for (blade, target) in blades.tight.iter().zip(&near_by) {
            let blade = std::slice::from_ref(blade);
            let is_cut = |((subpath, line), met): ((&Subpath, &Vec<Segment>), &bool)| {
                *met && pen.cut(line, subpath.closed, dashed, blade).is_some()
            };
            if !met_by.contains(target) && subpaths.iter().zip(&lines).zip(&in_stroke).any(is_cut) {
                met_by.insert(*target);
            }
        }

        let mut outcome = Outcome {
            met_by,
            ..Outcome::default()
        };
        let cut = |index: usize| {
            let subpath: &Subpath = &subpaths[index];
            if all_gone {
                Vec::new()
            } else {
                blades.cut_area(subpath, &outlines[index])
            }
        };
        if fills {
            let mut painted = subpaths.clone();
            if fill_met {
                let whole =
                    outcome.whole_shapes(&subpaths, &in_fill, matrix, &near, true, |subpath| {
                        subpath.is_rectangle()
                    });
                painted.clear();
                for (index, whole) in whole.into_iter().enumerate() {
                    if !whole {
                        painted.append(&mut cut(index));
                    }
                }
            }
            outcome.write_path(&painted, if even_odd { "f*" } else { "f" });
        }
        if strokes {
            let whole =
                outcome.whole_shapes(&subpaths, &in_stroke, matrix, &near, false, |subpath| {
                    subpath.segments.len() == 1
                        || Subpath::upright_sides(&subpath.outline()).is_some()
                });
            let mut kept = Vec::new();
            let mut pieces = Vec::new();
            for (index, subpath) in subpaths.iter().enumerate() {
                if whole[index] || all_gone {
                    continue;
                }
                let cut = in_stroke[index]
                    .then(|| pen.cut(&lines[index], subpath.closed, dashed, &blades.wide));
                match cut.flatten() {
                    Some(cut) => pieces.extend(cut),
                    None => kept.push(subpath.clone()),
                }
            }
            outcome.write_strokes(kept, pieces, blades.grid, self.state.dash.as_ref());
        }
        if let Some(clip) = path.clip {
            let mut outline: Vec<Subpath> = Vec::new();
            for (index, subpath) in subpaths.iter().enumerate() {
                if in_clip[index] {
                    outline.append(&mut cut(index));
                } else {
                    outline.push(subpath.clone());
                }
            }
            if outline.is_empty() {
                // Without any outline there would be no clipping at all.
                outline.push(Subpath {
                    rectangle: Some([0.0; 4]),
                    ..Subpath::new(Point::new(0.0, 0.0))
                });
            }
            outcome.write_path(&outline, clip);
            outcome.operations.push(operation("n", &[]));
        }
        Ok(Some(outcome))
    }

    /// Fails when a pattern painted under a target shows text of its own, or
    /// cannot be checked for it: a cut would leave that text in the file.
    /// The text of soft masks is looked at before any step changes the page,
    /// see [`crate::other_text::refuse_text_behind_paint`].
    fn refuse_text(&self, fill_met: bool, stroke_met: bool) -> PdfResult<()> {
        for (met, pattern) in [
            (fill_met, &self.state.fill_pattern),
            (stroke_met, &self.state.stroke_pattern),
        ] {
            let Some((resources, name)) = pattern.as_ref().filter(|_| met) else {
                continue;
            };
            let key = (std::ptr::from_ref(*resources), name.to_string());
            if self.textless.borrow().contains(&key) {
                continue;
            }
            let kind = named_resource(self.file, resources, "Pattern", name)
                .and_then(|pattern| self.file.resolve(pattern.get("PatternType")?).ok())
                .and_then(PdfValue::as_number);
            // A shading has no content stream.
            if kind != Some(2.0) && pattern_shows_text(self.file, resources, name)? {
                return Err(PdfError::Unsupported(format!(
                    "tiling pattern /{name} shows text under a redaction target"
                )));
            }
            self.textless.borrow_mut().insert(key);
        }
        Ok(())
    }
}

/// The targets near one path, in its user space.
struct Blades {
    /// The targets themselves decide what is met.
    tight: Vec<Blade>,
    /// Slightly larger ones cut.
    wide: Vec<Blade>,
    /// What the coordinates of a cut are rounded to: a hundredth of the
    /// margin between the two, or less.
    grid: f64,
}

impl Blades {
    fn new(targets: &[Quad], matrix: Matrix, scale: f64) -> Self {
        let (mut tight, mut wide) = (Vec::new(), Vec::new());
        if let Some(inverse) = matrix.inverse() {
            for target in targets {
                let (own, larger) = Blade::pair(target, inverse);
                tight.push(own);
                wide.push(larger);
            }
        }
        let mut grid = 1e5;
        while grid < 1e5 * scale {
            grid *= 10.0;
        }
        Self { tight, wide, grid }
    }

    /// `subpath` without the area of the targets that meet it.
    fn cut_area(&self, subpath: &Subpath, outline: &[Segment]) -> Vec<Subpath> {
        let mut cutting = Vec::new();
        for (tight, wide) in self.tight.iter().zip(&self.wide) {
            if tight.probe(outline) != (false, 0) {
                cutting.push(wide);
            }
        }
        if cutting.is_empty() {
            return vec![subpath.clone()];
        }
        let mut pieces = vec![outline.to_vec()];
        // First the cuts that divide a piece, until every target left lies
        // in one piece and clear of the others: those become holes.
        let mut holes = cutting.clone();
        loop {
            let count = holes.len();
            let mut whole = Vec::new();
            for blade in holes {
                let overlaps =
                    |other: &&Blade| !std::ptr::eq(*other, blade) && other.overlaps(blade);
                let divides = |piece: &Vec<Segment>| blade.probe(piece).0;
                if cutting.iter().any(overlaps) || pieces.iter().any(divides) {
                    pieces = blade.cut_all(pieces, false);
                } else {
                    whole.push(blade);
                }
            }
            holes = whole;
            if holes.len() == count {
                break;
            }
        }
        for blade in holes {
            pieces = blade.cut_all(pieces, true);
        }
        pieces
            .into_iter()
            .filter_map(|piece| Subpath::on_grid(piece, true, self.grid))
            .collect()
    }
}

/// What a path becomes.
#[derive(Default)]
struct Outcome {
    operations: Vec<Operation>,
    /// Whether a shape went whole although a part of it was in the clear.
    reaches_outside: bool,
    /// The plan indices of the targets that took something of the paint.
    met_by: BTreeSet<usize>,
}

impl Outcome {
    /// Which of the subpaths go as a whole, with the holes in them. Those
    /// `is_plain` accepts are cut however little a target leaves of them.
    fn whole_shapes(
        &mut self,
        subpaths: &[Subpath],
        met: &[bool],
        matrix: Matrix,
        targets: &[Quad],
        fills: bool,
        is_plain: impl Fn(&Subpath) -> bool,
    ) -> Vec<bool> {
        let boxes: Vec<Option<Rect>> = subpaths
            .iter()
            .map(|subpath| bounds(&subpath.segments))
            .collect();
        let holds = |outer: &Rect, inner: &Rect| {
            let slack = 1e-9 * (outer.width + outer.height);
            inner.x >= outer.x - slack
                && inner.y >= outer.y - slack
                && inner.max_x() <= outer.max_x() + slack
                && inner.max_y() <= outer.max_y() + slack
        };
        let area = |shape: &Rect| shape.width * shape.height;
        let mut shares: Vec<Option<f64>> = vec![None; subpaths.len()];
        let mut whole = vec![false; subpaths.len()];
        for (index, inner) in boxes.iter().enumerate() {
            let Some(inner) = inner.filter(|_| met[index] && !whole[index]) else {
                continue;
            };
            if is_plain(&subpaths[index]) {
                continue;
            }
            // It is held against all the others.
            if !spend(1 + boxes.len() / 4) {
                return whole;
            }
            // The largest shape around it, itself included, that targets
            // cover enough of: a letter with its hole, but not the panel
            // the letter is a hole in.
            let mut outer: Option<Rect> = None;
            for (candidate, around) in boxes.iter().enumerate() {
                let Some(around) = around.filter(|around| holds(around, &inner)) else {
                    continue;
                };
                if outer.is_some_and(|outer| area(&outer) >= area(&around))
                    || is_plain(&subpaths[candidate])
                {
                    continue;
                }
                let share = *shares[candidate].get_or_insert_with(|| {
                    if !spend(1 + boxes.len() / 4) {
                        return 0.0;
                    }
                    let is_hole_of_frame = fills
                        && boxes.iter().zip(subpaths).any(|(frame, subpath)| {
                            frame.is_some_and(|frame| {
                                area(&frame) > area(&around)
                                    && area(&around) > FRAME_SHARE * area(&frame)
                                    && holds(&frame, &around)
                                    && !is_plain(subpath)
                            })
                        });
                    if is_hole_of_frame {
                        return 0.0;
                    }
                    around.to_quad().transform(matrix).covered_fraction(targets)
                });
                if share >= WHOLE_SHAPE_SHARE {
                    outer = Some(around);
                }
            }
            let Some(mut outer) = outer else {
                continue;
            };
            // Without its hole a shape is painted there. When the hole takes up
            // much of it that could hide what showed through, so the two go
            // together.
            while let Some(around) = boxes.iter().flatten().find(|around| {
                spend(1)
                    && area(around) > area(&outer)
                    && area(&outer) >= WHOLE_SHAPE_SHARE * area(around)
                    && fills
                    && holds(around, &outer)
            }) {
                outer = *around;
            }
            let covered = outer.to_quad().transform(matrix).covered_fraction(targets);
            self.reaches_outside |= covered < 1.0 - 1e-6;
            for (whole, inner) in whole.iter_mut().zip(&boxes) {
                *whole |= inner.is_some_and(|inner| holds(&outer, &inner));
            }
        }
        whole
    }

    fn write_path(&mut self, subpaths: &[Subpath], operator: &str) {
        for subpath in subpaths {
            subpath.write(&mut self.operations);
        }
        if !subpaths.is_empty() {
            self.operations.push(operation(operator, &[]));
        }
    }

    /// `kept` lines are as they were, `pieces` are what is left of others.
    fn write_strokes(
        &mut self,
        mut kept: Vec<Subpath>,
        pieces: Vec<Stroke>,
        grid: f64,
        dash: Option<&(Rc<[PdfValue]>, f64)>,
    ) {
        let mut own = Vec::new();
        let mut square = Vec::new();
        for piece in pieces {
            if dash.is_some() || piece.half.is_some() {
                own.push(piece);
            } else {
                let lines = if piece.is_square {
                    &mut square
                } else {
                    &mut kept
                };
                lines.extend(Subpath::on_grid(piece.segments, false, grid));
            }
        }
        self.write_path(&kept, "S");
        if !square.is_empty() {
            self.operations.push(operation("q", &[]));
            self.operations.push(operation("J", &[0.0]));
            self.write_path(&square, "S");
            self.operations.push(operation("Q", &[]));
        }
        // Each piece writes the whole array again.
        let elements = dash.map_or(0, |(array, _)| 2 * array.len());
        for piece in own {
            if charge_values(elements).is_err() {
                return;
            }
            self.operations.push(operation("q", &[]));
            if let Some(half) = piece.half {
                let width = (2.0 * half * grid).round() / grid;
                self.operations.push(operation("w", &[width]));
                self.operations.push(operation("J", &[0.0]));
            }
            // Every subpath starts the dashes anew, so a piece from the
            // middle of a line needs a phase of its own to keep them where
            // they were.
            if let Some((array, phase)) = dash {
                let phase = ((phase + piece.offset) * grid).round() / grid;
                let mut dash = operation("d", &[phase]);
                dash.operands.insert(0, PdfValue::Array(array.to_vec()));
                self.operations.push(dash);
            }
            self.write_path(
                Subpath::on_grid(piece.segments, false, grid).as_slice(),
                "S",
            );
            self.operations.push(operation("Q", &[]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PaintState, PaintWalk, neutralize_vector_operations};
    use crate::test_targets::target;
    use pdf_content::parse_content_stream;
    use pdf_graphics::{Matrix, Rect};
    use pdf_objects::{PdfDictionary, parse_pdf};

    #[test]
    fn a_form_is_cut_with_the_state_its_caller_hands_on() {
        let bytes = include_bytes!("../../../tests/fixtures/vector-form-line-width.pdf");
        let file = parse_pdf(bytes).expect("the fixture parses").file;
        let resources = PdfDictionary::default();
        // 10 units under a scale of 2: y 90 to 110 on the page.
        let caller = parse_content_stream(b"q 3 w Q q 10 w 2 0 0 2 0 0 cm").expect("parses");
        let form = parse_content_stream(b"25 50 m 175 50 l S").expect("parses");
        let mut walk = PaintWalk::new(PaintState::new(Matrix::identity()));
        for operation in &caller.operations {
            walk.step(&file, &[&resources], operation).expect("a state");
        }
        let area = Rect {
            x: 150.0,
            y: 103.0,
            width: 50.0,
            height: 5.0,
        };
        let place = target(vec![area.to_quad()]);
        let cut = |state: PaintState| {
            let mut operations = form.operations.clone();
            neutralize_vector_operations(
                &file,
                &[&resources],
                &mut operations,
                &[&place],
                Matrix::identity(),
                state,
                &mut Vec::new(),
                &mut [],
            )
            .expect("no refusal")
        };
        assert_eq!(cut(PaintState::new(walk.state.ctm)), 0);
        assert_eq!(cut(walk.state.clone()), 1);
    }
}
