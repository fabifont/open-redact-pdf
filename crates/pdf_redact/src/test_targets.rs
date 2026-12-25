//! Hand-built targets for the unit tests of this crate.

use pdf_graphics::Quad;
use pdf_targets::NormalizedPageTarget;

pub(crate) fn target(quads: Vec<Quad>) -> NormalizedPageTarget {
    let mut bounds = quads[0].bounding_rect();
    for quad in &quads[1..] {
        bounds = bounds.union(&quad.bounding_rect());
    }
    NormalizedPageTarget {
        page_index: 0,
        quads,
        bounds,
        label: Some("[SECRET]".to_string()),
        plan_index: 0,
    }
}
