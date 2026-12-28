//! Taking the area of a target out of path outlines.
//!
//! Everything here is in the user space the path is painted in, where the
//! pen is a circle and the points the cut does not touch keep the numbers
//! the file has. Targets come in as convex polygons mapped into that space.

use pdf_graphics::{Matrix, Point, Quad, Rect, sort_indices};
use pdf_objects::limits::spend;

/// How far beyond the target a cut reaches, in points, so that rounding
/// cannot leave an edge of the cut on the inner side of the target's.
const CLEARANCE: f64 = 0.001;

/// Contact shallower than this share of the target's extent is rounding.
const TOUCH: f64 = 1e-6;

/// How often a curve is halved to find where its stroke meets a target.
const CURVE_DEPTH: u32 = 9;

/// A straight line, or a cubic Bezier curve with all four points in use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Segment {
    pub(super) points: [Point; 4],
    pub(super) is_curve: bool,
}

impl Segment {
    pub(super) fn line(from: Point, to: Point) -> Self {
        Self {
            points: [from, from, to, to],
            is_curve: false,
        }
    }

    pub(super) fn curve(points: [Point; 4]) -> Self {
        Self {
            points,
            is_curve: true,
        }
    }

    pub(super) fn start(&self) -> Point {
        self.points[0]
    }

    pub(super) fn end(&self) -> Point {
        self.points[3]
    }

    fn split(&self, t: f64) -> (Self, Self) {
        let [a, b, c, d] = self.points;
        if !self.is_curve {
            let middle = lerp(a, d, t);
            return (Self::line(a, middle), Self::line(middle, d));
        }
        let (ab, bc, cd) = (lerp(a, b, t), lerp(b, c, t), lerp(c, d, t));
        let (abc, bcd) = (lerp(ab, bc, t), lerp(bc, cd, t));
        let middle = lerp(abc, bcd, t);
        (
            Self::curve([a, ab, abc, middle]),
            Self::curve([middle, bcd, cd, d]),
        )
    }

    fn between(&self, from: f64, to: f64) -> Self {
        let head = if to < 1.0 { self.split(to).0 } else { *self };
        if from > 0.0 {
            head.split(from / to).1
        } else {
            head
        }
    }

    fn middle(&self) -> Point {
        self.split(0.5).0.end()
    }

    fn length(&self) -> f64 {
        if !self.is_curve {
            return distance(self.start(), self.end());
        }
        let chords = |count: u32| {
            let mut length = 0.0;
            let mut last = self.start();
            for step in 1..=count {
                let next = self.split(f64::from(step) / f64::from(count)).0.end();
                length += distance(last, next);
                last = next;
            }
            length
        };
        // Twice as many chords miss a quarter of the length.
        (4.0 * chords(64) - chords(32)) / 3.0
    }

    /// The unit directions in which the segment leaves its start and
    /// arrives at its end.
    fn directions(&self) -> (Point, Point) {
        let [a, .., d] = self.points;
        let leaves = self.points.iter().find(|point| **point != a);
        let arrives = self.points.iter().rev().find(|point| **point != d);
        (
            unit(a, *leaves.unwrap_or(&d)),
            unit(*arrives.unwrap_or(&a), d),
        )
    }

    /// Where the segment changes to the other side of a line, between 0 and
    /// 1, both included.
    fn crossings(&self, from: Point, to: Point) -> Vec<f64> {
        let side = self.points.map(|point| cross(from, to, point));
        let mut crossings = vec![0.0];
        if !self.is_curve {
            if side[0] * side[3] < 0.0 {
                crossings.push(side[0] / (side[0] - side[3]));
            }
        } else if side.iter().any(|value| *value < 0.0) && side.iter().any(|value| *value > 0.0) {
            // Between its turning points the distance only rises or falls,
            // so each stretch crosses the line once at most.
            let value = |t: f64| cross(from, to, self.split(t).0.end());
            let (a, b, c) = (side[1] - side[0], side[2] - side[1], side[3] - side[2]);
            let (square, linear) = (a - 2.0 * b + c, 2.0 * (b - a));
            let root = (linear * linear - 4.0 * square * a).max(0.0).sqrt();
            // The form of the solution that is stable for a small `square`.
            let half = -0.5 * (linear + root.copysign(linear));
            let (one, other) = (half / square, a / half);
            let turns = if one < other {
                [one, other]
            } else {
                [other, one]
            };
            let mut low = 0.0;
            for turn in turns.into_iter().chain([1.0]) {
                if !(turn > low && turn <= 1.0) {
                    continue;
                }
                let rises = value(turn) > 0.0;
                if value(low) * value(turn) < 0.0 {
                    let (mut before, mut after) = (low, turn);
                    for _ in 0..60 {
                        let middle = 0.5 * (before + after);
                        if (value(middle) > 0.0) == rises {
                            after = middle;
                        } else {
                            before = middle;
                        }
                    }
                    crossings.push(after);
                }
                low = turn;
            }
        }
        crossings.push(1.0);
        crossings
    }
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

fn distance(a: Point, b: Point) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}

fn unit(from: Point, to: Point) -> Point {
    let length = distance(from, to).max(f64::MIN_POSITIVE);
    Point::new((to.x - from.x) / length, (to.y - from.y) / length)
}

/// Positive when `point` lies to the left of the line.
fn cross(from: Point, to: Point, point: Point) -> f64 {
    (to.x - from.x) * (point.y - from.y) - (to.y - from.y) * (point.x - from.x)
}

fn polygon_area(corners: &[Point]) -> f64 {
    let mut area = 0.0;
    for (index, a) in corners.iter().enumerate() {
        let b = corners[(index + 1) % corners.len()];
        area += 0.5 * (a.x * b.y - b.x * a.y);
    }
    area
}

pub(super) fn bounds(segments: &[Segment]) -> Option<Rect> {
    let mut all = square(segments.first()?.start(), 0.0);
    for segment in segments {
        for point in segment.points {
            all = all.union(&square(point, 0.0));
        }
    }
    Some(all)
}

fn square(center: Point, half: f64) -> Rect {
    Rect {
        x: center.x - half,
        y: center.y - half,
        width: 2.0 * half,
        height: 2.0 * half,
    }
}

/// One quad of a target in the path's user space.
#[derive(Debug, Clone)]
pub(super) struct Blade {
    /// Convex and counter-clockwise, without corners that coincide.
    corners: Vec<Point>,
    quad: Quad,
}

impl Blade {
    /// The target itself, which decides whether anything meets it, and the
    /// slightly larger one to cut with.
    pub(super) fn pair(target: &Quad, to_user_space: Matrix) -> (Self, Self) {
        let mut corners = target.outline().to_vec();
        // An edge between two corners that nearly coincide points anywhere,
        // so it must not take part in a cut.
        corners.dedup_by(|a, b| distance(*a, *b) < 0.1 * CLEARANCE);
        if corners.len() > 1 && distance(corners[0], corners[corners.len() - 1]) < 0.1 * CLEARANCE {
            corners.pop();
        }
        if corners.len() < 3 {
            corners = target.bounding_rect().to_quad().points.to_vec();
        }
        let count = corners.len();
        let mut wide = corners.clone();
        for (index, corner) in wide.iter_mut().enumerate() {
            let before = unit(corners[(index + count - 1) % count], *corner);
            let after = unit(*corner, corners[(index + 1) % count]);
            let turn = 1.0 + before.x * after.x + before.y * after.y;
            let reach = CLEARANCE / turn.max(0.1);
            corner.x += reach * (before.y + after.y);
            corner.y -= reach * (before.x + after.x);
        }
        (
            Self::new(corners, to_user_space),
            Self::new(wide, to_user_space),
        )
    }

    fn new(mut corners: Vec<Point>, to_user_space: Matrix) -> Self {
        for corner in &mut corners {
            *corner = to_user_space.transform_point(*corner);
        }
        if polygon_area(&corners) < 0.0 {
            corners.reverse();
        }
        let quad = Quad {
            points: [0, 1, 2, 3].map(|index| corners[index.min(corners.len() - 1)]),
        };
        Self { corners, quad }
    }

    fn edge(&self, index: usize) -> (Point, Point) {
        let next = (index + 1) % self.corners.len();
        (self.corners[index], self.corners[next])
    }

    /// The outline of the area, counter-clockwise.
    fn outline(&self) -> Vec<Segment> {
        let mut outline = Vec::with_capacity(self.corners.len());
        for index in 0..self.corners.len() {
            let (from, to) = self.edge(index);
            outline.push(Segment::line(from, to));
        }
        outline
    }

    /// How far the area reaches to both sides of a line, the right one
    /// counted below zero.
    fn extent(&self, from: Point, to: Point) -> (f64, f64) {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for corner in &self.corners {
            let side = cross(from, to, *corner);
            low = low.min(side);
            high = high.max(side);
        }
        (low, high)
    }

    /// Whether `point` lies inside and clear of every edge.
    pub(super) fn holds(&self, point: Point) -> bool {
        (0..self.corners.len()).all(|index| {
            let (from, to) = self.edge(index);
            cross(from, to, point) > TOUCH * self.extent(from, to).1
        })
    }

    /// What a closed outline does to this area: whether an edge runs
    /// through it, and if none does how often the outline goes round it.
    pub(super) fn probe(&self, outline: &[Segment]) -> (bool, i32) {
        let Some(bounds) = bounds(outline) else {
            return (false, 0);
        };
        if !self.quad.bounding_rect().intersects(&bounds) {
            return (false, 0);
        }
        let mut inside = outline.to_vec();
        for index in 0..self.corners.len() {
            let (from, to) = self.edge(index);
            inside = clip(&inside, from, to);
        }
        let mut border = Vec::with_capacity(inside.len());
        for segment in &inside {
            if self.holds(segment.middle()) {
                return (true, 0);
            }
            border.push(segment.start());
        }
        // Without an edge inside, what is left runs along the border.
        let turns = polygon_area(&border) / polygon_area(&self.corners);
        (false, turns.round() as i32)
    }

    /// The closed outlines that together wind around every point outside
    /// this area as often as `outline` does, and around none inside.
    ///
    /// With `as_hole` an outline that goes round the area stays as it is and
    /// gets a counterpart. A later cut through that outline would run across
    /// the hole, where renderers can show it as a hairline, so holes come
    /// last.
    pub(super) fn cut_area(&self, outline: Vec<Segment>, as_hole: bool) -> Vec<Vec<Segment>> {
        let (has_edge, turns) = self.probe(&outline);
        if !has_edge && (as_hole || turns == 0) {
            let mut hole = self.outline();
            if turns > 0 {
                hole.reverse();
                for side in &mut hole {
                    side.points.reverse();
                }
            }
            let mut pieces = vec![outline];
            for _ in 0..turns.unsigned_abs() {
                pieces.push(hole.clone());
            }
            return pieces;
        }
        let mut pieces = Vec::new();
        let mut rest = vec![outline];
        for index in 0..self.corners.len() {
            let (from, to) = self.edge(index);
            let slack = TOUCH * self.extent(from, to).1;
            // An outline that only touches the line leaves nothing but that
            // line behind.
            let is_beyond = |segment: &Segment| {
                let mut points = segment.points.iter();
                points.any(|point| cross(to, from, *point) > slack)
            };
            let mut inner = Vec::new();
            for outline in rest {
                for piece in divide(&outline, to, from) {
                    if piece.iter().any(is_beyond) {
                        pieces.push(piece);
                    }
                }
                inner.append(&mut divide(&outline, from, to));
            }
            rest = inner;
        }
        pieces
    }

    pub(super) fn cut_all(&self, outlines: Vec<Vec<Segment>>, as_hole: bool) -> Vec<Vec<Segment>> {
        let mut pieces = Vec::with_capacity(outlines.len());
        for outline in outlines {
            pieces.append(&mut self.cut_area(outline, as_hole));
        }
        pieces
    }

    pub(super) fn overlaps(&self, other: &Self) -> bool {
        self.quad.intersects_quad(&other.quad)
    }

    /// Whether the box around a segment, grown by `reach`, meets this area.
    fn is_near(&self, segment: &Segment, reach: f64) -> bool {
        let mut area = square(segment.start(), reach);
        for point in segment.points {
            area = area.union(&square(point, reach));
        }
        self.quad.intersects_rect(&area)
    }

    /// The stretches of `segment`, from 0 to 1, along which a pen would
    /// paint in this area. `margin` is what a cap at a new end adds. For a
    /// straight line the answer is also where the area lies along it.
    fn painted_by(
        &self,
        segment: &Segment,
        half: f64,
        margin: f64,
        hits: &mut Vec<(f64, f64)>,
    ) -> Option<Band> {
        let length = distance(segment.start(), segment.end());
        if !self.is_near(segment, half + margin) {
            return None;
        }
        if segment.is_curve || length == 0.0 {
            self.search_curve(segment, (0.0, 1.0), half + margin, CURVE_DEPTH, hits);
            return None;
        }
        let (start, along) = (segment.start(), segment.directions().0);
        let (low, high) = self.extent(start, Point::new(start.x + along.x, start.y + along.y));
        let slack = TOUCH * (high - low);
        if low >= half - slack || high <= slack - half {
            return None;
        }
        // How far along the line the area reaches where it is no further
        // than `half` from it. A corner lies in that strip or an edge
        // crosses it, also when the strip has no width.
        let place = |corner: Point| {
            let (dx, dy) = (corner.x - start.x, corner.y - start.y);
            (dx * along.x + dy * along.y, dy * along.x - dx * along.y)
        };
        let (mut from, mut to) = (f64::INFINITY, f64::NEG_INFINITY);
        for index in 0..self.corners.len() {
            let (a, b) = self.edge(index);
            let ((a, side_a), (b, side_b)) = (place(a), place(b));
            if side_a.min(side_b) > half || side_a.max(side_b) < -half {
                continue;
            }
            for (reach, side) in [(a, side_a), (b, side_b)] {
                let mut reach = reach;
                if side.abs() > half {
                    let share = (half.copysign(side) - side_a) / (side_b - side_a);
                    reach = a + (b - a) * share.clamp(0.0, 1.0);
                }
                from = from.min(reach);
                to = to.max(reach);
            }
        }
        let slack = TOUCH * (to - from);
        if from - margin >= length - slack || to + margin <= slack {
            return None;
        }
        hits.push(((from - margin) / length, (to + margin) / length));
        Some(Band {
            from: from.max(0.0),
            to: to.min(length),
            low,
            high,
        })
    }

    /// The part of `painted_by` for curves, where the answer is an interval
    /// that is slightly too long at both ends.
    fn search_curve(
        &self,
        curve: &Segment,
        (from, to): (f64, f64),
        reach: f64,
        depth: u32,
        hits: &mut Vec<(f64, f64)>,
    ) {
        let part = curve.between(from, to);
        if !spend(16) || !self.is_near(&part, reach) {
            return;
        }
        if depth == 0 || part.points.iter().all(|point| self.holds(*point)) {
            // The halves of one stretch are one hit: a curve can have 512.
            match hits.last_mut() {
                Some(last) if last.1 == from && from > 0.0 => last.1 = to,
                _ => hits.push((from, to)),
            }
            return;
        }
        let middle = 0.5 * (from + to);
        self.search_curve(curve, (from, middle), reach, depth - 1, hits);
        self.search_curve(curve, (middle, to), reach, depth - 1, hits);
    }
}

/// The part of a closed outline to the left of a line, closed again along
/// that line. It winds around every point on that side as often as before.
fn clip(outline: &[Segment], from: Point, to: Point) -> Vec<Segment> {
    let mut kept: Vec<Segment> = Vec::with_capacity(outline.len() + 2);
    for segment in outline {
        for stretch in segment.crossings(from, to).windows(2) {
            let part = segment.between(stretch[0], stretch[1]);
            if cross(from, to, part.middle()) < 0.0 {
                continue;
            }
            if let Some(last) = kept.last().map(Segment::end) {
                if last != part.start() {
                    kept.push(Segment::line(last, part.start()));
                }
            }
            kept.push(part);
        }
    }
    if let (Some(first), Some(last)) = (kept.first(), kept.last()) {
        if first.start() != last.end() {
            kept.push(Segment::line(last.end(), first.start()));
        }
    }
    kept
}

/// The same part as separate outlines, which have no sides in common that
/// cancel each other out: of a U cut through both arms there are two pieces
/// and no line between them.
fn divide(outline: &[Segment], from: Point, to: Point) -> Vec<Vec<Segment>> {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    // What runs along the line itself is drawn anew where it is needed.
    let on_line = 1e-9 * (dx * dx + dy * dy);
    let mut runs: Vec<Vec<Segment>> = Vec::new();
    for segment in outline {
        for stretch in segment.crossings(from, to).windows(2) {
            let part = segment.between(stretch[0], stretch[1]);
            if cross(from, to, part.middle()) <= on_line {
                continue;
            }
            match runs.last_mut() {
                Some(run) if run[run.len() - 1].end() == part.start() => run.push(part),
                _ => runs.push(vec![part]),
            }
        }
    }
    let Some(last) = runs.len().checked_sub(1) else {
        return Vec::new();
    };
    // Every run ends on the line and goes on with another that starts there.
    // With both sorted along the line no two connections overlap in opposite
    // directions.
    let along = |point: Point| point.x * dx + point.y * dy;
    let end = |run: usize| runs[run][runs[run].len() - 1].end();
    let start = |run: usize| runs[run][0].start();
    let mut ends: Vec<usize> = (0..runs.len()).collect();
    let mut starts = ends.clone();
    let mut next = vec![0; runs.len()];
    // The point the outline begins at can be anywhere.
    if end(last) == start(0) {
        ends.pop();
        starts.remove(0);
    }
    sort_indices(&mut ends, &mut |a, b| {
        along(end(a)).total_cmp(&along(end(b)))
    });
    sort_indices(&mut starts, &mut |a, b| {
        along(start(a)).total_cmp(&along(start(b)))
    });
    for (from, to) in ends.into_iter().zip(starts) {
        next[from] = to;
    }
    let mut outlines = Vec::new();
    for first in 0..runs.len() {
        let mut whole: Vec<Segment> = Vec::new();
        let mut run = first;
        while !runs[run].is_empty() {
            let more = std::mem::take(&mut runs[run]);
            if let Some(last) = whole.last().map(Segment::end) {
                if last != more[0].start() {
                    whole.push(Segment::line(last, more[0].start()));
                }
            }
            whole.extend(more);
            run = next[run];
        }
        if let Some(last) = whole.last().map(Segment::end) {
            if last != whole[0].start() {
                whole.push(Segment::line(last, whole[0].start()));
            }
            outlines.push(whole);
        }
    }
    outlines
}

/// An upright rectangle in the coordinates of a straight line: how far along
/// it, and how far to its left.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Band {
    from: f64,
    to: f64,
    low: f64,
    high: f64,
}

pub(super) struct Pen {
    /// Half the line width.
    pub(super) half: f64,
    /// Whether the ends of a line reach beyond it by that much.
    pub(super) has_caps: bool,
    /// The miter limit, for the one kind of join that has corners.
    pub(super) miter_limit: Option<f64>,
    /// A band narrower than this is not worth keeping beside a target. Bands
    /// run on by as much into their neighbours.
    pub(super) narrowest: f64,
}

/// A run of segments drawn without lifting the pen.
pub(super) struct Stroke {
    pub(super) segments: Vec<Segment>,
    /// How far along the original line it starts, for the dash pattern.
    pub(super) offset: f64,
    /// Half the width it is drawn with, when that is not the line's own.
    pub(super) half: Option<f64>,
    /// Whether it ends square at both ends, whatever cap the line has.
    pub(super) is_square: bool,
}

impl Stroke {
    fn new(segments: Vec<Segment>, offset: f64) -> Self {
        Self {
            segments,
            offset,
            half: None,
            is_square: false,
        }
    }
}

impl Pen {
    /// A box around what the pen paints where two segments meet.
    fn join(&self, before: &Segment, after: &Segment) -> Rect {
        let corner = after.start();
        let (arrives, leaves) = (before.directions().1, after.directions().0);
        let round = square(corner, self.half);
        // The sine of half the angle between the two lines.
        let opening = 0.5 * (arrives.x + leaves.x).hypot(arrives.y + leaves.y);
        match self.miter_limit {
            Some(limit) if opening * limit >= 1.0 => {
                let outward = unit(leaves, arrives);
                let tip = self.half / opening;
                round.union(&square(
                    Point::new(corner.x + outward.x * tip, corner.y + outward.y * tip),
                    0.0,
                ))
            }
            _ => round,
        }
    }

    /// The parts of a line that paint nothing in any of `blades`, or `None`
    /// when that is all of it. `segments` includes the closing one.
    pub(super) fn cut(
        &self,
        segments: &[Segment],
        closed: bool,
        dashed: bool,
        blades: &[Blade],
    ) -> Option<Vec<Stroke>> {
        if !self.has_caps {
            return self.cut_with(0.0, segments, closed, dashed, blades);
        }
        let capped = self.cut_with(self.half, segments, closed, dashed, blades)?;
        // Every dash has caps.
        if dashed {
            return Some(capped);
        }
        // A cap at a new end can stick out where the line had a corner, so
        // only the pieces with an end of the line itself keep theirs.
        let mut square = self
            .cut_with(0.0, segments, closed, dashed, blades)
            .unwrap_or_else(|| vec![Stroke::new(segments.to_vec(), 0.0)]);
        for stroke in &mut square {
            stroke.is_square = true;
        }
        if closed {
            return Some(square);
        }
        let (first, last) = (segments[0].start(), segments[segments.len() - 1].end());
        let has_end = |stroke: &Stroke| {
            stroke.segments[0].start() == first
                || stroke.segments[stroke.segments.len() - 1].end() == last
        };
        let mut capped: Vec<Stroke> = capped
            .into_iter()
            .filter(|stroke| stroke.half.is_none())
            .collect();
        let mut strokes = Vec::with_capacity(square.len());
        // From the last piece to the first, each with what a cut that leaves
        // room for the caps keeps of it.
        for stroke in square.into_iter().rev() {
            if stroke.half.is_some() {
                strokes.push(stroke);
                continue;
            }
            let from = capped.partition_point(|part| part.offset < stroke.offset);
            let mut parts = capped.split_off(from);
            if has_end(&stroke) && parts.iter().any(has_end) {
                for part in &mut parts {
                    part.is_square = !has_end(part);
                }
                strokes.extend(parts.into_iter().rev());
            } else {
                strokes.push(stroke);
            }
        }
        strokes.reverse();
        Some(strokes)
    }

    /// Cuts so that a cap of the length `margin` fits at every new end.
    fn cut_with(
        &self,
        margin: f64,
        segments: &[Segment],
        closed: bool,
        dashed: bool,
        blades: &[Blade],
    ) -> Option<Vec<Stroke>> {
        let count = segments.len();
        let mut under: Vec<Vec<Band>> = Vec::with_capacity(count);
        let mut hits: Vec<Vec<(f64, f64)>> = Vec::with_capacity(count);
        for segment in segments {
            let (mut own, mut bands) = (Vec::new(), Vec::new());
            for blade in blades {
                bands.extend(blade.painted_by(segment, self.half, margin, &mut own));
            }
            hits.push(own);
            under.push(bands);
        }
        let lengths: Vec<f64> = segments.iter().map(Segment::length).collect();
        let mut lifted = vec![false; count];
        for index in usize::from(!closed)..count {
            let before = (index + count - 1) % count;
            let join = self.join(&segments[before], &segments[index]);
            let meets = |area: &Rect| blades.iter().any(|blade| blade.quad.intersects_rect(area));
            if meets(&join) {
                // The two lines now end where they met, and a cap there may
                // not reach into the target either.
                lifted[index] = true;
                let end = square(segments[index].start(), margin);
                let shorter = if meets(&end) { margin } else { 0.0 };
                hits[index].push((0.0, shorter / lengths[index]));
                hits[before].push((1.0 - shorter / lengths[before], 1.0));
            }
        }
        if hits.iter().all(Vec::is_empty) {
            return None;
        }

        let mut strokes: Vec<Stroke> = Vec::new();
        let mut offset = 0.0;
        let mut pen_down = false;
        for (index, segment) in segments.iter().enumerate() {
            let kept = complement(&hits[index]);
            pen_down &= !lifted[index] && !kept.is_empty();
            for (from, to) in kept {
                let part = segment.between(from, to);
                match strokes.last_mut() {
                    Some(stroke) if pen_down && from == 0.0 => stroke.segments.push(part),
                    _ => {
                        // Equal steps along a curve are not equally long.
                        let before = segment.between(0.0, from).length();
                        strokes.push(Stroke::new(vec![part], offset + before));
                    }
                }
                pen_down = to == 1.0;
            }
            offset += lengths[index];
        }
        // A closed line that is whole around its start stays whole there.
        // Dashes start anew at that point anyway.
        if closed
            && pen_down
            && !lifted[0]
            && !dashed
            && strokes.len() > 1
            && strokes[0].segments[0].start() == segments[0].start()
        {
            let first = strokes.remove(0);
            if let Some(last) = strokes.last_mut() {
                last.segments.extend(first.segments);
            }
        }
        let mut offset = 0.0;
        for (index, segment) in segments.iter().enumerate() {
            let (start, along) = (segment.start(), segment.directions().0);
            for band in self.beside(&mut under[index], lengths[index]) {
                let middle = 0.5 * (band.low + band.high);
                let at = |s: f64| {
                    Point::new(
                        start.x + along.x * s - along.y * middle,
                        start.y + along.y * s + along.x * middle,
                    )
                };
                strokes.push(Stroke {
                    segments: vec![Segment::line(at(band.from), at(band.to))],
                    offset: offset + band.from,
                    half: Some(0.5 * (band.high - band.low)),
                    is_square: true,
                });
            }
            offset += lengths[index];
        }
        Some(strokes)
    }

    /// What a thick straight line still paints beside the targets `under` it,
    /// where they take up a part of its width. Between two places where a
    /// target begins or ends the free parts of the width stay the same.
    fn beside(&self, under: &mut [Band], length: f64) -> Vec<Band> {
        let mut bands: Vec<Band> = Vec::new();
        if under.is_empty() || 2.0 * self.half < self.narrowest {
            return bands;
        }
        under.sort_by(|a, b| a.low.total_cmp(&b.low));
        let mut marks: Vec<f64> = under.iter().flat_map(|band| [band.from, band.to]).collect();
        marks.extend([0.0, length]);
        marks.sort_by(f64::total_cmp);
        marks.dedup_by(|a, b| *a - *b <= 1e-9 * length);

        // The free parts of the last stretch, and how long it is. The band
        // is `None` where no target is and the line itself goes on.
        let mut before: Vec<(Band, Option<usize>)> = Vec::new();
        let mut reach_back = 0.0;
        for mark in marks.windows(2) {
            let (from, to) = (mark[0], mark[1]);
            let middle = 0.5 * (from + to);
            let mut free: Vec<(Band, Option<usize>)> = Vec::new();
            let mut low = -self.half;
            let mut is_whole = true;
            for target in under.iter().filter(|t| t.from < middle && t.to > middle) {
                is_whole = false;
                let high = target.low.min(self.half);
                if high - low >= self.narrowest {
                    free.push((
                        Band {
                            from,
                            to,
                            low,
                            high,
                        },
                        None,
                    ));
                }
                low = low.max(target.high);
            }
            let high = self.half;
            if high - low >= self.narrowest {
                free.push((
                    Band {
                        from,
                        to,
                        low,
                        high,
                    },
                    None,
                ));
            }
            let reach = self.narrowest.min(to - from);
            if !is_whole {
                for (band, slot) in &mut free {
                    let same = |other: &&(Band, Option<usize>)| {
                        other.1.is_some() && other.0.low == band.low && other.0.high == band.high
                    };
                    let index = before.iter().find(same).and_then(|other| other.1);
                    let index = index.unwrap_or(bands.len());
                    if index == bands.len() {
                        bands.push(*band);
                    }
                    bands[index].to = to;
                    *slot = Some(index);
                }
            }
            // Two strokes that only touch show a seam, so one of the two runs
            // on into the other.
            for (left, left_slot) in &before {
                for (right, right_slot) in &free {
                    let (low, high) = (left.low.max(right.low), left.high.min(right.high));
                    if left_slot == right_slot || high - low < self.narrowest {
                        continue;
                    }
                    match (left_slot, right_slot) {
                        (_, Some(index)) if (low, high) == (right.low, right.high) => {
                            bands[*index].from = from - reach_back;
                        }
                        (Some(index), _) if (low, high) == (left.low, left.high) => {
                            bands[*index].to = from + reach;
                        }
                        _ => bands.push(Band {
                            from: from - reach_back,
                            to: from + reach,
                            low,
                            high,
                        }),
                    }
                }
            }
            before = free;
            reach_back = reach;
        }
        bands
    }
}

/// What the given stretches leave of the range from 0 to 1.
fn complement(hits: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut kept = vec![(0.0f64, 1.0f64)];
    for (from, to) in hits {
        let mut left = Vec::with_capacity(kept.len() + 1);
        for (start, end) in kept {
            for part in [(start, end.min(*from)), (start.max(*to), end)] {
                if part.1 - part.0 > 1e-9 {
                    left.push(part);
                }
            }
        }
        kept = left;
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed sequence of numbers from 0 to 1.
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 40) as f64 / (1u64 << 24) as f64
        }

        /// Half of the points lie on a coarse grid, where edges meet corners
        /// and run along the target's.
        fn point(&mut self, coarse: bool) -> Point {
            let step = if coarse { 10.0 } else { 1e-6 };
            let mut next = || (self.next() * 100.0 / step).round() * step;
            Point::new(next(), next())
        }

        fn segments(&mut self, coarse: bool) -> Vec<Segment> {
            let mut at = self.point(coarse);
            let count = 2 + (self.next() * 5.0) as usize;
            (0..count)
                .map(|_| {
                    let start = at;
                    at = self.point(coarse);
                    if self.next() < 0.5 {
                        Segment::line(start, at)
                    } else {
                        Segment::curve([start, self.point(coarse), self.point(coarse), at])
                    }
                })
                .collect()
        }

        fn target(&mut self, coarse: bool) -> Quad {
            if coarse {
                let (a, b) = (self.point(true), self.point(true));
                return Rect {
                    x: a.x.min(b.x),
                    y: a.y.min(b.y),
                    width: (a.x - b.x).abs().max(10.0),
                    height: (a.y - b.y).abs().max(10.0),
                }
                .to_quad();
            }
            let (angle, center) = (self.next() * 7.0, self.point(false));
            let (long, short) = (5.0 + self.next() * 40.0, 2.0 + self.next() * 20.0);
            let turn = Matrix {
                a: angle.cos(),
                b: angle.sin(),
                c: -angle.sin(),
                d: angle.cos(),
                e: center.x,
                f: center.y,
            };
            Rect {
                x: -long / 2.0,
                y: -short / 2.0,
                width: long,
                height: short,
            }
            .to_quad()
            .transform(turn)
        }
    }

    fn flat(segments: &[Segment]) -> Vec<Point> {
        let mut points = vec![segments[0].start()];
        for segment in segments {
            let steps = if segment.is_curve { 200 } else { 1 };
            points.extend((1..=steps).map(|step| {
                segment
                    .between(0.0, f64::from(step) / f64::from(steps))
                    .end()
            }));
        }
        points
    }

    /// How often a polygon winds around a point, and how near it comes.
    fn winding(polygon: &[Point], point: Point) -> (i32, f64) {
        let mut turns = 0;
        let mut nearest = f64::INFINITY;
        for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
            if (a.y <= point.y) != (b.y <= point.y) {
                let left = cross(*a, *b, point) > 0.0;
                if left == (b.y > a.y) {
                    turns += if left { 1 } else { -1 };
                }
            }
            nearest = nearest.min(distance_to_line(*a, *b, point));
        }
        (turns, nearest)
    }

    fn distance_to_line(a: Point, b: Point, point: Point) -> f64 {
        let square = distance(a, b).powi(2).max(f64::MIN_POSITIVE);
        let along = ((point.x - a.x) * (b.x - a.x) + (point.y - a.y) * (b.y - a.y)) / square;
        distance(lerp(a, b, along.clamp(0.0, 1.0)), point)
    }

    #[test]
    fn a_cut_area_is_empty_in_the_target_and_unchanged_outside() {
        let mut numbers = Numbers(1);
        let (mut inside, mut outside) = (0, 0);
        for round in 0..400 {
            let coarse = round % 2 == 0;
            let mut outline = numbers.segments(coarse);
            let (first, last) = (outline[0].start(), outline[outline.len() - 1].end());
            outline.push(Segment::line(last, first));
            let target = numbers.target(coarse);
            let (tight, wide) = Blade::pair(&target, Matrix::identity());
            let before = flat(&outline);
            let after: Vec<Vec<Point>> = wide
                .cut_area(outline.clone(), round % 3 != 0)
                .iter()
                .map(|piece| flat(piece))
                .collect();
            for _ in 0..40 {
                let point = numbers.point(false);
                let (turns, distance) = winding(&before, point);
                let border = winding(&wide.corners, point).1;
                if distance < 0.05 || border < 0.05 {
                    continue;
                }
                let left: i32 = after.iter().map(|piece| winding(piece, point).0).sum();
                if tight.holds(point) {
                    inside += usize::from(turns != 0);
                    assert_eq!(left, 0, "round {round}: paint is left at {point:?}");
                } else {
                    outside += usize::from(turns != 0);
                    assert_eq!(left, turns, "round {round}: paint changed at {point:?}");
                }
            }
            // No corner of the original stays behind in the target.
            for point in after.iter().flatten() {
                assert!(!tight.holds(*point), "round {round}: {point:?} is left");
            }
        }
        assert!(inside > 100 && outside > 100, "{inside} {outside}");
    }

    #[test]
    fn a_cut_line_paints_nothing_in_the_target_and_keeps_the_rest() {
        let mut numbers = Numbers(2);
        let (mut cut, mut kept) = (0, 0);
        for round in 0..800 {
            let coarse = round % 2 == 0;
            let mut line = numbers.segments(coarse);
            line.retain(|segment| segment.start() != segment.end());
            if line.is_empty() {
                continue;
            }
            let closed = numbers.next() < 0.5 && line[0].start() != line[line.len() - 1].end();
            if closed {
                line.push(Segment::line(line[line.len() - 1].end(), line[0].start()));
            }
            let pen = Pen {
                // Every fourth line is as thin as the device can draw it.
                half: if round % 4 > 1 && round % 8 < 4 {
                    0.0
                } else {
                    numbers.next() * 3.0
                },
                has_caps: numbers.next() < 0.5,
                miter_limit: (numbers.next() < 0.5).then_some(10.0),
                narrowest: 0.5,
            };
            let target = numbers.target(coarse);
            // The way through a page that is moved and turned leaves the
            // rounding a real page has.
            let (turn, scale) = (numbers.next() * 7.0, 0.1 + numbers.next() * 3.0);
            let page = Matrix {
                a: scale * turn.cos(),
                b: scale * turn.sin(),
                c: -scale * turn.sin(),
                d: scale * turn.cos(),
                e: numbers.next() * 400.0,
                f: numbers.next() * 400.0,
            };
            let (tight, wide) = if round % 3 == 0 {
                Blade::pair(&target, Matrix::identity())
            } else {
                let to_user_space = page.inverse().expect("an inverse");
                Blade::pair(&target.transform(page), to_user_space)
            };
            let Some(pieces) = pen.cut(&line, closed, false, std::slice::from_ref(&wide)) else {
                for point in flat(&line)
                    .windows(2)
                    .map(|side| lerp(side[0], side[1], 0.5))
                {
                    assert!(!tight.holds(point), "round {round}: {point:?} is left");
                }
                continue;
            };
            let near = |points: &[Point], point: Point| {
                points
                    .windows(2)
                    .map(|side| distance_to_line(side[0], side[1], point))
                    .fold(f64::INFINITY, f64::min)
            };
            let ends: Vec<_> = pieces.iter().map(|p| (p.half, p.is_square)).collect();
            let pieces: Vec<Vec<Point>> = pieces.iter().map(|p| flat(&p.segments)).collect();
            for (piece, (band, is_square)) in pieces.iter().zip(ends) {
                // A round cap at the ends of the line is painted.
                let reach = if pen.has_caps && !is_square {
                    pen.half
                } else {
                    0.0
                };
                let half = band.unwrap_or(pen.half);
                let ends = [piece[0], piece[piece.len() - 1]];
                for step in 0..64 {
                    let angle = f64::from(step) / 10.0;
                    for (point, reach) in piece
                        .iter()
                        .map(|p| (*p, 0.0))
                        .chain(ends.map(|p| (p, reach)))
                    {
                        let ink = Point::new(
                            point.x + 0.999 * reach * angle.cos(),
                            point.y + 0.999 * reach * angle.sin(),
                        );
                        assert!(!tight.holds(ink), "round {round}: ink at {ink:?}");
                    }
                    if piece.iter().all(|_| reach == 0.0) {
                        break;
                    }
                }
                // What lies square to a straight piece is painted too.
                for side in piece.windows(2) {
                    let along = unit(side[0], side[1]);
                    for share in [0.01, 0.3, 0.7, 0.99] {
                        let point = lerp(side[0], side[1], share);
                        for offset in [-0.999 * half, 0.999 * half] {
                            let ink =
                                Point::new(point.x - along.y * offset, point.y + along.x * offset);
                            assert!(!tight.holds(ink), "round {round}: ink at {ink:?}");
                        }
                    }
                }
            }
            // Whatever is clear of the target by more than the pen and the
            // step of the search in curves is still drawn.
            for segment in &line {
                for step in 0..=20 {
                    let point = segment.between(0.0, f64::from(step) / 20.0).end();
                    let gap = winding(&wide.corners, point).1;
                    if tight.holds(point) {
                        cut += 1;
                    } else if gap > 4.0 * pen.half + 1.5 {
                        kept += 1;
                        assert!(
                            pieces.iter().any(|piece| near(piece, point) < 0.02),
                            "round {round}: the line is gone at {point:?}"
                        );
                    }
                }
            }
        }
        assert!(cut > 100 && kept > 100, "{cut} {kept}");
    }

    /// What lies beside targets on a line along the x axis, each given by
    /// where it begins and ends along the line and to its left.
    fn left_beside(width: f64, targets: &[[f64; 4]]) -> Vec<[f64; 4]> {
        let pen = Pen {
            half: width / 2.0,
            has_caps: false,
            miter_limit: None,
            narrowest: 0.5,
        };
        let line = [Segment::line(Point::new(0.0, 0.0), Point::new(400.0, 0.0))];
        let blades: Vec<Blade> = targets
            .iter()
            .map(|[from, to, low, high]| {
                let area = Rect {
                    x: *from,
                    y: *low,
                    width: to - from,
                    height: high - low,
                };
                Blade::pair(&area.to_quad(), Matrix::identity()).0
            })
            .collect();
        let strokes = pen.cut(&line, false, false, &blades).expect("targets");
        strokes
            .iter()
            .map(|stroke| {
                let (from, to) = (stroke.segments[0].start(), stroke.segments[0].end());
                let half = stroke.half.unwrap_or(pen.half);
                [from.x, to.x, from.y - half, from.y + half]
            })
            .collect()
    }

    #[test]
    fn targets_above_each_other_leave_one_band_between_two() {
        // 40 rows, 10 apart and 8 high, on a line that is 400 wide.
        let rows: Vec<[f64; 4]> = (0..40)
            .map(|row| {
                let low = -199.0 + 10.0 * f64::from(row);
                [100.0, 160.0, low, low + 8.0]
            })
            .collect();
        let left = left_beside(400.0, &rows);
        // The line before and behind them, 39 bands between two rows and one
        // at each edge of the line.
        assert_eq!(left.len(), 2 + 39 + 2);
        assert!(left.contains(&[0.0, 100.0, -200.0, 200.0]));
        assert!(left.contains(&[99.5, 160.5, -191.0, -189.0]));

        // Rows of different length, as names are: every row adds a few bands
        // at most.
        let uneven: Vec<[f64; 4]> = rows
            .iter()
            .enumerate()
            .map(|(row, [from, to, low, high])| {
                let more = (row * 7 % 40) as f64;
                [from - more, to + 2.0 * more, *low, *high]
            })
            .collect();
        let left = left_beside(400.0, &uneven);
        assert!(left.len() < 6 * 40, "{} pieces", left.len());
    }

    #[test]
    fn bands_beside_targets_fill_what_no_target_covers() {
        let mut numbers = Numbers(3);
        for round in 0..200 {
            let targets: Vec<[f64; 4]> = (0..1 + round % 9)
                .map(|_| {
                    let mut next = |scale: f64| (numbers.next() * scale / 4.0).round() * 4.0;
                    let (from, low) = (next(360.0) - 12.0, next(100.0) - 60.0);
                    [from, from + 4.0 + next(80.0), low, low + 4.0 + next(30.0)]
                })
                .collect();
            if !targets
                .iter()
                .any(|[.., low, high]| *low < 40.0 && *high > -40.0)
            {
                continue;
            }
            let left = left_beside(80.0, &targets);
            // Every multiple of 4 is where something can begin.
            for x in 0..100 {
                for y in 0..20 {
                    let (x, y) = (2.0 + 4.0 * f64::from(x), -38.0 + 4.0 * f64::from(y));
                    let holds =
                        |area: &[f64; 4]| x > area[0] && x < area[1] && y > area[2] && y < area[3];
                    let is_free = !targets.iter().any(holds);
                    assert_eq!(left.iter().any(holds), is_free, "round {round}: ({x}, {y})");
                }
            }
            for [from, to, low, high] in &left {
                for target in &targets {
                    assert!(
                        *from >= target[1] - 1e-9
                            || *to <= target[0] + 1e-9
                            || *low >= target[3] - 1e-9
                            || *high <= target[2] + 1e-9,
                        "round {round}: {:?} meets {target:?}",
                        [from, to, low, high]
                    );
                }
            }
            // On both sides of a seam the same paint runs through.
            for x in 1..100 {
                for y in 0..20 {
                    let (x, y) = (4.0 * f64::from(x), -38.0 + 4.0 * f64::from(y));
                    let is_free = |x: f64| {
                        !targets
                            .iter()
                            .any(|t| x > t[0] && x < t[1] && y > t[2] && y < t[3])
                    };
                    if is_free(x - 0.1) && is_free(x + 0.1) {
                        assert!(
                            left.iter()
                                .any(|b| x > b[0] && x < b[1] && y > b[2] && y < b[3]),
                            "round {round}: a seam at ({x}, {y})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_target_with_corners_that_nearly_coincide_cuts_like_the_others() {
        // A triangle written as a quad whose last two corners differ by
        // rounding: the edge between them points anywhere.
        let corners = [(10.0, 10.0), (30.0, 10.0), (20.0, 30.0)];
        let mut points = corners.map(|(x, y)| Point::new(x, y)).to_vec();
        points.push(Point::new(20.0 + 1e-10, 30.0 + 2e-10));
        let target = Quad {
            points: [points[0], points[1], points[2], points[3]],
        };
        let (tight, wide) = Blade::pair(&target, Matrix::identity());
        let square = Rect {
            x: 15.0,
            y: 5.0,
            width: 50.0,
            height: 50.0,
        }
        .to_quad()
        .points;
        let outline: Vec<Segment> = (0..4)
            .map(|index| Segment::line(square[index], square[(index + 1) % 4]))
            .collect();
        assert!(tight.probe(&outline).0);
        let pieces = wide.cut_area(outline, true);
        let turns = |x: f64, y: f64| -> i32 {
            let point = Point::new(x, y);
            pieces.iter().map(|p| winding(&flat(p), point).0).sum()
        };
        assert_eq!(turns(20.0, 20.0), 0);
        assert_eq!(turns(28.0, 25.0), 1);
        assert_eq!(turns(40.0, 40.0), 1);
    }
}
