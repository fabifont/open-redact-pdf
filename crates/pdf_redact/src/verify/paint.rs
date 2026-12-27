//! Whether a path or an image that the output still draws reaches into a
//! target.

use super::walk::{Path, Pen, Scene, Subpath};
use crate::image_mask::{jpeg_samples, packed_row_stride};
use crate::image_spec::{MaskPath, classify_mask_path, resolve_alpha_spec, resolve_image_spec};
use pdf_graphics::{Matrix, Point, Quad, Rect};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue, decode_stream,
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
/// A JPEG blurs the edge of what was painted over, so there only what lies
/// deep enough inside a part is compared, and not to the last bit.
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
        /// A block of a JPEG with halved colour, and what smoothing adds.
        const JPEG_BLUR: f64 = 18.0;
        const JPEG_NOISE: u8 = 4;
        let (samples, components, blur, noise) = if is_jpeg {
            let (samples, components) = jpeg_samples(stream)?;
            (samples, components, JPEG_BLUR, JPEG_NOISE)
        } else {
            (decode_stream(stream)?, self.components, 0.0, 0)
        };
        let stride = packed_row_stride(self.width, components, self.bits);
        let pixel_bits = usize::from(components) * usize::from(self.bits);
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        for part in parts {
            // Row 0 of the samples is the top of the unit square.
            let part = Quad {
                points: part
                    .points
                    .map(|p| Point::new(p.x * width, (1.0 - p.y) * height)),
            };
            let part = Quad {
                points: part.outline(),
            };
            let area = part.bounding_rect();
            let range = |from: f64, to: f64, count: f64| {
                (
                    from.clamp(0.0, count) as u32,
                    to.clamp(0.0, count).ceil() as u32,
                )
            };
            let (left, right) = range(area.x, area.max_x(), width);
            let (top, bottom) = range(area.y, area.max_y(), height);
            let holds = |x: f64, y: f64| {
                let center = Point::new(x, y);
                has_part_inside(&part, center, center)
            };
            let mut first: Option<Vec<u8>> = None;
            for y in top..bottom {
                for x in left..right {
                    let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let is_inside = if blur == 0.0 {
                        holds(cx, cy)
                    } else {
                        [-blur, blur]
                            .iter()
                            .all(|dx| [-blur, blur].iter().all(|dy| holds(cx + dx, cy + dy)))
                    };
                    if !is_inside {
                        continue;
                    }
                    let start = y as usize * stride * 8 + x as usize * pixel_bits;
                    let pixel = (0..pixel_bits.div_ceil(8)).map(|byte| {
                        let at = start + 8 * byte;
                        let count = (pixel_bits - 8 * byte).min(8);
                        let value = |index: usize| samples.get(index).copied().unwrap_or(0);
                        let pair = u16::from_be_bytes([value(at / 8), value(at / 8 + 1)]);
                        ((pair >> (16 - at % 8 - count)) & ((1 << count) - 1)) as u8
                    });
                    match &first {
                        None => first = Some(pixel.collect()),
                        Some(first) => {
                            if !pixel.zip(first).all(|(a, b)| a.abs_diff(*b) <= noise) {
                                return Ok(false);
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    }
}
