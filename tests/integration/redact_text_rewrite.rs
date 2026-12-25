//! Redaction coverage: what replaces a removed glyph in the content stream.
//! Fixtures come from `tests/fixtures/specs/text_rewrite.mjs`, which lists
//! the advances every position below is worked out from.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};
use pdf_content::{Operation, parse_page_contents};

const MODES: [RedactionMode; 2] = [RedactionMode::Redact, RedactionMode::Erase];

fn plan(targets: Vec<RedactionTarget>, mode: RedactionMode) -> RedactionPlan {
    RedactionPlan {
        targets,
        mode: Some(mode),
        ..RedactionPlan::default()
    }
}

/// The text state of one line of "Dock Harbor Nine".
#[derive(Clone, Copy)]
struct Line {
    baseline: f64,
    size: f64,
    tc: f64,
    tw: f64,
    tz: f64,
    /// What the text matrix multiplies by.
    scale: f64,
}

impl Line {
    /// The ink of "Harbor". "Dock " is 2556 units, five characters and one
    /// space; "Harbor" is 3056 units with five gaps inside.
    fn harbor(self) -> RedactionTarget {
        let across = self.scale * self.tz / 100.0;
        let start = 40.0 + (2.556 * self.size + 5.0 * self.tc + self.tw) * across;
        let width = (3.056 * self.size + 5.0 * self.tc) * across;
        let em = self.size * self.scale;
        rect(
            0,
            start + 0.3,
            self.baseline + 0.1 * em,
            width - 0.6,
            0.4 * em,
        )
    }
}

fn operations(saved: &[u8], page_index: usize) -> Vec<Operation> {
    let parsed = pdf_objects::parse_pdf(saved).expect("the saved file parses");
    parse_page_contents(&parsed.file, &parsed.pages[page_index])
        .expect("the content parses")
        .operations
}

/// The list in the fixture: size, Tc, Tw, Tz and the scale of the matrix.
#[test]
fn text_after_a_removal_stays_for_every_setting_of_the_text_state() {
    let settings = [
        (20.0, 0.0, 0.0, 100.0, 1.0, 0.0),
        (20.0, 2.0, 0.0, 100.0, 1.0, 0.0),
        (20.0, 0.0, 9.0, 100.0, 1.0, 0.0),
        (20.0, 1.5, 7.0, 60.0, 1.0, 0.0),
        (16.0, -0.7, -1.3, 130.0, 1.0, 5.0),
        (0.5, 0.03, 0.21, 100.0, 40.0, 0.1),
        (200.0, 11.0, 33.0, 85.0, 0.1, -20.0),
    ];
    let targets = settings
        .iter()
        .enumerate()
        .map(|(row, &(size, tc, tw, tz, scale, rise))| {
            Line {
                baseline: 260.0 - 36.0 * row as f64 + rise * scale,
                size,
                tc,
                tw,
                tz,
                scale,
            }
            .harbor()
        })
        .collect::<Vec<_>>();
    for mode in MODES {
        let redacted = assert_redacted(
            &fixture("spacing-settings.pdf"),
            plan(targets.clone(), mode),
            "Harbor",
            &["Dock", "Nine", "Lane"],
        );
        // With a negative spacing (the fifth line) the spaces on both sides
        // reach into the word, by 2.6 and 0.91 pt, and go with it.
        assert_eq!(redacted.report.text_glyphs_removed, 7 * 6 + 2);
    }
}

/// Dock and its space: 51.12 + 5 + 4 = 60.12, less 2 for the number 100, so
/// Harbor starts at 98.12. It is 61.12 + 5 wide, plus 0.8 less 1.2 for its
/// inner numbers: it ends at 163.84.
#[test]
fn the_numbers_of_an_array_do_not_tell_the_widths_that_went() {
    let redacted = assert_redacted(
        &fixture("spacing-array.pdf"),
        plan(vec![rect(0, 98.4, 202.0, 65.0, 8.0)], RedactionMode::Erase),
        "Harbor",
        &["Dock", "Nine", "Lane"],
    );
    // One number for the whole gap: 100 - 40 + 60 - 200, less 3056 units
    // and six times 1 pt of spacing, 50 units each.
    let array = operations(&redacted.saved, 0)
        .into_iter()
        .find(|operation| operation.operator == "TJ")
        .expect("the array is still there")
        .operands;
    let items = array[0].as_array().expect("an array");
    assert_eq!(items.len(), 3, "{items:?}");
    let gap = items[1].as_number().expect("a number");
    assert!((gap + 3436.0).abs() < 1e-6, "{gap}");
}

fn quote_lines() -> [Line; 4] {
    let line = |baseline, tc, tw| Line {
        baseline,
        size: 20.0,
        tc,
        tw,
        tz: 100.0,
        scale: 1.0,
    };
    [
        line(200.0, 1.0, 0.0),
        line(160.0, 2.0, 6.0),
        line(120.0, 2.0, 6.0),
        line(60.0, 1.0, 3.0),
    ]
}

/// All lines at once, and each alone, so that an operator that becomes
/// several does not displace the removals of the ones around it.
#[test]
fn the_quote_operators_hold_the_place_of_what_they_lose() {
    let original = fixture("quote-operators.pdf");
    for mode in MODES {
        let redacted = assert_redacted(
            &original,
            plan(quote_lines().map(Line::harbor).to_vec(), mode),
            "Harbor",
            &["Dock", "Nine", "Lane"],
        );
        assert_eq!(redacted.report.text_glyphs_removed, 4 * 6);
        assert!(
            redacted.report.warnings.is_empty(),
            "{:?}",
            redacted.report.warnings
        );
    }
}

/// `"` sets the spacing for good, also when all of its text goes.
#[test]
fn a_quote_operator_without_any_text_left_still_sets_the_line() {
    let mut document = PdfDocument::open(&fixture("quote-operators.pdf")).expect("opens");
    let before = document.page_glyphs(0).expect("extracts");
    document
        .apply_redactions(plan(
            // "Dock Harbor Nine" on y 160 ends at 40 + 158.92 + 16 * 2 + 12.
            vec![rect(0, 39.0, 162.0, 200.0, 8.0)],
            RedactionMode::Erase,
        ))
        .expect("applies");
    let after = document.page_glyphs(0).expect("extracts");
    assert_eq!(after.len(), before.len() - 16);
    for (old, new) in before[..21].iter().chain(&before[37..]).zip(&after) {
        assert_eq!(old.text, new.text);
        assert!(
            (old.bbox.x - new.bbox.x).abs() < 0.001 && (old.bbox.y - new.bbox.y).abs() < 0.001,
            "{:?} moved from {:?} to {:?}",
            old.text,
            old.bbox,
            new.bbox
        );
    }
}

/// Strip mode closes the gap on purpose, and the operator stays.
#[test]
fn strip_mode_closes_the_gap_of_a_quote_operator() {
    let mut document = PdfDocument::open(&fixture("quote-operators.pdf")).expect("opens");
    let report = document
        .apply_redactions(plan(vec![quote_lines()[0].harbor()], RedactionMode::Strip))
        .expect("applies");
    assert_eq!(report.text_glyphs_removed, 6);
    let nine = &document.search_text(0, "Nine").expect("searches")[0];
    // 40 + (2278 + 2 * 278) * 0.02 + 6 * 1
    assert!((nine.quads[0].points[0].x - 102.68).abs() < 0.01);
}
