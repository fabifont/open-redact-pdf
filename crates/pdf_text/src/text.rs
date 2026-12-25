//! Types shared by the interpreter, the visual display and search, and by
//! the crates that consume extraction.

use std::collections::{BTreeMap, BTreeSet};

use crate::font::scope::{ExtGStateFontMap, load_fonts};
use crate::font::{LoadedFont, decode_font_glyphs, resolved_entry};
use pdf_content::{Operation, ParsedPageContent, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Quad, Rect};
use pdf_objects::document::get_stream;
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue, decode_stream,
};
use serde::{Deserialize, Serialize};

pub use crate::search::{
    PageSearchIndex, search_page_regex, search_page_text, search_page_text_with_options,
};

/// Maximum Form XObject recursion depth. Prevents pathological or adversarial
/// PDFs from driving the interpreter into unbounded recursion.
const MAX_FORM_XOBJECT_DEPTH: usize = 16;

/// Fraction of the smaller glyph height that an inter-glyph gap must exceed
/// to count as a word break. Measured against poppler on a real-document
/// corpus: the usable plateau is 0.08 to 0.18, with word joining above 0.20.
const WORD_GAP_HEIGHT_RATIO: f64 = 0.12;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextItem {
    pub text: String,
    pub bbox: Rect,
    pub quad: Option<Quad>,
    /// Byte offset of the item's first character in the visual-order
    /// [`ExtractedPageText::text`]. Always a char boundary of that string,
    /// never an offset into `content_order_text` and never a character
    /// count.
    pub byte_start: usize,
    /// Byte offset one past the item's last character in the visual-order
    /// [`ExtractedPageText::text`], so `text.get(byte_start..byte_end)` is
    /// always `Some`.
    ///
    /// For an item whose glyphs stayed adjacent in visual order, the
    /// common case, that slice is exactly [`TextItem::text`]. When visual
    /// ordering moved another item's glyphs, or a word break, in between,
    /// the slice widens to the smallest span holding all of this item's
    /// characters. It then holds every character of `text`, in order, but
    /// with the spliced characters between them, so it is not a substring
    /// equal to `text` and two items' spans can overlap.
    pub byte_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextMatch {
    pub text: String,
    pub page_index: usize,
    pub quads: Vec<Quad>,
}

#[derive(Debug, Clone)]
pub enum GlyphLocation {
    Direct {
        operand_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
}

#[derive(Debug, Clone)]
pub struct Glyph {
    pub text: char,
    pub bbox: Rect,
    pub quad: Quad,
    pub operation_index: usize,
    pub location: GlyphLocation,
    /// False when the glyph was rendered with Tr=3 (invisible mode).
    /// Invisible glyphs are still included for redaction but excluded from
    /// search results and extracted text items.
    pub visible: bool,
    /// Raw advance width in 1/1000 em font units. Used by kern-compensating
    /// redaction modes to preserve text positioning after byte removal.
    pub width_units: f64,
    /// When `Some`, the glyph originated inside a Form XObject invoked by
    /// `Do` on the page's content stream. `operation_index` and `location`
    /// then refer to positions inside that Form's content stream, not the
    /// page's — callers that want to rewrite the bytes must look up the
    /// corresponding Form object, decode its stream, and mutate the
    /// operations of the *Form*, not the page.
    pub source_form: Option<ObjectRef>,
}

/// Which of the two orders an extraction call reports.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextOrder {
    /// Visual reading order: glyphs clustered into lines along their own
    /// baseline, lines ordered down the page, word breaks inferred from
    /// inter-glyph gaps. This is what a human reads and what search
    /// indexes, so it is the default.
    #[default]
    Visual,
    /// The order the content stream draws in, which for many producers is
    /// neither reading order nor spaced into words. Kept reachable for
    /// debugging producer quirks; never a substitute for `Visual`.
    ContentStream,
}

/// Caller-facing knobs for a single extraction call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtractOptions {
    pub order: TextOrder,
}

/// Caller-facing knobs for a single search call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchOptions {
    /// When set, a match is kept only where it is not glued to a
    /// surrounding word: the character immediately before the match, and
    /// the one immediately after it, must not be alphanumeric. Searching
    /// `eta` on a page reading `Beta Gamma` then finds nothing, while
    /// `beta` still finds the word.
    ///
    /// Each side is tested only when the query's own edge character on
    /// that side is alphanumeric. A query ending in `)` already carries
    /// its own separator, so it does not additionally demand a
    /// non-alphanumeric character after the paren, and `(secret)` matches
    /// inside `a(secret)b`. A query that is entirely punctuation is
    /// therefore unaffected by this option.
    ///
    /// The test runs on the same normalized text the match itself was
    /// found in, so a line break, a hyphenation join, and a run of spaces
    /// all read as the single space they normalize to, and the query is
    /// compared after its own normalization: leading and trailing
    /// whitespace is trimmed off a query before its edge characters are
    /// read.
    pub word_boundary: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractedPageText {
    pub page_index: usize,
    /// Visual reading order: lines clustered along the baseline, with
    /// inferred word breaks. This is what callers should search and index.
    pub text: String,
    /// Raw content-stream order, kept for debugging producer quirks.
    pub content_order_text: String,
    pub items: Vec<TextItem>,
    pub glyphs: Vec<Glyph>,
    /// `text` as characters, one entry per char, including the synthetic
    /// spaces and line breaks. Parallel to `display_to_glyph`.
    pub display_chars: Vec<char>,
    /// For each entry of `display_chars`, the index into `glyphs` the
    /// character came from, or `None` for a synthetic space or line break.
    pub display_to_glyph: Vec<Option<usize>>,
    /// For each entry of `glyphs`, the visual line it joined, numbered in
    /// the order the lines are emitted into `display_chars`, or `None` for
    /// a glyph the visual pass left out (invisible glyphs). Indexes
    /// `line_dirs`. Kept crate-private: it is the shared line grouping the
    /// display and the search geometry are both derived from, not a
    /// published view of the page.
    ///
    /// The narrow index type keeps the entry at eight bytes; a page would
    /// need four billion lines to overflow it, which needs more glyphs than
    /// a 32-bit address space can hold.
    pub(crate) glyph_lines: Vec<Option<u32>>,
    /// Writing direction of each visual line, parallel to the line index
    /// stored in `glyph_lines`. A line's own baseline direction, not the
    /// page's dominant one, so a quarter-turn run reports the axis it
    /// actually advances along.
    pub(crate) line_dirs: Vec<(f64, f64)>,
}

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

pub fn analyze_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
) -> PdfResult<ExtractedPageText> {
    let parsed = parse_page_contents(file, page)?;
    let (fonts, extgstate_fonts) = load_fonts(file, &page.resources)?;
    interpret_page_text(file, page_index, page, &parsed, &fonts, &extgstate_fonts)
}

/// One visual-order pass over a page. The line arrays are numbered against
/// the display arrays produced in the same pass, so a consumer reading a
/// glyph's line and a consumer reading the display string are talking about
/// the same line; recomputing either separately is what would let them
/// drift.
struct VisualDisplay {
    display_chars: Vec<char>,
    display_to_glyph: Vec<Option<usize>>,
    glyph_lines: Vec<Option<u32>>,
    line_dirs: Vec<(f64, f64)>,
}

fn build_visual_display(glyphs: &[Glyph]) -> VisualDisplay {
    let mut lines = build_visual_lines(glyphs);
    for line in &mut lines {
        let dir = line.dir;
        line.indices.sort_by(|left, right| {
            glyph_along_extent(&glyphs[*left], dir)
                .0
                .partial_cmp(&glyph_along_extent(&glyphs[*right], dir).0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    // Lines are ordered against each other in one common frame. A line's
    // own perpendicular coordinate is meaningless outside its own writing
    // direction (for upright text it is a y, for a quarter-turn run it is
    // a signed x), so comparing them directly would splice a vertical
    // margin label into the middle of the horizontal reading flow at a
    // position decided by an unrelated axis.
    let frame = dominant_line_direction(&lines);
    lines.sort_by(|left, right| {
        let left_perp = average_line_perp(glyphs, left, frame);
        let right_perp = average_line_perp(glyphs, right, frame);
        right_perp
            .partial_cmp(&left_perp)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Recorded after the cross-line sort, so a line index means the same
    // thing to a glyph consumer and to a reader of the display string.
    let line_dirs = lines.iter().map(|line| line.dir).collect::<Vec<_>>();
    let mut glyph_lines = vec![None; glyphs.len()];

    let mut display_chars = Vec::new();
    let mut display_to_glyph = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        if line_index > 0 {
            display_chars.push('\n');
            display_to_glyph.push(None);
        }
        // (end of the previous glyph along the baseline, its bbox height).
        let mut previous: Option<(f64, f64)> = None;
        for glyph_index in &line.indices {
            let glyph = &glyphs[*glyph_index];
            let (along_start, along_end) = glyph_along_extent(glyph, line.dir);
            if let Some((previous_end, previous_height)) = previous {
                let gap = along_start - previous_end;
                let threshold =
                    previous_height.min(glyph.bbox.height).max(1.0) * WORD_GAP_HEIGHT_RATIO;
                if gap > threshold {
                    display_chars.push(' ');
                    display_to_glyph.push(None);
                }
            }
            display_chars.push(glyph.text);
            display_to_glyph.push(Some(*glyph_index));
            glyph_lines[*glyph_index] = Some(line_index as u32);
            previous = Some((along_end, glyph.bbox.height));
        }
    }
    VisualDisplay {
        display_chars,
        display_to_glyph,
        glyph_lines,
        line_dirs,
    }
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

fn build_visual_lines(glyphs: &[Glyph]) -> Vec<LineCluster> {
    let mut indices = (0..glyphs.len())
        .filter(|i| glyphs[*i].visible)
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
    indices.sort_by(|left, right| {
        let (left_perp, left_along) = glyph_sort_key(&glyphs[*left]);
        let (right_perp, right_along) = glyph_sort_key(&glyphs[*right]);
        right_perp
            .partial_cmp(&left_perp)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                left_along
                    .partial_cmp(&right_along)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut clusters: Vec<LineCluster> = Vec::new();
    for glyph_index in indices {
        let glyph = &glyphs[glyph_index];
        let glyph_dir = glyph_baseline_dir(glyph);
        let glyph_height = glyph.bbox.height;

        let target = clusters.iter_mut().find(|cluster| {
            let last_along = cluster
                .indices
                .last()
                .map(|i| glyph_along_extent(&glyphs[*i], cluster.dir).0);
            glyph_fits_line(cluster, glyph, glyph_dir, last_along)
        });

        match target {
            Some(cluster) => {
                cluster.indices.push(glyph_index);
                if glyph_height > cluster.height_ref {
                    cluster.height_ref = glyph_height;
                }
            }
            None => clusters.push(LineCluster {
                indices: vec![glyph_index],
                dir: glyph_dir,
                anchor_perp: glyph_axis_coords(glyph, glyph_dir).1,
                // Floor at 1pt to keep the tolerance non-degenerate when
                // the first glyph happens to be zero-height (defensive
                // only; real glyphs always have positive bbox height).
                height_ref: glyph_height.max(1.0),
            }),
        }
    }
    clusters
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
    let glyph_height = glyph.bbox.height;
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

/// The glyph's extent along `dir`, as (start, end). For `dir = (1.0, 0.0)`
/// this returns exactly (bbox.x, bbox.max_x()).
pub(crate) fn glyph_along_extent(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    for point in glyph.quad.points {
        let along = point.x * dir.0 + point.y * dir.1;
        start = start.min(along);
        end = end.max(along);
    }
    (start, end)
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

fn interpret_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
    parsed: &ParsedPageContent,
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
) -> PdfResult<ExtractedPageText> {
    let page_transform = page.page_box.normalized_transform();
    let mut context = TextContext::new(page_index);
    let mut ctm = Matrix::identity();
    let mut ctm_stack: Vec<(Matrix, RuntimeTextState)> = Vec::new();
    let mut text_state = RuntimeTextState::default();
    let mut xobject_stack: BTreeSet<ObjectRef> = BTreeSet::new();

    run_operations(
        file,
        &parsed.operations,
        fonts,
        extgstate_fonts,
        &page.resources,
        page_transform,
        &mut ctm,
        &mut ctm_stack,
        &mut text_state,
        &mut context,
        &mut xobject_stack,
        0,
    )?;

    Ok(ExtractedPageText::assemble(
        page_index,
        context.text,
        context.items,
        context.glyphs,
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_operations(
    file: &PdfFile,
    operations: &[Operation],
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
    resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    for (operation_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push((*ctm, text_state.clone())),
            "Q" => {
                let (saved_ctm, saved_text_state) = ctm_stack
                    .pop()
                    .unwrap_or((Matrix::identity(), RuntimeTextState::default()));
                *ctm = saved_ctm;
                *text_state = saved_text_state;
            }
            "gs" => {
                let gs_name = operand_name(operation, 0)?;
                if let Some((font_key, font_size)) = extgstate_fonts.get(gs_name) {
                    text_state.font = Some(font_key.clone());
                    text_state.font_size = *font_size;
                }
            }
            "cm" => {
                let matrix = matrix_from_operands(&operation.operands)?;
                *ctm = matrix.multiply(*ctm);
            }
            "BT" => {
                text_state.text_matrix = Matrix::identity();
                text_state.line_matrix = Matrix::identity();
            }
            "ET" => {}
            "Tf" => {
                let resource_name = operand_name(operation, 0)?;
                text_state.font = Some(resource_name.to_string());
                text_state.font_size = operand_number(operation, 1)?;
            }
            "Tm" => {
                text_state.text_matrix = matrix_from_operands(&operation.operands)?;
                text_state.line_matrix = text_state.text_matrix;
            }
            "Td" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                // Text/line matrix updates compose a text-space translation
                // BEFORE the current matrix (row-vector: `translate * Tm`),
                // not after. With scaled text matrices (Tm like 9.5 0 0 9.5 x y)
                // the previous `Tm * translate` form added tx/ty directly to
                // page coordinates instead of applying them in text space.
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                if ty.abs() > f64::EPSILON {
                    context.pending_line_break = true;
                }
            }
            "TD" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                text_state.leading = -ty;
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "T*" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "Tc" => text_state.character_spacing = operand_number(operation, 0)?,
            "Tw" => text_state.word_spacing = operand_number(operation, 0)?,
            "TL" => text_state.leading = operand_number(operation, 0)?,
            "Tr" => {
                text_state.text_render_mode = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_integer)
                    .unwrap_or(0);
            }
            "Ts" => text_state.text_rise = operand_number(operation, 0)?,
            "Tz" => text_state.horizontal_scaling = operand_number(operation, 0)?,
            "Tj" => {
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "'" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "\"" => {
                text_state.word_spacing = operand_number(operation, 0)?;
                text_state.character_spacing = operand_number(operation, 1)?;
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 2)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 2 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "TJ" => {
                let segments = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_array)
                    .ok_or_else(|| PdfError::Corrupt("TJ expects an array operand".to_string()))?;
                for (element_index, segment) in segments.iter().enumerate() {
                    match segment {
                        PdfValue::String(string) => show_text(
                            context,
                            operation_index,
                            ShowOperand::Array {
                                operand_index: 0,
                                element_index,
                            },
                            string,
                            text_state,
                            fonts,
                            *ctm,
                            page_transform,
                        )?,
                        value => {
                            let adjustment = value.as_number().ok_or_else(|| {
                                PdfError::Corrupt("TJ array contains unsupported value".to_string())
                            })?;
                            let scaled = -(adjustment / 1000.0)
                                * text_state.font_size
                                * (text_state.horizontal_scaling / 100.0);
                            text_state.text_matrix =
                                Matrix::translate(scaled, 0.0).multiply(text_state.text_matrix);
                        }
                    }
                }
            }
            "Do" => {
                let name = operand_name(operation, 0)?;
                enter_form_xobject(
                    file,
                    name,
                    fonts,
                    extgstate_fonts,
                    resources,
                    page_transform,
                    ctm,
                    ctm_stack,
                    text_state,
                    context,
                    xobject_stack,
                    depth,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn enter_form_xobject(
    file: &PdfFile,
    name: &str,
    outer_fonts: &BTreeMap<String, LoadedFont>,
    outer_extgstate: &ExtGStateFontMap,
    outer_resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    if depth + 1 > MAX_FORM_XOBJECT_DEPTH {
        return Ok(());
    }
    let Some(xobject_ref) = lookup_xobject_ref(file, outer_resources, name)? else {
        return Ok(());
    };
    if !xobject_stack.insert(xobject_ref) {
        // Cycle detected — bail out of this branch without an error.
        return Ok(());
    }

    let result = (|| -> PdfResult<()> {
        let stream = get_stream(file, xobject_ref)?;
        if resolved_entry(file, &stream.dict, "Subtype").and_then(PdfValue::as_name) != Some("Form")
        {
            // Image XObjects (or unknown subtypes) carry no text — skip silently.
            return Ok(());
        }

        let form_matrix = resolved_entry(file, &stream.dict, "Matrix")
            .and_then(PdfValue::as_array)
            .map(matrix_from_pdf_values)
            .transpose()?
            .unwrap_or_else(Matrix::identity);

        let form_resources_owned: PdfDictionary = stream
            .dict
            .get("Resources")
            .map(|value| file.resolve_dict(value).cloned())
            .transpose()?
            .unwrap_or_else(|| outer_resources.clone());

        let (form_fonts, form_extgstate) = load_fonts(file, &form_resources_owned)?;
        // Inherit from the caller's maps when the Form's own Resources did not
        // declare a given resource name. This matches PDF 32000-1 § 7.8.3: the
        // Form's Resources are preferred, but the parent scope is a fall-back
        // when the Form omits an entry.
        let mut effective_fonts: BTreeMap<String, LoadedFont> = outer_fonts.clone();
        for (key, value) in form_fonts {
            effective_fonts.insert(key, value);
        }
        let mut effective_extgstate: ExtGStateFontMap = outer_extgstate.clone();
        for (key, value) in form_extgstate {
            effective_extgstate.insert(key, value);
        }

        let decoded = decode_stream(stream)?;
        let form_operations = parse_content_stream(&decoded)?.operations;

        // Form invocation is bracketed by an implicit q/Q. Save CTM and
        // text_state, pre-multiply the Form's /Matrix into the CTM, and
        // restore both on exit. The current_form marker on the context lets
        // callers (redact) tell the difference between glyphs produced by
        // the page's own content stream and glyphs produced inside this
        // Form — their operation_index and location refer to different
        // byte streams.
        let saved_ctm = *ctm;
        let saved_text_state = text_state.clone();
        let saved_form = context.current_form;
        *ctm = form_matrix.multiply(saved_ctm);
        context.current_form = Some(xobject_ref);

        run_operations(
            file,
            &form_operations,
            &effective_fonts,
            &effective_extgstate,
            &form_resources_owned,
            page_transform,
            ctm,
            ctm_stack,
            text_state,
            context,
            xobject_stack,
            depth + 1,
        )?;

        *ctm = saved_ctm;
        *text_state = saved_text_state;
        context.current_form = saved_form;
        Ok(())
    })();

    xobject_stack.remove(&xobject_ref);
    result
}

/// The object a `Do` operand names, or `None` when this scope's
/// resources do not name it.
///
/// A `/XObject` map that is present but unreadable is an error rather
/// than an empty map: answering "this scope has no XObjects" would drop
/// every Form behind it out of extraction and search silently. This
/// mirrors the redact-side twin, `pdf_redact`'s `lookup_form_ref`.
fn lookup_xobject_ref(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Option<ObjectRef>> {
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(None);
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    // The entry itself is always a reference: an XObject is a stream, and
    // a stream is only ever an indirect object (PDF 32000-1 § 7.3.8).
    match xobjects.get(name) {
        Some(PdfValue::Reference(object_ref)) => Ok(Some(*object_ref)),
        _ => Ok(None),
    }
}

fn matrix_from_pdf_values(values: &[PdfValue]) -> PdfResult<Matrix> {
    if values.len() != 6 {
        return Err(PdfError::Corrupt(
            "Matrix array must have six numeric entries".to_string(),
        ));
    }
    let mut numbers = [0.0; 6];
    for (slot, value) in numbers.iter_mut().zip(values.iter()) {
        *slot = value
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("Matrix entry is not a number".to_string()))?;
    }
    Ok(Matrix {
        a: numbers[0],
        b: numbers[1],
        c: numbers[2],
        d: numbers[3],
        e: numbers[4],
        f: numbers[5],
    })
}

#[derive(Debug, Clone, Copy)]
enum ShowOperand {
    Direct {
        operand_index: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
    },
}

#[derive(Debug, Clone)]
struct RuntimeTextState {
    text_matrix: Matrix,
    line_matrix: Matrix,
    font_size: f64,
    character_spacing: f64,
    word_spacing: f64,
    text_rise: f64,
    horizontal_scaling: f64,
    leading: f64,
    font: Option<String>,
    /// PDF text rendering mode. Mode 3 = invisible (used in OCR/PDF-A).
    text_render_mode: i64,
}

impl Default for RuntimeTextState {
    fn default() -> Self {
        Self {
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
            font_size: 12.0,
            character_spacing: 0.0,
            word_spacing: 0.0,
            text_rise: 0.0,
            horizontal_scaling: 100.0,
            leading: 0.0,
            font: None,
            text_render_mode: 0,
        }
    }
}

struct TextContext {
    text: String,
    items: Vec<PendingTextItem>,
    glyphs: Vec<Glyph>,
    pending_line_break: bool,
    /// The Form XObject reference whose content is currently being
    /// interpreted. `None` while the page's own content stream is active.
    /// Glyphs pushed while this is `Some(_)` carry the same reference in
    /// their `source_form` field so downstream consumers (redact, in
    /// particular) can identify which stream holds the glyph's bytes.
    current_form: Option<ObjectRef>,
}

impl TextContext {
    fn new(page_index: usize) -> Self {
        let _ = page_index;
        Self {
            text: String::new(),
            items: Vec::new(),
            glyphs: Vec::new(),
            pending_line_break: false,
            current_form: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show_text(
    context: &mut TextContext,
    operation_index: usize,
    show_operand: ShowOperand,
    string: &pdf_objects::PdfString,
    text_state: &mut RuntimeTextState,
    fonts: &BTreeMap<String, LoadedFont>,
    ctm: Matrix,
    page_transform: Matrix,
) -> PdfResult<()> {
    if context.pending_line_break && !context.text.is_empty() {
        context.text.push('\n');
        context.pending_line_break = false;
    }

    let font_name = text_state.font.clone().ok_or_else(|| {
        PdfError::Unsupported("text-showing operator used without selected font".to_string())
    })?;
    let font = fonts.get(&font_name).ok_or_else(|| {
        PdfError::Unsupported(format!("font resource /{font_name} could not be resolved"))
    })?;
    let scaling = text_state.horizontal_scaling / 100.0;
    let item_glyph_start = context.glyphs.len();
    let mut item_quad: Option<Rect> = None;
    let mut item_text = String::new();
    let decoded_glyphs = decode_font_glyphs(font, &string.0)?;

    for decoded in decoded_glyphs {
        let advance = ((decoded.width_units / 1000.0) * text_state.font_size
            + text_state.character_spacing
            + if decoded.applies_word_spacing {
                text_state.word_spacing
            } else {
                0.0
            })
            * scaling;
        let text_to_page = text_state
            .text_matrix
            .multiply(ctm)
            .multiply(page_transform);
        // Use heuristic ascent/descent (80%/12% of em-square) instead of the
        // full font_size to avoid bboxes that span into adjacent text lines.
        let font_size = text_state.font_size.max(0.0);
        let local_rect = Rect {
            x: 0.0,
            y: text_state.text_rise - font_size * 0.12,
            width: advance.max(0.0),
            height: font_size * 0.8,
        };
        let quad = local_rect.to_quad().transform(text_to_page);
        let bbox = quad.bounding_rect();
        item_quad = Some(match item_quad {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        for character in decoded.text.chars() {
            let visible = text_state.text_render_mode != 3;
            context.glyphs.push(Glyph {
                text: character,
                bbox,
                quad,
                operation_index,
                source_form: context.current_form,
                location: match show_operand {
                    ShowOperand::Direct { operand_index } => GlyphLocation::Direct {
                        operand_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                    ShowOperand::Array {
                        operand_index,
                        element_index,
                    } => GlyphLocation::Array {
                        operand_index,
                        element_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                },
                visible,
                width_units: decoded.width_units,
            });
            if visible {
                context.text.push(character);
                item_text.push(character);
            }
        }
        text_state.text_matrix = Matrix::translate(advance, 0.0).multiply(text_state.text_matrix);
    }

    if !item_text.is_empty() {
        context.items.push(PendingTextItem {
            text: item_text,
            bbox: item_quad.unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            }),
            quad: item_quad.map(Rect::to_quad),
            glyph_start: item_glyph_start,
            glyph_end: context.glyphs.len(),
        });
    }
    Ok(())
}

fn matrix_from_operands(operands: &[PdfValue]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(PdfError::Corrupt(
            "matrix operator expects six operands".to_string(),
        ));
    }
    Ok(Matrix {
        a: operands[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        b: operands[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        c: operands[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        d: operands[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        e: operands[4]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        f: operands[5]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
    })
}

fn operand_name(operation: &Operation, index: usize) -> PdfResult<&str> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_name)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not a name")))
}

fn operand_number(operation: &Operation, index: usize) -> PdfResult<f64> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not numeric")))
}

fn operand_string(operation: &Operation, index: usize) -> PdfResult<&pdf_objects::PdfString> {
    match operation.operands.get(index) {
        Some(PdfValue::String(string)) => Ok(string),
        _ => Err(PdfError::Corrupt(format!(
            "operand {index} is not a string"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExtractOptions, Glyph, SearchOptions, TextOrder, WORD_GAP_HEIGHT_RATIO, build_visual_lines,
        glyph_along_extent, glyph_axis_coords, glyph_baseline_dir,
    };
    use crate::search::search_page_text;
    use crate::test_glyphs::{
        make_glyph, make_glyph_with_height, make_rotated_glyph, make_transformed_glyph, page_of,
    };
    use pdf_graphics::Matrix;

    #[test]
    fn extract_options_round_trip_through_their_wire_names() {
        // Nothing in the engine consumes these wire names yet: the wasm
        // boundary still calls the default-options wrapper. Pinning them
        // here is what stops the published spelling from drifting before
        // the first caller arrives.
        assert_eq!(
            serde_json::to_string(&ExtractOptions::default()).expect("serialize"),
            r#"{"order":"visual"}"#
        );
        assert_eq!(
            serde_json::to_string(&ExtractOptions {
                order: TextOrder::ContentStream,
            })
            .expect("serialize"),
            r#"{"order":"contentStream"}"#
        );
        // `default` on the container means an absent field is the visual
        // order rather than a deserialization error.
        let empty: ExtractOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(matches!(empty.order, TextOrder::Visual));
        let explicit: ExtractOptions =
            serde_json::from_str(r#"{"order":"contentStream"}"#).expect("deserialize");
        assert!(matches!(explicit.order, TextOrder::ContentStream));
    }

    #[test]
    fn search_options_round_trip_through_their_wire_names() {
        // Unlike `ExtractOptions`, these cross the wasm boundary, so the
        // spelling here is the spelling a browser caller types. Pinning it
        // is what stops `wordBoundary` from silently becoming
        // `word_boundary` and being read as a default.
        assert_eq!(
            serde_json::to_string(&SearchOptions::default()).expect("serialize"),
            r#"{"wordBoundary":false}"#
        );
        assert_eq!(
            serde_json::to_string(&SearchOptions {
                word_boundary: true,
            })
            .expect("serialize"),
            r#"{"wordBoundary":true}"#
        );
        // `default` on the container means an absent field is plain
        // substring search rather than a deserialization error, which is
        // what lets a caller pass `{}`.
        let empty: SearchOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(!empty.word_boundary);
        let explicit: SearchOptions =
            serde_json::from_str(r#"{"wordBoundary":true}"#).expect("deserialize");
        assert!(explicit.word_boundary);
    }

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
                build_visual_lines(&page.glyphs).len(),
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
            build_visual_lines(&page.glyphs).len(),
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
        let lines = build_visual_lines(&glyphs);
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
        let lines = build_visual_lines(&page.glyphs);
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
        let clusters = build_visual_lines(&glyphs);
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
