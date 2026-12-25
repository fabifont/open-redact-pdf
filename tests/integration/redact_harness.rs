//! `assert_redacted` itself: that it passes a correct redaction and fails
//! each kind of broken one.

mod common;

use common::{assert_absent_from_bytes, assert_redacted, fixture, search_targets};
use open_redact_pdf::{RedactionMode, RedactionPlan};

/// Targets every engine-reported occurrence of `words` in
/// `simple-text.pdf`, which reads "Secret Alpha" over "Beta Gamma".
fn plan(mode: RedactionMode, words: &str) -> RedactionPlan {
    RedactionPlan {
        targets: search_targets(&fixture("simple-text.pdf"), words),
        mode: Some(mode),
        ..Default::default()
    }
}

#[test]
fn a_correct_redaction_passes() {
    for mode in [RedactionMode::Redact, RedactionMode::Erase] {
        let redacted = assert_redacted(
            &fixture("simple-text.pdf"),
            plan(mode, "Secret"),
            "Secret",
            &["Alpha", "Beta Gamma"],
        );
        assert_eq!(redacted.report.text_glyphs_removed, 6);
    }
}

#[test]
#[should_panic(expected = "still extracts")]
fn a_surviving_word_fails() {
    assert_redacted(
        &fixture("simple-text.pdf"),
        plan(RedactionMode::Erase, "Alpha"),
        "Secret",
        &[],
    );
}

#[test]
#[should_panic(expected = "not found as often")]
fn a_lost_neighbour_fails() {
    assert_redacted(
        &fixture("simple-text.pdf"),
        plan(RedactionMode::Erase, "Secret Alpha"),
        "Secret",
        &["Alpha"],
    );
}

#[test]
#[should_panic(expected = "moved from")]
fn a_moved_neighbour_fails() {
    // Strip mode closes the gap, so "Alpha" slides left.
    assert_redacted(
        &fixture("simple-text.pdf"),
        plan(RedactionMode::Strip, "Secret"),
        "Secret",
        &["Alpha"],
    );
}

#[test]
#[should_panic(expected = "is not in the original")]
fn an_absent_word_proves_nothing() {
    assert_redacted(
        &fixture("simple-text.pdf"),
        plan(RedactionMode::Erase, "Secret"),
        "Omega",
        &[],
    );
}

#[test]
#[should_panic(expected = "in the shown text")]
fn a_word_split_over_two_operands_is_still_seen() {
    // `[(Mario) -900 (Rossi)] TJ`: no single string holds the needle.
    assert_absent_from_bytes(&fixture("tj-kerned-words.pdf"), "MarioRossi");
}
