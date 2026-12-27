use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn normalize(self) -> Self {
        let mut rect = self;
        if rect.width < 0.0 {
            rect.x += rect.width;
            rect.width = -rect.width;
        }
        if rect.height < 0.0 {
            rect.y += rect.height;
            rect.height = -rect.height;
        }
        rect
    }

    pub fn max_x(self) -> f64 {
        self.x + self.width
    }

    pub fn max_y(self) -> f64 {
        self.y + self.height
    }

    /// Whether the two overlap. Sharing an edge is not enough, but a
    /// rectangle without width or height counts when it lies inside the
    /// other.
    pub fn intersects(self, other: &Rect) -> bool {
        self.x < other.max_x()
            && other.x < self.max_x()
            && self.y < other.max_y()
            && other.y < self.max_y()
    }

    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x && point.x <= self.max_x() && point.y >= self.y && point.y <= self.max_y()
    }

    pub fn union(self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let max_x = self.max_x().max(other.max_x());
        let max_y = self.max_y().max(other.max_y());
        Rect {
            x,
            y,
            width: max_x - x,
            height: max_y - y,
        }
    }

    pub fn to_quad(self) -> Quad {
        let rect = self.normalize();
        Quad {
            points: [
                Point::new(rect.x, rect.y),
                Point::new(rect.max_x(), rect.y),
                Point::new(rect.max_x(), rect.max_y()),
                Point::new(rect.x, rect.max_y()),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Quad {
    pub points: [Point; 4],
}

impl Quad {
    pub fn bounding_rect(self) -> Rect {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for point in self.points {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
        Rect {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }

    pub fn intersects_rect(self, rect: &Rect) -> bool {
        self.intersects_quad(&rect.to_quad())
    }

    /// Whether the two overlap, by the separating axis theorem. Sharing an
    /// edge is not enough. A quad that is not convex, or has no area, stands
    /// for its bounding rectangle, so that nothing it encloses is missed.
    pub fn intersects_quad(self, other: &Quad) -> bool {
        if !self.bounding_rect().intersects(&other.bounding_rect()) {
            return false;
        }
        match (self.convex_outline(), other.convex_outline()) {
            (Some(a), Some(b)) => !has_separating_edge(&a, &b) && !has_separating_edge(&b, &a),
            _ => true,
        }
    }

    /// The share of this quad's area that `covers` cover together, from 0 to
    /// 1. A quad without area is covered as soon as one of them meets it.
    pub fn covered_fraction<'a>(self, covers: impl IntoIterator<Item = &'a Quad>) -> f64 {
        let covers = covers
            .into_iter()
            .filter(|cover| self.intersects_quad(cover));
        let outline = self.outline();
        let area = polygon_area(&outline);
        if area <= 0.0 {
            return if covers.count() > 0 { 1.0 } else { 0.0 };
        }
        // What is left uncovered, as convex pieces: each edge of a cover
        // cuts off the part of a piece that lies beyond it.
        let mut uncovered = vec![outline.to_vec()];
        for cover in covers {
            let edges = supporting_edges(&cover.outline());
            let mut left = Vec::new();
            for mut piece in uncovered {
                for &(from, to) in &edges {
                    let beyond = clip_to_left(&piece, to, from);
                    if polygon_area(&beyond) > 0.0 {
                        left.push(beyond);
                    }
                    piece = clip_to_left(&piece, from, to);
                }
            }
            uncovered = left;
        }
        let left: f64 = uncovered.iter().map(|piece| polygon_area(piece)).sum();
        (1.0 - left / area).clamp(0.0, 1.0)
    }

    /// The corners in counter-clockwise order, or those of the bounding
    /// rectangle when they do not outline a convex area.
    pub fn outline(self) -> [Point; 4] {
        self.convex_outline()
            .unwrap_or_else(|| self.bounding_rect().to_quad().points)
    }

    /// The corners in counter-clockwise order, or `None` when they do not
    /// outline a convex area in the order given.
    fn convex_outline(self) -> Option<[Point; 4]> {
        let mut points = self.points;
        let area = polygon_area(&points);
        if area < 0.0 {
            points.reverse();
        }
        let area = area.abs();
        let is_convex = area > 0.0
            && (0..4).all(|index| {
                let turn = cross(
                    points[index],
                    points[(index + 1) % 4],
                    points[(index + 2) % 4],
                );
                turn >= -1e-9 * area
            });
        is_convex.then_some(points)
    }

    pub fn transform(self, matrix: Matrix) -> Self {
        Quad {
            points: self.points.map(|point| matrix.transform_point(point)),
        }
    }
}

/// Twice the signed area of the triangle, positive when `point` lies to the
/// left of the line from `from` to `to`.
fn cross(from: Point, to: Point, point: Point) -> f64 {
    (to.x - from.x) * (point.y - from.y) - (to.y - from.y) * (point.x - from.x)
}

/// Signed, positive for counter-clockwise corners.
fn polygon_area(points: &[Point]) -> f64 {
    let Some((first, rest)) = points.split_first() else {
        return 0.0;
    };
    rest.windows(2)
        .map(|pair| cross(*first, pair[0], pair[1]) / 2.0)
        .sum()
}

/// The edges of a counter-clockwise outline that have the whole outline on
/// their inner side. The edge between two corners that nearly coincide points
/// wherever rounding left it, so it can have the outline on its outer side;
/// such an edge bounds nothing.
fn supporting_edges(outline: &[Point; 4]) -> Vec<(Point, Point)> {
    let extent = Quad { points: *outline }.bounding_rect();
    // How far, relative to the outline, a corner may lie beyond an edge.
    let slack = 1e-9 * (extent.width + extent.height);
    let mut edges = Vec::with_capacity(4);
    for index in 0..4 {
        let (from, to) = (outline[index], outline[(index + 1) % 4]);
        let length = (to.x - from.x).abs() + (to.y - from.y).abs();
        if length > 0.0
            && outline
                .iter()
                .all(|corner| cross(from, to, *corner) >= -slack * length)
        {
            edges.push((from, to));
        }
    }
    edges
}

/// Whether some edge of the counter-clockwise outline `a` has all of `b` on
/// its outer side, and `a` itself on its inner side.
fn has_separating_edge(a: &[Point; 4], b: &[Point; 4]) -> bool {
    supporting_edges(a)
        .iter()
        .any(|(from, to)| b.iter().all(|point| cross(*from, *to, *point) <= 0.0))
}

/// The part of a convex polygon to the left of the line from `from` to `to`.
fn clip_to_left(polygon: &[Point], from: Point, to: Point) -> Vec<Point> {
    let mut kept = Vec::with_capacity(polygon.len() + 1);
    for (index, point) in polygon.iter().enumerate() {
        let next = polygon[(index + 1) % polygon.len()];
        let (side, next_side) = (cross(from, to, *point), cross(from, to, next));
        if side >= 0.0 {
            kept.push(*point);
        }
        if side * next_side < 0.0 {
            let share = side / (side - next_side);
            kept.push(Point::new(
                point.x + (next.x - point.x) * share,
                point.y + (next.y - point.y) * share,
            ));
        }
    }
    kept
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Matrix {
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn multiply(self, other: Matrix) -> Matrix {
        Matrix {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }

    pub fn translate(tx: f64, ty: f64) -> Matrix {
        Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    pub fn scale(sx: f64, sy: f64) -> Matrix {
        Matrix {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn rotate_degrees(angle: i32) -> Matrix {
        match angle.rem_euclid(360) {
            90 => Matrix {
                a: 0.0,
                b: 1.0,
                c: -1.0,
                d: 0.0,
                e: 0.0,
                f: 0.0,
            },
            180 => Matrix {
                a: -1.0,
                b: 0.0,
                c: 0.0,
                d: -1.0,
                e: 0.0,
                f: 0.0,
            },
            270 => Matrix {
                a: 0.0,
                b: -1.0,
                c: 1.0,
                d: 0.0,
                e: 0.0,
                f: 0.0,
            },
            _ => Matrix::identity(),
        }
    }

    pub fn inverse(self) -> Option<Self> {
        let determinant = self.a * self.d - self.b * self.c;
        if determinant.abs() < 1e-12 {
            return None;
        }
        Some(Self {
            a: self.d / determinant,
            b: -self.b / determinant,
            c: -self.c / determinant,
            d: self.a / determinant,
            e: (self.c * self.f - self.d * self.e) / determinant,
            f: (self.b * self.e - self.a * self.f) / determinant,
        })
    }

    pub fn transform_point(self, point: Point) -> Point {
        Point {
            x: point.x * self.a + point.y * self.c + self.e,
            y: point.x * self.b + point.y * self.d + self.f,
        }
    }

    pub fn transform_rect(self, rect: Rect) -> Rect {
        rect.to_quad().transform(self).bounding_rect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageBox {
    pub media_box: Rect,
    /// The area a viewer displays. [`PageBox::visible_area`] turns the
    /// `/CropBox` a file declares into this.
    pub crop_box: Rect,
    /// `/Rotate`: degrees clockwise.
    pub rotate: i32,
    /// `/UserUnit`: points per user-space unit, 1 unless the page says
    /// otherwise.
    pub user_unit: f64,
}

impl PageBox {
    /// The part of the media box a viewer displays: the crop box clipped to
    /// it (ISO 32000-1 14.11.2.1), or the whole media box when there is no
    /// crop box or nothing would be left of it.
    pub fn visible_area(media_box: Rect, crop_box: Option<Rect>) -> Rect {
        let media_box = media_box.normalize();
        let Some(crop_box) = crop_box.map(Rect::normalize) else {
            return media_box;
        };
        let x = crop_box.x.max(media_box.x);
        let y = crop_box.y.max(media_box.y);
        let max_x = crop_box.max_x().min(media_box.max_x());
        let max_y = crop_box.max_y().min(media_box.max_y());
        if x >= max_x || y >= max_y {
            media_box
        } else if (x, y, max_x, max_y)
            == (crop_box.x, crop_box.y, crop_box.max_x(), crop_box.max_y())
        {
            crop_box
        } else {
            Rect {
                x,
                y,
                width: max_x - x,
                height: max_y - y,
            }
        }
    }

    /// From user space to page space: the page as it is displayed, in
    /// points, with the origin at its lower left corner.
    pub fn normalized_transform(self) -> Matrix {
        let visible = self.crop_box.normalize();
        let translate = Matrix::translate(-visible.x, -visible.y);
        // `/Rotate` turns clockwise, `rotate_degrees` counter-clockwise.
        let rotate = Matrix::rotate_degrees(360 - self.rotate.rem_euclid(360));
        let rotated = rotate.transform_rect(Rect {
            x: 0.0,
            y: 0.0,
            width: visible.width,
            height: visible.height,
        });
        let fixup = Matrix::translate(-rotated.x, -rotated.y);
        translate
            .multiply(rotate)
            .multiply(fixup)
            .multiply(Matrix::scale(self.user_unit, self.user_unit))
    }

    pub fn size(self) -> Size {
        let rect = self.normalized_transform().transform_rect(self.crop_box);
        Size {
            width: rect.width,
            height: rect.height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0 };
}

#[cfg(test)]
mod tests {
    use super::{Matrix, PageBox, Point, Quad, Rect};

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn diamond(x: f64, y: f64, radius: f64) -> Quad {
        Quad {
            points: [
                Point::new(x, y - radius),
                Point::new(x + radius, y),
                Point::new(x, y + radius),
                Point::new(x - radius, y),
            ],
        }
    }

    #[test]
    fn page_rotation_turns_clockwise() {
        // The upper left corner of an upright page is the upper right one
        // of the page turned a quarter clockwise.
        let corner = |rotate| {
            PageBox {
                media_box: rect(0.0, 0.0, 400.0, 300.0),
                crop_box: rect(0.0, 0.0, 400.0, 300.0),
                rotate,
                user_unit: 1.0,
            }
            .normalized_transform()
            .transform_point(Point::new(0.0, 300.0))
        };
        assert_eq!(corner(0), Point::new(0.0, 300.0));
        assert_eq!(corner(90), Point::new(300.0, 400.0));
        assert_eq!(corner(180), Point::new(400.0, 0.0));
        assert_eq!(corner(270), Point::new(0.0, 0.0));
        assert_eq!(corner(-90), corner(270));
        assert_eq!(corner(450), corner(90));
        assert_eq!(corner(45), corner(0));
    }

    #[test]
    fn quads_are_tested_by_their_shape() {
        let quad = diamond(10.0, 10.0, 10.0);
        // In the corner of the bounding box, clear of the slope x + y = 10.
        assert!(!quad.intersects_rect(&rect(0.0, 0.0, 4.9, 4.9)));
        assert!(quad.intersects_rect(&rect(0.0, 0.0, 5.1, 5.1)));
        // One inside the other, either way round and in either direction.
        let mut reversed = quad;
        reversed.points.reverse();
        assert!(quad.intersects_rect(&rect(9.0, 9.0, 2.0, 2.0)));
        assert!(reversed.intersects_quad(&diamond(10.0, 10.0, 50.0)));
        // A shared edge is not an overlap.
        assert!(!rect(0.0, 0.0, 5.0, 5.0).intersects(&rect(5.0, 0.0, 5.0, 5.0)));
    }

    #[test]
    fn a_quad_that_is_no_convex_shape_stands_for_its_bounding_box() {
        let zigzag = Quad {
            points: [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(0.0, 10.0),
                Point::new(10.0, 10.0),
            ],
        };
        let line = Quad {
            points: [Point::new(0.0, 0.0), Point::new(10.0, 10.0)]
                .repeat(2)
                .try_into()
                .expect("four points"),
        };
        for quad in [zigzag, line] {
            assert!(quad.intersects_rect(&rect(0.0, 4.0, 1.0, 2.0)));
            assert_eq!(
                rect(0.0, 0.0, 10.0, 10.0)
                    .to_quad()
                    .covered_fraction(&[quad]),
                1.0
            );
        }
        // No width, but inside.
        assert!(rect(5.0, 0.0, 0.0, 10.0).intersects(&rect(0.0, 0.0, 10.0, 10.0)));
        let triangle = Quad {
            points: [
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(0.0, 10.0),
            ],
        };
        assert!(triangle.intersects_rect(&rect(1.0, 1.0, 1.0, 1.0)));
        assert!(!triangle.intersects_rect(&rect(6.0, 6.0, 1.0, 1.0)));
        assert_eq!(
            rect(0.0, 0.0, 10.0, 10.0)
                .to_quad()
                .covered_fraction(&[triangle]),
            0.5
        );
    }

    /// A triangle sent as a quad, whose repeated corner has been through
    /// arithmetic: the edge between the two copies points anywhere.
    #[test]
    fn nearly_coincident_corners_do_not_make_a_quad_miss_what_it_covers() {
        let corners = [
            Point::new(60.0, 190.0),
            Point::new(200.0, 190.0),
            Point::new(126.0, 260.0),
        ];
        // Around the centroid, (128.67, 213.33).
        let inside = rect(127.0, 212.0, 3.0, 3.0).to_quad();
        for repeated in 0..3 {
            for exponent in 6..=15 {
                for step in 0..16 {
                    let noise = 10f64.powi(-exponent);
                    let angle = f64::from(step) * std::f64::consts::PI / 8.0;
                    let corner = corners[repeated];
                    let copy = Point::new(
                        corner.x + noise * angle.cos(),
                        corner.y + noise * angle.sin(),
                    );
                    let mut points = corners.to_vec();
                    points.insert(repeated + 1, copy);
                    let mut quad = Quad {
                        points: points.try_into().expect("four points"),
                    };
                    for _ in 0..2 {
                        assert!(quad.intersects_quad(&inside), "{quad:?}");
                        assert!(inside.intersects_quad(&quad), "{quad:?}");
                        let covered = inside.covered_fraction(&[quad]);
                        assert!((covered - 1.0).abs() < 1e-9, "{covered} {quad:?}");
                        quad.points.reverse();
                    }
                }
            }
        }
    }

    #[test]
    fn covered_fraction_counts_overlapping_covers_once() {
        let square = rect(0.0, 0.0, 10.0, 10.0).to_quad();
        let close = |covers: &[Quad], expected: f64| {
            let covered = square.covered_fraction(covers);
            assert!((covered - expected).abs() < 1e-12, "{covered}");
        };
        close(&[], 0.0);
        close(&[rect(0.0, 0.0, 10.0, 4.0).to_quad()], 0.4);
        close(
            &[
                rect(0.0, 0.0, 6.0, 10.0).to_quad(),
                rect(4.0, 0.0, 6.0, 10.0).to_quad(),
            ],
            1.0,
        );
        close(
            &[
                rect(-5.0, 0.0, 10.0, 10.0).to_quad(),
                rect(0.0, 5.0, 10.0, 10.0).to_quad(),
            ],
            0.75,
        );
        // The diamond through the middle of each side covers half.
        close(&[diamond(5.0, 5.0, 5.0)], 0.5);
    }

    #[test]
    fn rect_normalization_flips_negative_dimensions() {
        let normalized = Rect {
            x: 10.0,
            y: 20.0,
            width: -4.0,
            height: -2.0,
        }
        .normalize();
        assert_eq!(
            normalized,
            Rect {
                x: 6.0,
                y: 18.0,
                width: 4.0,
                height: 2.0,
            }
        );
    }

    #[test]
    fn matrix_transforms_points() {
        let matrix = Matrix::translate(10.0, 5.0).multiply(Matrix::scale(2.0, 3.0));
        let point = matrix.transform_point(Point::new(4.0, 2.0));
        assert_eq!(point, Point::new(28.0, 21.0));
    }

    #[test]
    fn matrix_inverse_round_trips_points() {
        let matrix = Matrix::translate(15.0, -7.0)
            .multiply(Matrix::rotate_degrees(90))
            .multiply(Matrix::scale(2.0, 3.0));
        let inverse = matrix.inverse().expect("matrix should be invertible");
        let point = Point::new(12.5, -4.0);
        let transformed = matrix.transform_point(point);
        let round_tripped = inverse.transform_point(transformed);
        assert!((round_tripped.x - point.x).abs() < 1e-9);
        assert!((round_tripped.y - point.y).abs() < 1e-9);
    }
}
