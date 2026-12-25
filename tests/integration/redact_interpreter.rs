//! Redaction coverage: graphics state, text state and glyph placement.
//! Fixtures come from `tests/fixtures/specs/interpreter.mjs`, which lists
//! the advances every position below is worked out from.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{RedactionMode, RedactionPlan, RedactionTarget};

fn plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        // Erase mode adds nothing to the page, so the test sees the
        // rewritten content alone.
        mode: Some(RedactionMode::Erase),
        ..RedactionPlan::default()
    }
}

/// 2 pt follow every glyph and 10 pt more every space, so Harbor starts at
/// 91.12 + 5 * 2 + 10 = 111.12 and its ink ends at 111.12 + 61.12 + 5 * 2 =
/// 182.24. A replacement that restores the widths alone would pull "Nine"
/// and the next string 12 pt to the left.
#[test]
fn removed_text_keeps_the_spacing_that_followed_it() {
    let original = fixture("text-spacing.pdf");
    assert_redacted(
        &original,
        plan(vec![rect(0, 111.2, 200.0, 71.0, 14.0)]),
        "Harbor",
        &["Dock", "Nine", "Lane"],
    );
}
