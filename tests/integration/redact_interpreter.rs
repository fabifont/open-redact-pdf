//! Redaction coverage: graphics state, text state and glyph placement.
//! Fixtures come from `tests/fixtures/specs/interpreter.mjs`, which lists
//! the advances every position below is worked out from.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{GlyphInfo, PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};

fn plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        // Erase mode adds nothing to the page, so the test sees the
        // rewritten content alone.
        mode: Some(RedactionMode::Erase),
        ..RedactionPlan::default()
    }
}

fn page_glyphs(bytes: &[u8]) -> Vec<GlyphInfo> {
    PdfDocument::open(bytes)
        .expect("the file should open")
        .page_glyphs(0)
        .expect("the page should extract")
}

#[track_caller]
fn assert_near(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 0.001,
        "{what}: {actual}, expected {expected}"
    );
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

/// The index of each `Do` counts in its own stream: the page's are
/// operations 0 and 3, the one inside the outer Form is operation 6.
#[test]
fn every_glyph_names_the_placement_that_drew_it() {
    let parsed = pdf_objects::parse_pdf(&fixture("form-invocations.pdf")).expect("parses");
    let text = pdf_text::analyze_page_text(&parsed.file, 0, &parsed.pages[0]).expect("extracts");
    let mut runs: Vec<(String, Vec<usize>)> = Vec::new();
    for glyph in &text.glyphs {
        match runs.last_mut() {
            Some((run, path)) if path[..] == glyph.invocation[..] => run.push(glyph.text),
            _ => runs.push((glyph.text.to_string(), glyph.invocation.to_vec())),
        }
    }
    let expected = [
        ("Dock", vec![0]),
        ("Harbor", vec![0, 6]),
        ("Dock", vec![3]),
        ("Harbor", vec![3, 6]),
        ("Nine", vec![]),
    ];
    assert_eq!(
        runs,
        expected.map(|(run, path)| (run.to_string(), path)).to_vec()
    );
}

/// The boxes hold the font's advances alone: 2 pt of `Tc` lie between the
/// box of D (14.44 pt) and the pen, and 12 pt after the space (5.56 pt).
#[test]
fn spacing_after_a_glyph_is_not_part_of_its_box() {
    let glyphs = page_glyphs(&fixture("text-spacing.pdf"));
    assert_near(glyphs[0].bbox.x, 40.0, "D starts");
    assert_near(glyphs[0].bbox.width, 14.44, "D");
    assert_near(glyphs[1].bbox.x, 56.44, "o starts");
    // 40 + 45.56 + 4 * 2
    assert_near(glyphs[4].bbox.x, 93.56, "the space starts");
    assert_near(glyphs[4].bbox.width, 5.56, "the space");
    assert_near(glyphs[5].bbox.x, 111.12, "H starts");
}

/// A target in the gap that `Tc` leaves after "Harbor" (182.24 to 184.24)
/// meets no ink and removes nothing.
#[test]
fn a_target_in_the_spacing_after_a_word_removes_nothing() {
    let mut document = PdfDocument::open(&fixture("text-spacing.pdf")).expect("opens");
    let report = document
        .apply_redactions(plan(vec![rect(0, 182.4, 200.0, 1.6, 14.0)]))
        .expect("applies");
    assert_eq!(report.text_glyphs_removed, 0);
}

/// Each target is the ink of the word: Helvetica capitals are 0.72 em high,
/// and the third line hangs upside down from its baseline.
#[test]
fn text_with_a_negative_size_or_scaling_is_removed() {
    let original = fixture("negative-text-scale.pdf");
    for (word, target) in [
        ("Harbor", rect(0, 91.5, 240.0, 60.0, 14.4)),
        ("Meadow", rect(0, 91.5, 180.0, 74.8, 14.4)),
        // 300 - 51.12 = 248.88 down to 248.88 - 60.02 = 188.86.
        ("Quartz", rect(0, 189.2, 45.6, 59.3, 14.4)),
    ] {
        let redacted = assert_redacted(&original, plan(vec![target]), word, &["Dock", "Nine"]);
        assert_eq!(redacted.report.text_glyphs_removed, 6, "{word}");
    }
}

/// The first edge of the box follows the writing direction, and the band
/// lies on the side of the baseline the ink is on.
#[test]
fn a_negative_size_turns_the_box_and_does_not_empty_it() {
    let glyphs = page_glyphs(&fixture("negative-text-scale.pdf"));
    let (upright, hanging) = (&glyphs[0], &glyphs[32]);
    assert_eq!((upright.text.as_str(), hanging.text.as_str()), ("D", "D"));
    let [start, end, _, _] = upright.quad.points;
    assert_near(start.x, 40.0, "upright start");
    assert_near(end.x, 54.44, "upright end");
    assert_near(upright.bbox.y, 237.6, "upright bottom");
    assert_near(upright.bbox.height, 16.0, "upright height");
    let [start, end, _, _] = hanging.quad.points;
    assert_near(start.x, 300.0, "hanging start");
    assert_near(end.x, 285.56, "hanging end");
    assert_near(hanging.bbox.y, 46.4, "hanging bottom");
}

/// Courier at 20 pt has a pitch of 12 pt, so the sixth letter starts at
/// 40 + 5 * 12 = 100 and the word ends at 172.
#[test]
fn glyphs_that_do_not_move_the_pen_are_removed() {
    let original = fixture("zero-advance.pdf");
    // The gaps between the letters of the second line read as spaces.
    for (word, y, neighbour) in [("Harbor", 240.0, "Dock"), ("M e a d o w", 180.0, "D o c k")] {
        assert_redacted(
            &original,
            plan(vec![rect(0, 100.5, y, 71.0, 13.0)]),
            word,
            &[neighbour],
        );
    }
}

/// What search returns for a glyph without a width has to work as a target.
#[test]
fn a_search_match_on_one_zero_width_glyph_removes_it() {
    let original = fixture("zero-advance.pdf");
    let targets = common::search_targets(&original, "w");
    assert_eq!(targets.len(), 1);
    let mut document = PdfDocument::open(&original).expect("opens");
    document.apply_redactions(plan(targets)).expect("applies");
    assert!(document.search_text(0, "w").expect("searches").is_empty());
}

#[test]
fn text_of_size_zero_is_removed_by_a_target_over_its_origin() {
    let redacted = assert_redacted(
        &fixture("zero-size-text.pdf"),
        plan(vec![rect(0, 139.0, 99.0, 2.0, 2.0)]),
        "Hidden",
        &["Dock", "Nine"],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 6);
}

/// The "b" has no text and leaves a gap, so the word extracts as "Har or",
/// and the letter still has to go with the rest.
#[test]
fn a_glyph_without_text_is_removed() {
    let original = fixture("tounicode-empty-entry.pdf");
    let glyphs = page_glyphs(&original);
    assert_eq!(glyphs.len(), 16, "one glyph per code");
    assert_eq!(glyphs[8].text, "");
    // H a r = 722 + 556 + 333 units after 91.12.
    assert_near(glyphs[8].bbox.x, 123.34, "the b starts");
    let redacted = assert_redacted(
        &original,
        plan(vec![rect(0, 91.5, 200.0, 60.0, 14.4)]),
        "Har or",
        &["Dock", "Nine"],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 6);
}

/// The box of "Harbor", "Meadow" or "Quartz" in the usual Helvetica line
/// on `baseline`, moved right by `dx`: the ink without its side bearings.
fn word_box(width: f64, dx: f64, baseline: f64) -> RedactionTarget {
    rect(0, 91.5 + dx, baseline, width - 0.8, 14.4)
}

#[test]
fn an_unmatched_restore_changes_nothing() {
    let redacted = assert_redacted(
        &fixture("unmatched-q.pdf"),
        plan(vec![word_box(61.12, 0.0, 200.0)]),
        "Harbor",
        &["Dock", "Nine"],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 6);
}

#[test]
fn a_form_cannot_unbalance_the_page_or_be_unbalanced_by_it() {
    let original = fixture("form-unbalanced-q.pdf");
    for (word, target) in [
        ("Harbor", word_box(61.12, 0.0, 220.0)),
        ("Meadow", word_box(75.58, 0.0, 140.0)),
        ("Quartz", word_box(60.02, 20.0, 60.0)),
    ] {
        let redacted = assert_redacted(&original, plan(vec![target]), word, &["Dock", "Nine"]);
        assert_eq!(redacted.report.text_glyphs_removed, 6, "{word}");
    }
}

/// Helvetica's Harbor starts at 91.12; Courier's sixth letter at
/// 40 + 5 * 12 = 100, and six letters are 72 pt wide.
#[test]
fn a_form_uses_the_font_that_was_selected_and_not_one_of_the_same_name() {
    let original = fixture("form-font-scope.pdf");
    for (word, target) in [
        ("Harbor", word_box(61.12, 0.0, 220.0)),
        ("Meadow", rect(0, 100.5, 140.0, 71.0, 13.0)),
        ("Quartz", word_box(60.02, 0.0, 60.0)),
    ] {
        let redacted = assert_redacted(&original, plan(vec![target]), word, &["Dock", "Nine"]);
        assert_eq!(redacted.report.text_glyphs_removed, 6, "{word}");
    }
}

#[test]
fn a_font_that_shows_nothing_does_not_refuse_the_page() {
    assert_redacted(
        &fixture("type3-unused.pdf"),
        plan(vec![word_box(61.12, 0.0, 200.0)]),
        "Harbor",
        &["Dock", "Nine"],
    );
}

/// Extraction only: the Form rewrite does not follow the name yet.
#[test]
fn a_form_name_missing_in_a_form_is_looked_up_in_the_page() {
    let glyphs = page_glyphs(&fixture("form-xobject-of-the-page.pdf"));
    assert_eq!(glyphs.len(), 16);
    assert_near(glyphs[5].bbox.x, 91.12, "Harbor starts");
}

/// Each strip lies outside -0.12 to 0.68 em, on ink of the word alone: an
/// underscore about 0.2 em deep, the tails of "gyp", the tops of "HEB".
#[test]
fn ink_outside_the_layout_band_is_removed() {
    let original = fixture("ink-outside-the-band.pdf");
    for (word, target) in [
        ("____", rect(0, 91.5, 235.7, 43.6, 0.8)),
        ("gyp", rect(0, 91.5, 216.0, 31.4, 1.4)),
        ("HEB", rect(0, 91.5, 213.8, 40.3, 0.5)),
    ] {
        assert_redacted(&original, plan(vec![target]), word, &["Dock", "Nine"]);
    }
}

/// The rows are one font size apart. A target as high as the capitals
/// leaves the tails above it and the capitals below it alone.
#[test]
fn a_selection_box_does_not_reach_into_a_tight_row() {
    assert_redacted(
        &fixture("ink-outside-the-band.pdf"),
        plan(vec![word_box(41.12, 0.0, 200.0)]),
        "HEB",
        &["gyp", "Dock", "Nine"],
    );
    assert_redacted(
        &fixture("ink-outside-the-band.pdf"),
        plan(vec![rect(0, 91.5, 215.7, 31.4, 15.0)]),
        "gyp",
        &["HEB", "____", "Dock", "Nine"],
    );
}

/// 40 pt below the baseline is 2 em.
#[test]
fn a_font_with_deep_glyphs_is_selected_over_its_whole_depth() {
    assert_redacted(
        &fixture("deep-font.pdf"),
        plan(vec![rect(0, 91.5, 200.0, 10.0, 5.0)]),
        "Z",
        &["Dock", "Nine"],
    );
}

/// A box as high as a viewer's highlight, -0.21 to 0.9 em, in rows 1.4 em
/// apart.
#[test]
fn a_large_font_bounding_box_does_not_reach_into_the_next_rows() {
    let redacted = assert_redacted(
        &fixture("text-font-large-bbox.pdf"),
        plan(vec![rect(0, 91.5, 207.8, 60.3, 22.2)]),
        "Harbor",
        &["gypsy", "HEB", "Dock", "Nine"],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 6);
}

/// A file of one page. Objects 1 to 4 are the catalog, the page tree, the
/// page and its content, so `objects` starts at number 5. Pages the engine
/// refuses are built here and not kept as fixtures, because the
/// differential harness extracts every fixture.
fn one_page_file(resources: &str, content: &str, objects: &[String]) -> Vec<u8> {
    let stream = format!(
        "<< /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    );
    let mut all = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
             /Resources << {resources} >> >>"
        ),
        stream,
    ];
    all.extend_from_slice(objects);
    let mut file = "%PDF-1.7\n".to_string();
    let mut offsets = Vec::new();
    for (index, body) in all.iter().enumerate() {
        offsets.push(file.len());
        file += &format!("{} 0 obj\n{body}\nendobj\n", index + 1);
    }
    let start = file.len();
    file += &format!("xref\n0 {}\n0000000000 65535 f \n", all.len() + 1);
    for offset in offsets {
        file += &format!("{offset:010} 00000 n \n");
    }
    file += &format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        all.len() + 1
    );
    file.into_bytes()
}

const HELVETICA: &str =
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 65 /Widths [667] >>";

#[track_caller]
fn assert_refused(bytes: &[u8], message: &str) {
    let mut document = PdfDocument::open(bytes).expect("the file should open");
    let extraction = document.extract_text(0).expect_err("no text to rely on");
    assert_eq!(
        extraction.to_string(),
        format!("unsupported feature: {message}")
    );
    document
        .apply_redactions(plan(vec![rect(0, 0.0, 0.0, 400.0, 300.0)]))
        .expect_err("the apply should be refused as well");
}

/// The font reference leads nowhere, or there is no size. The text before
/// it is in a good font, whose widths must not be used for the rest.
#[test]
fn text_in_a_graphics_state_font_that_cannot_be_loaded_is_refused() {
    for (entry, message) in [
        (
            "[99 0 R 20]",
            "the font that resource /G selects is not in the file",
        ),
        (
            "[5 0 R]",
            "the /Font entry of graphics state /G is not a font and a size",
        ),
    ] {
        let file = one_page_file(
            &format!("/Font << /F1 5 0 R >> /ExtGState << /G << /Font {entry} >> >>"),
            "BT /F1 20 Tf 40 200 Td (A) Tj /G gs (A) Tj ET",
            &[HELVETICA.to_string()],
        );
        assert_refused(&file, message);
    }
}

/// The descriptor of a mathematics font: line metrics of a text font and a
/// bounding box of 3 em below the baseline. The sum (code 80) can be that
/// deep, the beta (code 66) cannot. The target is 2 em below the baseline.
#[test]
fn only_the_large_operators_of_a_text_font_are_selected_far_below_the_line() {
    let cmap = "begincmap\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
                2 beginbfchar\n<42> <03B2>\n<50> <2211>\nendbfchar\nendcmap\n";
    let file = one_page_file(
        "/Font << /F1 5 0 R >>",
        "BT /F1 20 Tf 40 200 Td (P) Tj 60 0 Td (B) Tj ET",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Maths /FirstChar 66 /LastChar 80 \
             /Widths [1000 0 0 0 0 0 0 0 0 0 0 0 0 0 1000] /FontDescriptor 6 0 R \
             /ToUnicode 7 0 R >>"
                .to_string(),
            "<< /Type /FontDescriptor /FontName /Maths /Flags 4 /Ascent 806 /Descent -194 \
             /FontBBox [-1042 -3060 4082 3560] >>"
                .to_string(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ],
    );
    let texts: Vec<String> = page_glyphs(&file).into_iter().map(|g| g.text).collect();
    assert_eq!(texts, ["\u{2211}", "\u{3b2}"]);
    for (x, removed) in [(41.0, 1), (101.0, 0)] {
        let mut document = PdfDocument::open(&file).expect("opens");
        let report = document
            .apply_redactions(plan(vec![rect(0, x, 158.0, 18.0, 4.0)]))
            .expect("applies");
        assert_eq!(report.text_glyphs_removed, removed, "at x = {x}");
    }
}

/// `q` and `Q` inside a text object, which is not legal. After the `Q`,
/// Ghostscript and pdf.js go back to the text position the `q` saved, so
/// Harbor starts at (40, 200) and Meadow at (40, 120). poppler restores the
/// matrix and keeps the pen and the line: Harbor starts at (100, 240), after
/// the five letters of 12 pt, and Meadow at (40, 160). A target from either
/// view has to work, and one between the two places removes nothing.
#[test]
fn text_after_a_restore_in_a_text_object_is_removed_where_any_renderer_draws_it() {
    let courier = format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding \
         /FirstChar 32 /LastChar 126 /Widths [{}] >>",
        "600 ".repeat(95)
    );
    let file = one_page_file(
        "/Font << /F1 5 0 R >>",
        "BT /F1 20 Tf 40 200 Td q 0 40 Td (Dock ) Tj Q (Harbor) Tj 0 -80 Td (Meadow) Tj \
         1 0 0 1 40 40 Tm (Nine) Tj ET",
        &[courier],
    );
    for (word, neighbour, places) in [
        ("Harbor", "Meadow", [(40.0, 200.0), (100.0, 240.0)]),
        ("Meadow", "Harbor", [(40.0, 120.0), (40.0, 160.0)]),
    ] {
        for (x, y) in places {
            let redacted = assert_redacted(
                &file,
                plan(vec![rect(0, x + 0.5, y, 71.0, 13.0)]),
                word,
                &["Dock", neighbour, "Nine"],
            );
            assert_eq!(redacted.report.text_glyphs_removed, 6, "{word} at {x} {y}");
        }
    }
    let mut document = PdfDocument::open(&file).expect("opens");
    let report = document
        .apply_redactions(plan(vec![rect(0, 60.0, 218.0, 60.0, 10.0)]))
        .expect("applies");
    assert_eq!(report.text_glyphs_removed, 0);
}

/// `depth` Forms, one inside the other, with an "A" in the last.
fn nested_forms(depth: usize) -> Vec<u8> {
    let mut objects = vec![HELVETICA.to_string()];
    for index in 0..depth {
        let (resources, content) = if index + 1 < depth {
            let next = format!("/XObject << /Next {} 0 R >>", 7 + index);
            (next, "/Next Do")
        } else {
            let font = "/Font << /F1 5 0 R >>".to_string();
            (font, "BT /F1 20 Tf 40 200 Td (A) Tj ET")
        };
        objects.push(format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 400 300] /Resources << {resources} >> \
             /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    one_page_file("/XObject << /Next 6 0 R >>", "/Next Do", &objects)
}

#[test]
fn text_below_the_nesting_limit_is_refused_and_not_skipped() {
    assert_eq!(page_glyphs(&nested_forms(16)).len(), 1);
    assert_refused(&nested_forms(17), "Form XObjects nested more than 16 deep");
}
