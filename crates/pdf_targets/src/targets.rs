use pdf_graphics::{Color, Matrix, Point, Quad, Rect};
use pdf_objects::{PdfError, PdfResult};
use serde::{Deserialize, Serialize};

/// Controls the visual output of text redaction.
///
/// - `Strip` — physically remove bytes; text shifts, no overlay.
/// - `Redact` — replace bytes with kern compensation, draw colored overlay. **(default)**
/// - `Erase` — replace bytes with kern compensation, no overlay (blank space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RedactionMode {
    Strip,
    #[default]
    Redact,
    Erase,
}

/// What happens when a redaction target partially overlaps an image
/// whose format the mask path cannot rewrite.
///
/// - `Error`: refuse the whole apply with `Unsupported`. A read-only
///   pre-flight catches the conditions visible in the image
///   dictionaries (filter, colour space, bit depth, decode array,
///   filter parameters, alpha) before any page is rewritten; failures
///   only a full decode can reveal, such as a corrupt JPEG stream or a
///   fax stream whose parameters contradict the image's own dimensions,
///   come later. The document is unchanged after either.
///   **(default)**
/// - `Remove`: drop each such image invocation entirely and record a
///   warning.
///
/// It decides the same for a picture in a tiling pattern that a target covers
/// in part, and for one in a soft mask under a target that touches something
/// painted through the mask. With `Remove` all that the path paints with the
/// pattern goes, such as a whole background, or all that is shown through the
/// mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnsupportedImageFallback {
    #[default]
    Error,
    Remove,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<FillColor> for Color {
    fn from(value: FillColor) -> Self {
        Color {
            r: value.r,
            g: value.g,
            b: value.b,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RectTarget {
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "pageIndex")]
    pub page_index: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuadTarget {
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "pageIndex")]
    pub page_index: usize,
    pub points: [Point; 4],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuadTargetGroup {
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "pageIndex")]
    pub page_index: usize,
    pub quads: Vec<[Point; 4]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RedactionTarget {
    #[serde(rename = "rect")]
    Rect {
        #[serde(rename = "pageIndex")]
        page_index: usize,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        /// Optional per-target overlay label, stamped inside this target's
        /// concrete quad in redact mode. Falls back to the plan level
        /// `overlayText` when absent. Rejected with `UnsupportedOption`
        /// under strip and erase modes, which paint no overlay, so a
        /// label there would be dropped without a trace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    #[serde(rename = "quad")]
    Quad {
        #[serde(rename = "pageIndex")]
        page_index: usize,
        points: [Point; 4],
        /// Optional per-target overlay label, stamped inside this target's
        /// quad in redact mode. A labelled quad must be a non-degenerate
        /// parallelogram so the text frame and clip cannot escape it. Falls back to the plan level
        /// `overlayText` when absent. Rejected with `UnsupportedOption`
        /// under strip and erase modes, which paint no overlay, so a
        /// label there would be dropped without a trace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    #[serde(rename = "quadGroup")]
    QuadGroup {
        #[serde(rename = "pageIndex")]
        page_index: usize,
        quads: Vec<[Point; 4]>,
        /// Optional per-target overlay label, stamped inside the largest
        /// non-degenerate parallelogram quad in this group in redact mode.
        /// Falls back to the plan level
        /// `overlayText` when absent. Rejected with `UnsupportedOption`
        /// under strip and erase modes, which paint no overlay, so a
        /// label there would be dropped without a trace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RedactionPlan {
    pub targets: Vec<RedactionTarget>,
    pub mode: Option<RedactionMode>,
    #[serde(rename = "fillColor")]
    pub fill_color: Option<FillColor>,
    /// Fallback label for targets without their own label. Because it is
    /// applied per target, every target must contain at least one
    /// non-degenerate parallelogram quad when this is set.
    #[serde(rename = "overlayText")]
    pub overlay_text: Option<String>,
    #[serde(rename = "removeIntersectingAnnotations")]
    pub remove_intersecting_annotations: Option<bool>,
    #[serde(rename = "stripMetadata")]
    pub strip_metadata: Option<bool>,
    #[serde(rename = "stripAttachments")]
    pub strip_attachments: Option<bool>,
    /// When `Some(true)`, the engine accepts documents that hide Optional
    /// Content, by a layer that is off or not shown on the screen or by a
    /// membership dictionary. What the hidden layers cover is taken out
    /// wherever the document draws it, and the output shows all layers.
    /// Defaults to rejecting such documents (`None` / `Some(false)`).
    #[serde(rename = "sanitizeHiddenOcgs")]
    pub sanitize_hidden_ocgs: Option<bool>,
    /// What to do when a target partially overlaps an image whose format
    /// the mask path cannot rewrite. Defaults to
    /// [`UnsupportedImageFallback::Error`], which refuses the apply
    /// up front for every condition the dict-level pre-flight can see;
    /// see the enum documentation for the conditions it cannot.
    #[serde(rename = "unsupportedImageFallback")]
    pub unsupported_image_fallback: Option<UnsupportedImageFallback>,
    /// When `Some(true)`, the engine accepts a document carrying digital
    /// signatures and strips them. A full-save rewrite relocates every
    /// byte the signatures' `/ByteRange` digests cover, so no signature
    /// can survive redaction; the only choice is between refusing and
    /// removing. Defaults to refusing (`None` / `Some(false)`).
    #[serde(rename = "allowInvalidatingSignatures")]
    pub allow_invalidating_signatures: Option<bool>,
    /// How much of a letter a target has to cover when it comes from the row
    /// above or below, as a share of the height of the letter's selection
    /// box: from 0 (any contact, the default) to 0.2. Raising it spares the
    /// neighbouring rows a loosely drawn box grazes; 0.2 spares the most.
    ///
    /// It only concerns letters, digits and spaces, and only targets that
    /// lie outside the box with more than half of their height. Punctuation
    /// and signs, and whatever a target drawn on the glyph's own row
    /// touches, go at any value.
    ///
    /// Anything outside the range is refused with `UnsupportedOption`. See
    /// [`targets_select_glyph`] for the exact rule.
    #[serde(rename = "minGlyphOverlap")]
    pub min_glyph_overlap: Option<f64>,
    /// When `Some(true)`, remove the document-level text that can repeat
    /// what a page says: outline titles, destination names, page labels
    /// and what is said about article threads. Links and actions by name
    /// get the destination itself.
    /// Defaults to leaving them (`None` / `Some(false)`), with a warning
    /// when they quote removed text.
    #[serde(rename = "stripNavigation")]
    pub strip_navigation: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct NormalizedPageTarget {
    pub page_index: usize,
    pub quads: Vec<Quad>,
    pub bounds: Rect,
    pub label: Option<String>,
    /// Index of this target in the original plan's `targets` vector,
    /// used to report per-target outcomes such as clipped labels.
    pub plan_index: usize,
}

impl NormalizedPageTarget {
    pub fn intersects_rect(&self, rect: &Rect) -> bool {
        self.quads.iter().any(|quad| quad.intersects_rect(rect))
    }

    pub fn intersects_quad(&self, quad: &Quad) -> bool {
        self.quads
            .iter()
            .any(|candidate| candidate.intersects_quad(quad))
    }
}

/// How far into a glyph's selection quad a target may reach without
/// touching it, as a share of the quad's advance and of its height.
///
/// Along the advance this is the white space a letter keeps beside its
/// strokes: a box around one word reaches it in the next letter without
/// covering any ink. Across the advance there is no such room: an underscore
/// or a macron is a few hundredths of an em of ink at the very edge of the
/// quad, so there the share only absorbs rounding.
const SIDE_BEARING: (f64, f64) = (0.05, 0.001);

/// The most the allowance along the advance may be, as a share of the quad's
/// height. The quad can be wider than the letter, by the character spacing
/// for one, and a share of that space could be more than the whole letter.
const MAX_SIDE_BEARING: f64 = 0.05;

/// The highest `minGlyphOverlap` a plan may ask for. A target over all the ink
/// of a letter or digit has to cover more of its selection quad than this,
/// whichever side it enters from. That is a close matter for raised and
/// lowered forms, which fonts give the character of the plain one: a
/// superscript letter can cover as little as 0.22 of the quad.
const MAX_GLYPH_OVERLAP: f64 = 0.2;

/// Whether the targets of one page select a glyph for removal, given the
/// glyph's selection quad, whose first edge is the advance. The one rule for
/// that question, on the page and inside Forms alike.
///
/// A target selects the glyph it touches: one that meets the quad further in
/// than [`SIDE_BEARING`]. It is the quad itself that is met, not the upright
/// box around it, which for slanted text also holds pieces of other glyphs.
///
/// `min_glyph_overlap`, the plan option of that name, spares the letters a
/// loose box grazes in the rows above and below. Above 0, contact is not
/// enough when
///
/// - the glyph is one whose ink reaches through most of its quad
///   (`ink_fills_quad`, which is `Glyph::ink_fills_selection` in `pdf_text`).
///   What covers the whole of such ink covers more than
///   [`MAX_GLYPH_OVERLAP`] of the quad, so no value the option may have lets
///   a covered glyph stay. A comma or an underscore can lie wholly under a
///   target that barely enters its quad;
/// - and every target that touches the glyph lies outside the quad, above or
///   below it, with more than half of its height. Any other target was drawn
///   on this row.
///
/// Then the targets must cover that share of the quad's height between them,
/// which is why the question is asked of all of them at once. How much of the
/// advance they cover makes no difference. Raising the option can only take
/// glyphs out of the selection.
pub fn targets_select_glyph(
    targets: &[&NormalizedPageTarget],
    selection: &Quad,
    ink_fills_quad: bool,
    min_glyph_overlap: f64,
) -> bool {
    let core = inset(selection, SIDE_BEARING);
    let mut touching = targets
        .iter()
        .flat_map(|target| &target.quads)
        .filter(|quad| quad.intersects_quad(&core))
        .peekable();
    if touching.peek().is_none() {
        return false;
    }
    if min_glyph_overlap <= 0.0 || !ink_fills_quad {
        return true;
    }
    let Some(to_glyph) = glyph_frame(selection).inverse() else {
        return true;
    };
    // Where the targets that enter the quad from below end, and where those
    // that enter it from above do.
    let (mut from_below, mut from_above) = (0.0_f64, 1.0_f64);
    for quad in touching {
        let (low, high) = span_across(quad, to_glyph);
        let inside = high.min(1.0) - low.max(0.0);
        if 2.0 * inside >= high - low {
            return true;
        }
        if low < 0.0 {
            from_below = from_below.max(high);
        }
        if high > 1.0 {
            from_above = from_above.min(low);
        }
    }
    // A fifth of a glyph is a fifth of a glyph, whatever the rounding.
    from_below + (1.0 - from_above) >= min_glyph_overlap - 1e-9
}

/// From a glyph's own frame to page space. In that frame its selection quad
/// is the unit square: x runs along the advance, y across the line.
fn glyph_frame(selection: &Quad) -> Matrix {
    let [origin, end, _, top] = selection.points;
    Matrix {
        a: end.x - origin.x,
        b: end.y - origin.y,
        c: top.x - origin.x,
        d: top.y - origin.y,
        e: origin.x,
        f: origin.y,
    }
}

/// From where to where `target` reaches across the line, in the glyph's
/// frame, over the glyph's own advance. A box along a line at a slight angle
/// to the text lies elsewhere at its far end, which says nothing about this
/// glyph.
fn span_across(target: &Quad, to_glyph: Matrix) -> (f64, f64) {
    let outline = target
        .outline()
        .map(|corner| to_glyph.transform_point(corner));
    let mut span = (f64::INFINITY, f64::NEG_INFINITY);
    for (index, from) in outline.iter().enumerate() {
        let to = outline[(index + 1) % 4];
        // Where the edge enters and leaves the advance, 0 to 1. The corners
        // of the shape cut out there are among these points.
        for x in [from.x, to.x, 0.0, 1.0] {
            if (0.0..=1.0).contains(&x) && x >= from.x.min(to.x) && x <= from.x.max(to.x) {
                let share = if to.x == from.x {
                    0.0
                } else {
                    (x - from.x) / (to.x - from.x)
                };
                let y = from.y + (to.y - from.y) * share;
                span = (span.0.min(y), span.1.max(y));
            }
        }
    }
    span
}

/// `quad` without the outer share of its first edge at both ends, up to
/// [`MAX_SIDE_BEARING`], and of the edge across it.
fn inset(quad: &Quad, (along, across): (f64, f64)) -> Quad {
    let toward = |from: Point, to: Point, share: f64| {
        Point::new(
            from.x + (to.x - from.x) * share,
            from.y + (to.y - from.y) * share,
        )
    };
    let [a, b, c, d] = quad.points;
    let length = |from: Point, to: Point| (to.x - from.x).hypot(to.y - from.y);
    let (advance, height) = (length(a, b), length(a, d));
    // A quad without an advance divides by zero, and `min` keeps the share.
    let along = along.min(MAX_SIDE_BEARING * height / advance);
    let (a, b) = (toward(a, b, along), toward(b, a, along));
    let (d, c) = (toward(d, c, along), toward(c, d, along));
    Quad {
        points: [
            toward(a, d, across),
            toward(b, c, across),
            toward(c, b, across),
            toward(d, a, across),
        ],
    }
}

#[derive(Debug, Clone)]
pub struct NormalizedRedactionPlan {
    pub targets: Vec<NormalizedPageTarget>,
    pub mode: RedactionMode,
    pub fill_color: Color,
    pub overlay_text: Option<String>,
    pub remove_intersecting_annotations: bool,
    pub strip_metadata: bool,
    pub strip_attachments: bool,
    pub sanitize_hidden_ocgs: bool,
    pub unsupported_image_fallback: UnsupportedImageFallback,
    pub allow_invalidating_signatures: bool,
    pub min_glyph_overlap: f64,
    pub strip_navigation: bool,
}

pub fn normalize_plan(
    plan: RedactionPlan,
    page_sizes: &[pdf_graphics::Size],
) -> PdfResult<NormalizedRedactionPlan> {
    if let Some(text) = plan.overlay_text.as_deref() {
        if text.is_empty() {
            return Err(PdfError::UnsupportedOption(
                "overlayText must not be empty".to_string(),
            ));
        }
        if mode_paints_nothing(plan.mode) {
            return Err(PdfError::UnsupportedOption(
                "overlayText requires mode \"redact\" (strip and erase modes paint nothing)"
                    .to_string(),
            ));
        }
    }

    let min_glyph_overlap = plan.min_glyph_overlap.unwrap_or(0.0);
    if !(0.0..=MAX_GLYPH_OVERLAP).contains(&min_glyph_overlap) {
        return Err(PdfError::UnsupportedOption(format!(
            "minGlyphOverlap must be between 0 and {MAX_GLYPH_OVERLAP}"
        )));
    }

    let plan_mode = plan.mode;
    let mut targets = Vec::new();
    for (plan_index, target) in plan.targets.into_iter().enumerate() {
        let normalized = match target {
            RedactionTarget::Rect {
                page_index,
                x,
                y,
                width,
                height,
                label,
            } => {
                validate_page(page_index, page_sizes)?;
                validate_label(label.as_deref(), plan_mode)?;
                let rect = Rect {
                    x,
                    y,
                    width,
                    height,
                }
                .normalize();
                validate_extent(rect)?;
                NormalizedPageTarget {
                    page_index,
                    quads: vec![rect.to_quad()],
                    bounds: rect,
                    label,
                    plan_index,
                }
            }
            RedactionTarget::Quad {
                page_index,
                points,
                label,
            } => {
                validate_page(page_index, page_sizes)?;
                validate_label(label.as_deref(), plan_mode)?;
                let quad = Quad { points };
                validate_extent(quad.bounding_rect())?;
                NormalizedPageTarget {
                    page_index,
                    quads: vec![quad],
                    bounds: quad.bounding_rect(),
                    label,
                    plan_index,
                }
            }
            RedactionTarget::QuadGroup {
                page_index,
                quads,
                label,
            } => {
                validate_page(page_index, page_sizes)?;
                validate_label(label.as_deref(), plan_mode)?;
                if quads.is_empty() {
                    return Err(PdfError::Parse(
                        "quadGroup target must contain at least one quad".to_string(),
                    ));
                }
                let quads = quads
                    .into_iter()
                    .map(|points| Quad { points })
                    .collect::<Vec<_>>();
                let mut bounds = quads[0].bounding_rect();
                for quad in &quads[1..] {
                    bounds = bounds.union(&quad.bounding_rect());
                }
                validate_extent(bounds)?;
                NormalizedPageTarget {
                    page_index,
                    quads,
                    bounds,
                    label,
                    plan_index,
                }
            }
        };
        targets.push(normalized);
    }

    Ok(NormalizedRedactionPlan {
        targets,
        mode: plan.mode.unwrap_or_default(),
        fill_color: plan.fill_color.unwrap_or_default().into(),
        overlay_text: plan.overlay_text,
        remove_intersecting_annotations: plan.remove_intersecting_annotations.unwrap_or(true),
        strip_metadata: plan.strip_metadata.unwrap_or(false),
        strip_attachments: plan.strip_attachments.unwrap_or(false),
        sanitize_hidden_ocgs: plan.sanitize_hidden_ocgs.unwrap_or(false),
        unsupported_image_fallback: plan.unsupported_image_fallback.unwrap_or_default(),
        allow_invalidating_signatures: plan.allow_invalidating_signatures.unwrap_or(false),
        min_glyph_overlap,
        strip_navigation: plan.strip_navigation.unwrap_or(false),
    })
}

fn validate_page(page_index: usize, page_sizes: &[pdf_graphics::Size]) -> PdfResult<()> {
    if page_index >= page_sizes.len() {
        return Err(PdfError::InvalidPageIndex(page_index));
    }
    Ok(())
}

/// True for the modes whose apply path never emits an overlay. Only
/// `Redact` paints, and an absent mode defaults to `Redact`, so a label
/// combined with `Strip` or `Erase` would be discarded without a trace.
fn mode_paints_nothing(plan_mode: Option<RedactionMode>) -> bool {
    matches!(
        plan_mode,
        Some(RedactionMode::Strip) | Some(RedactionMode::Erase)
    )
}

fn validate_label(label: Option<&str>, plan_mode: Option<RedactionMode>) -> PdfResult<()> {
    if let Some(label) = label {
        if label.is_empty() {
            return Err(PdfError::UnsupportedOption(
                "target label must not be empty".to_string(),
            ));
        }
        if mode_paints_nothing(plan_mode) {
            return Err(PdfError::UnsupportedOption(
                "target labels require mode \"redact\" (strip and erase modes paint nothing)"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// A target may lie outside the page: what it covers there is removed too,
/// and the apply says so in a warning.
fn validate_extent(rect: Rect) -> PdfResult<()> {
    if ![rect.x, rect.y, rect.max_x(), rect.max_y()]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(PdfError::Parse(
            "redaction target coordinates must be finite".to_string(),
        ));
    }
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Err(PdfError::Parse(
            "redaction target dimensions must be positive".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pdf_graphics::{Point, Quad, Rect, Size};

    use super::{
        NormalizedPageTarget, RedactionPlan, RedactionTarget, normalize_plan, targets_select_glyph,
    };

    fn target(rects: &[[f64; 4]]) -> NormalizedPageTarget {
        let quads: Vec<Quad> = rects.iter().map(|rect| quad(*rect)).collect();
        let bounds = quads
            .iter()
            .map(|quad| quad.bounding_rect())
            .reduce(|union, rect| union.union(&rect))
            .expect("a quad");
        NormalizedPageTarget {
            page_index: 0,
            quads,
            bounds,
            label: None,
            plan_index: 0,
        }
    }

    fn quad([x, y, width, height]: [f64; 4]) -> Quad {
        Rect {
            x,
            y,
            width,
            height,
        }
        .to_quad()
    }

    /// Whether boxes select a letter of 10 pt type that advances 6 pt from
    /// the origin, on a selection quad from -1.2 to 6.8.
    fn selects(boxes: &[[f64; 4]], min_glyph_overlap: f64) -> bool {
        selects_ink(boxes, true, min_glyph_overlap)
    }

    fn selects_ink(boxes: &[[f64; 4]], ink_fills_quad: bool, min_glyph_overlap: f64) -> bool {
        let targets: Vec<_> = boxes.iter().map(|rect| target(&[*rect])).collect();
        targets_select_glyph(
            &targets.iter().collect::<Vec<_>>(),
            &quad([0.0, -1.2, 6.0, 8.0]),
            ink_fills_quad,
            min_glyph_overlap,
        )
    }

    #[test]
    fn a_glyph_is_selected_when_its_ink_is_covered() {
        // The ink of a hyphen, a full stop, an underscore and a macron in
        // Helvetica, boxed to the hundredth of an em.
        for ink in [
            [0.44, 2.32, 2.42, 0.9],
            [0.87, 0.0, 1.04, 1.06],
            [0.0, -1.25, 5.56, 0.5],
            [0.1, 6.27, 3.13, 0.57],
        ] {
            assert!(selects(&[ink], 0.0), "{ink:?}");
            assert!(selects_ink(&[ink], false, 0.5), "{ink:?}");
        }
        // A strip across the letter, however thin.
        assert!(selects(&[[-5.0, 3.0, 20.0, 0.01]], 0.0));
    }

    #[test]
    fn a_neighbour_is_not_selected_through_its_side_bearing() {
        // 0.29 pt of the 6 pt advance from either side, then 0.31 pt.
        assert!(!selects(&[[-9.0, -2.0, 9.29, 10.0]], 0.0));
        assert!(!selects(&[[5.71, -2.0, 9.0, 10.0]], 0.0));
        assert!(selects(&[[-9.0, -2.0, 9.31, 10.0]], 0.0));
        assert!(selects(&[[5.69, -2.0, 9.0, 10.0]], 0.0));
    }

    #[test]
    fn character_spacing_does_not_widen_the_side_bearing() {
        // A 10 pt Helvetica "i" (222 wide, ink from 67 to 155) whose box
        // also holds the character spacing after it.
        let ink = target(&[[0.67, 0.0, 0.88, 7.2]]);
        for spacing in [0.0, 10.0, 30.0, 300.0] {
            let selection = quad([0.0, -1.2, 2.22 + spacing, 8.0]);
            assert!(
                targets_select_glyph(&[&ink], &selection, true, 0.0),
                "{spacing}"
            );
        }
    }

    #[test]
    fn min_glyph_overlap_is_the_share_of_the_height_all_targets_cover() {
        // 2 of the 8 pt of height.
        let quarter = [-5.0, -3.2, 20.0, 4.0];
        assert!(selects(&[quarter], 0.25));
        assert!(!selects(&[quarter], 0.26));
        // A second box over the same part adds nothing, one over another
        // part does.
        assert!(!selects(&[quarter, quarter], 0.26));
        assert!(!selects(&[quarter, [-5.0, -4.0, 20.0, 4.6]], 0.26));
        assert!(selects(&[quarter, [-5.0, 4.8, 20.0, 9.0]], 0.5));
        // How much of the advance it covers does not count: 0.5 of 6 pt.
        assert!(selects(&[[-5.0, -3.2, 5.5, 4.0]], 0.25));
        assert!(selects(&[[-5.0, -9.0, 5.5, 20.0]], 0.5));
    }

    #[test]
    fn a_target_inside_the_band_selects_whatever_it_covers() {
        for min_glyph_overlap in [0.05, 0.2, 0.5] {
            // A hyphen of a font that calls it a letter, and a hairline.
            assert!(selects(&[[0.44, 2.32, 2.42, 0.9]], min_glyph_overlap));
            assert!(selects(&[[-5.0, 3.0, 20.0, 0.01]], min_glyph_overlap));
            // Level with the bottom, but for a coordinate rounded down.
            assert!(selects(&[[-5.0, -1.21, 20.0, 0.3]], min_glyph_overlap));
            // An acute accent that is called an "a" sticks out by 0.54 of
            // its 1.41 pt, an underscore by 0.05 of 0.5.
            assert!(selects(&[[1.22, 5.93, 1.97, 1.41]], min_glyph_overlap));
            assert!(selects(&[[0.0, -1.25, 5.56, 0.5]], min_glyph_overlap));
            // One that lies outside for the most part does not become a
            // target of this row because it is thin.
            assert!(!selects(&[[-5.0, -1.4, 20.0, 0.3]], min_glyph_overlap));
        }
    }

    #[test]
    fn a_target_on_the_side_bearing_alone_does_not_count() {
        // From the row below up into a tenth of the letter, and over the
        // outer 0.2 pt of its 6: neither takes it, so both do not.
        let from_below = [-5.0, -3.2, 20.0, 2.8];
        let beside = [-9.0, 0.0, 9.2, 5.0];
        assert!(!selects(&[beside], 0.0));
        assert!(!selects(&[from_below], 0.2));
        assert!(!selects(&[from_below, beside], 0.2));
    }

    #[test]
    fn a_sign_goes_with_any_contact() {
        // An underscore boxed from the row below: 5 of its 80 units of quad.
        let below = [-5.0, -9.0, 20.0, 8.2];
        assert!(selects_ink(&[below], false, 0.5));
        assert!(!selects(&[below], 0.06));
        // Its white space at the sides stays white space.
        assert!(!selects_ink(&[[-9.0, -2.0, 9.29, 10.0]], false, 0.5));
    }

    #[test]
    fn the_band_is_measured_across_the_line_of_the_glyph() {
        // The glyph of `selects` on a line that runs up at 3:4:5, slanted by
        // 0.3, and mirrored as a negative font size does it.
        for flip in [1.0, -1.0] {
            let place = |x: f64, y: f64| {
                let (x, y) = (flip * (x + 0.3 * y), flip * y);
                Point::new(100.0 + 0.8 * x - 0.6 * y, 50.0 + 0.6 * x + 0.8 * y)
            };
            let along = |[left, bottom, right, top]: [f64; 4]| Quad {
                points: [
                    place(left, bottom),
                    place(right, bottom),
                    place(right, top),
                    place(left, top),
                ],
            };
            let selects = |shape: Quad, min_glyph_overlap: f64| {
                let target = NormalizedPageTarget {
                    page_index: 0,
                    quads: vec![shape],
                    bounds: shape.bounding_rect(),
                    label: None,
                    plan_index: 0,
                };
                let selection = along([0.0, -1.2, 6.0, 6.8]);
                targets_select_glyph(&[&target], &selection, true, min_glyph_overlap)
            };
            assert!(selects(along([1.0, 2.3, 4.0, 3.2]), 0.5));
            assert!(selects(along([-50.0, -5.0, 60.0, 0.4]), 0.2 - 1e-6));
            assert!(!selects(along([-50.0, -5.0, 60.0, 0.4]), 0.21));
            // The corners in an order that is no outline.
            let [a, b, c, d] = along([-50.0, -5.0, 60.0, 30.0]).points;
            assert!(selects(
                Quad {
                    points: [a, b, d, c]
                },
                0.5
            ));
        }
    }

    #[test]
    fn only_the_part_of_a_target_over_the_glyph_counts() {
        // A thin strip that crosses the glyph within its band and leaves it
        // far away, along a line the target follows badly.
        let strip = Quad {
            points: [
                Point::new(-60.0, -5.0),
                Point::new(60.0, 10.0),
                Point::new(60.0, 10.5),
                Point::new(-60.0, -4.5),
            ],
        };
        let target = NormalizedPageTarget {
            page_index: 0,
            quads: vec![strip],
            bounds: strip.bounding_rect(),
            label: None,
            plan_index: 0,
        };
        let selection = quad([0.0, -1.2, 6.0, 8.0]);
        assert!(targets_select_glyph(&[&target], &selection, true, 0.5));
    }

    #[test]
    fn a_group_does_not_reach_into_its_gaps() {
        let group = target(&[[0.0, 0.0, 10.0, 10.0], [0.0, 30.0, 10.0, 10.0]]);
        let between = quad([2.0, 15.0, 5.0, 5.0]);
        assert!(!group.intersects_quad(&between));
        assert!(!group.intersects_rect(&between.bounding_rect()));
    }

    #[test]
    fn targets_outside_the_page_normalize_and_broken_ones_do_not() {
        let plan = |x: f64, width: f64| RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x,
                y: 0.0,
                width,
                height: 10.0,
                label: None,
            }],
            ..Default::default()
        };
        let sizes = [Size {
            width: 100.0,
            height: 100.0,
        }];
        assert!(normalize_plan(plan(-50.0, 10.0), &sizes).is_ok());
        assert!(normalize_plan(plan(0.0, 0.0), &sizes).is_err());
        assert!(normalize_plan(plan(f64::NAN, 10.0), &sizes).is_err());
        assert!(normalize_plan(plan(0.0, f64::INFINITY), &sizes).is_err());
    }

    #[test]
    fn normalizes_rect_targets() {
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: None,
            }],
            ..Default::default()
        };
        let normalized = normalize_plan(
            plan,
            &[Size {
                width: 200.0,
                height: 300.0,
            }],
        )
        .expect("plan should normalize");
        assert_eq!(normalized.targets.len(), 1);
    }

    #[test]
    fn rejects_quad_group_without_quads() {
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads: Vec::<[Point; 4]>::new(),
                label: None,
            }],
            ..Default::default()
        };
        assert!(
            normalize_plan(
                plan,
                &[Size {
                    width: 100.0,
                    height: 100.0,
                }]
            )
            .is_err()
        );
    }

    #[test]
    fn unsupported_image_fallback_parses_and_defaults() {
        use super::UnsupportedImageFallback;
        let json = r#"{"targets": [], "unsupportedImageFallback": "remove"}"#;
        let plan: RedactionPlan = serde_json::from_str(json).unwrap();
        assert_eq!(
            plan.unsupported_image_fallback,
            Some(UnsupportedImageFallback::Remove)
        );
        let json = r#"{"targets": []}"#;
        let plan: RedactionPlan = serde_json::from_str(json).unwrap();
        assert_eq!(plan.unsupported_image_fallback, None);
        let normalized = normalize_plan(plan, &[]).unwrap();
        assert_eq!(
            normalized.unsupported_image_fallback,
            UnsupportedImageFallback::Error
        );
        assert!(
            serde_json::from_str::<RedactionPlan>(
                r#"{"targets": [], "unsupportedImageFallback": "explode"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn allow_invalidating_signatures_parses_and_defaults() {
        let json = r#"{"targets": [], "allowInvalidatingSignatures": true}"#;
        let plan: RedactionPlan = serde_json::from_str(json).unwrap();
        assert_eq!(plan.allow_invalidating_signatures, Some(true));
        assert!(
            normalize_plan(plan, &[])
                .unwrap()
                .allow_invalidating_signatures
        );

        // Absent means refuse, which is the whole point of the option:
        // a caller who never heard of it must not silently get the
        // signature-destroying behaviour.
        let json = r#"{"targets": []}"#;
        let plan: RedactionPlan = serde_json::from_str(json).unwrap();
        assert_eq!(plan.allow_invalidating_signatures, None);
        assert!(
            !normalize_plan(plan, &[])
                .unwrap()
                .allow_invalidating_signatures
        );

        // No cross-field validation: unlike a label, the option does not
        // interact with the mode, and setting it on a document that
        // carries no signature is a no-op rather than an error.
        let plan = RedactionPlan {
            allow_invalidating_signatures: Some(true),
            mode: Some(super::RedactionMode::Strip),
            ..Default::default()
        };
        assert!(normalize_plan(plan, &[]).is_ok());
    }

    #[test]
    fn glyph_overlap_and_navigation_options_parse_and_default() {
        let json = r#"{"targets": [], "minGlyphOverlap": 0.15, "stripNavigation": true}"#;
        let plan: RedactionPlan = serde_json::from_str(json).unwrap();
        let normalized = normalize_plan(plan, &[]).unwrap();
        assert_eq!(normalized.min_glyph_overlap, 0.15);
        assert!(normalized.strip_navigation);

        let plan: RedactionPlan = serde_json::from_str(r#"{"targets": []}"#).unwrap();
        let normalized = normalize_plan(plan, &[]).unwrap();
        assert_eq!(normalized.min_glyph_overlap, 0.0);
        assert!(!normalized.strip_navigation);
    }

    #[test]
    fn target_json_without_label_still_deserializes() {
        let json = r#"{"kind":"rect","pageIndex":0,"x":1.0,"y":2.0,"width":3.0,"height":4.0}"#;
        let target: RedactionTarget = serde_json::from_str(json).expect("legacy json should parse");
        match target {
            RedactionTarget::Rect { label, .. } => assert!(label.is_none()),
            _ => panic!("expected rect target"),
        }
    }

    #[test]
    fn label_survives_normalization_with_plan_index() {
        let plan = RedactionPlan {
            targets: vec![
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 10.0,
                    y: 20.0,
                    width: 50.0,
                    height: 40.0,
                    label: None,
                },
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 10.0,
                    y: 80.0,
                    width: 50.0,
                    height: 40.0,
                    label: Some("[FULLNAME_1]".to_string()),
                },
            ],
            ..Default::default()
        };
        let normalized = normalize_plan(
            plan,
            &[Size {
                width: 200.0,
                height: 300.0,
            }],
        )
        .expect("plan should normalize");
        assert_eq!(normalized.targets[0].label, None);
        assert_eq!(normalized.targets[0].plan_index, 0);
        assert_eq!(normalized.targets[1].label.as_deref(), Some("[FULLNAME_1]"));
        assert_eq!(normalized.targets[1].plan_index, 1);
    }

    #[test]
    fn empty_label_is_rejected() {
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: Some(String::new()),
            }],
            ..Default::default()
        };
        assert!(
            normalize_plan(
                plan,
                &[Size {
                    width: 100.0,
                    height: 100.0,
                }]
            )
            .is_err()
        );
    }

    #[test]
    fn labels_are_rejected_for_strip_mode() {
        use super::RedactionMode;
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: Some("[X]".to_string()),
            }],
            mode: Some(RedactionMode::Strip),
            ..Default::default()
        };
        let message = normalize_plan(
            plan,
            &[Size {
                width: 100.0,
                height: 100.0,
            }],
        )
        .expect_err("strip mode must reject labels")
        .to_string();
        assert!(
            message.contains("strip and erase modes paint nothing"),
            "got: {message}"
        );
    }

    #[test]
    fn labels_are_rejected_for_erase_mode() {
        use super::RedactionMode;
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: Some("[X]".to_string()),
            }],
            mode: Some(RedactionMode::Erase),
            ..Default::default()
        };
        let message = normalize_plan(
            plan,
            &[Size {
                width: 100.0,
                height: 100.0,
            }],
        )
        .expect_err("erase mode must reject labels instead of dropping them")
        .to_string();
        assert!(
            message.contains("target labels require mode \"redact\""),
            "got: {message}"
        );
        assert!(
            message.contains("strip and erase modes paint nothing"),
            "got: {message}"
        );
    }

    #[test]
    fn overlay_text_is_rejected_for_erase_mode() {
        use super::RedactionMode;
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: None,
            }],
            mode: Some(RedactionMode::Erase),
            overlay_text: Some("[X]".to_string()),
            ..Default::default()
        };
        let message = normalize_plan(
            plan,
            &[Size {
                width: 100.0,
                height: 100.0,
            }],
        )
        .expect_err("erase mode must reject overlayText instead of dropping it")
        .to_string();
        assert!(
            message.contains("overlayText requires mode \"redact\""),
            "got: {message}"
        );
        assert!(
            message.contains("strip and erase modes paint nothing"),
            "got: {message}"
        );
    }

    #[test]
    fn overlay_text_is_rejected_for_strip_mode() {
        use super::RedactionMode;
        let plan = RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 40.0,
                label: None,
            }],
            mode: Some(RedactionMode::Strip),
            overlay_text: Some("[X]".to_string()),
            ..Default::default()
        };
        let message = normalize_plan(
            plan,
            &[Size {
                width: 100.0,
                height: 100.0,
            }],
        )
        .expect_err("strip mode must reject overlayText")
        .to_string();
        assert!(
            message.contains("strip and erase modes paint nothing"),
            "got: {message}"
        );
    }
}
