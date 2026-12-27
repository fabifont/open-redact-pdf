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

/// On every page of the fixture "Harbor" is drawn from 91.12 to 152.24.
/// The label is drawn in the same frame as the mark, so where the engine
/// reads it back is where the mark is.
#[test]
fn content_that_does_not_balance_keeps_its_place_and_gets_its_mark() {
    let original = fixture("unbalanced-content.pdf");
    for mode in MODES {
        let targets: Vec<_> = (0..9)
            .map(|page_index| rect(page_index, 91.5, 200.0, 60.0, 14.4))
            .collect();
        let redacted = assert_redacted(&original, plan(targets, mode), "Harbor", &["Dock", "Nine"]);
        assert_eq!(redacted.report.text_glyphs_removed, 9 * 6);
        // Page 7 draws a Form with stray Qs, which pdf.js let act on the page.
        let warned = usize::from(mode == RedactionMode::Redact);
        let warnings = &redacted.report.warnings;
        assert_eq!(warnings.len(), warned, "{warnings:?}");
        assert!(warnings.iter().all(|text| text.starts_with("page 7: ")));
    }
}

#[test]
fn the_mark_is_painted_in_page_space_after_any_content() {
    let original = fixture("unbalanced-content.pdf");
    let targets = (0..9)
        .map(|page_index| RedactionTarget::Rect {
            page_index,
            x: 91.5,
            y: 200.0,
            width: 60.0,
            height: 14.4,
            label: Some("Mark".to_string()),
        })
        .collect();
    let redacted = assert_redacted(
        &original,
        plan(targets, RedactionMode::Redact),
        "Harbor",
        &["Dock", "Nine"],
    );
    let reopened = PdfDocument::open(&redacted.saved).expect("opens");
    for page_index in 0..9 {
        let found = reopened.search_text(page_index, "Mark").expect("searches");
        assert_eq!(found.len(), 1, "page {page_index}");
        let points = found[0].quads[0].points;
        // fit_label_size: 60% of 14.4 is 8.64 pt, a quarter em in from the
        // left edge is 91.5 + 2.16.
        assert!(
            (points[0].x - 93.66).abs() < 0.01 && (200.0..214.4).contains(&points[0].y),
            "page {page_index}: the label is at {points:?}"
        );
        assert_overlay_starts_clean(&operations(&redacted.saved, page_index), page_index);
    }
}

/// pdf.js lets a Form restore what its page saved, so a Form that still has
/// a stray `Q` would undo the `q` around the page content. The Form on page
/// 7 was rewritten for the target; here a target elsewhere leaves the Form
/// alone, and it has to be balanced all the same.
#[test]
fn no_form_can_undo_the_state_around_the_page_content() {
    let mut document = PdfDocument::open(&fixture("unbalanced-content.pdf")).expect("opens");
    let before = document.page_glyphs(7).expect("extracts");
    let report = document
        .apply_redactions(plan(
            vec![rect(7, 300.0, 20.0, 20.0, 20.0)],
            RedactionMode::Redact,
        ))
        .expect("applies");
    assert_eq!(report.form_xobjects_rewritten, 0);
    let saved = document.save().expect("saves");
    assert_eq!(balanced_streams(&saved, "BBox"), 2);
    let after = PdfDocument::open(&saved).expect("opens").page_glyphs(7);
    let quads = |glyphs: Vec<open_redact_pdf::GlyphInfo>| -> Vec<_> {
        glyphs.into_iter().map(|glyph| glyph.quad).collect()
    };
    assert_eq!(quads(before), quads(after.expect("extracts")));
}

/// How many streams have `key`, after checking that each closes what it opens
/// and no more. A Form and a tiling pattern have a `/BBox`.
fn balanced_streams(saved: &[u8], key: &str) -> usize {
    let parsed = pdf_objects::parse_pdf(saved).expect("parses");
    let mut found = 0;
    for object in parsed.file.objects.values() {
        let pdf_objects::PdfObject::Stream(stream) = object else {
            continue;
        };
        if !stream.dict.contains_key(key) {
            continue;
        }
        let data = pdf_objects::decode_stream(stream).expect("decodes");
        let content = pdf_content::parse_content_stream(&data).expect("parses");
        let (mut saves, mut marks) = (0i32, 0i32);
        for operation in &content.operations {
            match operation.operator.as_str() {
                "q" => saves += 1,
                "Q" => saves -= 1,
                "BMC" | "BDC" => marks += 1,
                "EMC" => marks -= 1,
                _ => {}
            }
            assert!(saves >= 0, "a stream has a stray Q");
            assert!(marks >= 0, "a stream has a stray EMC");
        }
        assert_eq!(marks, 0, "a stream leaves marked content open");
        found += 1;
    }
    found
}

/// A layer that a Form, a soft mask or a pattern leaves open would hide the
/// mark. A `Q` too many in a soft mask, or an `EMC` too many in a group that a
/// layer hides, keeps pdf.js from drawing the saved page at all. The six pages
/// draw eight streams, two each on pages 1 and 5.
#[test]
fn nothing_a_page_draws_reaches_the_mark() {
    let original = fixture("unbalanced-drawn-streams.pdf");
    let targets = |x| (0..6).map(move |page| rect(page, x, 200.0, 60.0, 14.4));
    let on_the_word = assert_redacted(
        &original,
        plan(targets(91.5).collect(), RedactionMode::Redact),
        "Harbor",
        &["Dock", "Nine"],
    );
    assert_eq!(balanced_streams(&on_the_word.saved, "BBox"), 8);

    // Targets that touch nothing: the streams are as they were but for this.
    let mut document = PdfDocument::open(&original).expect("opens");
    let report = document
        .apply_redactions(plan(targets(300.0).collect(), RedactionMode::Redact))
        .expect("applies");
    assert_eq!(report.text_glyphs_removed, 0);
    let saved = document.save().expect("saves");
    assert_eq!(balanced_streams(&saved, "BBox"), 8);

    // Other viewers can show these pages differently now, so the report says
    // so, once a page. It has nothing to say where nothing is painted.
    for report in [&on_the_word.report, &report] {
        let warnings = report.warnings.iter();
        let warnings: Vec<_> = warnings.filter(|w| w.contains("corrected")).collect();
        assert_eq!(warnings.len(), 6, "{:?}", report.warnings);
        for (page, warning) in warnings.into_iter().enumerate() {
            assert!(warning.starts_with(&format!("page {page}: ")), "{warning}");
        }
    }
    let mut document = PdfDocument::open(&original).expect("opens");
    let erased = document
        .apply_redactions(plan(targets(91.5).collect(), RedactionMode::Erase))
        .expect("applies");
    assert!(erased.warnings.is_empty(), "{:?}", erased.warnings);
}

/// The mark begins when nothing the page opened is open any more: no saved
/// state (a clip would hide the mark), text object, marked content (its
/// layer could be switched off) or path (the mark would fill it).
fn assert_overlay_starts_clean(operations: &[Operation], page_index: usize) {
    let (mut saves, mut texts, mut marks, mut path) = (0i32, 0i32, 0i32, false);
    let mut mark_starts = 0;
    for (index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => {
                if index > 0 && saves == 0 {
                    assert!(
                        texts == 0 && marks == 0 && !path,
                        "page {page_index}: the content leaves something open"
                    );
                    mark_starts += 1;
                }
                saves += 1;
            }
            "Q" => saves -= 1,
            "BT" => texts += 1,
            "ET" => texts -= 1,
            "BMC" | "BDC" => marks += 1,
            "EMC" => marks -= 1,
            "m" | "re" => path = true,
            "f" | "n" => path = false,
            _ => {}
        }
        assert!(saves >= 0, "page {page_index}: a Q without a q");
    }
    assert_eq!(mark_starts, 1, "page {page_index}");
    assert_eq!((saves, texts, marks), (0, 0, 0), "page {page_index}");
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
