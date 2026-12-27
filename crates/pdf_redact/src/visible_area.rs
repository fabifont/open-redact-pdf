//! Targets and text of a touched page that lie outside the area a viewer
//! displays.

use pdf_graphics::Rect;
use pdf_objects::PageInfo;
use pdf_targets::{NormalizedPageTarget, targets_select_glyph};
use pdf_text::Glyph;

/// Warns about targets nobody can see on the page, and about text that stays
/// in the file although no viewer shows it. The message counts the text and
/// never quotes it.
///
/// Called once per page, before any step rewrites it. `glyphs` are all of
/// the page's, those of its Forms included; the ones the targets select are
/// about to be removed and do not stay.
pub(crate) fn warn_outside_visible_area(
    page_index: usize,
    page: &PageInfo,
    glyphs: &[Glyph],
    targets: &[&NormalizedPageTarget],
    min_glyph_overlap: f64,
    warnings: &mut Vec<String>,
) {
    let size = page.page_box.size();
    let visible = Rect {
        x: 0.0,
        y: 0.0,
        width: size.width,
        height: size.height,
    };

    for target in targets {
        if !target.intersects_rect(&visible) {
            warnings.push(format!(
                "page {page_index}: target {} lies outside the visible page area; \
                 what it covers there is removed",
                target.plan_index
            ));
        }
    }

    let staying = glyphs
        .iter()
        .filter(|glyph| {
            let is_blank = glyph.has_text && glyph.text.is_whitespace();
            !is_blank
                && !glyph.selection.intersects_rect(&visible)
                && !targets_select_glyph(
                    targets,
                    &glyph.selection,
                    glyph.ink_fills_selection(),
                    min_glyph_overlap,
                )
        })
        .count();
    if staying > 0 {
        warnings.push(format!(
            "page {page_index}: {staying} character(s) outside the visible page area stay in \
             the file and can be extracted from it"
        ));
    }
}
