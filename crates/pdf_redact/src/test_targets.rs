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

/// What this thread has run so far. A machine that is busy with something else
/// must not fail a test, as it does when a clock on the wall is asked. Other
/// systems than Linux say nothing, and bound nothing.
pub(crate) fn cpu_time() -> std::time::Duration {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    let nanoseconds = text.split(' ').next().and_then(|first| first.parse().ok());
    std::time::Duration::from_nanos(nanoseconds.unwrap_or(0))
}
