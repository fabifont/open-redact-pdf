//! Text of a touched page that lies outside the area a viewer displays.

use pdf_objects::PageInfo;
use pdf_targets::NormalizedPageTarget;
use pdf_text::Glyph;

/// The place to warn that text outside the visible area stays on a touched
/// page. No warning is given yet.
///
/// Called once per page, before any step rewrites it. `glyphs` are all of
/// the page's, those of its Forms included; the ones the targets select
/// (`targets_select_glyph`) are about to be removed and do not stay.
pub(crate) fn warn_outside_visible_area(
    _page_index: usize,
    _page: &PageInfo,
    _glyphs: &[Glyph],
    _targets: &[&NormalizedPageTarget],
    _min_glyph_overlap: f64,
    _warnings: &mut Vec<String>,
) {
}
