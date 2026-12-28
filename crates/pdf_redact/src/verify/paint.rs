//! Whether a path or an image that the output still draws reaches into a
//! target.

use super::walk::{Image, Path, Pen, Scene, Subpath};
use crate::image_mask::{PixelSpan, jpeg_samples, packed_row_stride};
use crate::image_spec::{MaskPath, classify_mask_path, resolve_alpha_spec, resolve_image_spec};
use pdf_graphics::{Matrix, Point, Quad, Rect};
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue, decode_samples,
};

/// How many chords stand for a curve.
const CHORDS: u32 = 32;

/// `quad` as a convex shape, a five hundredth smaller around its middle, so
/// that what only touches it is not in it.
pub(super) fn smaller(quad: &Quad) -> Quad {
    let outline = quad.outline();
    let middle = |axis: fn(&Point) -> f64| outline.iter().map(axis).sum::<f64>() / 4.0;
    let (x, y) = (middle(|p| p.x), middle(|p| p.y));
    let shrink = |from: f64, to: f64| from + (to - from) * 0.998;
    Quad {
        points: outline.map(|p| Point::new(shrink(x, p.x), shrink(y, p.y))),
    }
}

/// Whether a target reaches into the boxes of all Forms around a paint. What
/// a Form draws outside its box is not painted, and stays there when no
/// target reaches the box.
pub(super) fn is_reached(target: &Quad, scene: Scene<'_>) -> bool {
    let mut boxes = scene.boxes.iter();
    boxes.all(|area| target.intersects_quad(area))
}

impl Image<'_> {
    /// The targets it is drawn under.
    pub(super) fn is_under<'t>(&self, targets: &'t [Quad]) -> impl Iterator<Item = &'t Quad> {
        let unit = unit_square(self.to_page);
        targets
            .iter()
            .filter(move |target| target.intersects_quad(&unit) && is_reached(target, self.scene))
    }
}

fn unit_square(to_page: Matrix) -> Quad {
    Quad {
        points: [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
            .map(|(x, y)| to_page.transform_point(Point::new(x, y))),
    }
}

/// A path or an image as the ledger compares it: what is painted and where,
/// small because a page can have a million of them.
#[derive(Clone, Copy)]
pub(super) struct Drawn {
    /// The operator in its first two bytes and the count of the segments, or
    /// 0 for an image.
    kind: u64,
    /// The box of a path, or the matrix of an image.
    numbers: [f32; 6],
    /// Whatever the pen does stays in here.
    reach: f32,
}

impl Drawn {
    /// `None` for a path that is not painted.
    pub(super) fn path(path: &Path<'_>) -> Option<Self> {
        let operator = path.operator.as_bytes();
        let areas = path.subpaths.iter();
        let area = areas.map(|subpath| near_box(subpath, path.to_page, 0.0));
        let area = area.reduce(|all, area| all.union(&area))?;
        if path.operator == "n" {
            return None;
        }
        let count: usize = path.subpaths.iter().map(|part| part.segments.len()).sum();
        let operator = operator
            .iter()
            .fold(0, |all, byte| all << 8 | u64::from(*byte));
        let numbers = [area.x, area.y, area.max_x(), area.max_y(), 0.0, 0.0];
        Some(Self {
            kind: operator << 40 | count as u64,
            numbers: numbers.map(|value| value as f32),
            // Corners stick out by the limit for mitres, 10 unless set.
            reach: 1.0 + 10.0 * reach(path) as f32,
        })
    }

    pub(super) fn image(to_page: Matrix) -> Self {
        let Matrix { a, b, c, d, e, f } = to_page;
        Self {
            kind: 0,
            numbers: [a, b, c, d, e, f].map(|value| value as f32),
            reach: 1.0,
        }
    }

    /// Whether no target is anywhere near it, so that nothing the apply does
    /// can have to do with it.
    pub(super) fn is_far(&self, targets: &[Quad]) -> bool {
        let [a, b, c, d, e, f] = self.numbers.map(f64::from);
        let area = if self.kind == 0 {
            unit_square(Matrix { a, b, c, d, e, f }).bounding_rect()
        } else {
            Rect {
                x: a,
                y: b,
                width: c - a,
                height: d - b,
            }
        };
        let reach = f64::from(self.reach);
        let area = Rect {
            x: area.x - reach,
            y: area.y - reach,
            width: area.width + 2.0 * reach,
            height: area.height + 2.0 * reach,
        };
        let mut targets = targets.iter();
        // What has no place is near everything.
        area.width.is_finite()
            && area.height.is_finite()
            && !targets.any(|target| target.bounding_rect().intersects(&area))
    }

    pub(super) fn is_same(&self, other: &Self) -> bool {
        let near = |(a, b): (&f32, &f32)| (a - b).abs() <= 0.05 + 1e-5 * b.abs();
        self.kind == other.kind && self.numbers.iter().zip(&other.numbers).all(near)
    }
}

/// A set of paths and images, by their left edge.
pub(super) struct Places(Vec<Drawn>);

impl Places {
    pub(super) fn new(mut places: Vec<Drawn>) -> Self {
        places.sort_unstable_by(|a, b| a.numbers[0].total_cmp(&b.numbers[0]));
        places.dedup_by(|a, b| a.is_same(b));
        Self(places)
    }

    pub(super) fn has(&self, place: &Drawn) -> bool {
        let left = place.numbers[0];
        let reach = 0.05 + 2e-5 * left.abs();
        let first = self.0.partition_point(|at| at.numbers[0] < left - reach);
        let near = self.0[first..].iter();
        near.take_while(|at| at.numbers[0] <= left + reach)
            .any(|at| at.is_same(place))
    }

    /// Without those that `others` have as well.
    pub(super) fn without(mut self, others: &Self) -> Self {
        self.0.retain(|place| !others.has(place));
        self
    }
}

/// Whether an edge of what the path fills, or a part of the line it draws,
/// lies in `target`.
///
/// Paint without an edge in the target tells nothing. A path that is never
/// painted does by being in the file, and so does the outline of a clip
/// unless it is a rectangle.
pub(super) fn path_meets(path: &Path<'_>, target: &Quad) -> bool {
    let strokes = matches!(path.operator, "S" | "s" | "B" | "B*" | "b" | "b*");
    let fills = !matches!(path.operator, "S" | "s" | "n");
    let only_clips = path.operator == "n" && path.clips;
    let to_page = path.to_page;
    let reach = reach(path);
    let near = target.bounding_rect();
    let last = path.subpaths.len().saturating_sub(1);
    path.subpaths.iter().enumerate().any(|(index, subpath)| {
        if !near_box(subpath, to_page, reach).intersects(&near)
            || (only_clips && is_rectangle(subpath))
        {
            return false;
        }
        let closes = subpath.closed || (index == last && matches!(path.operator, "s" | "b" | "b*"));
        let has_edge = (fills || !strokes)
            && chords(subpath, true).any(|(from, to, _)| {
                let (from, to) = (to_page.transform_point(from), to_page.transform_point(to));
                has_part_inside(target, from, to)
            });
        has_edge || (strokes && line_meets(subpath, closes, path.pen, to_page, target))
    })
}

/// As far as a line can reach from its path, whatever its caps.
fn reach(path: &Path<'_>) -> f64 {
    if matches!(path.operator, "f" | "F" | "f*" | "n") {
        return 0.0;
    }
    let Matrix { a, b, c, d, .. } = path.to_page;
    let scale = a.hypot(b).hypot(c.hypot(d));
    0.5 * path.pen.width.abs() * scale * std::f64::consts::SQRT_2
}

/// The targets near a path. A page can have as many of them as of the other.
pub(super) fn targets_near<'t>(path: &Path<'_>, targets: &'t [Quad]) -> Vec<&'t Quad> {
    let reach = reach(path);
    let areas = path.subpaths.iter();
    let areas = areas.map(|subpath| near_box(subpath, path.to_page, reach));
    let Some(area) = areas.reduce(|all, area| all.union(&area)) else {
        return Vec::new();
    };
    let targets = targets.iter();
    targets
        .filter(|target| target.bounding_rect().intersects(&area))
        .collect()
}

fn near_box(subpath: &Subpath, to_page: Matrix, reach: f64) -> Rect {
    let start = to_page.transform_point(subpath.start);
    let (mut low, mut high) = (start, start);
    for point in subpath.segments.iter().flatten() {
        let point = to_page.transform_point(*point);
        low = Point::new(low.x.min(point.x), low.y.min(point.y));
        high = Point::new(high.x.max(point.x), high.y.max(point.y));
    }
    // A line along an axis has no extent across it.
    let reach = reach + 1e-9;
    Rect {
        x: low.x - reach,
        y: low.y - reach,
        width: high.x - low.x + 2.0 * reach,
        height: high.y - low.y + 2.0 * reach,
    }
}

/// Four sides along the axes of the space it is drawn in.
fn is_rectangle(subpath: &Subpath) -> bool {
    let sides = chords(subpath, true).filter(|(from, to, _)| from != to);
    let mut count = 0;
    sides
        .inspect(|_| count += 1)
        .all(|(from, to, is_curve)| !is_curve && (from.x == to.x || from.y == to.y))
        && count <= 4
}

/// The straight pieces of a subpath, with whether each comes from a curve.
fn chords(subpath: &Subpath, close: bool) -> impl Iterator<Item = (Point, Point, bool)> + '_ {
    let end = subpath
        .segments
        .last()
        .map_or(subpath.start, |last| last[3]);
    let closing = (close && end != subpath.start).then_some((end, subpath.start, false));
    let pieces = subpath.segments.iter().flat_map(|segment| {
        let [a, b, c, d] = *segment;
        let is_curve = b != a || c != d;
        let count = if is_curve { CHORDS } else { 1 };
        let at = move |step: u32| {
            if step == 0 {
                return a;
            }
            if step == count {
                return d;
            }
            let t = f64::from(step) / f64::from(count);
            let s = 1.0 - t;
            let mix = |axis: fn(Point) -> f64| {
                s * s * s * axis(a)
                    + 3.0 * s * s * t * axis(b)
                    + 3.0 * s * t * t * axis(c)
                    + t * t * t * axis(d)
            };
            Point::new(mix(|p| p.x), mix(|p| p.y))
        };
        (0..count).map(move |step| (at(step), at(step + 1), is_curve))
    });
    pieces.chain(closing)
}

/// Whether some of the line between two points is inside a convex quad with
/// its corners in counter-clockwise order.
fn has_part_inside(quad: &Quad, from: Point, to: Point) -> bool {
    let (mut first, mut last) = (0.0_f64, 1.0_f64);
    for (index, a) in quad.points.iter().enumerate() {
        let b = quad.points[(index + 1) % 4];
        let side = |p: Point| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        let (start, end) = (side(from), side(to));
        if start <= 0.0 && end <= 0.0 {
            return false;
        }
        if start < 0.0 {
            first = first.max(start / (start - end));
        } else if end < 0.0 {
            last = last.min(start / (start - end));
        }
    }
    first < last
}

/// Whether the pen paints in `target`. A dashed line counts as a solid one.
/// The corners that stick out where two lines meet do not count.
fn line_meets(subpath: &Subpath, closed: bool, pen: Pen, to_page: Matrix, target: &Quad) -> bool {
    let Some(inverse) = to_page.inverse() else {
        // All of it lies on one line of the page.
        return chords(subpath, closed).any(|(from, to, _)| {
            let (from, to) = (to_page.transform_point(from), to_page.transform_point(to));
            has_part_inside(target, from, to)
        });
    };
    let target = Quad {
        points: target.transform(inverse).outline(),
    };
    let half = 0.5 * pen.width.abs();
    let is_under = |center: Point| {
        let reaches = |index: usize| {
            let (a, b) = (target.points[index], target.points[(index + 1) % 4]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let along = ((center.x - a.x) * dx + (center.y - a.y) * dy) / (dx * dx + dy * dy);
            let along = along.clamp(0.0, 1.0);
            (a.x + along * dx - center.x).hypot(a.y + along * dy - center.y) < half
        };
        has_part_inside(&target, center, center) || (0..4).any(reaches)
    };
    let count = chords(subpath, closed).count();
    let mut before_is_curve = true;
    chords(subpath, closed)
        .enumerate()
        .any(|(index, (mut from, mut to, is_curve))| {
            let is_end = [!closed && index == 0, !closed && index + 1 == count];
            let is_corner = !(is_end[0] || (is_curve && before_is_curve));
            before_is_curve = is_curve;
            let is_round = (pen.join == 1.0 && is_corner && is_under(from))
                || (pen.cap == 1.0
                    && ((is_end[0] && is_under(from)) || (is_end[1] && is_under(to))));
            if is_round {
                return true;
            }
            let length = (to.x - from.x).hypot(to.y - from.y);
            let along = if length > 0.0 {
                Point::new((to.x - from.x) / length, (to.y - from.y) / length)
            } else if pen.cap == 2.0 {
                Point::new(1.0, 0.0)
            } else {
                return false;
            };
            if pen.cap == 2.0 {
                let reach = is_end.map(|is_end| if is_end { half } else { 0.0 });
                from = Point::new(from.x - along.x * reach[0], from.y - along.y * reach[0]);
                to = Point::new(to.x + along.x * reach[1], to.y + along.y * reach[1]);
            }
            if half == 0.0 {
                return has_part_inside(&target, from, to);
            }
            let (x, y) = (-along.y * half, along.x * half);
            let band = Quad {
                points: [
                    Point::new(from.x - x, from.y - y),
                    Point::new(to.x - x, to.y - y),
                    Point::new(to.x + x, to.y + y),
                    Point::new(from.x + x, from.y + y),
                ],
            };
            target.intersects_quad(&band)
        })
}

/// Whether the samples of an image are the same all over each part that
/// `draws` lists with it, a shape on its unit square, and those of its masks
/// too. What tells nothing
/// apart is masked.
///
/// A JPEG blurs the edge of what was painted over. What lies deep enough
/// inside a part is compared closely, and the rest only as far as print on
/// paper would show.
pub(super) fn is_masked(
    file: &PdfFile,
    resources: &PdfDictionary,
    draws: &[(ObjectRef, Quad)],
) -> PdfResult<bool> {
    let Some((image, _)) = draws.first() else {
        return Ok(true);
    };
    let parts: Vec<Quad> = draws.iter().map(|(_, part)| *part).collect();
    let PdfObject::Stream(stream) = file.get_object(*image)? else {
        return Ok(false);
    };
    // Another version of the image (ISO 32000-1 8.9.5.4) shows what it was.
    if stream.dict.contains_key("Alternates") {
        return Ok(false);
    }
    let spec = resolve_image_spec(file, resources, &stream.dict)?;
    let components = spec.color_space.components().unwrap_or(1);
    let grid = Grid {
        width: spec.width,
        height: spec.height,
        components,
        bits: spec.bpc,
    };
    let is_jpeg = matches!(classify_mask_path(&spec), Some(MaskPath::Jpeg));
    if !grid.is_even(stream, is_jpeg, &parts)? {
        return Ok(false);
    }
    for key in ["SMask", "Mask"] {
        let Some(PdfValue::Reference(mask)) = stream.dict.get(key) else {
            continue;
        };
        let PdfObject::Stream(mask) = file.get_object(*mask)? else {
            return Ok(false);
        };
        let spec = resolve_alpha_spec(file, &mask.dict)?;
        let is_jpeg = matches!(classify_mask_path(&spec), Some(MaskPath::Jpeg));
        let grid = Grid {
            width: spec.width,
            height: spec.height,
            components: 1,
            bits: spec.bpc,
        };
        if !grid.is_even(mask, is_jpeg, &parts)? {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Grid {
    width: u32,
    height: u32,
    components: u8,
    bits: u8,
}

impl Grid {
    fn is_even(&self, stream: &PdfStream, is_jpeg: bool, parts: &[Quad]) -> PdfResult<bool> {
        /// How far inside a part samples are compared, in pixels, and by how
        /// much they may differ. In a JPEG a block with halved colour, and what
        /// smoothing adds, ends within 18 pixels. Two pixels inside, what is
        /// left of the surroundings was measured to be 31 at most.
        const RAW: &[(f64, u8)] = &[(0.0, 0)];
        const JPEG: &[(f64, u8)] = &[(18.0, 4), (2.0, 80)];
        let (samples, components, depths) = if is_jpeg {
            let (samples, components) = jpeg_samples(stream)?;
            (samples, components, JPEG)
        } else {
            (decode_samples(stream)?, self.components, RAW)
        };
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        // Row 0 of the samples is the top of the unit square.
        let parts: Vec<Quad> = parts
            .iter()
            .map(|part| {
                let points = part.points;
                let points = points.map(|p| Point::new(p.x * width, (1.0 - p.y) * height));
                Quad {
                    points: Quad { points }.outline(),
                }
            })
            .collect();
        let stride = packed_row_stride(self.width, components, self.bits);
        let pixel_bits = u64::from(components) * u64::from(self.bits);
        // One colour fills all the parts, so each pixel is looked at once,
        // however many of them it is in.
        for (depth, noise) in depths {
            let rows = (self.height as usize).saturating_mul(1 + parts.len());
            charge(Limit::Steps, rows / 2)?;
            // A row in which every pixel is the first one looked at.
            let mut expected: Option<Vec<u8>> = None;
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for y in 0..self.height {
                let middle = f64::from(y) + 0.5;
                spans.clear();
                spans.extend(parts.iter().filter_map(|part| {
                    let (above, below) = (row(part, middle - depth)?, row(part, middle + depth)?);
                    let left = above.0.max(below.0) + depth;
                    let right = above.1.min(below.1) - depth;
                    // The pixels with their middle in between.
                    let from = ((left - 0.5).floor() + 1.0).clamp(0.0, width);
                    let to = (right - 0.5).ceil().clamp(0.0, width);
                    (from < to).then_some((from as usize, to as usize))
                }));
                if spans.is_empty() {
                    continue;
                }
                spans.sort_unstable();
                let mut done = 0;
                let start = y as usize * stride;
                let Some(line) = samples.get(start..start.saturating_add(stride)) else {
                    return Ok(false);
                };
                for (from, to) in &spans {
                    let from = done.max(*from);
                    if from < *to {
                        let expected = expected.get_or_insert_with(|| {
                            repeated_pixel(line, from, self.width, pixel_bits)
                        });
                        let span = PixelSpan::new(from as u32, *to as u32, pixel_bits);
                        let is_near = |at: usize, mask: u8| {
                            (line[at] & mask).abs_diff(expected[at] & mask) <= *noise
                        };
                        let whole = span.whole.clone();
                        let is_even = if *noise == 0 {
                            line[whole.clone()] == expected[whole]
                        } else {
                            whole.into_iter().all(|at| is_near(at, 0xFF))
                        };
                        let mut edges = span.edges.iter().filter(|(_, mask)| *mask != 0);
                        if !is_even || !edges.all(|(at, mask)| is_near(*at, *mask)) {
                            return Ok(false);
                        }
                    }
                    done = done.max(*to);
                }
            }
        }
        Ok(true)
    }
}

/// A row of `width` pixels that are all what the pixel `at` of `row` is.
fn repeated_pixel(row: &[u8], at: usize, width: u32, pixel_bits: u64) -> Vec<u8> {
    let bit = |index: u64| (row[(index / 8) as usize] >> (7 - index % 8)) & 1;
    let start = at as u64 * pixel_bits;
    let mut expected = vec![0; row.len()];
    if pixel_bits % 8 == 0 {
        let pixel = (start / 8) as usize..((start + pixel_bits) / 8) as usize;
        for copy in expected.chunks_exact_mut(pixel.len()) {
            copy.copy_from_slice(&row[pixel.clone()]);
        }
        return expected;
    }
    for index in 0..u64::from(width) * pixel_bits {
        expected[(index / 8) as usize] |= bit(start + index % pixel_bits) << (7 - index % 8);
    }
    expected
}

/// Where the line at height `y` enters and leaves a convex quad with its
/// corners in counter-clockwise order, or `None` when it only passes by.
fn row(quad: &Quad, y: f64) -> Option<(f64, f64)> {
    let (mut left, mut right) = (f64::NEG_INFINITY, f64::INFINITY);
    for (index, a) in quad.points.iter().enumerate() {
        let b = quad.points[(index + 1) % 4];
        // Inside is where `slope * x + rest` is more than 0.
        let slope = a.y - b.y;
        let rest = (b.x - a.x) * (y - a.y) - slope * a.x;
        if slope > 0.0 {
            left = left.max(-rest / slope);
        } else if slope < 0.0 {
            right = right.min(-rest / slope);
        } else if rest <= 0.0 {
            return None;
        }
    }
    (left < right).then_some((left, right))
}
