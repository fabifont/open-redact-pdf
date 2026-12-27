use open_redact_pdf::{PdfDocument, RedactionPlan, RedactionTarget, SearchOptions};
use pdf_graphics::Point;
use pdf_objects::parse_pdf;

fn fixture(name: &str) -> Vec<u8> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .canonicalize()
        .expect("fixture directory should exist");
    std::fs::read(root.join(name)).expect("fixture should exist")
}

/// Asserts a match quad's four corners in order, to a hundredth of a point.
/// Corner *order* is part of the contract: the first edge runs along the
/// line's writing direction, which is what lets a label be stamped in the
/// line's own orientation.
fn assert_quad_corners(quad: pdf_graphics::Quad, expected: [(f64, f64); 4], what: &str) {
    for (index, (x, y)) in expected.into_iter().enumerate() {
        let point = quad.points[index];
        assert!(
            (point.x - x).abs() < 0.01 && (point.y - y).abs() < 0.01,
            "{what}: corner {index} should be ({x}, {y}), got ({}, {})",
            point.x,
            point.y
        );
    }
}

/// A plan that removes the targeted glyphs and paints nothing, so a test
/// can read the removal a geometry change drives without a fill or a
/// label in the way.
fn strip_plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    use open_redact_pdf::RedactionMode;
    RedactionPlan {
        targets,
        mode: Some(RedactionMode::Strip),
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

/// Shoelace area of a match quad. A rotated quad and its axis-aligned
/// bounding box can share every extent while differing several-fold in
/// area, so area is what separates "follows the line" from "spans the
/// line's diagonal".
fn quad_area(quad: pdf_graphics::Quad) -> f64 {
    let points = quad.points;
    let mut sum = 0.0;
    for index in 0..4 {
        let current = points[index];
        let next = points[(index + 1) % 4];
        sum += current.x * next.y - next.x * current.y;
    }
    sum.abs() / 2.0
}

#[test]
fn extracts_text_from_simple_fixture() {
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(extracted.text.contains("Secret Alpha"));
    assert!(extracted.text.contains("Beta Gamma"));
}

#[test]
fn word_boundary_search_keeps_whole_words_and_drops_substrings() {
    // simple-text.pdf reads "Secret Alpha" then "Beta Gamma", so `eta`
    // exists on the page only inside `Beta`.
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let bounded = SearchOptions {
        word_boundary: true,
    };

    let loose = document
        .search_text(0, "eta")
        .expect("search should succeed");
    assert_eq!(
        loose.len(),
        1,
        "the default search is a substring search and still finds `eta` in `Beta`"
    );
    assert!(
        document
            .search_text_with_options(0, "eta", &bounded)
            .expect("search should succeed")
            .is_empty(),
        "a bounded search must not redact half of a word"
    );

    // The option filters matches; it does not move the ones it keeps.
    let whole = document
        .search_text_with_options(0, "beta", &bounded)
        .expect("search should succeed");
    let unbounded_whole = document
        .search_text(0, "beta")
        .expect("search should succeed");
    assert_eq!(whole.len(), 1, "the whole word survives the boundary test");
    assert_eq!(whole[0].text, "Beta", "match text keeps the page's case");
    assert_eq!(
        whole[0].quads, unbounded_whole[0].quads,
        "an accepted match carries the same geometry either way"
    );

    // The boundary test reads the normalized text, where the line break
    // between the two rows is a single space, so a query can still span
    // the rows and be bounded at both of its own ends.
    assert_eq!(
        document
            .search_text_with_options(0, "alpha beta", &bounded)
            .expect("search should succeed")
            .len(),
        1,
        "a line break is a word separator on both sides of the query"
    );
    assert!(
        document
            .search_text_with_options(0, "lpha beta", &bounded)
            .expect("search should succeed")
            .is_empty(),
        "a query that starts mid-word is still rejected when it spans rows"
    );
}

#[test]
fn regex_search_reads_the_page_in_its_own_case_and_drives_redaction() {
    // simple-text.pdf reads "Secret Alpha" then "Beta Gamma". A folded
    // haystack would make this class match nothing at all, silently,
    // which on a redaction query means leaving the text on the page.
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let defaults = SearchOptions::default();

    let capitalised = document
        .search_regex(0, r"[A-Z][a-z]+", &defaults)
        .expect("pattern should compile");
    assert_eq!(
        capitalised
            .iter()
            .map(|found| found.text.as_str())
            .collect::<Vec<_>>(),
        ["Secret", "Alpha", "Beta", "Gamma"],
        "the pattern sees the capitals the page actually draws"
    );

    // Case folding is opt-in through the pattern, not baked into the
    // haystack, so both spellings are reachable.
    assert_eq!(
        document
            .search_regex(0, "(?i)secret", &defaults)
            .expect("pattern should compile")
            .len(),
        1
    );
    assert!(
        document
            .search_regex(0, "secret", &defaults)
            .expect("pattern should compile")
            .is_empty(),
        "a lowercase literal does not match a capitalised page word"
    );

    // A regex match carries the same geometry a literal match does, so it
    // is a redaction target on the same terms.
    let literal = document
        .search_text(0, "Secret")
        .expect("search should succeed");
    let pattern = document
        .search_regex(0, r"Sec\w+", &defaults)
        .expect("pattern should compile");
    assert_eq!(pattern.len(), 1);
    assert_eq!(
        pattern[0].quads, literal[0].quads,
        "the two search paths recover the same page-space geometry"
    );

    // The boundary option composes with the pattern.
    let bounded = SearchOptions {
        word_boundary: true,
    };
    assert!(
        document
            .search_regex(0, "eta", &bounded)
            .expect("pattern should compile")
            .is_empty(),
        "`eta` sits inside `Beta`, so a bounded regex search must reject it"
    );
}

#[test]
fn regex_search_refuses_a_question_the_page_text_cannot_answer() {
    use pdf_objects::PdfError;

    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let defaults = SearchOptions::default();

    // The index has no newlines: the page's line break between the two
    // rows is already a single space. Answering "no matches" here would
    // be a silent wrong answer.
    let error = document
        .search_regex(0, r"Alpha\nBeta", &defaults)
        .expect_err("a newline pattern must be rejected");
    assert!(
        matches!(&error, PdfError::UnsupportedOption(message) if message.contains("newline")),
        "unexpected error: {error}"
    );
    // Spelled as the single space it really is, the same query works,
    // and so does `\s`: the class holds a newline the page does not
    // have, and what it matches here is the collapsed row break.
    for spelled in ["Alpha Beta", r"Alpha\sBeta", r"(?s)Alpha.Beta"] {
        assert_eq!(
            document
                .search_regex(0, spelled, &defaults)
                .expect("pattern should compile")
                .len(),
            1,
            "{spelled} should span the rows through the collapsed line break"
        );
    }

    // Only a pattern with no newline-free match at all is refused, and
    // the test is on what the pattern compiled to rather than on how it
    // was spelled. So the negated class is accepted and takes the page,
    // while every spelling of a newline-only pattern is refused.
    assert_eq!(
        document
            .search_regex(0, r"[^\n]+", &defaults)
            .expect("a negated newline class must be accepted")
            .len(),
        1,
        "the rest-of-line idiom matches a page that is one line"
    );
    for spelled in [r"Alpha\x0aBeta", r"[\n]", r"\u{000a}", r"\n+"] {
        assert!(
            matches!(
                document.search_regex(0, spelled, &defaults),
                Err(PdfError::UnsupportedOption(_))
            ),
            "{spelled} has no newline-free match and must be rejected"
        );
    }

    // A short pattern can compile to an arbitrarily large program, which
    // in a browser tab is a page nobody can close.
    assert!(matches!(
        document.search_regex(0, "(?:ab){65535}", &defaults),
        Err(PdfError::UnsupportedOption(_))
    ));

    let error = document
        .search_regex(0, "(?P<unclosed", &defaults)
        .expect_err("an invalid pattern must be rejected");
    assert!(
        matches!(&error, PdfError::UnsupportedOption(_)),
        "unexpected error: {error}"
    );

    // A pattern that matches the empty string everywhere yields nothing
    // rather than spinning or reporting glyph-less matches.
    assert!(
        document
            .search_regex(0, r"z*", &defaults)
            .expect("pattern should compile")
            .is_empty()
    );
}

#[test]
fn word_spacing_widens_only_the_single_byte_space_line() {
    // word-spacing-tw.pdf draws two lines under `20 Tw`, both three glyphs
    // wide at 600/1000 em and 12pt, so each line's glyphs advance
    // 3 * 0.6 * 12 = 21.6pt before word spacing:
    //
    //   "A B" in Helvetica, whose space is the single-byte code 32
    //   "C D" in Identity-H, whose space is the two-byte code <0020>
    //
    // PDF 32000-1 § 9.3.3 applies Tw to the single-byte character code 32
    // only, so the simple line must gain the full 20pt and the composite
    // line must gain nothing, even though both spaces decode to U+0020.
    // Anything that keys word spacing off the decoded text instead of the
    // code width widens the composite line too and fails here.
    let document = PdfDocument::open(&fixture("word-spacing-tw.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert_eq!(extracted.text, "A B\nC D");
    assert_eq!(extracted.items.len(), 2, "one item per show-text operation");

    let simple = &extracted.items[0];
    let composite = &extracted.items[1];
    assert_eq!(simple.text, "A B");
    assert_eq!(composite.text, "C D");

    let glyph_advance = 3.0 * 0.6 * 12.0;
    let word_spacing = 20.0;
    assert!(
        (simple.bbox.width - (glyph_advance + word_spacing)).abs() < 0.5,
        "single-byte space must receive Tw: expected width {}, got {}",
        glyph_advance + word_spacing,
        simple.bbox.width
    );
    assert!(
        (composite.bbox.width - glyph_advance).abs() < 0.5,
        "two-byte composite space must not receive Tw: expected width {}, got {}",
        glyph_advance,
        composite.bbox.width
    );
    assert!(
        (simple.bbox.width - composite.bbox.width - word_spacing).abs() < 0.5,
        "the only difference between the two lines must be the 20pt of word spacing"
    );
}

#[test]
fn rotated_page_text_is_searchable_in_reading_order() {
    // rotated-text.pdf draws "Rotated Secret" with Tm 0 1 -1 0, so every
    // glyph advances upward. Axis-aligned line clustering puts each glyph
    // on its own line in reverse order, which makes search fail entirely.
    let document = PdfDocument::open(&fixture("rotated-text.pdf")).expect("fixture should open");

    let matches = document
        .search_text(0, "Rotated Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
    assert_eq!(
        matches[0].text, "Rotated Secret",
        "the rotated line must come back in reading order"
    );
    // Match coalescing groups the matched glyphs by the visual line they
    // joined and builds one quad per run in that line's own frame, so the
    // stacked per-glyph boxes of a quarter-turn line collapse into a
    // single rotated box instead of fourteen. The corners are emitted
    // along the writing direction first: the line advances up the page,
    // so corner 0 to corner 1 runs up the column's right edge. The font is
    // Helvetica without /Widths, so the advances are the AFM's:
    //   "Rotated " 722 556 278 556 278 556 556 278 = 3780, 68.04pt at 18pt
    //   "Secret"   667 556 500 333 556 278         = 2890, 52.02pt
    // The line runs from y 200 to 320.06, "Secret" from 268.04.
    assert_eq!(
        matches[0].quads.len(),
        1,
        "a quarter-turn line must coalesce into one quad, got {:?}",
        matches[0].quads
    );
    assert_quad_corners(
        matches[0].quads[0],
        [
            (202.16, 200.0),
            (202.16, 320.06),
            (187.76, 320.06),
            (187.76, 200.0),
        ],
        "rotated \"Rotated Secret\"",
    );

    for query in ["Rot", "ted", "Secret"] {
        let partial = document
            .search_text(0, query)
            .expect("search should succeed");
        assert_eq!(
            partial.len(),
            1,
            "query {query} should match once on the rotated page"
        );
        assert_eq!(
            partial[0].quads.len(),
            1,
            "query {query} should coalesce into one quad, got {:?}",
            partial[0].quads
        );
    }

    // The tail of the line, pinned separately: a partial match must sit
    // where its own glyphs are, not inherit the whole line's extent.
    let secret = document
        .search_text(0, "Secret")
        .expect("search should succeed");
    assert_quad_corners(
        secret[0].quads[0],
        [
            (202.16, 268.04),
            (202.16, 320.06),
            (187.76, 320.06),
            (187.76, 268.04),
        ],
        "rotated \"Secret\"",
    );
}

#[test]
fn diagonal_match_quads_follow_the_line_instead_of_its_diagonal() {
    // diagonal-text.pdf runs at 45 degrees. Coalescing in axis-aligned
    // rects used to merge the whole run into one box spanning the line's
    // full diagonal extent, 56.0 x 56.0 pt for a run whose true extent
    // along its own baseline is 64.8 x 14.4 pt. The direction-aware
    // coalescer measures both extents in the line's frame, so the quad is
    // a tight rotated box and its area drops by the documented 3.36x.
    let document = PdfDocument::open(&fixture("diagonal-text.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
    assert_eq!(
        matches[0].quads.len(),
        1,
        "a single diagonal line stays a single quad, got {:?}",
        matches[0].quads
    );
    let quad = matches[0].quads[0];
    assert_quad_corners(
        quad,
        [
            (170.2584, 267.2037),
            (216.0792, 313.0245),
            (205.8968, 323.2068),
            (160.0761, 277.3861),
        ],
        "diagonal \"Secret\"",
    );
    let area = quad_area(quad);
    assert!(
        (area - 933.13).abs() < 1.0,
        "tight diagonal quad should cover ~933.13 pt^2, not the 3136.35 pt^2 of its own bounding box; got {area}"
    );

    // The removal follows the quad and not its 56.0 x 56.0 bounding box,
    // which also holds the "l" and the space before the match.
    let bounds = quad.bounding_rect();
    assert!(
        (bounds.width - 56.0031).abs() < 0.01 && (bounds.height - 56.0031).abs() < 0.01,
        "the tight quad's bounding box is unchanged, got {bounds:?}"
    );
    let mut document = PdfDocument::open(&fixture("diagonal-text.pdf")).expect("fixture opens");
    let report = document
        .apply_redactions(strip_plan(vec![RedactionTarget::QuadGroup {
            page_index: 0,
            quads: vec![quad.points],
            label: None,
        }]))
        .expect("strip redaction should succeed");
    assert_eq!(
        report.text_glyphs_removed, 6,
        "the six matched glyphs and nothing beside them"
    );
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    assert_eq!(
        reopened
            .extract_text(0)
            .expect("extraction should succeed")
            .text,
        "Diagonal "
    );
}

#[test]
fn horizontal_match_quads_are_unchanged_by_direction_aware_coalescing() {
    // The whole point of measuring extents in the line's own frame is
    // that for an upright line the frame is the page's, so the output has
    // to be the axis-aligned box of the glyphs. The font is Helvetica
    // without /Widths, 24pt from x 72, so by the AFM:
    //   "Secret " 667 556 500 333 556 278 278 = 3168, 76.032pt
    //   "Alpha"   667 222 556 556 556         = 2557, 61.368pt
    //   "Beta"    667 556 278 556             = 2057, 49.368pt
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Alpha Beta")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
    assert_eq!(
        matches[0].quads.len(),
        2,
        "one quad per row, got {:?}",
        matches[0].quads
    );
    assert_quad_corners(
        matches[0].quads[0],
        [
            (148.032, 697.12),
            (209.4, 697.12),
            (209.4, 716.32),
            (148.032, 716.32),
        ],
        "simple-text row 1",
    );
    assert_quad_corners(
        matches[0].quads[1],
        [
            (72.0, 665.12),
            (121.368, 665.12),
            (121.368, 684.32),
            (72.0, 684.32),
        ],
        "simple-text row 2",
    );
}

#[test]
fn wide_gaps_inside_one_line_split_the_match_instead_of_being_painted_over() {
    // Line membership decides which glyphs share a quad, but not how many
    // quads that line gets: a run still breaks where the along-baseline
    // gap exceeds four fifths of the run's height, so a match spanning a
    // tab-sized gap does not come back as one solid box painted over the
    // whitespace. Dropping that split is invisible to every other test in
    // this file, which is why this one exists.
    let document = PdfDocument::open(&fixture("tj-kerned-words.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Mario Rossi")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
    assert_eq!(
        matches[0].quads.len(),
        2,
        "the 10.8pt inter-word gap must split the run, got {:?}",
        matches[0].quads
    );
    let first = matches[0].quads[0].bounding_rect();
    let second = matches[0].quads[1].bounding_rect();
    assert!(
        (first.max_x() - 108.0).abs() < 0.01 && (second.x - 118.8).abs() < 0.01,
        "the gap between the words must survive, got {first:?} then {second:?}"
    );

    // The other side of the same threshold. tc-spread-items.pdf spreads
    // one operator's glyphs with `12 Tc` until another operator's glyph
    // lands between them, so "PR T" carries a 4.0pt gap before "T": wide
    // enough for a word break (0.12 of the height) but well inside the
    // merge tolerance (0.8 of it), so it stays one quad exactly as it did
    // before. The two fixtures pin the threshold from both sides.
    let spread = PdfDocument::open(&fixture("tc-spread-items.pdf")).expect("fixture should open");
    let spread_matches = spread
        .search_text(0, "PR T")
        .expect("search should succeed");
    assert_eq!(spread_matches.len(), 1);
    assert_eq!(
        spread_matches[0].quads.len(),
        1,
        "a sub-tolerance gap must not split, got {:?}",
        spread_matches[0].quads
    );
    assert_quad_corners(
        spread_matches[0].quads[0],
        [
            (72.0, 618.56),
            (98.4, 618.56),
            (98.4, 628.16),
            (72.0, 628.16),
        ],
        "tc-spread-items \"PR T\"",
    );
}

#[test]
fn text_at_non_axis_angles_is_searchable_in_reading_order() {
    // angled-text.pdf is tilted 0.35 degrees, the angle a producer emits
    // for an angled stamp or a signature block; diagonal-text.pdf is a
    // full 45 degrees. Both matrices carry the five-decimal mantissas a
    // producer writes, so no two glyphs on a line land on coordinates
    // that compare exactly equal. Line grouping keyed on a quantity that
    // is constant along the line only in exact arithmetic orders those
    // glyphs by floating-point residue instead, and the line is shredded
    // into one cluster per glyph, which makes search fail entirely.
    for (name, phrase) in [
        ("angled-text.pdf", "Angled Secret"),
        ("diagonal-text.pdf", "Diagonal Secret"),
    ] {
        let document = PdfDocument::open(&fixture(name)).expect("fixture should open");
        let matches = document
            .search_text(0, phrase)
            .expect("search should succeed");
        assert_eq!(
            matches.len(),
            1,
            "{name}: expected one match, got {matches:?}"
        );
        assert_eq!(
            matches[0].text, phrase,
            "{name}: the line must come back in reading order"
        );
        assert_eq!(
            document
                .search_text(0, "Secret")
                .expect("search should succeed")
                .len(),
            1,
            "{name}: a partial query must match once"
        );
    }
}

#[test]
fn positional_word_gaps_extract_as_separate_words() {
    let document =
        PdfDocument::open(&fixture("positional-word-gaps.pdf")).expect("fixture should open");
    let text = document
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(
        text.contains("Mario Rossi"),
        "expected a word break, got: {text:?}"
    );
    assert!(
        !text.contains("MarioRossi"),
        "words must not be glued: {text:?}"
    );
    assert!(
        text.contains("Paolo"),
        "a sub-threshold positional gap must not split a word: {text:?}"
    );
}

#[test]
fn tj_kerned_word_gaps_extract_as_separate_words() {
    let document = PdfDocument::open(&fixture("tj-kerned-words.pdf")).expect("fixture should open");
    let text = document
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(
        text.contains("Mario Rossi"),
        "expected a word break, got: {text:?}"
    );
    assert!(
        !text.contains("Ro ssi"),
        "an intra-word kern must not split: {text:?}"
    );
}

#[test]
fn content_stream_order_stays_available_behind_an_option() {
    use open_redact_pdf::{ExtractOptions, TextOrder};

    // positional-word-gaps.pdf is the fixture whose two orders differ, so
    // it is the one that can tell the branches apart: the content stream
    // draws five words with no space glyph in it, and only the visual
    // string has the inferred breaks. Asking for ContentStream and getting
    // the visual string back would pass every assertion below on
    // rotated-text.pdf alone.
    let glued =
        PdfDocument::open(&fixture("positional-word-gaps.pdf")).expect("fixture should open");
    assert_eq!(
        glued
            .extract_text_with_options(
                0,
                &ExtractOptions {
                    order: TextOrder::ContentStream,
                },
            )
            .expect("content order extraction should succeed")
            .text,
        "MarioRossiPaolo",
        "content-stream order must stay unspaced"
    );
    assert_eq!(
        glued
            .extract_text(0)
            .expect("visual extraction should succeed")
            .text,
        "Mario Rossi\nPaolo",
        "the default must be visual reading order"
    );

    let document = PdfDocument::open(&fixture("rotated-text.pdf")).expect("fixture should open");
    let content = document
        .extract_text_with_options(
            0,
            &ExtractOptions {
                order: TextOrder::ContentStream,
            },
        )
        .expect("content order extraction should succeed");
    assert!(content.text.contains("Rotated Secret"));

    let visual = document
        .extract_text(0)
        .expect("visual extraction should succeed");
    assert!(visual.text.contains("Rotated Secret"));
}

#[test]
fn text_item_offsets_slice_the_visual_text() {
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let page = document.extract_text(0).expect("extraction should succeed");
    assert!(!page.items.is_empty(), "fixture should produce items");
    for item in &page.items {
        let slice = page
            .text
            .get(item.byte_start..item.byte_end)
            .unwrap_or_else(|| {
                panic!(
                    "offsets {}..{} are not a char boundary of the visual text",
                    item.byte_start, item.byte_end
                )
            });
        assert_eq!(
            slice, item.text,
            "item offsets must slice the visual text exactly"
        );
    }
}

#[test]
fn page_glyphs_expose_per_glyph_geometry() {
    let document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let glyphs = document
        .page_glyphs(0)
        .expect("glyph geometry should be available");
    assert!(!glyphs.is_empty(), "fixture should produce glyphs");

    let first = &glyphs[0];
    assert!(!first.text.is_empty());
    assert!(first.bbox.width > 0.0 && first.bbox.height > 0.0);
    assert!(first.width_units > 0.0);

    // Glyphs come back in content-stream draw order, and every visible
    // glyph's quad must sit inside the page box.
    let size = document.page_size(0).expect("page size");
    for glyph in glyphs.iter().filter(|g| g.visible) {
        for point in glyph.quad.points {
            assert!(
                point.x >= -1.0 && point.x <= size.width + 1.0,
                "glyph quad escaped the page horizontally: {point:?}"
            );
            assert!(
                point.y >= -1.0 && point.y <= size.height + 1.0,
                "glyph quad escaped the page vertically: {point:?}"
            );
        }
    }
}

#[test]
fn text_item_offsets_stay_valid_across_synthetic_word_breaks() {
    // positional-word-gaps.pdf draws "MarioRossiPaolo" with no space glyph
    // anywhere in the content stream; the visual text is "Mario Rossi\nPaolo",
    // so the characters an item drew can be separated in that string by a
    // synthetic space or line break the item never produced. The offsets must
    // still land on char boundaries, and the slice must still carry every
    // character the item drew.
    let document =
        PdfDocument::open(&fixture("positional-word-gaps.pdf")).expect("fixture should open");
    let page = document.extract_text(0).expect("extraction should succeed");
    assert!(!page.items.is_empty(), "fixture should produce items");
    for item in &page.items {
        let slice = page
            .text
            .get(item.byte_start..item.byte_end)
            .unwrap_or_else(|| {
                panic!(
                    "offsets {}..{} are not a char boundary of the visual text",
                    item.byte_start, item.byte_end
                )
            });
        for character in item.text.chars() {
            assert!(
                slice.contains(character),
                "slice {slice:?} must contain every character of item {:?}",
                item.text
            );
        }
    }
}

#[test]
fn text_item_offsets_widen_when_visual_order_splices_items() {
    // Nothing else in the corpus makes an item's byte range wider than the
    // item's own text, so redefining `byte_end` as `byte_start + text.len()`
    // used to pass the whole suite. tc-spread-items.pdf forces the widening:
    // a character spacing wider than the advance itself spreads one show
    // operator's glyphs far enough apart for a second operator's glyphs to
    // land between them. The page reads "SPREAD ITEMS\nKLMN\nPR T" where
    // "KM" and "LN" are one operator each and interleave, and where "PT"
    // has "R" plus a synthetic word break inside its span.
    let document = PdfDocument::open(&fixture("tc-spread-items.pdf")).expect("fixture should open");
    let page = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(page.text, "SPREAD ITEMS\nKLMN\nPR T");
    assert!(!page.items.is_empty(), "fixture should produce items");

    // Every range is a valid char boundary pair, and the slice always holds
    // every character the item drew.
    let mut slices = Vec::new();
    for item in &page.items {
        let slice = page
            .text
            .get(item.byte_start..item.byte_end)
            .unwrap_or_else(|| {
                panic!(
                    "offsets {}..{} are not a char boundary of the visual text",
                    item.byte_start, item.byte_end
                )
            });
        for character in item.text.chars() {
            assert!(
                slice.contains(character),
                "slice {slice:?} must contain every character of item {:?}",
                item.text
            );
        }
        slices.push((item, slice));
    }

    // At least one item widened: the slice is strictly longer than the item's
    // own text because visual order put other characters inside its span.
    let widened = slices
        .iter()
        .filter(|(item, slice)| slice.len() > item.text.len())
        .collect::<Vec<_>>();
    assert!(
        !widened.is_empty(),
        "no item widened, so the offsets carry no more information than \
         byte_start + text.len(): {:?}",
        page.items
    );

    // A widened slice keeps the item's own first and last character at its
    // ends, with the spliced characters strictly inside, and holds the
    // item's characters in order. It is not a contiguous substring: the
    // whole point is that other glyphs sit between them.
    for (item, slice) in &widened {
        let mut item_chars = item.text.chars();
        let mut wanted = item_chars.next();
        for character in slice.chars() {
            if Some(character) == wanted {
                wanted = item_chars.next();
            }
        }
        assert!(
            wanted.is_none(),
            "item {:?} should appear in order inside its slice {slice:?}",
            item.text
        );
        assert_eq!(
            slice.chars().next(),
            item.text.chars().next(),
            "a widened slice must start on the item's own first character"
        );
        assert_eq!(
            slice.chars().next_back(),
            item.text.chars().next_back(),
            "a widened slice must end on the item's own last character"
        );
    }

    // The interleaved pair widens both ways: "KM" covers "KLM" and "LN"
    // covers "LMN", each three bytes for two drawn characters.
    let widened_texts = widened
        .iter()
        .map(|(item, slice)| (item.text.as_str(), *slice))
        .collect::<Vec<_>>();
    assert!(
        widened_texts.contains(&("KM", "KLM")) && widened_texts.contains(&("LN", "LMN")),
        "expected the interleaved pair to widen both ways, got {widened_texts:?}"
    );
    // The spliced pair swallows a foreign glyph and a synthetic word break.
    assert!(
        widened_texts.contains(&("PT", "PR T")),
        "expected the spliced item to swallow a word break, got {widened_texts:?}"
    );

    // At least two items' ranges overlap. "KM" and "LN" overlap without
    // either containing the other, which no single-item widening could fake.
    let overlapping = page
        .items
        .iter()
        .enumerate()
        .flat_map(|(index, left)| {
            page.items[index + 1..]
                .iter()
                .map(move |right| (left, right))
        })
        .filter(|(left, right)| {
            left.byte_start < right.byte_end && right.byte_start < left.byte_end
        })
        .count();
    assert!(
        overlapping >= 2,
        "expected at least two overlapping item ranges, found {overlapping}"
    );
    let km = page
        .items
        .iter()
        .find(|item| item.text == "KM")
        .expect("KM item");
    let ln = page
        .items
        .iter()
        .find(|item| item.text == "LN")
        .expect("LN item");
    assert!(
        km.byte_start < ln.byte_start && ln.byte_start < km.byte_end && km.byte_end < ln.byte_end,
        "KM {}..{} and LN {}..{} should interleave, not nest",
        km.byte_start,
        km.byte_end,
        ln.byte_start,
        ln.byte_end
    );
}

#[test]
fn text_item_offsets_are_bytes_not_char_counts() {
    // type0-utf16-h.pdf renders "\u{20000}中": two chars, seven UTF-8 bytes.
    // A char-counting offset and a byte offset agree only at position zero
    // here, so the end offset alone separates the two definitions.
    let document = PdfDocument::open(&fixture("type0-utf16-h.pdf")).expect("fixture should open");
    let page = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(page.text, "\u{20000}中");
    assert!(!page.items.is_empty(), "fixture should produce items");
    for item in &page.items {
        let slice = page
            .text
            .get(item.byte_start..item.byte_end)
            .unwrap_or_else(|| {
                panic!(
                    "offsets {}..{} are not a char boundary of the visual text",
                    item.byte_start, item.byte_end
                )
            });
        assert_eq!(
            slice, item.text,
            "item offsets must slice the visual text exactly"
        );
    }
    let last = page.items.last().expect("fixture should produce items");
    assert_eq!(
        last.byte_end,
        page.text.len(),
        "the final item must end at the byte length of the visual text"
    );
}

#[test]
fn rectangle_redaction_removes_target_text_but_preserves_other_text() {
    // By the Helvetica AFM "Secret" runs from x 72 to 141.36 and "Alpha"
    // starts at 148.032, so a box that ends at 141 takes the one word.
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 71.0,
                height: 30.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.text_glyphs_removed, 6);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted = reopened
        .extract_text(0)
        .expect("reopened text extraction should succeed");
    assert!(!extracted.text.contains("Secret"));
    assert!(extracted.text.contains("Alpha"));
    assert!(extracted.text.contains("Beta Gamma"));

    // Verify that old content stream objects are removed from the output:
    // the raw bytes of the saved PDF must not contain the original unredacted text.
    let raw = String::from_utf8_lossy(&saved);
    assert!(
        !raw.contains("Secret Alpha"),
        "original content stream survived in saved PDF"
    );
}

#[test]
fn search_derived_quads_can_drive_redaction() {
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Beta Gamma")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("quad redaction should succeed");
    assert!(report.text_glyphs_removed > 0);
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted = reopened.extract_text(0).expect("extract should succeed");
    assert!(extracted.text.contains("Secret Alpha"));
    assert!(!extracted.text.contains("Beta Gamma"));
}

#[test]
fn type0_fonts_with_tounicode_are_searchable_and_redactable() {
    let mut document =
        PdfDocument::open(&fixture("type0-search.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(extracted.text.contains("Secret CID"));

    let matches = document
        .search_text(0, "cid")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("extraction should still succeed");
    assert!(extracted_after.text.contains("Secret"));
    assert!(!extracted_after.text.contains("CID"));
}

#[test]
fn type0_ucs2_h_extracts_searches_redacts_cjk_text() {
    let mut document =
        PdfDocument::open(&fixture("type0-ucs2-h.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert_eq!(
        extracted.text, "中文",
        "UniGB-UCS2-H bytes must decode directly to Unicode"
    );

    // Confirm search finds the single target glyph and use those quads
    // directly for redaction now that padding is removed.
    let matches = document
        .search_text(0, "中")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "exactly one match for '中'");
    assert_eq!(matches[0].quads.len(), 1, "match should be a single quad");

    let quads: Vec<[Point; 4]> = matches[0].quads.iter().map(|q| q.points).collect();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let after = reopened
        .extract_text(0)
        .expect("extraction should still succeed");
    assert!(!after.text.contains("中"), "redacted glyph must be gone");
    assert!(after.text.contains("文"), "non-redacted glyph must remain");
}

#[test]
fn type0_utf16_h_handles_surrogate_pair_redaction() {
    let mut document =
        PdfDocument::open(&fixture("type0-utf16-h.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert_eq!(
        extracted.text, "\u{20000}中",
        "UTF-16 surrogate pair must compose a single SMP scalar"
    );

    // The SMP scalar must be searchable as a single match. Use the search
    // quads directly for redaction.
    let matches = document
        .search_text(0, "\u{20000}")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "exactly one match for the SMP scalar");
    assert_eq!(
        matches[0].quads.len(),
        1,
        "surrogate pair should be a single quad"
    );

    let quads: Vec<[Point; 4]> = matches[0].quads.iter().map(|q| q.points).collect();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(
        report.text_glyphs_removed > 0,
        "the surrogate-pair glyph must be removed"
    );

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let after = reopened
        .extract_text(0)
        .expect("extraction should still succeed");
    assert!(
        !after.text.contains('\u{20000}'),
        "redacted SMP glyph must be gone"
    );
    assert!(after.text.contains('中'), "BMP glyph must remain");
}

#[test]
fn can_strip_metadata_and_attachments() {
    let mut document =
        PdfDocument::open(&fixture("metadata-attachments.pdf")).expect("fixture should open");
    document
        .apply_redactions(RedactionPlan {
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(true),
            strip_attachments: Some(true),
            ..Default::default()
        })
        .expect("stripping should succeed");
    let saved = document.save().expect("save should succeed");
    let parsed = parse_pdf(&saved).expect("saved document should parse");
    assert!(!parsed.file.trailer.contains_key("Info"));
    let root_ref = match parsed.file.trailer.get("Root") {
        Some(pdf_objects::PdfValue::Reference(reference)) => *reference,
        _ => panic!("Root reference missing"),
    };
    let root = parsed
        .file
        .get_dictionary(root_ref)
        .expect("catalog should exist");
    // Names key should be removed from catalog after stripping attachments
    assert!(
        root.get("Names").is_none(),
        "Names key should be removed from catalog"
    );
    // Verify that metadata and attachment content are not in the raw output bytes.
    // The Info dictionary contained "Fixture Generator" and "Metadata Fixture".
    let raw = String::from_utf8_lossy(&saved);
    assert!(
        !raw.contains("Fixture Generator"),
        "Info dictionary content survived in saved PDF"
    );
}

#[test]
fn incremental_update_reads_latest_revision_and_redacts() {
    let mut document = PdfDocument::open(&fixture("incremental-update.pdf"))
        .expect("incremental fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Updated Secret"),
        "should see updated text, got: {}",
        extracted.text
    );
    assert!(
        !extracted.text.contains("Original Secret"),
        "should not see original text"
    );

    let matches = document
        .search_text(0, "Updated")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("Updated"));
    assert!(extracted_after.text.contains("Secret"));
}

#[test]
fn extgstate_font_text_is_extractable_and_redactable() {
    let mut document =
        PdfDocument::open(&fixture("extgstate-font.pdf")).expect("extgstate fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("ExtGState Secret"),
        "should extract text set via gs operator, got: {}",
        extracted.text
    );
    assert!(extracted.text.contains("Normal Line"));

    let matches = document
        .search_text(0, "ExtGState")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("ExtGState"));
    assert!(extracted_after.text.contains("Normal Line"));
}

#[test]
fn inline_image_and_dictionary_operand_pages_are_parseable() {
    let mut document =
        PdfDocument::open(&fixture("inline-image.pdf")).expect("inline-image fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed despite inline image");
    assert!(
        extracted.text.contains("Inline Image Secret"),
        "should extract text before inline image, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("After Image"),
        "should extract text after inline image"
    );

    let matches = document
        .search_text(0, "Inline Image")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("Inline Image"));
    assert!(extracted_after.text.contains("After Image"));
}

#[test]
fn ocg_hidden_layer_refuses_redaction() {
    // The fixture's catalog declares one Optional Content Group marked as
    // OFF in the default configuration. Redaction must refuse to run on such
    // a document because the hidden layer may carry text that the user never
    // saw and therefore cannot target. Text extraction must still work so
    // callers can inspect what is there.
    let document =
        PdfDocument::open(&fixture("ocg-hidden-layer.pdf")).expect("ocg fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should still succeed");
    assert!(extracted.text.contains("Visible Line"));

    let mut document =
        PdfDocument::open(&fixture("ocg-hidden-layer.pdf")).expect("ocg fixture should open");
    let err = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 95.0,
                height: 30.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect_err("redaction must refuse documents with hidden OCGs");
    let message = err.to_string();
    assert!(
        message.contains("Optional Content Groups")
            || message.contains("OCProperties")
            || message.contains("hidden"),
        "error should mention hidden layers, got: {message}"
    );
}

#[test]
fn sanitize_hidden_ocgs_strips_hidden_content_and_allows_redaction() {
    // Fixture: a page with "Visible Line" (outside any OCG) plus
    // "Hidden Secret" inside a `BDC /OC /Hidden ... EMC` block pointing
    // at an OCG that is OFF by default. With `sanitize_hidden_ocgs`
    // set, the hidden block is stripped before redaction runs; the
    // visible line survives, the hidden line is gone, and re-opening
    // the saved PDF confirms the hidden bytes did not make it through.
    let document =
        PdfDocument::open(&fixture("ocg-hidden-content.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should still succeed");
    assert!(extracted.text.contains("Visible Line"));
    assert!(extracted.text.contains("Hidden Secret"));

    let mut document =
        PdfDocument::open(&fixture("ocg-hidden-content.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            sanitize_hidden_ocgs: Some(true),
            ..Default::default()
        })
        .expect("sanitization should allow redaction to run");
    assert_eq!(report.text_glyphs_removed, 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved PDF should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("extraction should still succeed");
    assert!(extracted_after.text.contains("Visible Line"));
    assert!(
        !extracted_after.text.contains("Hidden Secret"),
        "sanitized output must not contain the previously-hidden OCG text"
    );

    let raw = String::from_utf8_lossy(&saved);
    assert!(
        !raw.contains("Hidden Secret"),
        "Hidden OCG bytes must not survive in the saved PDF"
    );
}

#[test]
fn sanitize_hidden_ocgs_handles_base_state_off() {
    // /BaseState /OFF hides every OCG unless it is explicitly listed
    // under /ON. Verify the sanitization pass recognises that form and
    // still strips the hidden block.
    let mut document =
        PdfDocument::open(&fixture("ocg-base-state-off.pdf")).expect("fixture should open");
    document
        .apply_redactions(RedactionPlan {
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            sanitize_hidden_ocgs: Some(true),
            ..Default::default()
        })
        .expect("sanitization should accept /BaseState /OFF");
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved PDF should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("extraction should still succeed");
    assert!(extracted_after.text.contains("Visible Line"));
    assert!(!extracted_after.text.contains("Hidden Secret"));
}

#[test]
fn overlay_text_is_stamped_over_redacted_regions() {
    use open_redact_pdf::{FillColor, RedactionMode};

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 95.0,
                height: 30.0,
                label: None,
            }],
            mode: Some(RedactionMode::Redact),
            fill_color: Some(FillColor { r: 0, g: 0, b: 0 }),
            overlay_text: Some("REDACTED".to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction with overlay text should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted.text.contains("Secret Alpha"));
    // The overlay label is now part of the page's text layer, so text
    // extraction should find it above the redacted region.
    assert!(
        extracted.text.contains("REDACTED"),
        "overlay text should survive save + reopen as page text, got: {}",
        extracted.text
    );
}

#[test]
fn overlay_apply_supports_in_memory_extraction_and_reapply() {
    use open_redact_pdf::{FillColor, RedactionMode};

    fn overlay_plan(text: &str, x: f64, y: f64, w: f64, h: f64) -> RedactionPlan {
        RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x,
                y,
                width: w,
                height: h,
                label: None,
            }],
            mode: Some(RedactionMode::Redact),
            fill_color: Some(FillColor { r: 0, g: 0, b: 0 }),
            overlay_text: Some(text.to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        }
    }

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    document
        .apply_redactions(overlay_plan("REDACTED", 70.0, 695.0, 95.0, 30.0))
        .expect("first apply should succeed");

    // Both calls below fail before the fix with
    // Unsupported("font resource /_ORP_Overlay could not be resolved").
    let text = document
        .extract_text(0)
        .expect("in-memory extraction after an overlay apply should succeed");
    assert!(text.text.contains("REDACTED"));

    let report = document
        .apply_redactions(overlay_plan("HIDDEN", 70.0, 660.0, 95.0, 25.0))
        .expect("second in-memory apply should succeed");
    assert!(report.pages_touched >= 1);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let final_text = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(final_text.text.contains("REDACTED"));
    assert!(final_text.text.contains("HIDDEN"));
}

#[test]
fn overlay_text_rejected_for_strip_mode() {
    use open_redact_pdf::RedactionMode;

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let err = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 95.0,
                height: 30.0,
                label: None,
            }],
            mode: Some(RedactionMode::Strip),
            overlay_text: Some("REDACTED".to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect_err("strip mode must refuse overlay_text");
    let message = err.to_string();
    assert!(
        message.contains("overlayText"),
        "error should mention overlayText, got: {message}"
    );
}

#[test]
fn accented_overlay_label_round_trips_through_winansi() {
    use open_redact_pdf::{FillColor, RedactionMode};

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 95.0,
                height: 30.0,
                label: None,
            }],
            mode: Some(RedactionMode::Redact),
            fill_color: Some(FillColor { r: 0, g: 0, b: 0 }),
            overlay_text: Some("[CITTÀ_1]".to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("apply should succeed");
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened.extract_text(0).expect("extraction should succeed");
    assert!(
        text.text.contains("[CITTÀ_1]"),
        "accented label must survive the WinAnsi round trip, got: {}",
        text.text
    );
}

#[test]
fn unencodable_overlay_label_fails_before_any_mutation() {
    use open_redact_pdf::RedactionMode;

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let before = document
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    let err = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 70.0,
                y: 695.0,
                width: 95.0,
                height: 30.0,
                label: None,
            }],
            mode: Some(RedactionMode::Redact),
            overlay_text: Some("機密".to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect_err("non WinAnsi label must be rejected");
    assert!(err.to_string().contains("WinAnsiEncoding"));
    let after = document
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert_eq!(
        before, after,
        "a rejected plan must not mutate the document"
    );
}

fn labeled_rect(x: f64, y: f64, w: f64, h: f64, label: &str) -> RedactionTarget {
    RedactionTarget::Rect {
        page_index: 0,
        x,
        y,
        width: w,
        height: h,
        label: Some(label.to_string()),
    }
}

fn label_plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    use open_redact_pdf::{FillColor, RedactionMode};
    RedactionPlan {
        targets,
        mode: Some(RedactionMode::Redact),
        fill_color: Some(FillColor { r: 0, g: 0, b: 0 }),
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

#[test]
fn distinct_labels_stamp_in_a_single_pass() {
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(label_plan(vec![
            labeled_rect(70.0, 695.0, 95.0, 30.0, "[NOME_1]"),
            labeled_rect(70.0, 660.0, 95.0, 25.0, "[NOME_2]"),
        ]))
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 2);
    assert!(report.overlay_labels_clipped.is_empty());

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(text.contains("[NOME_1]"), "got: {text}");
    assert!(text.contains("[NOME_2]"), "got: {text}");
}

#[test]
fn ten_adjacent_labels_survive_a_single_pass_intact() {
    // Regression for the label corruption seen when distinct labels
    // required one save and reopen cycle per label: adjacent word-sized
    // boxes with 14pt leading, all labeled in one plan.
    let mut targets = Vec::new();
    for i in 0..10 {
        let y = 700.0 - (i as f64) * 14.0;
        targets.push(labeled_rect(
            72.0,
            y,
            60.0,
            12.0,
            &format!("[FULLNAME_{}]", i + 1),
        ));
    }
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(label_plan(targets))
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 10);
    assert!(
        report.overlay_labels_clipped.is_empty(),
        "word-sized boxes must fit their labels, got: {:?}",
        report.overlay_labels_clipped
    );

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    for i in 1..=10 {
        let label = format!("[FULLNAME_{i}]");
        assert!(text.contains(&label), "missing {label} in: {text}");
    }
}

#[test]
fn oversized_label_is_clipped_and_reported_but_still_extractable() {
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(label_plan(vec![labeled_rect(
            72.0,
            700.0,
            20.0,
            10.0,
            "[VERYLONGPLACEHOLDER_123]",
        )]))
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 1);
    assert_eq!(report.overlay_labels_clipped.len(), 1);
    assert_eq!(report.overlay_labels_clipped[0].page_index, 0);
    assert_eq!(report.overlay_labels_clipped[0].target_index, 0);

    // Clipping is visual only: the text layer carries the full label, so
    // the reversible dictionary round trip still works.
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(text.contains("[VERYLONGPLACEHOLDER_123]"), "got: {text}");
}

#[test]
fn label_too_tall_for_a_short_target_is_reported_clipped() {
    // The box is wide enough for any label but only 3pt tall, so the 4pt
    // floor overflows it vertically and the clip rect truncates the
    // glyphs. Vertical non-fit must be reported just like horizontal.
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(label_plan(vec![labeled_rect(
            72.0, 700.0, 200.0, 3.0, "[NOME_1]",
        )]))
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 1);
    assert_eq!(
        report.overlay_labels_clipped.len(),
        1,
        "a label taller than its target must be reported, got: {:?}",
        report.overlay_labels_clipped
    );
    assert_eq!(report.overlay_labels_clipped[0].page_index, 0);
    assert_eq!(report.overlay_labels_clipped[0].target_index, 0);

    // Clipping stays visual only: the full label is still in the text layer.
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(text.contains("[NOME_1]"), "got: {text}");
}

#[test]
fn a_rotated_search_match_gives_its_label_the_whole_line_to_fit_in() {
    // Labels are stamped in the orientation of one concrete target quad,
    // so what the coalescer hands back decides what a label has to fit
    // into. Fourteen per-glyph boxes gave the label a 14.4 x 10.8 frame
    // and it was reported clipped; the single rotated quad gives it the
    // line's own 52.02 x 14.4 frame, running up the page, and it fits.
    let mut document =
        PdfDocument::open(&fixture("rotated-text.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let report = document
        .apply_redactions(label_plan(vec![RedactionTarget::QuadGroup {
            page_index: 0,
            quads: matches[0]
                .quads
                .iter()
                .map(|quad| quad.points)
                .collect::<Vec<_>>(),
            label: Some("[NOME_1]".to_string()),
        }]))
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 1);
    assert_eq!(
        report.overlay_labels_clipped,
        vec![],
        "the coalesced rotated quad must be big enough for its label"
    );

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(text.contains("[NOME_1]"), "got: {text}");
    assert!(!text.contains("Secret"), "got: {text}");
}

#[test]
fn label_is_wrapped_in_a_clip_matching_its_concrete_quad() {
    // The counters and the extracted text are both blind to the clip
    // block, so pin the emitted structure: every label must be painted
    // inside its own `q ... m/l/h W n ... Q` clipped to the actual target
    // quad, never a bounding rectangle that can include unredacted space.
    use pdf_objects::{PdfObject, decode_stream};

    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    document
        .apply_redactions(label_plan(vec![labeled_rect(
            72.0,
            700.0,
            20.0,
            10.0,
            "[VERYLONGPLACEHOLDER_123]",
        )]))
        .expect("apply should succeed");
    let saved = document.save().expect("save should succeed");

    let parsed = parse_pdf(&saved).expect("saved pdf should reopen");
    let content_ref = parsed.pages[0]
        .content_refs
        .first()
        .expect("page should have a content stream");
    let stream = match parsed
        .file
        .get_object(*content_ref)
        .expect("content object")
    {
        PdfObject::Stream(stream) => stream,
        _ => panic!("Contents should be a stream"),
    };
    let decoded = decode_stream(stream).expect("content should decode");
    let text = String::from_utf8_lossy(&decoded);

    // (a) the concrete target quad is installed as a clipping path, inside
    // a `q`, before the label's own text object.
    let clip_path = "72 700 m\n92 700 l\n92 710 l\n72 710 l\nh\nW n";
    let clip_at = text
        .find(clip_path)
        .unwrap_or_else(|| panic!("clip path for the target quad is missing in: {text}"));
    assert!(
        text[..clip_at].ends_with("q\n"),
        "the clip must open its own graphics state, got: {:?}",
        &text[clip_at.saturating_sub(20)..clip_at]
    );
    let after_clip = &text[clip_at..];
    let w_n_at = after_clip
        .find("W n")
        .unwrap_or_else(|| panic!("quad is never turned into a clipping path in: {text}"));
    let bt_at = after_clip
        .find("BT")
        .unwrap_or_else(|| panic!("label text object is missing in: {text}"));
    let label_at = after_clip
        .find("([VERYLONGPLACEHOLDER_123]) Tj")
        .unwrap_or_else(|| panic!("label show operator is missing in: {text}"));
    assert!(
        w_n_at < bt_at && bt_at < label_at,
        "expected quad -> `W n` -> `BT` -> label, got offsets {w_n_at}/{bt_at}/{label_at}"
    );

    // (b) every `q` in the stream is matched by a `Q`, counted as whole
    // operator tokens so operands and string contents cannot skew it.
    let opens = text
        .split_whitespace()
        .filter(|token| *token == "q")
        .count();
    let closes = text
        .split_whitespace()
        .filter(|token| *token == "Q")
        .count();
    assert_eq!(
        opens, closes,
        "unbalanced graphics state in the emitted stream: {text}"
    );
    assert!(
        opens >= 2,
        "expected the page wrap plus the overlay's own q"
    );
}

#[test]
fn plan_overlay_text_is_the_fallback_for_unlabeled_targets() {
    use open_redact_pdf::{FillColor, RedactionMode};
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![
                labeled_rect(70.0, 695.0, 95.0, 30.0, "[NOME_1]"),
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 70.0,
                    y: 660.0,
                    width: 95.0,
                    height: 25.0,
                    label: None,
                },
            ],
            mode: Some(RedactionMode::Redact),
            fill_color: Some(FillColor { r: 0, g: 0, b: 0 }),
            overlay_text: Some("REDACTED".to_string()),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("apply should succeed");
    assert_eq!(report.overlay_labels_applied, 2);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let text = reopened
        .extract_text(0)
        .expect("extraction should succeed")
        .text;
    assert!(text.contains("[NOME_1]"), "got: {text}");
    assert!(text.contains("REDACTED"), "got: {text}");
}

#[test]
fn encoding_differences_array_resolves_glyph_names() {
    // /Encoding is a dict with /BaseEncoding /WinAnsiEncoding and a
    // /Differences array that remaps byte 0x40 to /AE (Æ) and 0x7B to /fi
    // (the fi ligature). Text extraction must resolve both glyph names
    // through the AGL subset instead of falling back to U+FFFD.
    let document = PdfDocument::open(&fixture("encoding-differences.pdf"))
        .expect("encoding-differences fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains('Æ'),
        "/AE glyph name should resolve to Æ, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains('\u{FB01}'),
        "/fi glyph name should resolve to U+FB01 (ﬁ), got: {}",
        extracted.text
    );
    assert!(
        !extracted.text.contains('\u{FFFD}'),
        "no replacement character should appear, got: {}",
        extracted.text
    );
    // Characters that are NOT in Differences still decode via the base WinAnsi
    // table — the space byte 0x20 remains a space, and the ASCII word stays
    // intact.
    assert!(extracted.text.contains("nice"));
}

#[test]
fn type1c_builtin_encoding_decodes_a_font_dictionary_with_no_encoding() {
    // The font dictionary carries no /Encoding and no /ToUnicode, so PDF
    // 32000-1 § 9.6.6.2 makes the embedded font program's own encoding the
    // base encoding. That program is a bare CFF (/FontFile3, /Subtype
    // /Type1C) whose built-in Encoding maps 0xE0/0xE4/0xE9/0xFC to
    // agrave/adieresis/eacute/udieresis. Without reading it every one of
    // those bytes decodes to U+FFFD.
    let document = PdfDocument::open(&fixture("cff-builtin-encoding.pdf"))
        .expect("cff-builtin-encoding fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert_eq!(
        extracted.text, "A\u{E0}\u{E4}\u{E9}\u{FC}B",
        "built-in encoding should decode every code the CFF assigns"
    );
    assert!(
        !extracted.text.contains('\u{FFFD}'),
        "no replacement character should appear, got: {}",
        extracted.text
    );
}

#[test]
fn an_explicitly_named_encoding_beats_the_font_programs_builtin_one() {
    // The same embedded Type1C program as cff-builtin-encoding.pdf, but the
    // dictionary names /MacRomanEncoding. PDF 32000-1 § 9.6.6.2 only falls
    // back to the program's built-in encoding when the dictionary names
    // nothing, so the built-in table must not be consulted here at all: the
    // four high codes decode through Mac Roman (0xE0 = U+2021, 0xE4 =
    // U+2030, 0xE9 = U+00C8, 0xFC = U+00B8), not as agrave/adieresis/
    // eacute/udieresis. Poppler reads this fixture the same way.
    let document = PdfDocument::open(&fixture("cff-explicit-encoding-wins.pdf"))
        .expect("cff-explicit-encoding-wins fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert_eq!(
        extracted.text, "A\u{2021}\u{2030}\u{C8}\u{B8}B",
        "the named base encoding must win over the font program's built-in one"
    );
    assert!(
        !extracted.text.contains('\u{E0}'),
        "the built-in encoding's agrave must not leak through a named encoding"
    );
}

#[test]
fn a_truncated_font_program_degrades_to_replacement_characters() {
    // Same dictionary as cff-builtin-encoding.pdf, but the /FontFile3 stream
    // is cut off after the top-level INDEXes so every table offset in its Top
    // DICT points past the end of the buffer. An unreadable program must not
    // error the page and must not be guessed at: decoding falls back to the
    // identity path, where the four high codes have no source and U+FFFD is
    // the honest marker.
    let document = PdfDocument::open(&fixture("cff-truncated-program.pdf"))
        .expect("cff-truncated-program fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("a malformed font program must not fail the page");
    assert_eq!(
        extracted.text, "A\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}B",
        "ASCII still decodes; the high codes degrade rather than being guessed"
    );
}

#[test]
fn vector_v_and_y_curve_segments_are_included_in_path_bounds() {
    // The fixture draws a filled curved shape built from v and y Bezier
    // shorthands directly under "Curve Secret". A search-driven redaction
    // that hits the text must also neutralize the underlying path.
    let mut document =
        PdfDocument::open(&fixture("vector-vy-curves.pdf")).expect("vector-vy fixture should open");
    let matches = document
        .search_text(0, "Curve Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);
    assert!(
        report.path_paints_removed > 0,
        "v/y curve segments should be included in path bounds so the fill is neutralized"
    );

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let raw = String::from_utf8_lossy(&saved);
    assert!(!raw.contains("Curve Secret"));
    let _ = reopened; // ensure save round-trips cleanly
}

#[test]
fn form_xobject_text_is_extracted_and_searchable() {
    let document = PdfDocument::open(&fixture("form-xobject-text.pdf"))
        .expect("form-xobject fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Page Outer"),
        "outer page text should still be extracted, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("Form Inner Secret"),
        "Form XObject text should be extracted, got: {}",
        extracted.text
    );

    // Search should locate the Form XObject text and produce a valid quad.
    let matches = document
        .search_text(0, "Form Inner Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    assert!(!matches[0].quads.is_empty());

    // The quad should land inside the page bounds (612 x 792). The Form's
    // Matrix translates content by +100 in y, and the page content stream
    // places the Form origin at (72, 400), so the glyphs sit near y=500.
    let bbox = matches[0].quads[0].bounding_rect();
    assert!(
        bbox.x >= 0.0 && bbox.max_x() <= 612.0 && bbox.y >= 0.0 && bbox.max_y() <= 792.0,
        "quad should be within page bounds, got bbox: {:?}",
        bbox
    );
}

#[test]
fn form_xobject_does_not_block_redaction_when_target_is_on_page_content() {
    // Redacting the outer page text must succeed even though the page also
    // invokes a Form XObject — the Form does not overlap the target so the
    // engine should leave the Do alone and proceed with the rewrite.
    let mut document = PdfDocument::open(&fixture("form-xobject-text.pdf"))
        .expect("form-xobject fixture should open");
    let matches = document
        .search_text(0, "Page Outer")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction of outer text should succeed even with a Form present");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("Page Outer"));
    assert!(
        extracted_after.text.contains("Form Inner Secret"),
        "Form XObject content should remain untouched since it did not intersect the target"
    );
}

#[test]
fn nested_form_xobject_redaction_recurses_into_inner_forms() {
    // form-xobject-nested.pdf is three layers deep: page → FmOuter → FmInner.
    // The targeted text "Nested Secret" lives in FmInner. The engine must
    // walk through both Forms, rewrite the inner Form's content, then
    // repoint the outer Form's own Resources.XObject at the redacted
    // inner copy.
    let mut document = PdfDocument::open(&fixture("form-xobject-nested.pdf"))
        .expect("nested form fixture should open");
    let extracted_before = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(extracted_before.text.contains("Nested Secret"));
    assert!(extracted_before.text.contains("Middle Layer"));
    assert!(extracted_before.text.contains("Page Outer"));

    let matches = document
        .search_text(0, "Nested Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("nested Form redaction should succeed");
    assert!(report.text_glyphs_removed > 0);
    assert!(report.form_xobjects_rewritten >= 1);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(
        !extracted_after.text.contains("Nested Secret"),
        "inner-Form text should be gone after save, got: {}",
        extracted_after.text
    );
    assert!(
        extracted_after.text.contains("Page Outer"),
        "outermost text should survive"
    );
    assert!(
        extracted_after.text.contains("Middle Layer"),
        "middle Form text should survive (it was not targeted)"
    );
}

#[test]
fn form_xobject_redaction_rewrites_the_form_content_stream() {
    // The Form XObject in this fixture carries "Form Inner Secret".
    // Redacting that string now succeeds: the engine allocates a per-page
    // copy of the Form, rewrites its content stream to strip the targeted
    // glyphs, and updates the page's Resources.XObject to point at the
    // copy. The page text "Page Outer" (which lives in the page's own
    // content stream) must survive untouched.
    let mut document = PdfDocument::open(&fixture("form-xobject-text.pdf"))
        .expect("form-xobject fixture should open");
    let matches = document
        .search_text(0, "Form Inner Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction inside a Form XObject should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(
        !extracted.text.contains("Form Inner Secret"),
        "Form-interior text should be gone after save, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("Page Outer"),
        "outer page text should remain untouched, got: {}",
        extracted.text
    );
}

#[test]
fn winansi_encoded_simple_font_decodes_non_ascii_bytes() {
    let mut document =
        PdfDocument::open(&fixture("winansi-font.pdf")).expect("winansi fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("CaffÉ"),
        "É byte (0xC9) should decode under WinAnsi, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("50°"),
        "° byte should decode under WinAnsi, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("€"),
        "€ byte (0x80) should decode under WinAnsi, got: {}",
        extracted.text
    );
    assert!(
        extracted.text.contains("l’anno"),
        "’ byte (0x92) should decode to U+2019, got: {}",
        extracted.text
    );
    assert!(
        !extracted.text.contains('\u{FFFD}'),
        "no replacement characters should appear, got: {}",
        extracted.text
    );

    // Search + redact should still work end-to-end on the decoded text.
    let matches = document
        .search_text(0, "50°")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("50°"));
    assert!(extracted_after.text.contains("CaffÉ"));
}

#[test]
fn xref_stream_and_object_stream_fixture_is_parseable_and_redactable() {
    let mut document = PdfDocument::open(&fixture("xref-object-stream.pdf"))
        .expect("xref+ObjStm fixture should open");
    assert_eq!(document.page_count(), 1);

    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed on an ObjStm-backed page tree");
    assert!(
        extracted.text.contains("OBJSTM Secret"),
        "should extract text whose Page dictionary lives inside an ObjStm, got: {}",
        extracted.text
    );
    assert!(extracted.text.contains("Beta Gamma"));

    let matches = document
        .search_text(0, "OBJSTM Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed on an ObjStm-backed page tree");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("OBJSTM Secret"));
    assert!(extracted_after.text.contains("Beta Gamma"));

    // The saved output mirrors the input shape: xref stream + ObjStm
    // compression of eligible structural objects, NOT a classic xref
    // table. The redacted content stream must not survive in the raw
    // bytes (the writer rebuilds ObjStms from the post-redaction object
    // map; the original ObjStm container is dropped at parse time).
    let raw = String::from_utf8_lossy(&saved);
    assert!(
        !raw.contains("OBJSTM Secret"),
        "original content stream survived in saved PDF"
    );
    assert!(
        contains_subslice(&saved, b"/Type /XRef"),
        "modern-input PDF must round-trip with an xref stream"
    );
    assert!(
        contains_subslice(&saved, b"/Type /ObjStm"),
        "modern-input PDF should pack eligible objects into a fresh ObjStm"
    );
    assert!(
        !contains_subslice(&saved, b"\nxref\n"),
        "saved bytes should not contain a classic xref keyword"
    );
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn xref_stream_input_without_objstm_round_trips_as_xref_stream() {
    // Input is xref-stream-shaped but has no compressed (ObjStm) members.
    // The writer must mirror the input's xref-stream shape on save.
    // Because every object is compressible (gen=0, non-stream values),
    // the writer is also expected to pack them into a fresh ObjStm.
    let document = PdfDocument::open(&fixture("xref-stream-no-objstm.pdf"))
        .expect("xref-stream fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(extracted.text.contains("Plain XRef Stream"));

    let saved = document.save().expect("save should succeed");
    assert!(
        contains_subslice(&saved, b"/Type /XRef"),
        "xref-stream-shaped input must save as xref stream"
    );
    assert!(
        !contains_subslice(&saved, b"\nxref\n"),
        "saved bytes should not contain a classic xref keyword"
    );

    let reopened = PdfDocument::open(&saved).expect("saved xref-stream PDF should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(extracted_after.text.contains("Plain XRef Stream"));
}

#[test]
fn classic_xref_input_saves_as_classic_xref() {
    // Round-trip a classic-xref fixture and confirm the writer keeps
    // emitting a classic xref table (no regression introduced by the
    // new modern-shape path).
    let document =
        PdfDocument::open(&fixture("simple-text.pdf")).expect("classic fixture should open");
    let saved = document.save().expect("save should succeed");
    assert!(
        contains_subslice(&saved, b"\nxref\n"),
        "classic-input PDF must continue saving as a classic xref table"
    );
    assert!(
        !contains_subslice(&saved, b"/Type /XRef"),
        "classic-input PDF must not emit an xref stream"
    );
    let reopened = PdfDocument::open(&saved).expect("saved classic PDF should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(extracted_after.text.contains("Secret Alpha"));
}

#[test]
fn nested_cm_operators_produce_page_space_quads() {
    let mut document =
        PdfDocument::open(&fixture("nested-cm.pdf")).expect("nested-cm fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Nested CM Secret"),
        "should extract text from inner cm block, got: {}",
        extracted.text
    );
    assert!(extracted.text.contains("Outer Text"));

    // Search-derived quads must be within page bounds (612x792)
    let matches = document
        .search_text(0, "Nested CM")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    for quad in &matches[0].quads {
        let bbox = quad.bounding_rect();
        assert!(
            bbox.x >= -1.0 && bbox.max_x() <= 613.0 && bbox.y >= -1.0 && bbox.max_y() <= 793.0,
            "quad should be within page bounds, got bbox: {:?}",
            bbox
        );
    }

    // Quads should also drive a successful redaction
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(!extracted_after.text.contains("Nested CM"));
    assert!(extracted_after.text.contains("Outer Text"));
}

#[test]
fn standard_encoded_simple_font_decodes_quoteright_and_quoteleft() {
    // The fixture encodes the byte sequence `D o n 0x27 t 0x60 e`. Under
    // Adobe StandardEncoding 0x27 is `quoteright` = U+2019 and 0x60 is
    // `quoteleft` = U+2018, so the extracted text should be
    // "Don\u{2019}t\u{2018}e" rather than "Don't`e" that Identity /
    // WinAnsi decoders would produce.
    let document =
        PdfDocument::open(&fixture("standard-encoding.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Don\u{2019}t\u{2018}e"),
        "StandardEncoding 0x27/0x60 should decode to curly quotes: got {:?}",
        extracted.text
    );
}

#[test]
fn mac_roman_encoded_simple_font_decodes_mac_specific_bytes() {
    // The fixture encodes `Hello "World"` where the outer quotes are
    // Mac Roman bytes 0xD2 (U+201C) and 0xD3 (U+201D). Under WinAnsi
    // these bytes would decode to different glyphs (or U+FFFD), so a
    // correct MacRoman path is the only way the expected Unicode comes
    // out.
    let document =
        PdfDocument::open(&fixture("mac-roman-encoding.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Hello \u{201C}World\u{201D}"),
        "MacRoman bytes 0xD2/0xD3 should decode to curly double quotes: got {:?}",
        extracted.text
    );

    // Also verify redaction: search for "World" and confirm the match
    // covers only the World glyphs (not the curly quotes or "Hello"),
    // then redact and reopen.
    let mut document =
        PdfDocument::open(&fixture("mac-roman-encoding.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "World")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("MacRoman redaction should succeed");
    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let after = reopened.extract_text(0).expect("reopen extraction");
    assert!(!after.text.contains("World"));
    assert!(after.text.contains("Hello"));
}

#[test]
fn ultra_dense_rows_one_pt_apart_are_probed() {
    // Rows sit only 1pt apart at 8pt Helvetica. Previously the line
    // grouper's y-tolerance used `> 1.0pt` so a 1pt gap merged — the
    // later row's trailing glyphs drifted into the earlier row once
    // their x passed the earlier row's last-glyph watermark. The `>=`
    // boundary keeps exactly-1pt-apart rows on their own lines.
    let document =
        PdfDocument::open(&fixture("ultra-dense-layout.pdf")).expect("fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(extracted.text.contains("Row Alpha 1000"));
    assert!(extracted.text.contains("Row Beta 2000"));
    assert!(extracted.text.contains("Row Gamma 3000"));

    for needle in ["1000", "2000", "3000"] {
        let matches = document
            .search_text(0, needle)
            .expect("search should succeed");
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one match for {needle}, got {:?}",
            matches
        );
    }
}

#[test]
fn multi_row_match_quads_coalesce_without_panicking() {
    // Match quad coalescing used to sort with a comparator that compared by
    // x for rects within 1.5pt of each other in y and by y otherwise. That
    // rule is not transitive: on this fixture the rows sit 1pt apart, so a
    // chain of rects can each be "same row" as its neighbour while the ends
    // are two rows apart. The sort implementation detects the broken order
    // and aborts the process, which took down every caller of search_text.
    // Row membership is now a sort key, so the order is total by
    // construction.
    let document =
        PdfDocument::open(&fixture("ultra-dense-layout.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "Alpha 1000 Row Beta 2000 Row Gamma")
        .expect("search should succeed");
    assert_eq!(
        matches.len(),
        1,
        "a query spanning three 1pt-apart rows should still match once, got {matches:?}"
    );
    for quad in &matches[0].quads {
        for point in quad.points {
            assert!(
                point.x.is_finite() && point.y.is_finite(),
                "quad points must be finite, got {point:?}"
            );
        }
    }

    // Grouping by visual line is also what stops a cross-row match from
    // coming back as one box spanning every row it touches. The three
    // rows are emitted top to bottom, and each row's quad starts where
    // that row's *matched* text starts: row 1 at x 90.224, where "Alpha"
    // begins, not at x 72.0 where the unmatched "Row " prefix sits. 8pt
    // Helvetica without /Widths, by the AFM:
    //   "Row "       722 556 722 278           = 2278, 18.224pt
    //   "Alpha 1000" 667 222 3 x 556 278 4 x 556 = 5059, 40.472pt
    //   "Row Beta 2000"  2278 2057 278 4 x 556 = 6837, 54.696pt
    //   "Row Gamma"  2278 778 556 833 833 556  = 5834, 46.672pt
    assert_eq!(
        matches[0].quads.len(),
        3,
        "one quad per row, got {:?}",
        matches[0].quads
    );
    for (index, (min_x, min_y, max_x, max_y)) in [
        (90.224, 699.04, 130.696, 705.44),
        (72.0, 698.04, 126.696, 704.44),
        (72.0, 697.04, 118.672, 703.44),
    ]
    .into_iter()
    .enumerate()
    {
        assert_quad_corners(
            matches[0].quads[index],
            [
                (min_x, min_y),
                (max_x, min_y),
                (max_x, max_y),
                (min_x, max_y),
            ],
            &format!("ultra-dense row {index}"),
        );
    }
}

#[test]
fn line_end_hyphens_and_dashes_join_in_the_search_index() {
    // hyphen-join.pdf is flowing prose whose line breaks carry each shape
    // the search index joins, and one it must leave alone. Extraction
    // stays faithful to the printed page, so every mark is still in the
    // extracted text; only the index reads across the break.
    let document = PdfDocument::open(&fixture("hyphen-join.pdf")).expect("fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(
        extracted.text.contains("Over-\nflow"),
        "extraction must keep the hyphen and the line break: {:?}",
        extracted.text
    );
    assert!(
        extracted.text.contains("so\u{00AD}ft"),
        "extraction must keep the soft hyphen the index skips: {:?}",
        extracted.text
    );

    // A word-internal hyphen before a line break joins both halves and
    // emits no space between them.
    let matches = document
        .search_text(0, "overflow")
        .expect("search should succeed");
    assert_eq!(
        matches.len(),
        1,
        "a hyphenated word should match once, got {matches:?}"
    );
    assert_eq!(
        matches[0].text, "Overflow",
        "the match text drops the join marks and keeps the page's case"
    );
    assert_eq!(
        matches[0].quads.len(),
        2,
        "one quad per line the match crosses, got {:?}",
        matches[0].quads
    );

    // A dash that ends a line after a space is elided, not joined: the
    // word break survives, so the two halves stay two words.
    let spaced = document
        .search_text(0, "Cantabile Andante")
        .expect("search should succeed");
    assert_eq!(
        spaced.len(),
        1,
        "a spaced line-end dash should be elided, got {spaced:?}"
    );
    assert_eq!(spaced[0].text, "Cantabile Andante");
    assert_eq!(spaced[0].quads.len(), 2);

    // The other side of that rule, pinned deliberately: an elided dash is
    // gone from the index, so a query that spells it out no longer
    // matches, and a line whose only content is a dash cannot be found at
    // all. A caller writes the query the way the words read, without the
    // dash the line break carried. Poppler drops the same dash, so this
    // is the shape of the page both readers agree on, not a defect.
    assert!(
        document
            .search_text(0, "Cantabile - Andante")
            .expect("search should succeed")
            .is_empty(),
        "an elided dash cannot be searched for"
    );

    // The same spaced dash in the middle of a line is a real dash and
    // must never be elided.
    assert!(
        document
            .search_text(0, "alpha beta")
            .expect("search should succeed")
            .is_empty(),
        "a mid-line spaced dash must not be elided"
    );
    assert_eq!(
        document
            .search_text(0, "alpha - beta")
            .expect("search should succeed")
            .len(),
        1,
        "the mid-line pair is still on the page"
    );

    // A soft hyphen is invisible by definition, so it is skipped wherever
    // it sits, mid-line and at the end of a line alike.
    let soft = document
        .search_text(0, "soft")
        .expect("search should succeed");
    assert_eq!(soft.len(), 1, "a soft hyphen should join, got {soft:?}");
    assert_eq!(soft[0].text, "soft");
    assert_eq!(
        soft[0].quads.len(),
        1,
        "one line, so one quad, got {:?}",
        soft[0].quads
    );

    let split = document
        .search_text(0, "redaction")
        .expect("search should succeed");
    assert_eq!(
        split.len(),
        1,
        "a soft hyphen at a line end should join, got {split:?}"
    );
    assert_eq!(split[0].text, "Redaction");
    assert_eq!(split[0].quads.len(), 2);
}

#[test]
fn a_joined_match_covers_the_hyphen_it_read_through() {
    // Recovery walks the contiguous display range the match spans, so the
    // hyphen the index skipped is still inside it and still contributes
    // its quad. Every code in hyphen-join.pdf is 600/1000 em, so at 12pt
    // each advances 7.2pt: "Over-" starts 58 characters into the first
    // line at x = 72 + 58 * 7.2 = 489.6 and its five glyphs reach 525.6.
    // Ending at 518.4 would mean the dash was dropped from the geometry
    // and a redaction built on this match would leave it on the page.
    let document = PdfDocument::open(&fixture("hyphen-join.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "overflow")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    assert_quad_corners(
        matches[0].quads[0],
        [
            (489.6, 698.56),
            (525.6, 698.56),
            (525.6, 708.16),
            (489.6, 708.16),
        ],
        "the first line of a joined match",
    );
    // The second line contributes only the four glyphs of "flow", from
    // the left margin to 72 + 4 * 7.2, and the line break itself carries
    // no glyph at all.
    assert_quad_corners(
        matches[0].quads[1],
        [
            (72.0, 668.56),
            (100.8, 668.56),
            (100.8, 678.16),
            (72.0, 678.16),
        ],
        "the second line of a joined match",
    );
}

#[test]
fn a_match_text_reads_as_one_line_even_where_nothing_joined() {
    // Rebuilding a match's text from the characters the index emitted
    // collapses whitespace for every match, not only the joined ones, so
    // a plain match across a line break no longer hands a caller a raw
    // '\n' in a field that is rendered inline. dense-layout.pdf carries
    // no dash and no soft hyphen: its rows read "Account A 1111" down to
    // "Account D 4444", and this query crosses the break between the
    // first two.
    let document = PdfDocument::open(&fixture("dense-layout.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "1111 Account B")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
    assert_eq!(
        matches[0].text, "1111 Account B",
        "the line break should read as the single space the query has"
    );
    assert_eq!(matches[0].quads.len(), 2, "one quad per row");
}

#[test]
fn dense_layout_rows_are_not_merged_into_one_line() {
    // The fixture stacks four rows only 2pt apart in y at 6pt Helvetica,
    // the kind of layout that previously tripped up `line_height × 0.3`
    // tolerance heuristics. Extraction should yield four distinct matches
    // for "Account" and each account number's surrounding row text should
    // stay on its own visual line so search and quad derivation don't
    // confuse adjacent rows.
    let document = PdfDocument::open(&fixture("dense-layout.pdf")).expect("fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(extracted.text.contains("Account A 1111"));
    assert!(extracted.text.contains("Account B 2222"));
    assert!(extracted.text.contains("Account C 3333"));
    assert!(extracted.text.contains("Account D 4444"));

    let matches = document
        .search_text(0, "Account")
        .expect("search should succeed");
    assert_eq!(
        matches.len(),
        4,
        "each row's Account label should be its own match"
    );

    // Each match's quad should stay within a single row — height of a
    // single 6pt line (≈ 4.8pt), not span two rows (≈ 6.8pt+). If the
    // line grouper collapses two rows into one the resulting match quad
    // would straddle both rows and be noticeably taller.
    for m in &matches {
        let rect = m
            .quads
            .first()
            .expect("each match should have a quad")
            .bounding_rect();
        // A single 6pt row has glyph-height ~5.5pt from the ascent/descent
        // heuristic. Two merged rows sitting 2pt apart would produce a
        // match quad of ~7.5pt or more — guard against that boundary.
        assert!(
            rect.height < 7.0,
            "match should be confined to a single row: got height {} for {:?}",
            rect.height,
            m
        );
    }
}

#[test]
fn sub_pt_dense_rows_split_into_separate_lines() {
    // Three rows of 6pt Helvetica only 0.5pt apart in y. The previous
    // line grouper capped y-tolerance at 1.0pt and merged all three rows
    // into a single visual line; the proportional `height_ref * 0.10`
    // tolerance (0.48pt at 6pt) keeps each row separate.
    let document =
        PdfDocument::open(&fixture("sub-pt-dense-layout.pdf")).expect("fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(extracted.text.contains("Row A 111"));
    assert!(extracted.text.contains("Row B 222"));
    assert!(extracted.text.contains("Row C 333"));

    for needle in ["111", "222", "333"] {
        let matches = document
            .search_text(0, needle)
            .expect("search should succeed");
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one match for {needle}, got {:?}",
            matches
        );
        let rect = matches[0]
            .quads
            .first()
            .expect("each match should have a quad")
            .bounding_rect();
        assert!(
            rect.height < 6.0,
            "match quad for {needle} must fit within one 6pt row, got height {}",
            rect.height
        );
    }
}

#[test]
fn bx_ex_compat_section_lets_redaction_proceed() {
    let mut document =
        PdfDocument::open(&fixture("bx-ex-compat.pdf")).expect("fixture should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(extracted.text.contains("Redact compat sample"));
    assert!(extracted.text.contains("Keep alpha"));

    // The fixture's content stream carries an unrecognized `sh` operator
    // inside a BX/EX section. Without the compatibility-section pass-through
    // the engine would refuse to redact; with it, the redaction succeeds and
    // the recognized text glyphs are still removed cleanly.
    let matches = document
        .search_text(0, "compat")
        .expect("search should succeed");
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed inside BX/EX fixture");

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let after = reopened.extract_text(0).expect("reopen extraction");
    assert!(!after.text.contains("compat"));
    assert!(after.text.contains("Keep alpha"));
}

#[test]
fn apply_redactions_invalidates_cached_page_text() {
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("fixture should open");

    // Warm the per-page text cache.
    let before = document.extract_text(0).expect("extraction should succeed");
    assert!(before.text.contains("Secret Alpha"));

    // Redact the "Secret" glyph run in place.
    let matches = document
        .search_text(0, "Secret Alpha")
        .expect("search should succeed");
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");

    // The cache must have been cleared — a second extraction reflects
    // the post-redaction content stream.
    let after = document
        .extract_text(0)
        .expect("post-redaction extraction should succeed");
    assert!(
        !after.text.contains("Secret Alpha"),
        "cache should be invalidated after apply_redactions, got: {:?}",
        after.text
    );
    assert!(after.text.contains("Beta Gamma"));
}

#[test]
fn run_length_compressed_content_stream_is_readable_and_redactable() {
    let document =
        PdfDocument::open(&fixture("run-length-content.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Redact RLE sample"),
        "RunLength stream text should extract: got {:?}",
        extracted.text
    );
    assert!(extracted.text.contains("Keep alpha"));

    let mut document =
        PdfDocument::open(&fixture("run-length-content.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "RLE")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("RunLength-stream redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(
        !extracted_after.text.contains("RLE"),
        "RLE glyphs should be removed after redaction: got {:?}",
        extracted_after.text
    );
    assert!(extracted_after.text.contains("Keep alpha"));
}

#[test]
fn lzw_compressed_content_stream_is_readable_and_redactable() {
    let document = PdfDocument::open(&fixture("lzw-content.pdf")).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(
        extracted.text.contains("Redact LZW sample"),
        "LZW stream text should extract: got {:?}",
        extracted.text
    );
    assert!(extracted.text.contains("Keep alpha"));

    let mut document = PdfDocument::open(&fixture("lzw-content.pdf")).expect("fixture should open");
    let matches = document
        .search_text(0, "LZW")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    let quads = matches[0]
        .quads
        .iter()
        .map(|quad| quad.points)
        .collect::<Vec<_>>();
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("LZW-stream redaction should succeed");
    assert!(report.text_glyphs_removed > 0);

    let saved = document.save().expect("save should succeed");
    let reopened = PdfDocument::open(&saved).expect("saved pdf should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");
    assert!(
        !extracted_after.text.contains("LZW"),
        "LZW glyphs should be removed after redaction: got {:?}",
        extracted_after.text
    );
    assert!(extracted_after.text.contains("Keep alpha"));
}

// ---------------------------------------------------------------------
// Partial Image XObject rewriting tests.
//
// Each test builds an Image XObject in-code (Flate-compressed RGB, raw
// or DCT-encoded JPEG), assembles a minimal PDF that draws the image
// at known page-space coordinates, applies a redaction target covering
// part of the image, then inspects the saved bytes.
// ---------------------------------------------------------------------

fn build_partial_image_flate_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    // 32x32 RGB gradient: each pixel's R, G, B is its (x, y, x^y) value.
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push((x as u8) ^ (y as u8));
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();

    // Image is drawn at user-space (72, 600)..(232, 760) via cm 160 0 0 160 72 600.
    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n"
            .to_string();

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn build_partial_image_named_cs_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    // Same gradient and placement as build_partial_image_flate_pdf, but the
    // image names its colour space through the page resources
    // (/ColorSpace /CS0 with /CS0 aliasing /DeviceRGB) instead of naming a
    // device space directly.
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push((x as u8) ^ (y as u8));
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();

    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n"
            .to_string();

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> \
          /ColorSpace << /CS0 /DeviceRGB >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /CS0 /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn build_partial_image_decode_inverted_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    // Same gradient and placement as build_partial_image_flate_pdf, but
    // every stored byte is inverted and the image carries a /Decode that
    // inverts each component back. The rendered appearance is identical
    // to the plain fixture, so a mask that ignores /Decode paints white
    // where it promised black.
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push(!((x * 8) as u8));
            raw.push(!((y * 8) as u8));
            raw.push(!((x as u8) ^ (y as u8)));
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();

    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n"
            .to_string();

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Decode [1 0 1 0 1 0] \
         /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn build_form_image_pdf() -> Vec<u8> {
    // A page invokes a unit-square Form through a 160pt placement CTM; the
    // Form in turn invokes a 2x2 RGB Image XObject. Intersecting image work
    // inside the Form must fail explicitly until nested-resource COW can
    // remove or mask the actual raster stream.
    let page_content = "q\n160 0 0 160 72 600 cm\n/Fm1 Do\nQ\n";
    let form_content = "/Im1 Do\n";
    let pixels = [
        255_u8, 0, 0, 0, 255, 0, // top row
        0, 0, 255, 255, 255, 255, // bottom row
    ];

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Fm1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let page_content_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{page_content}endstream\nendobj\n",
            page_content.len()
        )
        .as_bytes(),
    );
    let form_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 1 1] \
             /Resources << /XObject << /Im1 6 0 R >> >> /Length {} >>\nstream\n\
             {form_content}endstream\nendobj\n",
            form_content.len()
        )
        .as_bytes(),
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width 2 /Height 2 \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            pixels.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&pixels);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        page_content_offset,
        form_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn build_partial_image_gray1_pdf(width: u32, height: u32) -> Vec<u8> {
    // 1 bit per component DeviceGray, uncompressed: each row is
    // ceil(width / 8) bytes. All bits set = white page-sized block.
    let row_bytes = width.div_ceil(8) as usize;
    let raw: Vec<u8> = vec![0xFF; row_bytes * height as usize];

    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n"
            .to_string();

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceGray /BitsPerComponent 1 /Length {} >>\nstream\n",
            raw.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&raw);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

/// The partial-overlap plan the JBIG2 fixture tests share: a 40x40 rect
/// over the 160x160 drawn image, so the overlap is partial and the codec
/// decides the outcome.
fn jbig2_partial_plan() -> RedactionPlan {
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 90.0,
            y: 620.0,
            width: 40.0,
            height: 40.0,
            label: None,
        }],
        remove_intersecting_annotations: Some(false),
        ..Default::default()
    }
}

#[test]
fn unsupported_image_partial_redaction_errors_by_default() {
    use pdf_objects::PdfError;
    let pdf = build_partial_image_jbig2_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let before = document.save().expect("save before the rejected apply");

    let error = document
        .apply_redactions(jbig2_partial_plan())
        .expect_err("an unmaskable codec must refuse the apply by default");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    // The refusal has to name the blocker, not just the fact of it: a
    // reader who sees this needs to know which page, which image and
    // which codec cost them the apply.
    assert!(
        error.to_string().contains("JBIG2Decode"),
        "expected the error to name the codec, got: {error}"
    );
    assert!(
        error.to_string().contains("page 0: image /Im1"),
        "expected the error to name the page and the image, got: {error}"
    );

    // The whole point of the pre-flight: a rejected plan leaves the
    // document exactly as it was, not half redacted.
    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "a rejected plan must leave the document byte-identical"
    );
}

#[test]
fn unsupported_image_partial_redaction_removes_when_opted_in() {
    use open_redact_pdf::UnsupportedImageFallback;
    let pdf = build_partial_image_jbig2_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
            ..jbig2_partial_plan()
        })
        .expect("apply should succeed");
    // The 40x40 rect covers only part of the 160x160 drawn image, the
    // codec (JBIG2) is outside the masking subset, so the whole image is
    // dropped. That must land in the dedicated counter with a warning.
    assert_eq!(report.image_draws_removed_unsupported, 1);
    assert_eq!(report.image_draws_removed, 0);
    assert_eq!(report.image_draws_masked, 0);
    // Match the codec suffix rather than the shared prefix: the prefix
    // cannot tell a codec fallback apart from a geometry one.
    assert!(
        report.warnings.iter().any(|w| w.contains("JBIG2Decode")),
        "expected the warning to name the codec, got: {:?}",
        report.warnings
    );
}

#[test]
fn full_cover_unsupported_image_still_removes_by_default() {
    // Full coverage never reads a sample, so it is codec-blind: an image
    // the mask path cannot rewrite is still removed whole, with no
    // opt-in and no error.
    let pdf = build_partial_image_jbig2_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 60.0,
                y: 590.0,
                width: 200.0,
                height: 180.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            ..Default::default()
        })
        .expect("a full-cover removal must not depend on the codec");
    assert_eq!(report.image_draws_removed, 1);
    assert_eq!(report.image_draws_removed_unsupported, 0);
    assert_eq!(report.image_draws_masked, 0);
}

#[test]
fn geometry_fallback_removes_the_image_under_both_policies() {
    use open_redact_pdf::UnsupportedImageFallback;
    // An overlap whose pixel rect cannot be computed carries no question
    // about the image's format, so there is nothing for the option to
    // govern: the invocation is removed and warned about whether the
    // policy says error or remove. This is the half of the split the
    // codec tests cannot see.
    for fallback in [None, Some(UnsupportedImageFallback::Remove)] {
        let pdf = build_degenerate_ctm_image_pdf();
        let mut document = PdfDocument::open(&pdf).expect("fixture should open");
        let report = document
            .apply_redactions(RedactionPlan {
                targets: vec![RedactionTarget::Rect {
                    page_index: 0,
                    x: 90.0,
                    y: 620.0,
                    width: 40.0,
                    height: 40.0,
                    label: None,
                }],
                remove_intersecting_annotations: Some(false),
                unsupported_image_fallback: fallback,
                ..Default::default()
            })
            .unwrap_or_else(|error| {
                panic!("the geometry fallback must not consult the policy ({fallback:?}): {error}")
            });
        assert_eq!(
            report.image_draws_removed_unsupported, 1,
            "policy {fallback:?}"
        );
        assert_eq!(report.image_draws_masked, 0, "policy {fallback:?}");
        assert_eq!(report.image_draws_removed, 0, "policy {fallback:?}");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("geometry could not be computed")),
            "policy {fallback:?}: expected the geometry warning, got: {:?}",
            report.warnings
        );
    }
}

#[test]
fn unsupported_image_on_a_later_page_leaves_earlier_pages_untouched() {
    use pdf_objects::PdfError;
    // Page 0's image masks cleanly, page 1's codec does not. The apply
    // mutates in place and walks pages in order, so only a pre-flight
    // keeps page 0's rewrite from shipping under a plan that was
    // refused.
    let pdf = build_two_page_maskable_then_jbig2_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let before = document.save().expect("save before the rejected apply");

    let plan = RedactionPlan {
        targets: vec![
            RedactionTarget::Rect {
                page_index: 0,
                x: 90.0,
                y: 620.0,
                width: 40.0,
                height: 40.0,
                label: None,
            },
            RedactionTarget::Rect {
                page_index: 1,
                x: 90.0,
                y: 620.0,
                width: 40.0,
                height: 40.0,
                label: None,
            },
        ],
        remove_intersecting_annotations: Some(false),
        ..Default::default()
    };
    let error = document
        .apply_redactions(plan)
        .expect_err("an unmaskable codec on page 1 must refuse the whole apply");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "page 0 must not carry a mask from a plan that was refused"
    );
    assert!(
        error.to_string().contains("page 1: image /Im1"),
        "expected the error to name the offending page, got: {error}"
    );
}

/// Refuse a two-page plan whose page 1 image carries `blocked`, and
/// assert the refusal was transactional: the pre-flight names the page
/// and the image, and page 0's mask never reached the saved bytes.
///
/// A blocker the pre-flight misses still fails the apply, so the error
/// alone proves nothing. The byte comparison is the assertion that
/// distinguishes the two.
fn assert_blocked_image_refused_before_any_page_is_written(
    blocked: (String, Vec<u8>),
    expected_reason: &str,
) {
    use pdf_objects::PdfError;
    let (entries, data) = blocked;
    let pdf = build_two_page_maskable_then_blocked_pdf(&entries, &data);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let before = document.save().expect("save before the rejected apply");

    let plan = RedactionPlan {
        targets: vec![
            RedactionTarget::Rect {
                page_index: 0,
                x: 90.0,
                y: 620.0,
                width: 40.0,
                height: 40.0,
                label: None,
            },
            RedactionTarget::Rect {
                page_index: 1,
                x: 90.0,
                y: 620.0,
                width: 40.0,
                height: 40.0,
                label: None,
            },
        ],
        remove_intersecting_annotations: Some(false),
        ..Default::default()
    };
    let error = document
        .apply_redactions(plan)
        .expect_err("a blocker readable from the dictionary must refuse the whole apply");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    assert!(
        error.to_string().contains("page 1: image /Im1"),
        "expected the pre-flight to name the page and the image, got: {error}"
    );
    assert!(
        error.to_string().contains(expected_reason),
        "expected the error to name the blocker ({expected_reason}), got: {error}"
    );

    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "page 0 must not carry a mask from a plan that was refused"
    );
}

#[test]
fn array_decode_parms_is_refused_before_any_page_is_written() {
    // Per-filter /DecodeParms arrays are refused by the decoder, and the
    // shape is plainly visible in the image dictionary, so the pre-flight
    // owes the caller this verdict before a single page moves.
    assert_blocked_image_refused_before_any_page_is_written(
        array_decode_parms_image(32, 32),
        "DecodeParms",
    );
}

#[test]
fn tiff_predictor_below_eight_bpc_is_refused_before_any_page_is_written() {
    // The TIFF predictor only runs at 8 bits per component, and sub-byte
    // depths are exactly what the packed mask path invites, so this pair
    // is reachable rather than theoretical. It is also a dictionary read.
    assert_blocked_image_refused_before_any_page_is_written(
        tiff_predictor_gray1_image(32, 32),
        "TIFF predictor",
    );
}

/// Apply the shared partial-overlap plan to a single-page fixture whose
/// image carries `blocked`, under the opt-in removal policy, and assert
/// the image was dropped loudly rather than silently kept or masked.
fn assert_blocked_image_falls_back_loudly(blocked: (String, Vec<u8>), expected_reason: &str) {
    use open_redact_pdf::UnsupportedImageFallback;
    let (entries, data) = blocked;
    let pdf = build_partial_image_pdf(32, 32, &entries, &data);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let report = document
        .apply_redactions(RedactionPlan {
            unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
            ..upper_right_quarter_plan()
        })
        .expect("the opt-in policy must turn the refusal into a removal");
    assert_eq!(report.image_draws_removed_unsupported, 1);
    assert_eq!(report.image_draws_masked, 0);
    assert_eq!(report.image_draws_removed, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains(expected_reason)),
        "expected a warning naming the blocker ({expected_reason}), got: {:?}",
        report.warnings
    );
}

#[test]
fn array_decode_parms_falls_back_loudly_when_opted_in() {
    assert_blocked_image_falls_back_loudly(array_decode_parms_image(32, 32), "DecodeParms");
}

#[test]
fn tiff_predictor_below_eight_bpc_falls_back_loudly_when_opted_in() {
    assert_blocked_image_falls_back_loudly(tiff_predictor_gray1_image(32, 32), "TIFF predictor");
}

fn build_partial_image_jpeg_pdf(width: u32, height: u32) -> Vec<u8> {
    use jpeg_encoder::{ColorType, Encoder};

    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push(((x as u8) ^ (y as u8)).wrapping_mul(2));
        }
    }
    let mut jpeg_bytes: Vec<u8> = Vec::new();
    {
        let encoder = Encoder::new(&mut jpeg_bytes, 90);
        encoder
            .encode(&raw, width as u16, height as u16, ColorType::Rgb)
            .unwrap();
    }

    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n";

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg_bytes.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&jpeg_bytes);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn page_image_stream(document: &pdf_objects::ParsedDocument) -> &pdf_objects::PdfStream {
    page_image_stream_named(document, "Im1")
}

fn page_image_stream_named<'a>(
    document: &'a pdf_objects::ParsedDocument,
    name: &str,
) -> &'a pdf_objects::PdfStream {
    page_image_stream_on_page(document, 0, name)
}

fn page_image_stream_on_page<'a>(
    document: &'a pdf_objects::ParsedDocument,
    page_index: usize,
    name: &str,
) -> &'a pdf_objects::PdfStream {
    use pdf_objects::{PdfObject, PdfValue};
    let page = &document.pages[page_index];
    let xobjects_value = page
        .resources
        .get("XObject")
        .expect("page resources have /XObject");
    let xobjects = document
        .file
        .resolve_dict(xobjects_value)
        .expect("XObject resolves to dict");
    let entry = xobjects
        .get(name)
        .unwrap_or_else(|| panic!("/{name} entry present"));
    let image_ref = match entry {
        PdfValue::Reference(r) => *r,
        _ => panic!("/{name} must be an indirect reference"),
    };
    match document.file.get_object(image_ref).expect("image obj") {
        PdfObject::Stream(stream) => stream,
        _ => panic!("/{name} should be a stream"),
    }
}

fn decode_flate_image(saved: &[u8]) -> (u32, u32, Vec<u8>) {
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let stream = page_image_stream(&document);
    let width = stream
        .dict
        .get("Width")
        .and_then(|v| v.as_integer())
        .unwrap_or(0) as u32;
    let height = stream
        .dict
        .get("Height")
        .and_then(|v| v.as_integer())
        .unwrap_or(0) as u32;
    let pixels = pdf_objects::decode_stream(stream).expect("decode image");
    (width, height, pixels)
}

fn decode_jpeg_image(saved: &[u8]) -> (u32, u32, Vec<u8>) {
    use jpeg_decoder::Decoder;
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let stream = page_image_stream(&document);
    let width = stream
        .dict
        .get("Width")
        .and_then(|v| v.as_integer())
        .unwrap_or(0) as u32;
    let height = stream
        .dict
        .get("Height")
        .and_then(|v| v.as_integer())
        .unwrap_or(0) as u32;
    let mut decoder = Decoder::new(stream.data.as_slice());
    let pixels = decoder.decode().expect("JPEG decode");
    (width, height, pixels)
}

#[test]
fn partial_image_flate_masks_pixels() {
    let pdf = build_partial_image_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Image is drawn at user-space (72, 600)..(232, 760), 160pt wide × 160pt tall,
    // rendering 32×32 px → 5 user-space pt per pixel.
    // Redact the upper-right 80×80 pt region: page-space (152, 680)..(232, 760).
    // Mapped to image space: top-right 16×16 pixels.
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);

    // The redacted region is the top-right 16×16 px of the image.
    // In image space (Y=0 at top), that's columns 16..32, rows 0..16.
    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                assert_eq!(pixels[off], 0, "pixel ({x},{y}) R should be 0");
                assert_eq!(pixels[off + 1], 0, "pixel ({x},{y}) G should be 0");
                assert_eq!(pixels[off + 2], 0, "pixel ({x},{y}) B should be 0");
            } else {
                // Outside the mask: original gradient values.
                let expected_r = (x * 8) as u8;
                let expected_g = (y * 8) as u8;
                let expected_b = (x as u8) ^ (y as u8);
                assert_eq!(pixels[off], expected_r, "unmasked pixel ({x},{y}) R drift");
                assert_eq!(pixels[off + 1], expected_g);
                assert_eq!(pixels[off + 2], expected_b);
            }
        }
    }
}

#[test]
fn sliver_overlap_masks_one_pixel_instead_of_removing() {
    // The image of build_partial_image_flate_pdf covers page-space
    // (72, 600)..(232, 760) with 32x32 pixels, so one pixel is 5pt. This
    // target sits below the image and grazes its bottom edge by 1e-9pt:
    // an overlap two ten-billionths of a pixel tall, which collapses to
    // a zero-height span in unit space. Dropping the whole scan over a
    // touch that small is hostile, and masking nothing would be a silent
    // non-redaction, so the span is clamped up to a single pixel row.
    let pdf = build_partial_image_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 60.0,
                y: 540.0,
                width: 190.0,
                height: 60.000000001,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("a sliver overlap should mask, not fail");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(
        report.image_draws_removed_unsupported, 0,
        "a sub-pixel graze must not destroy the whole image"
    );
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);

    // v=0 is the bottom of the image, which is row 31 in image space.
    // Exactly that row, across the full requested width, is filled.
    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            if y == 31 {
                assert_eq!(
                    &pixels[off..off + 3],
                    &[0, 0, 0],
                    "pixel ({x},{y}) should be masked"
                );
            } else {
                let expected_r = (x * 8) as u8;
                let expected_g = (y * 8) as u8;
                let expected_b = (x as u8) ^ (y as u8);
                assert_eq!(
                    &pixels[off..off + 3],
                    &[expected_r, expected_g, expected_b],
                    "pixel ({x},{y}) outside the clamped row drifted"
                );
            }
        }
    }
}

#[test]
fn named_colorspace_image_partial_redaction_is_masked() {
    // /ColorSpace /CS0 resolves through the page resources to /DeviceRGB,
    // so the image is masked in place instead of being dropped whole.
    let pdf = build_partial_image_named_cs_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);

    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                assert_eq!(pixels[off], 0, "pixel ({x},{y}) R should be 0");
                assert_eq!(pixels[off + 1], 0, "pixel ({x},{y}) G should be 0");
                assert_eq!(pixels[off + 2], 0, "pixel ({x},{y}) B should be 0");
            } else {
                let expected_r = (x * 8) as u8;
                let expected_g = (y * 8) as u8;
                let expected_b = (x as u8) ^ (y as u8);
                assert_eq!(pixels[off], expected_r, "unmasked pixel ({x},{y}) R drift");
                assert_eq!(pixels[off + 1], expected_g);
                assert_eq!(pixels[off + 2], expected_b);
            }
        }
    }
}

#[test]
fn decode_inverted_image_partial_redaction_masks_black() {
    // The image stores the inverse of what it renders and says so with
    // /Decode [1 0 1 0 1 0]. Masking with sample 0 would render white,
    // so the stored sample has to be the inverse image of black.
    let pdf = build_partial_image_decode_inverted_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);

    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                // 255 through /Decode [1 0] renders 0.0: black.
                assert_eq!(pixels[off], 255, "pixel ({x},{y}) R should be 255");
                assert_eq!(pixels[off + 1], 255, "pixel ({x},{y}) G should be 255");
                assert_eq!(pixels[off + 2], 255, "pixel ({x},{y}) B should be 255");
            } else {
                let expected_r = !((x * 8) as u8);
                let expected_g = !((y * 8) as u8);
                let expected_b = !((x as u8) ^ (y as u8));
                assert_eq!(pixels[off], expected_r, "unmasked pixel ({x},{y}) R drift");
                assert_eq!(pixels[off + 1], expected_g);
                assert_eq!(pixels[off + 2], expected_b);
            }
        }
    }

    // The rewrite re-encodes the samples in place, so the decode array
    // that gives them their meaning has to survive untouched.
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let decode = page_image_stream(&parsed)
        .dict
        .get("Decode")
        .expect("/Decode survives the rewrite");
    let entries = match decode {
        pdf_objects::PdfValue::Array(items) => items
            .iter()
            .map(|item| item.as_number().expect("/Decode entry is a number"))
            .collect::<Vec<_>>(),
        other => panic!("/Decode should still be an array, got {other:?}"),
    };
    assert_eq!(entries, vec![1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
}

#[test]
fn partial_image_mask_survives_overlay_font_registration() {
    use pdf_objects::PdfObject;

    let pdf = build_partial_image_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let report = document
        .apply_redactions(label_plan(vec![labeled_rect(
            152.0, 680.0, 80.0, 80.0, "[IMAGE]",
        )]))
        .expect("image masking plus a label should succeed");
    assert_eq!(report.image_draws_masked, 1);
    assert_eq!(report.overlay_labels_applied, 1);

    let saved = document.save().expect("save");
    let (_, _, pixels) = decode_flate_image(&saved);
    for y in 0..16u32 {
        for x in 16..32u32 {
            let offset = ((y * 32 + x) * 3) as usize;
            assert_eq!(
                &pixels[offset..offset + 3],
                &[0, 0, 0],
                "masked pixel ({x},{y}) was restored by a later resource rewrite"
            );
        }
    }

    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let image_streams = parsed
        .file
        .objects
        .values()
        .filter(|object| {
            matches!(
                object,
                PdfObject::Stream(stream)
                    if stream.dict.get("Subtype").and_then(|value| value.as_name()) == Some("Image")
            )
        })
        .count();
    assert_eq!(
        image_streams, 1,
        "the original unmasked image must not survive as an orphan object"
    );

    let reopened = PdfDocument::open(&saved).expect("saved PDF should reopen");
    let extracted = reopened.extract_text(0).expect("label should extract");
    assert!(extracted.text.contains("[IMAGE]"));
}

#[test]
fn image_redaction_inside_a_form_fails_explicitly() {
    let pdf = build_form_image_pdf();
    let mut document = PdfDocument::open(&pdf).expect("Form-image fixture should open");
    let error = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect_err("recoverable raster bytes inside a Form must not pass silently");
    assert!(
        error.to_string().contains("inside Form XObjects"),
        "unexpected error: {error}"
    );
}

#[test]
fn partial_image_jpeg_masks_pixels() {
    let pdf = build_partial_image_jpeg_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Same target geometry as the Flate test.
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_jpeg_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);

    // JPEG is lossy: assert the masked region is "near black" (sum of
    // R+G+B per pixel below a tolerance) and the unmasked region still
    // has measurable colour content.
    let mut masked_sum = 0u32;
    let mut masked_count = 0u32;
    let mut unmasked_sum = 0u32;
    let mut unmasked_count = 0u32;
    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            let total = pixels[off] as u32 + pixels[off + 1] as u32 + pixels[off + 2] as u32;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                masked_sum += total;
                masked_count += 1;
            } else {
                unmasked_sum += total;
                unmasked_count += 1;
            }
        }
    }
    let masked_avg = masked_sum / masked_count;
    let unmasked_avg = unmasked_sum / unmasked_count;
    assert!(
        masked_avg < 30,
        "masked region should be near black, got avg sum {masked_avg}"
    );
    assert!(
        unmasked_avg > 100,
        "unmasked region should retain colour, got avg sum {unmasked_avg}"
    );
}

#[test]
fn full_cover_image_drops_to_n() {
    let pdf = build_partial_image_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Cover the entire image (and then some).
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 50.0,
                y: 580.0,
                width: 200.0,
                height: 200.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 0);
    assert_eq!(
        report.image_draws_removed, 1,
        "image should be fully dropped"
    );
}

// ---------------------------------------------------------------------
// Text-safe raster codecs.
//
// LZW, RunLength, ASCIIHex and ASCII85 all decode to the same packed
// samples FlateDecode does, so an image wearing one of them is masked in
// place and re-encoded as plain Flate instead of being dropped whole.
// The fixtures below reuse the gradient and the placement of
// build_partial_image_flate_pdf so the pixel oracle carries over.
// ---------------------------------------------------------------------

/// Minimal PDF-flavour LZW encoder for fixtures: 8 bit input, clear
/// code 256, EOD 257, code width 9 to 12 bits, early change (width
/// grows one code before the table forces it, matching the default
/// /EarlyChange 1).
fn lzw_encode(data: &[u8]) -> Vec<u8> {
    use std::collections::HashMap;
    const CLEAR: u16 = 256;
    const EOD: u16 = 257;
    let mut out: Vec<u8> = Vec::new();
    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    let mut code_width: u32 = 9;
    let emit =
        |code: u16, width: u32, out: &mut Vec<u8>, bit_buf: &mut u32, bit_count: &mut u32| {
            *bit_buf = (*bit_buf << width) | u32::from(code);
            *bit_count += width;
            while *bit_count >= 8 {
                out.push((*bit_buf >> (*bit_count - 8)) as u8);
                *bit_count -= 8;
            }
        };
    let mut table: HashMap<Vec<u8>, u16> = HashMap::new();
    let mut next_code: u16 = 258;
    emit(CLEAR, code_width, &mut out, &mut bit_buf, &mut bit_count);
    let mut current: Vec<u8> = Vec::new();
    for &byte in data {
        let mut candidate = current.clone();
        candidate.push(byte);
        let known = candidate.len() == 1 || table.contains_key(&candidate);
        if known {
            current = candidate;
            continue;
        }
        let code = if current.len() == 1 {
            u16::from(current[0])
        } else {
            table[&current]
        };
        emit(code, code_width, &mut out, &mut bit_buf, &mut bit_count);
        table.insert(candidate, next_code);
        next_code += 1;
        if next_code == 511 || next_code == 1023 || next_code == 2047 {
            code_width += 1;
        }
        if next_code == 4095 {
            emit(CLEAR, code_width, &mut out, &mut bit_buf, &mut bit_count);
            table.clear();
            next_code = 258;
            code_width = 9;
        }
        current = vec![byte];
    }
    if !current.is_empty() {
        let code = if current.len() == 1 {
            u16::from(current[0])
        } else {
            table[&current]
        };
        emit(code, code_width, &mut out, &mut bit_buf, &mut bit_count);
    }
    emit(EOD, code_width, &mut out, &mut bit_buf, &mut bit_count);
    if bit_count > 0 {
        out.push((bit_buf << (8 - bit_count)) as u8);
    }
    out
}

/// RunLength encoder: plain literal runs of at most 128 bytes, then the
/// 0x80 end marker. Valid, if uncompressed, RunLengthDecode output.
fn run_length_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in data.chunks(128) {
        out.push((chunk.len() - 1) as u8);
        out.extend_from_slice(chunk);
    }
    out.push(128);
    out
}

fn ascii_hex_encode(data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = data
        .iter()
        .flat_map(|b| format!("{b:02X}").into_bytes())
        .collect();
    out.push(b'>');
    out
}

/// The gradient of build_partial_image_flate_pdf: each pixel's R, G, B
/// is its (x * 8, y * 8, x ^ y) value.
fn image_gradient_rgb(width: u32, height: u32) -> Vec<u8> {
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push((x as u8) ^ (y as u8));
        }
    }
    raw
}

fn image_gradient_gray(width: u32, height: u32) -> Vec<u8> {
    let mut raw: Vec<u8> = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((y * 16 + x) as u8);
        }
    }
    raw
}

/// Assemble the shared partial-image fixture around one already encoded
/// image stream: same page, same 160pt placement CTM and same text as
/// build_partial_image_flate_pdf, with the colour space, bit depth and
/// filter entries of the image dictionary supplied by the caller.
fn build_partial_image_pdf(width: u32, height: u32, image_entries: &str, data: &[u8]) -> Vec<u8> {
    build_partial_image_pdf_with_objects(width, height, image_entries, data, &[])
}

/// [`build_partial_image_pdf`] plus trailing indirect objects, numbered
/// from 7 upward, so an image dictionary can point at something the
/// fixture also has to carry (an ICC profile stream, a palette object).
/// Each entry is the object body between `N 0 obj` and `endobj`.
fn build_partial_image_pdf_with_objects(
    width: u32,
    height: u32,
    image_entries: &str,
    data: &[u8],
    extra_objects: &[Vec<u8>],
) -> Vec<u8> {
    let content =
        "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 14 Tf\n72 760 Td\n(Above image) Tj\nET\n";

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         {image_entries} /Length {} >>\nstream\n",
            data.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(data);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let mut offsets = vec![
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ];
    for (index, body) in extra_objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 7).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

fn build_partial_image_lzw_pdf(width: u32, height: u32) -> Vec<u8> {
    let encoded = lzw_encode(&image_gradient_rgb(width, height));
    build_partial_image_pdf(
        width,
        height,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /LZWDecode",
        &encoded,
    )
}

fn build_partial_image_lzw_predictor_pdf(width: u32, height: u32) -> Vec<u8> {
    // PNG predictor 12 announces per-row filter bytes; type 0 (None)
    // leaves the row bytes alone, which is a legal stream under it.
    let raw = image_gradient_rgb(width, height);
    let mut predicted: Vec<u8> = Vec::with_capacity(raw.len() + height as usize);
    for row in raw.chunks((width * 3) as usize) {
        predicted.push(0);
        predicted.extend_from_slice(row);
    }
    let encoded = lzw_encode(&predicted);
    build_partial_image_pdf(
        width,
        height,
        &format!(
            "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /LZWDecode \
             /DecodeParms << /Predictor 12 /Colors 3 /Columns {width} >>"
        ),
        &encoded,
    )
}

fn build_partial_image_runlength_gray_pdf(width: u32, height: u32) -> Vec<u8> {
    let encoded = run_length_encode(&image_gradient_gray(width, height));
    build_partial_image_pdf(
        width,
        height,
        "/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /RunLengthDecode",
        &encoded,
    )
}

fn build_partial_image_ahx_flate_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&image_gradient_rgb(width, height))
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let encoded = ascii_hex_encode(&compressed);
    build_partial_image_pdf(
        width,
        height,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter [/ASCIIHexDecode /FlateDecode]",
        &encoded,
    )
}

/// The target geometry every codec test shares: the upper-right 80x80 pt
/// of the 160x160 pt placement, which is the top-right quarter of the
/// image in pixel space.
fn upper_right_quarter_plan() -> RedactionPlan {
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 152.0,
            y: 680.0,
            width: 80.0,
            height: 80.0,
            label: None,
        }],
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

/// Assert the saved image was re-encoded as predictor-free Flate: the
/// mask path rewrites the samples, so whatever codec the source wore is
/// gone and any /DecodeParms describing it would now misread them.
fn assert_saved_image_is_plain_flate(saved: &[u8]) {
    let parsed = parse_pdf(saved).expect("saved PDF should reopen");
    let dict = &page_image_stream(&parsed).dict;
    assert_eq!(
        dict.get("Filter").and_then(|value| value.as_name()),
        Some("FlateDecode"),
        "masked image should be re-encoded as plain Flate, got {:?}",
        dict.get("Filter")
    );
    assert!(
        dict.get("DecodeParms").is_none(),
        "predictor parameters must not survive the re-encode, got {:?}",
        dict.get("DecodeParms")
    );
}

/// Assert the top-right quarter of the RGB gradient is black and every
/// other pixel still carries its original gradient value.
fn assert_rgb_gradient_masked_top_right(pixels: &[u8]) {
    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = ((y * 32 + x) * 3) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                assert_eq!(pixels[off], 0, "pixel ({x},{y}) R should be 0");
                assert_eq!(pixels[off + 1], 0, "pixel ({x},{y}) G should be 0");
                assert_eq!(pixels[off + 2], 0, "pixel ({x},{y}) B should be 0");
            } else {
                let expected_r = (x * 8) as u8;
                let expected_g = (y * 8) as u8;
                let expected_b = (x as u8) ^ (y as u8);
                assert_eq!(pixels[off], expected_r, "unmasked pixel ({x},{y}) R drift");
                assert_eq!(pixels[off + 1], expected_g);
                assert_eq!(pixels[off + 2], expected_b);
            }
        }
    }
}

#[test]
fn partial_image_lzw_masks_pixels() {
    let pdf = build_partial_image_lzw_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);
    assert_rgb_gradient_masked_top_right(&pixels);
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn full_cover_lzw_image_drops_to_n() {
    let pdf = build_partial_image_lzw_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Cover the entire image (and then some).
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 50.0,
                y: 580.0,
                width: 200.0,
                height: 200.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 0);
    assert_eq!(
        report.image_draws_removed, 1,
        "image should be fully dropped"
    );
    assert_eq!(report.image_draws_removed_unsupported, 0);
}

#[test]
fn partial_image_lzw_predictor_masks_pixels() {
    let pdf = build_partial_image_lzw_predictor_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);
    assert_rgb_gradient_masked_top_right(&pixels);
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn partial_image_runlength_gray_masks_pixels() {
    let pdf = build_partial_image_runlength_gray_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            let off = (y * 32 + x) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            if inside {
                assert_eq!(pixels[off], 0, "pixel ({x},{y}) should be 0");
            } else {
                assert_eq!(
                    pixels[off],
                    (y * 16 + x) as u8,
                    "unmasked pixel ({x},{y}) drift"
                );
            }
        }
    }
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn partial_image_chained_ahx_flate_masks_pixels() {
    let pdf = build_partial_image_ahx_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!(width, 32);
    assert_eq!(height, 32);
    assert_eq!(pixels.len(), 32 * 32 * 3);
    assert_rgb_gradient_masked_top_right(&pixels);
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn partial_image_drops_original_ref_when_unreferenced() {
    // Regression for the leak path: after a partial mask the original
    // image stream must not survive in the saved PDF (no other live
    // reference points at it). Otherwise a reader could recover the
    // unmasked pixels from the orphan indirect object.
    let pdf = build_partial_image_flate_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 152.0,
                y: 680.0,
                width: 80.0,
                height: 80.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1);

    let saved = document.save().expect("save");
    let reopened = parse_pdf(&saved).expect("saved PDF should reopen");

    // The fixture's only Image XObject is at object 6; after a partial
    // mask + COW the saved PDF should contain exactly one Image stream
    // (the masked copy) and no orphan original.
    use pdf_objects::PdfObject;
    let mut image_refs: Vec<_> = reopened
        .file
        .objects
        .iter()
        .filter(|(_, object)| match object {
            PdfObject::Stream(stream) => {
                stream.dict.get("Subtype").and_then(|v| v.as_name()) == Some("Image")
            }
            _ => false,
        })
        .map(|(r, _)| *r)
        .collect();
    image_refs.sort_by_key(|r| r.object_number);
    assert_eq!(
        image_refs.len(),
        1,
        "exactly one Image XObject should survive in the saved PDF, got {image_refs:?}"
    );
}

#[test]
fn partial_image_two_invocations_mask_both_rects() {
    // Regression for the repeated-name bug: when the same Image
    // XObject is drawn twice on a page with two different partial
    // overlap rectangles, BOTH rectangles must be masked in the
    // saved file. Previously the second `apply_partial_mask` rewired
    // /Im1 to a new copy that only had its own rect masked, losing
    // the first invocation's mask.

    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    // 32x32 RGB gradient.
    let width = 32u32;
    let height = 32u32;
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push((x as u8) ^ (y as u8));
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();

    // Two Do invocations of /Im1 at non-overlapping page-space rects:
    //   first  at (72, 600)..(232, 760)  — image space x∈[0,32), y∈[0,32)
    //   second at (300, 600)..(460, 760) — same image-space tile, drawn elsewhere
    // The first redaction target hits ONLY the first invocation's
    // top-right quadrant; the second target hits ONLY the second
    // invocation's bottom-left quadrant.
    let content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nq\n160 0 0 160 300 600 cm\n/Im1 Do\nQ\n";

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        image_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 7 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());

    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![
                // First-invocation top-right 16x16 px → page rect (152, 680)..(232, 760)
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 152.0,
                    y: 680.0,
                    width: 80.0,
                    height: 80.0,
                    label: None,
                },
                // Second-invocation bottom-left 16x16 px → page rect (300, 600)..(380, 680)
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 300.0,
                    y: 600.0,
                    width: 80.0,
                    height: 80.0,
                    label: None,
                },
            ],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(
        report.image_draws_masked, 2,
        "both Do invocations should be tracked"
    );
    assert_eq!(report.image_draws_removed, 0);

    let saved = document.save().expect("save");
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let page = &parsed.pages[0];
    let names = parsed
        .file
        .resolve_dict(&page.resources["XObject"])
        .expect("the page has XObjects");
    let content = pdf_content::parse_page_contents(&parsed.file, page).expect("content");
    let drawn: Vec<Vec<u8>> = content
        .operations
        .iter()
        .filter(|operation| operation.operator == "Do")
        .map(|operation| {
            let name = operation.operands[0].as_name().expect("a name");
            let Some(pdf_objects::PdfValue::Reference(image)) = names.get(name) else {
                panic!("/{name} is not in the resources");
            };
            let image = pdf_objects::document::get_stream(&parsed.file, *image).expect("stream");
            pdf_objects::decode_stream(image).expect("decode image")
        })
        .collect();

    // Each draw is black under its own target and nowhere else.
    // First-invocation top-right: x∈[16,32), y∈[0,16)
    // Second-invocation bottom-left: x∈[0,16), y∈[16,32)
    let covered = [(16..32u32, 0..16u32), (0..16, 16..32)];
    assert_eq!(drawn.len(), covered.len());
    for (pixels, (columns, rows)) in drawn.iter().zip(covered) {
        assert_eq!(pixels.len(), 32 * 32 * 3);
        for y in 0..32u32 {
            for x in 0..32u32 {
                let off = ((y * 32 + x) * 3) as usize;
                let expected = if columns.contains(&x) && rows.contains(&y) {
                    [0; 3]
                } else {
                    [(x * 8) as u8, (y * 8) as u8, (x as u8) ^ (y as u8)]
                };
                assert_eq!(pixels[off..off + 3], expected, "pixel ({x},{y})");
            }
        }
    }
}

#[test]
fn form_xobject_redaction_and_partial_image_mask_compose_on_one_page() {
    // Regression for the resource-cache stale-write path: when a
    // single page has both a Form XObject that gets redacted (COW
    // with content rewrite, points the page's Resources.XObject[Fm1]
    // at the new ref) AND an Image XObject that gets a partial mask
    // (COW with pixel rewrite, points Resources.XObject[Im1] at the
    // new ref), neither override may clobber the other. Previously
    // the image pass wrote a stale snapshot of the page resources
    // back into the page object, undoing the form override.
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    // 32x32 gradient image, FlateDecode-compressed.
    let width = 32u32;
    let height = 32u32;
    let mut raw: Vec<u8> = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push((x * 8) as u8);
            raw.push((y * 8) as u8);
            raw.push((x as u8) ^ (y as u8));
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();

    // Form XObject content: draws "Form Inner Secret" at position
    // (50, 50) inside the form, which is mapped via /Matrix [1 0 0 1
    // 0 100] to roughly (50, 150) in page space.
    let form_content = "BT\n/F2 14 Tf\n0 0 Td\n(Form Inner Secret) Tj\nET\n";

    // Page content: header text outside both targets (y=400, well
    // below the image at y∈[600,760] and far above the form at y≈150),
    // Form Do, image Do.
    let page_content = "BT\n/F1 18 Tf\n72 400 Td\n(Page Header) Tj\nET\n\
         q\n1 0 0 1 50 50 cm\n/Fm1 Do\nQ\n\
         q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\n";

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R /Im1 7 0 R >> >> \
          /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(
        format!("4 0 obj\n<< /Length {} >>\nstream\n", page_content.len()).as_bytes(),
    );
    pdf.extend_from_slice(page_content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let form_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 400 200] \
         /Matrix [1 0 0 1 0 100] /Resources << /Font << /F2 8 0 R >> >> \
         /Length {} >>\nstream\n",
            form_content.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(form_content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let image_offset = pdf.len();
    pdf.extend_from_slice(
        format!(
            "7 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let form_font_offset = pdf.len();
    pdf.extend_from_slice(
        b"8 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 9\n0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
        form_offset,
        image_offset,
        form_font_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 9 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());

    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Sanity: extraction sees both the Form text and the page header.
    let extracted_before = document
        .extract_text(0)
        .expect("text extraction should succeed");
    assert!(extracted_before.text.contains("Form Inner Secret"));
    assert!(extracted_before.text.contains("Page Header"));

    // Two redaction targets:
    //  - The Form's "Form Inner Secret" sits around y=150 in page space.
    //  - The image's top-right 16×16 pixels at page-space (152, 680)..(232, 760).
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 40.0,
                    y: 140.0,
                    width: 220.0,
                    height: 40.0,
                    label: None,
                },
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 152.0,
                    y: 680.0,
                    width: 80.0,
                    height: 80.0,
                    label: None,
                },
            ],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert!(
        report.form_xobjects_rewritten >= 1,
        "Form XObject should be COW-rewritten"
    );
    assert_eq!(
        report.image_draws_masked, 1,
        "image should be partial-masked"
    );

    let saved = document.save().expect("save");
    let reopened = PdfDocument::open(&saved).expect("saved PDF should reopen");
    let extracted_after = reopened
        .extract_text(0)
        .expect("reopened extraction should succeed");

    // Form text gone, page header survives.
    assert!(
        !extracted_after.text.contains("Form Inner Secret"),
        "Form override must persist through the image-mask rewire (text should be redacted): {:?}",
        extracted_after.text,
    );
    assert!(
        extracted_after.text.contains("Page Header"),
        "untouched page text should remain"
    );

    // Image still present and partially masked. Verify via the saved
    // page's Resources.XObject pointing at a fresh image stream.
    let document = parse_pdf(&saved).expect("saved PDF should reopen");
    let stream = page_image_stream(&document);
    assert_eq!(
        stream.dict.get("Subtype").and_then(|v| v.as_name()),
        Some("Image"),
        "Im1 should still be an Image XObject in the saved PDF"
    );
}

#[test]
fn overlay_isolated_from_unbalanced_clipping_path() {
    // Regression for the overlay-clipped-by-image bug. A page whose
    // content stream sets a rounded clipping path before drawing an
    // image (the typical "rounded image" pattern) and ends without a
    // matching `Q` would propagate that clip into the redaction
    // overlay — every overlay rectangle silently gets clipped to the
    // image's rounded shape. Wrapping the rewritten page content in
    // `q` / `Q` so the overlay starts from the initial graphics state
    // is the fix; this test shows that even a deliberately-malformed
    // page (no closing `Q`, clip still active at end) renders the
    // overlay rectangle in full.

    use open_redact_pdf::{FillColor, RedactionMode};

    // Page content with an unbalanced clipping path:
    //
    //   q                       <- save state
    //   100 100 50 50 re        <- 50x50 rect path at (100,100)
    //   W n                     <- intersect clipping path
    //   BT /F1 12 Tf 100 130 Td (Inside clip) Tj ET
    //   <- NO matching Q: clip leaks past end
    let content = "q\n100 100 50 50 re\nW n\nBT\n/F1 12 Tf\n100 130 Td\n(Inside clip) Tj\nET\n";

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let catalog_offset = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages_offset = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
    let page_offset = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    let content_offset = pdf.len();
    pdf.extend_from_slice(format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes());
    pdf.extend_from_slice(content.as_bytes());
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let font_offset = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );
    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in [
        catalog_offset,
        pages_offset,
        page_offset,
        content_offset,
        font_offset,
    ] {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 6 /Root 1 0 R >>\n");
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());

    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Redaction target far outside the [100,100,150,150] clip rect:
    // (200, 200)..(300, 250). With the leftover clip active, the
    // overlay rectangle would be entirely outside the clip and would
    // not paint at all. After the fix the overlay starts from the
    // initial graphics state and the rectangle paints fully.
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 200.0,
                y: 200.0,
                width: 100.0,
                height: 50.0,
                label: None,
            }],
            mode: Some(RedactionMode::Redact),
            fill_color: Some(FillColor { r: 255, g: 0, b: 0 }),
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    let _ = report;

    let saved = document.save().expect("save");
    // Decode the saved content stream so we can inspect the post-fix
    // shape: the rewritten page content must be wrapped in q...Q so
    // the appended overlay paints starting from the initial graphics
    // state, not the leftover clip.
    use pdf_objects::{PdfObject, decode_stream};
    let document = parse_pdf(&saved).expect("saved PDF should reopen");
    let page = &document.pages[0];
    let content_ref = page.content_refs.first().expect("content stream present");
    let stream = match document.file.get_object(*content_ref).expect("content obj") {
        PdfObject::Stream(s) => s,
        _ => panic!("Contents should be a stream"),
    };
    let decoded = decode_stream(stream).expect("decode content");
    let text = String::from_utf8_lossy(&decoded);
    // Sanity: the content starts with q (wrapping the original) and
    // contains a Q before the overlay's own q...Q block.
    assert!(
        text.starts_with("q\n"),
        "rewritten content must begin with `q` to isolate the overlay; got: {:?}",
        &text[..text.len().min(40)]
    );
    // Two `q\n` markers expected (outer wrap + overlay's own block).
    let q_count = text.matches("q\n").count();
    assert!(
        q_count >= 2,
        "expected outer `q` + overlay `q`, got {q_count} in: {text}"
    );
    // Two `Q\n` markers expected (one closes the wrap, one closes the overlay).
    let big_q_count = text.matches("Q\n").count();
    assert!(
        big_q_count >= 2,
        "expected outer `Q` + overlay `Q`, got {big_q_count} in: {text}"
    );
}

// ---------------------------------------------------------------------
// Sub-byte bit depths.
//
// Scanned pages are 1 bit per component far more often than 8, and the
// packed writer masks at native depth: /BitsPerComponent and
// /ColorSpace survive the rewrite untouched. The helpers below unpack
// saved rows into per-component samples so the assertions read the same
// way at any depth.
// ---------------------------------------------------------------------

/// Unpack MSB-first packed rows, each padded to a byte boundary, into
/// one u16 per component sample.
fn unpack_image_samples(data: &[u8], width: u32, height: u32, components: u8, bpc: u8) -> Vec<u16> {
    let per_row = width as usize * components as usize;
    let stride = (per_row * bpc as usize).div_ceil(8);
    let mut samples = Vec::with_capacity(per_row * height as usize);
    for y in 0..height as usize {
        let row = &data[y * stride..(y + 1) * stride];
        for index in 0..per_row {
            let start = index * bpc as usize;
            let mut value = 0u16;
            for bit in 0..bpc as usize {
                let pos = start + bit;
                value = (value << 1) | u16::from((row[pos / 8] >> (7 - pos % 8)) & 1);
            }
            samples.push(value);
        }
    }
    samples
}

/// Inverse of [`unpack_image_samples`], used to build the fixtures.
fn pack_image_samples(
    samples: &[u16],
    width: u32,
    height: u32,
    components: u8,
    bpc: u8,
) -> Vec<u8> {
    let per_row = width as usize * components as usize;
    let stride = (per_row * bpc as usize).div_ceil(8);
    let mut data = vec![0u8; stride * height as usize];
    for y in 0..height as usize {
        for index in 0..per_row {
            let value = samples[y * per_row + index];
            let start = index * bpc as usize;
            for bit in 0..bpc as usize {
                if (value >> (bpc as usize - 1 - bit)) & 1 == 1 {
                    let pos = start + bit;
                    data[y * stride + pos / 8] |= 1 << (7 - pos % 8);
                }
            }
        }
    }
    data
}

/// Decode the named page image from saved PDF bytes and unpack its
/// packed rows into per-component u16 samples, so assertions are bit
/// depth agnostic. Returns (width, height, bpc, components, samples).
fn decode_image_samples(saved: &[u8], name: &str) -> (u32, u32, u8, u8, Vec<u16>) {
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let stream = page_image_stream_named(&document, name);
    let integer = |key: &str| stream.dict.get(key).and_then(|value| value.as_integer());
    let width = integer("Width").expect("image /Width") as u32;
    let height = integer("Height").expect("image /Height") as u32;
    let bpc = integer("BitsPerComponent").unwrap_or(8) as u8;
    let components = match stream
        .dict
        .get("ColorSpace")
        .and_then(|value| value.as_name())
    {
        Some("DeviceGray") => 1u8,
        Some("DeviceRGB") => 3,
        Some("DeviceCMYK") => 4,
        other => panic!("decode_image_samples cannot read /ColorSpace {other:?}"),
    };
    let data = pdf_objects::decode_stream(stream).expect("decode image");
    let samples = unpack_image_samples(&data, width, height, components, bpc);
    (width, height, bpc, components, samples)
}

/// Component `c` of pixel `(x, y)` is `(3x + 5y + 7c) mod 16`, which
/// changes along every axis so a mask that slips a row, a column or a
/// component shows up in the untouched samples.
fn image_gradient_rgb4_samples(width: u32, height: u32) -> Vec<u16> {
    let mut samples = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            for component in 0..3u32 {
                samples.push(((3 * x + 5 * y + 7 * component) % 16) as u16);
            }
        }
    }
    samples
}

fn png_paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let pa = (p - i32::from(a)).abs();
    let pb = (p - i32::from(b)).abs();
    let pc = (p - i32::from(c)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Encode packed rows with the PNG predictor, cycling the per-row filter
/// type through None, Sub, Up, Average and Paeth. `bytes_per_pixel` is
/// the left-neighbour distance the decoder has to derive from the bit
/// depth, `ceil(colors * bpc / 8)`, which is not `colors` below 8 bpc.
fn png_predict_rows(raw: &[u8], row_len: usize, bytes_per_pixel: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len().div_ceil(row_len.max(1)));
    let mut prev = vec![0u8; row_len];
    for (y, row) in raw.chunks(row_len).enumerate() {
        let filter = (y % 5) as u8;
        out.push(filter);
        for index in 0..row_len {
            let left = if index >= bytes_per_pixel {
                row[index - bytes_per_pixel]
            } else {
                0
            };
            let up = prev[index];
            let up_left = if index >= bytes_per_pixel {
                prev[index - bytes_per_pixel]
            } else {
                0
            };
            let predicted = match filter {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => png_paeth(left, up, up_left),
                _ => 0,
            };
            out.push(row[index].wrapping_sub(predicted));
        }
        prev.copy_from_slice(row);
    }
    out
}

/// 4 bpc DeviceRGB: 12 bits per pixel, so rows are ceil(width * 12 / 8)
/// bytes and the predictor's left neighbour is 2 bytes back. The PNG
/// predictor is part of the fixture on purpose: a sub-byte image that
/// carries one fails inside decode_stream before the mask path ever
/// sees bytes unless the predictor knows its own bit depth.
fn build_partial_image_rgb4_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let raw = pack_image_samples(
        &image_gradient_rgb4_samples(width, height),
        width,
        height,
        3,
        4,
    );
    let row_len = (width as usize * 3 * 4).div_ceil(8);
    let predicted = png_predict_rows(&raw, row_len, 2);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&predicted).unwrap();
    let compressed = encoder.finish().unwrap();
    build_partial_image_pdf(
        width,
        height,
        &format!(
            "/ColorSpace /DeviceRGB /BitsPerComponent 4 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 4 /Columns {width} >>"
        ),
        &compressed,
    )
}

/// A 1 bpc DeviceGray image wearing /JBIG2Decode. The stream bytes are a
/// placeholder because nothing decodes them: check_mask_support rejects
/// the filter name first, which is precisely what makes this an honest
/// stand-in for a codec the engine cannot read.
fn build_partial_image_jbig2_pdf(width: u32, height: u32) -> Vec<u8> {
    build_partial_image_pdf(
        width,
        height,
        "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
        &[0u8; 8],
    )
}

/// A maskable-looking Flate RGB image whose `/DecodeParms` wears the
/// per-filter array spelling. Every codec name in the chain is one the
/// mask path supports, so nothing but the parameter shape stands between
/// this image and a mask, and that shape is readable from the dictionary.
fn array_decode_parms_image(width: u32, height: u32) -> (String, Vec<u8>) {
    (
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
         /DecodeParms [ << /Predictor 1 >> ]"
            .to_string(),
        flate_fixture_bytes(&image_gradient_rgb(width, height)),
    )
}

/// A 1 bpc DeviceGray image under a TIFF predictor. The depth is one the
/// packed mask path masks natively, so the image reads as supported right
/// up to the point where the predictor refuses to run at anything but 8
/// bits per component.
fn tiff_predictor_gray1_image(width: u32, height: u32) -> (String, Vec<u8>) {
    let row_bytes = width.div_ceil(8) as usize;
    (
        format!(
            "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode \
             /DecodeParms << /Predictor 2 /Colors 1 /BitsPerComponent 1 /Columns {width} >>"
        ),
        flate_fixture_bytes(&vec![0xFFu8; row_bytes * height as usize]),
    )
}

/// Two pages, each drawing its own image at the same placement: page 0
/// carries a maskable Flate RGB image, page 1 a `/JBIG2Decode` one. The
/// apply walks pages in ascending order, so without a pre-flight page 0
/// is masked and written before page 1's codec refuses, and the caller
/// is handed a half-redacted document.
fn build_two_page_maskable_then_jbig2_pdf() -> Vec<u8> {
    build_two_page_maskable_then_blocked_pdf(
        "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode",
        &[0u8; 8],
    )
}

/// [`build_two_page_maskable_then_jbig2_pdf`] with page 1's image
/// dictionary entries and stream bytes supplied by the caller, so any
/// blocker can be put behind a page the apply reaches second. Page 0's
/// image is always maskable, which is what makes a byte-identical save
/// after a refusal mean something: it says page 0 was never written.
fn build_two_page_maskable_then_blocked_pdf(blocked_entries: &str, blocked_data: &[u8]) -> Vec<u8> {
    let content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\n";
    let maskable = flate_fixture_bytes(&image_gradient_rgb(32, 32));

    let mut pdf: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");

    let object = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, number: usize, body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };
    let mut content_object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    object(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        2,
        b"<< /Type /Pages /Count 2 /Kids [3 0 R 6 0 R] >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>",
    );
    object(&mut pdf, &mut offsets, 4, &content_object);
    let mut maskable_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        maskable.len()
    )
    .into_bytes();
    maskable_object.extend_from_slice(&maskable);
    maskable_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 5, &maskable_object);
    object(
        &mut pdf,
        &mut offsets,
        6,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im1 8 0 R >> >> /Contents 7 0 R >>",
    );
    object(&mut pdf, &mut offsets, 7, &content_object);
    let mut blocked_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 {blocked_entries} /Length {} >>\nstream\n",
        blocked_data.len()
    )
    .into_bytes();
    blocked_object.extend_from_slice(blocked_data);
    blocked_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 8, &blocked_object);

    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

/// A maskable Flate/DeviceRGB image placed under a `cm` whose
/// determinant is zero: the unit square lands on the diagonal segment
/// from (72, 600) to (232, 760), so the quad still bounds a region a
/// target can hit, but the transform cannot be inverted and no pixel
/// rect exists to mask. Nothing about the image format is in question
/// here, which is what makes it the geometry fallback in isolation.
fn build_degenerate_ctm_image_pdf() -> Vec<u8> {
    let content = "q\n160 160 0 0 72 600 cm\n/Im1 Do\nQ\n";
    let image_data = flate_fixture_bytes(&image_gradient_rgb(32, 32));

    let mut pdf: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");

    let object = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, number: usize, body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    object(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        2,
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>",
    );
    let mut content_object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 4, &content_object);
    let mut image_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        image_data.len()
    )
    .into_bytes();
    image_object.extend_from_slice(&image_data);
    image_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 5, &image_object);

    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

/// Page-space rect covering image pixels x in 3..10 and y in 5..11 of a
/// 32x32 image drawn 160pt wide at (72, 600), so 5pt per pixel. Inset
/// half a point on every side so float noise cannot push the floor/ceil
/// pixel mapping either way. At 4 bpc RGB both x edges land mid-byte.
fn mid_byte_rect_plan() -> RedactionPlan {
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 87.5,
            y: 705.5,
            width: 34.0,
            height: 29.0,
            label: None,
        }],
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

#[test]
fn gray1_image_partial_redaction_is_masked() {
    let pdf = build_partial_image_gray1_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    // The saved dictionary still says 1 bpc DeviceGray: masking happens
    // at native depth, so neither entry is rewritten.
    let (width, height, bpc, components, samples) = decode_image_samples(&saved, "Im1");
    assert_eq!((width, height, bpc, components), (32, 32, 1, 1));
    for y in 0..32u32 {
        for x in 0..32u32 {
            // The fixture is all bits set (white); black at 1 bpc is 0.
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            let expected = if inside { 0 } else { 1 };
            assert_eq!(samples[(y * 32 + x) as usize], expected, "pixel ({x},{y})");
        }
    }
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn full_cover_gray1_image_drops_to_n() {
    let pdf = build_partial_image_gray1_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Cover the entire image (and then some).
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 50.0,
                y: 580.0,
                width: 200.0,
                height: 200.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 0);
    assert_eq!(
        report.image_draws_removed, 1,
        "image should be fully dropped"
    );
    assert_eq!(report.image_draws_removed_unsupported, 0);
}

#[test]
fn partial_image_rgb4_masks_pixels() {
    let pdf = build_partial_image_rgb4_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(mid_byte_rect_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, bpc, components, samples) = decode_image_samples(&saved, "Im1");
    assert_eq!((width, height, bpc, components), (32, 32, 4, 3));
    let original = image_gradient_rgb4_samples(32, 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            for component in 0..3u32 {
                let index = ((y * 32 + x) * 3 + component) as usize;
                // Black at 4 bpc through the default decode is sample 0.
                let inside = (3..10).contains(&x) && (5..11).contains(&y);
                let expected = if inside { 0 } else { original[index] };
                assert_eq!(
                    samples[index], expected,
                    "sample ({x},{y}) component {component}"
                );
            }
        }
    }
    assert_saved_image_is_plain_flate(&saved);
}

// ---------------------------------------------------------------------
// Colour spaces beyond the device names: Indexed, ICCBased, Cal*.
//
// Indexed images are masked in index space. The fill colour is appended
// to the palette when the bit depth leaves an unused code point, so
// /BitsPerComponent never changes and the surviving pixels keep their
// original indices; when the palette is full the nearest existing entry
// is used instead and the report says so. ICCBased and Cal* fold onto
// the device rule they render through, which the mask path already
// writes, so their dictionaries survive untouched.
// ---------------------------------------------------------------------

/// Three entries: red, green, blue. Room for a fourth at 2 bpc.
const INDEXED_PALETTE_RGB: [[u8; 3]; 3] = [[255, 0, 0], [0, 255, 0], [0, 0, 255]];

/// Four entries at 2 bpc: red, green, dark gray, white. Every code point
/// is taken, so a fill can only pick an existing entry. Dark gray is the
/// nearest to black.
const INDEXED_PALETTE_RGB_FULL: [[u8; 3]; 4] =
    [[255, 0, 0], [0, 255, 0], [16, 16, 16], [255, 255, 255]];

fn palette_bytes(entries: &[[u8; 3]]) -> Vec<u8> {
    entries.iter().flat_map(|entry| entry.to_vec()).collect()
}

fn palette_hex(entries: &[[u8; 3]]) -> String {
    let mut hex = String::from("<");
    for byte in palette_bytes(entries) {
        hex.push_str(&format!("{byte:02X}"));
    }
    hex.push('>');
    hex
}

/// Index of pixel (x, y) in a palette of `entries` entries. Runs along
/// both axes so a mask that slips a row or a column shows up in the
/// samples that were supposed to survive.
fn indexed_pixel(x: u32, y: u32, entries: u32) -> u16 {
    ((x + y) % entries) as u16
}

fn indexed_samples(width: u32, height: u32, entries: u32) -> Vec<u16> {
    let mut samples = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            samples.push(indexed_pixel(x, y, entries));
        }
    }
    samples
}

fn build_indexed_pdf(width: u32, height: u32, entries: &[[u8; 3]]) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let raw = pack_image_samples(
        &indexed_samples(width, height, entries.len() as u32),
        width,
        height,
        1,
        2,
    );
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();
    build_partial_image_pdf(
        width,
        height,
        &format!(
            "/ColorSpace [/Indexed /DeviceRGB {} {}] /BitsPerComponent 2 /Filter /FlateDecode",
            entries.len() - 1,
            palette_hex(entries)
        ),
        &compressed,
    )
}

/// 2 bpc Indexed with a three-entry palette: one code point is still
/// free, so the fill colour can be appended.
fn build_partial_image_indexed_pdf(width: u32, height: u32) -> Vec<u8> {
    build_indexed_pdf(width, height, &INDEXED_PALETTE_RGB)
}

/// 2 bpc Indexed with all four code points taken.
fn build_partial_image_indexed_full_pdf(width: u32, height: u32) -> Vec<u8> {
    build_indexed_pdf(width, height, &INDEXED_PALETTE_RGB_FULL)
}

/// The RGB gradient fixture wearing an [/ICCBased 7 0 R] colour space.
/// The profile bytes are never read: /N 3 is what says the samples are
/// RGB, and the mask path only needs the device rule underneath.
fn build_partial_image_iccbased_pdf(width: u32, height: u32) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&image_gradient_rgb(width, height))
        .unwrap();
    let compressed = encoder.finish().unwrap();
    let profile = vec![0u8; 256];
    let mut profile_object = format!("<< /N 3 /Length {} >>\nstream\n", profile.len()).into_bytes();
    profile_object.extend_from_slice(&profile);
    profile_object.extend_from_slice(b"\nendstream");
    build_partial_image_pdf_with_objects(
        width,
        height,
        "/ColorSpace [/ICCBased 7 0 R] /BitsPerComponent 8 /Filter /FlateDecode",
        &compressed,
        &[profile_object],
    )
}

/// Read the saved image's `[/Indexed /DeviceRGB hival lookup]` colour
/// space and its packed index samples. Returns (bpc, hival, lookup,
/// samples).
fn decode_indexed_image(saved: &[u8], name: &str) -> (u8, u8, Vec<u8>, Vec<u16>) {
    use pdf_objects::PdfValue;
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let stream = page_image_stream_named(&document, name);
    let integer = |key: &str| stream.dict.get(key).and_then(|value| value.as_integer());
    let width = integer("Width").expect("image /Width") as u32;
    let height = integer("Height").expect("image /Height") as u32;
    let bpc = integer("BitsPerComponent").unwrap_or(8) as u8;
    let items = match stream.dict.get("ColorSpace") {
        Some(PdfValue::Array(items)) => items.clone(),
        other => panic!("expected an [/Indexed ...] colour space, got {other:?}"),
    };
    assert_eq!(items.len(), 4, "[/Indexed base hival lookup]");
    assert_eq!(items[0].as_name(), Some("Indexed"));
    assert_eq!(items[1].as_name(), Some("DeviceRGB"), "base space survives");
    let hival = items[2].as_integer().expect("/Indexed hival") as u8;
    let lookup = match &items[3] {
        PdfValue::String(bytes) => bytes.0.clone(),
        other => panic!("expected a palette string, got {other:?}"),
    };
    let data = pdf_objects::decode_stream(stream).expect("decode image");
    let samples = unpack_image_samples(&data, width, height, 1, bpc);
    (bpc, hival, lookup, samples)
}

/// Resolve every pixel of a saved Indexed image through its palette and
/// assert the top-right quarter renders `masked` while every other pixel
/// still resolves to the entry the fixture gave it.
fn assert_indexed_masked_top_right(
    lookup: &[u8],
    samples: &[u16],
    original: &[[u8; 3]],
    masked: [u8; 3],
) {
    for y in 0..32u32 {
        for x in 0..32u32 {
            let index = samples[(y * 32 + x) as usize] as usize;
            let entry = lookup
                .get(index * 3..index * 3 + 3)
                .unwrap_or_else(|| panic!("index {index} at ({x},{y}) is outside the palette"));
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            let expected = if inside {
                masked
            } else {
                original[indexed_pixel(x, y, original.len() as u32) as usize]
            };
            assert_eq!(entry, expected, "pixel ({x},{y}) resolved colour");
        }
    }
}

#[test]
fn partial_image_indexed_appends_palette_entry() {
    let pdf = build_partial_image_indexed_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains("nearest palette entry")),
        "an exact fill entry was appended, nothing was approximated: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    let (bpc, hival, lookup, samples) = decode_indexed_image(&saved, "Im1");
    // Masking stays in index space at native depth.
    assert_eq!(bpc, 2, "/BitsPerComponent must survive the rewrite");
    assert_eq!(hival, 3, "the fill colour grew the palette by one entry");
    assert_eq!(lookup.len(), 4 * 3, "four RGB entries");
    assert_indexed_masked_top_right(&lookup, &samples, &INDEXED_PALETTE_RGB, [0, 0, 0]);
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn partial_image_indexed_full_palette_uses_nearest() {
    let pdf = build_partial_image_indexed_full_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("nearest palette entry")),
        "an approximated fill must be reported: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    let (bpc, hival, lookup, samples) = decode_indexed_image(&saved, "Im1");
    assert_eq!(bpc, 2, "/BitsPerComponent must survive the rewrite");
    assert_eq!(hival, 3, "a full palette cannot grow");
    assert_eq!(lookup.len(), 4 * 3, "still four RGB entries");
    // Dark gray is the nearest entry to the black fill.
    assert_indexed_masked_top_right(&lookup, &samples, &INDEXED_PALETTE_RGB_FULL, [16, 16, 16]);
    assert_saved_image_is_plain_flate(&saved);
}

#[test]
fn partial_image_iccbased_masks_pixels() {
    use pdf_objects::PdfValue;
    let pdf = build_partial_image_iccbased_pdf(32, 32);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, pixels) = decode_flate_image(&saved);
    assert_eq!((width, height), (32, 32));
    assert_eq!(pixels.len(), 32 * 32 * 3);
    assert_rgb_gradient_masked_top_right(&pixels);
    assert_saved_image_is_plain_flate(&saved);

    // The profile is untouched: the samples are still ICC RGB, and the
    // masked block is a flat fill written through the same device rule.
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    match page_image_stream(&parsed).dict.get("ColorSpace") {
        Some(PdfValue::Array(items)) => {
            assert_eq!(items[0].as_name(), Some("ICCBased"));
            assert!(
                matches!(items[1], PdfValue::Reference(_)),
                "profile reference should survive, got {:?}",
                items[1]
            );
        }
        other => panic!("expected the [/ICCBased ...] colour space, got {other:?}"),
    }
}

// ---------------------------------------------------------------------
// CCITTFaxDecode: the codec scanned bilevel pages arrive in.
//
// These fixtures are the corpus exception at 16x16 rather than the 32x32
// every other image fixture uses: the encoded bytes below were produced
// with libtiff and verified byte for byte against the decoder, so they
// are pinned data, not something a helper regenerates. The pattern is a
// black 8x8 square in the top-left corner on a white field.
// ---------------------------------------------------------------------

/// CCITT G4 (K = -1), 16x16, top-left 8x8 black square.
const CCITT_G4_SQUARE: &[u8] = &[0x26, 0xa2, 0xff, 0xff, 0xfe, 0x3f, 0xe0, 0x02, 0x00, 0x20];

/// Same pattern, CCITT G3 2D (K = 4), with EOL markers and tag bits.
const CCITT_G3_2D_SQUARE: &[u8] = &[
    0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x19, 0xa8, 0xb3,
    0x00, 0x17, 0x00, 0x19, 0xa8, 0xb3, 0x00, 0x17, 0x00, 0x1d, 0x40, 0x02, 0x80, 0x0e, 0xa0, 0x01,
    0x40, 0x07, 0x50, 0x00, 0xa0, 0x03, 0xa8, 0x00, 0x50,
];

/// The sample the fixture pattern stores at (x, y): 0 is black at 1 bpc
/// DeviceGray, and only the top-left 8x8 square is black.
fn ccitt_square_sample(x: u32, y: u32) -> u16 {
    if x < 8 && y < 8 { 0 } else { 1 }
}

fn build_partial_image_ccitt_g4_pdf() -> Vec<u8> {
    build_partial_image_pdf(
        16,
        16,
        "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode \
         /DecodeParms << /K -1 /Columns 16 /Rows 16 >>",
        CCITT_G4_SQUARE,
    )
}

fn build_partial_image_ccitt_g3_2d_pdf() -> Vec<u8> {
    build_partial_image_pdf(
        16,
        16,
        "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode \
         /DecodeParms << /K 4 /Columns 16 /Rows 16 /EndOfLine true >>",
        CCITT_G3_2D_SQUARE,
    )
}

/// Pixels x in 10..14 and y in 2..6 of the 16x16 image, which sits well
/// inside the white field: the black square survives the mask, so a
/// misplaced rewrite shows up in the pattern rather than hiding in it.
/// The image is drawn 160pt wide at (72, 600), so 10pt per pixel; every
/// edge is inset half a point so float noise cannot move the floor/ceil
/// pixel mapping.
fn ccitt_white_field_plan() -> RedactionPlan {
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 172.5,
            y: 700.5,
            width: 39.0,
            height: 39.0,
            label: None,
        }],
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

/// Every CCITT fixture masks the same rect and re-reads the same pattern,
/// so the assertions live here and each test names its own encoding.
fn assert_ccitt_square_masked(saved: &[u8]) {
    let (width, height, bpc, components, samples) = decode_image_samples(saved, "Im1");
    // Masking happens at native depth, so /Width, /Height and
    // /BitsPerComponent are the ones the fixture wrote.
    assert_eq!((width, height, bpc, components), (16, 16, 1, 1));
    for y in 0..16u32 {
        for x in 0..16u32 {
            let inside = (10..14).contains(&x) && (2..6).contains(&y);
            let expected = if inside { 0 } else { ccitt_square_sample(x, y) };
            assert_eq!(samples[(y * 16 + x) as usize], expected, "pixel ({x},{y})");
        }
    }
    // The fax codec is gone from the saved file, and with it the
    // /DecodeParms that described it.
    assert_saved_image_is_plain_flate(saved);
}

#[test]
fn partial_image_ccitt_g4_masks_pixels() {
    let pdf = build_partial_image_ccitt_g4_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(ccitt_white_field_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    assert_ccitt_square_masked(&saved);
}

#[test]
fn partial_image_ccitt_g3_2d_masks_pixels() {
    let pdf = build_partial_image_ccitt_g3_2d_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(ccitt_white_field_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    assert_ccitt_square_masked(&saved);
}

#[test]
fn full_cover_ccitt_image_drops_to_n() {
    let pdf = build_partial_image_ccitt_g4_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Cover the entire image (and then some).
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 50.0,
                y: 580.0,
                width: 200.0,
                height: 200.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 0);
    assert_eq!(
        report.image_draws_removed, 1,
        "image should be fully dropped"
    );
    assert_eq!(report.image_draws_removed_unsupported, 0);
}

// ---------------------------------------------------------------------
// Alpha-channel masking tests.
//
// An image's information can live entirely in its alpha: a scanned
// signature composited as one flat colour plus a shape-carrying /SMask
// reads as a shape, not as a colour field. Masking only the colour
// channels there changes nothing a reader can see, so the tests below
// assert on the SAVED alpha stream and not only on the base image.
// ---------------------------------------------------------------------

/// Zlib-compress fixture bytes, which every alpha stream below needs.
fn flate_fixture_bytes(raw: &[u8]) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}

/// An image object body wrapping already encoded bytes, ready to be
/// handed to [`build_partial_image_pdf_with_objects`] as a trailing
/// object. The caller supplies every entry that says what the samples
/// mean, the filter included, so the same helper builds an 8 bpc gray
/// `/SMask`, a 1 bpc stencil and an alpha wearing a codec nothing reads.
fn alpha_object_with_entries(width: u32, height: u32, entries: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         {entries} /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    object.extend_from_slice(data);
    object.extend_from_slice(b"\nendstream");
    object
}

/// An 8 bpc DeviceGray Flate `/SMask` object body.
fn alpha_image_object(width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
    alpha_object_with_entries(
        width,
        height,
        "/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &flate_fixture_bytes(samples),
    )
}

/// A 1 bpc stencil `/Mask` object body carrying the 8x8 shape. A stencil
/// sample of 0 marks the area that is painted, so the square is the only
/// part of the base image a reader ever sees.
fn stencil_mask_object() -> Vec<u8> {
    let mut samples = Vec::with_capacity(32 * 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            samples.push(stencil_mask_sample(x, y));
        }
    }
    alpha_object_with_entries(
        32,
        32,
        "/ImageMask true /Filter /FlateDecode",
        &flate_fixture_bytes(&pack_image_samples(&samples, 32, 32, 1, 1)),
    )
}

/// The stored stencil sample at `(x, y)`: 0 paints, so the 8x8 square is
/// the shape the stencil carries.
fn stencil_mask_sample(x: u32, y: u32) -> u16 {
    u16::from(!((18..26).contains(&x) && (4..12).contains(&y)))
}

/// An alpha object wearing `/JPXDecode`. The bytes are a placeholder
/// because nothing ever decodes them: the filter name is rejected before
/// any decode, which is what makes the placeholder honest.
fn jpx_alpha_object() -> Vec<u8> {
    alpha_object_with_entries(
        32,
        32,
        "/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode",
        &[0u8; 8],
    )
}

/// Alpha samples that carry information: a checkerboard of two clearly
/// different opacities, so an alpha the mask path left alone shows up in
/// the saved samples instead of hiding in a flat field.
fn alpha_checkerboard_sample(x: u32, y: u32) -> u16 {
    if (x + y) % 2 == 0 { 40 } else { 220 }
}

fn alpha_checkerboard(width: u32, height: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            raw.push(alpha_checkerboard_sample(x, y) as u8);
        }
    }
    raw
}

/// The 32x32 RGB gradient with a checkerboard `/SMask` of `alpha_dims`,
/// which may be coarser than the base image.
fn build_partial_image_smask_pdf(alpha_dims: (u32, u32)) -> Vec<u8> {
    let (alpha_width, alpha_height) = alpha_dims;
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /SMask 7 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[alpha_image_object(
            alpha_width,
            alpha_height,
            &alpha_checkerboard(alpha_width, alpha_height),
        )],
    )
}

/// The shape the alpha carries in [`build_partial_image_smask_shape_pdf`]:
/// an 8x8 dark square on a light field, sitting inside the redacted
/// quarter of the image.
fn alpha_shape_sample(x: u32, y: u32) -> u16 {
    if (18..26).contains(&x) && (4..12).contains(&y) {
        16
    } else {
        240
    }
}

/// The actual disclosure regression: the base image is a single flat
/// colour, so every pixel of information lives in the alpha. A mask that
/// only rewrites the colour channels here leaves the redacted shape
/// legible at full fidelity.
fn build_partial_image_smask_shape_pdf() -> Vec<u8> {
    let mut flat = Vec::with_capacity(32 * 32 * 3);
    let mut shape = Vec::with_capacity(32 * 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            flat.extend_from_slice(&[200, 0, 0]);
            shape.push(alpha_shape_sample(x, y) as u8);
        }
    }
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /SMask 7 0 R",
        &flate_fixture_bytes(&flat),
        &[alpha_image_object(32, 32, &shape)],
    )
}

/// The gradient fixture with a colour-key `/Mask` whose range covers
/// pure black, which is the default fill colour: kept in place, the
/// masked block would itself become transparent.
fn build_partial_image_colorkey_pdf() -> Vec<u8> {
    build_partial_image_pdf(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Mask [0 0 0 0 0 0]",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
    )
}

/// The gradient with an `/SMask` whose `/Decode [1 0]` inverts it: every
/// stored sample is the complement of the checkerboard, so the alpha
/// renders exactly like [`build_partial_image_smask_pdf`] does. Opaque
/// here is the stored sample 0, and a rewrite that wrote a naive maximum
/// would make the redacted region fully TRANSPARENT instead, which is
/// the precise inverse of the intent.
fn build_partial_image_smask_inverted_pdf() -> Vec<u8> {
    let mut inverted = Vec::with_capacity(32 * 32);
    for y in 0..32u32 {
        for x in 0..32u32 {
            inverted.push(255 - alpha_checkerboard_sample(x, y) as u8);
        }
    }
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /SMask 7 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[alpha_object_with_entries(
            32,
            32,
            "/ColorSpace /DeviceGray /BitsPerComponent 8 /Decode [1 0] /Filter /FlateDecode",
            &flate_fixture_bytes(&inverted),
        )],
    )
}

/// The gradient with a stencil `/Mask`: the shape lives in the stencil,
/// not in the colour channels.
fn build_partial_image_stencil_mask_pdf() -> Vec<u8> {
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Mask 7 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[stencil_mask_object()],
    )
}

/// The gradient carrying BOTH alpha channels at once: an 8 bpc gray
/// `/SMask` and a 1 bpc stencil `/Mask`. Legal, and the case where the
/// masker has two rewrites to compute before it may insert either.
fn build_partial_image_both_alphas_pdf() -> Vec<u8> {
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
         /SMask 7 0 R /Mask 8 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[
            alpha_image_object(32, 32, &alpha_checkerboard(32, 32)),
            stencil_mask_object(),
        ],
    )
}

/// The same pair with the SECOND alpha undecodable: the `/SMask` masks
/// cleanly and the stencil `/Mask` wears `/JPXDecode`, so the group has
/// to fail after one alpha rewrite is already computed and before any of
/// it reaches the document.
fn build_partial_image_both_alphas_jpx_stencil_pdf() -> Vec<u8> {
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
         /SMask 7 0 R /Mask 8 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[
            alpha_image_object(32, 32, &alpha_checkerboard(32, 32)),
            jpx_alpha_object(),
        ],
    )
}

/// A maskable base whose `/SMask` wears `/JPXDecode`.
fn build_partial_image_smask_jpx_pdf() -> Vec<u8> {
    build_partial_image_pdf_with_objects(
        32,
        32,
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /SMask 7 0 R",
        &flate_fixture_bytes(&image_gradient_rgb(32, 32)),
        &[jpx_alpha_object()],
    )
}

/// Decode the alpha image the named page image points at through `key`
/// (`SMask` or `Mask`) and unpack its packed rows into one sample per
/// pixel, so an assertion reads the alpha the same way
/// [`decode_image_samples`] reads colour. Returns (width, height, bpc,
/// samples).
fn decode_alpha_samples(saved: &[u8], name: &str, key: &str) -> (u32, u32, u8, Vec<u16>) {
    decode_alpha_samples_on_page(saved, 0, name, key)
}

fn decode_alpha_samples_on_page(
    saved: &[u8],
    page_index: usize,
    name: &str,
    key: &str,
) -> (u32, u32, u8, Vec<u16>) {
    use pdf_objects::{PdfObject, PdfValue};
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let base = page_image_stream_on_page(&document, page_index, name);
    let alpha_ref = match base.dict.get(key) {
        Some(PdfValue::Reference(reference)) => *reference,
        other => panic!("/{key} should be an indirect reference, got {other:?}"),
    };
    let stream = match document.file.get_object(alpha_ref).expect("alpha object") {
        PdfObject::Stream(stream) => stream,
        _ => panic!("/{key} should point at a stream"),
    };
    let integer = |key: &str| stream.dict.get(key).and_then(|value| value.as_integer());
    let width = integer("Width").expect("alpha /Width") as u32;
    let height = integer("Height").expect("alpha /Height") as u32;
    let bpc = integer("BitsPerComponent").unwrap_or(1) as u8;
    let data = pdf_objects::decode_stream(stream).expect("decode alpha");
    let samples = unpack_image_samples(&data, width, height, 1, bpc);
    (width, height, bpc, samples)
}

/// How many Image XObject streams the saved file still holds. A partial
/// mask leaves exactly the copy-on-write copies behind, so an extra one
/// here is an original a reader could still recover.
fn saved_image_count(saved: &[u8]) -> usize {
    use pdf_objects::PdfObject;
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    document
        .file
        .objects
        .values()
        .filter(|object| match object {
            PdfObject::Stream(stream) => {
                stream.dict.get("Subtype").and_then(|value| value.as_name()) == Some("Image")
            }
            _ => false,
        })
        .count()
}

#[test]
fn partial_image_smask_same_dims_masks_alpha_opaque() {
    let pdf = build_partial_image_smask_pdf((32, 32));
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed, 0, "no whole-image drops");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, bpc, samples) = decode_alpha_samples(&saved, "Im1", "SMask");
    assert_eq!((width, height, bpc), (32, 32, 8));
    for y in 0..32u32 {
        for x in 0..32u32 {
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            let expected = if inside {
                255
            } else {
                alpha_checkerboard_sample(x, y)
            };
            assert_eq!(samples[(y * 32 + x) as usize], expected, "alpha ({x},{y})");
        }
    }
    // Base and alpha copy-on-write copies, and nothing else: the two
    // originals lost their last referent and were swept.
    assert_eq!(
        saved_image_count(&saved),
        2,
        "the original base and alpha streams must not survive"
    );
}

#[test]
fn partial_image_smask_downscaled_covers_fringe() {
    // A 16x16 alpha under a 32x32 base: every base pixel the redaction
    // touches has to land inside the mapped alpha region, so the mapping
    // rounds outward. A translucent fringe around a redaction is a leak.
    let pdf = build_partial_image_smask_pdf((16, 16));
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    // Base pixels x in 3..8 and y in 9..15 of the 32x32 image, drawn
    // 160pt wide at (72, 600), so 5pt per pixel. Every edge is inset half
    // a point so float noise cannot move the floor/ceil pixel mapping.
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::Rect {
                page_index: 0,
                x: 87.5,
                y: 685.5,
                width: 24.0,
                height: 29.0,
                label: None,
            }],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");

    let saved = document.save().expect("save");
    let (width, height, _, samples) = decode_alpha_samples(&saved, "Im1", "SMask");
    assert_eq!((width, height), (16, 16));
    // floor(3/2)=1 to ceil(8/2)=4, and floor(9/2)=4 to ceil(15/2)=8.
    for y in 4..8u32 {
        for x in 1..4u32 {
            assert_eq!(samples[(y * 16 + x) as usize], 255, "alpha ({x},{y})");
        }
    }
    // Outward rounding covers the fringe, it does not swallow the image:
    // an alpha pixel clear of the mapped region keeps its own value.
    assert_eq!(
        samples[(4 * 16 + 6) as usize],
        alpha_checkerboard_sample(6, 4),
        "alpha outside the mapped region must survive"
    );
}

#[test]
fn partial_image_smask_shape_leak_is_destroyed() {
    // The regression this task exists for: the base is one flat colour,
    // so a colour-only mask leaves the redacted shape fully legible in
    // the alpha channel.
    let pdf = build_partial_image_smask_shape_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");

    let saved = document.save().expect("save");
    let (width, height, _, samples) = decode_alpha_samples(&saved, "Im1", "SMask");
    assert_eq!((width, height), (32, 32));
    for y in 0..32u32 {
        for x in 0..32u32 {
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            // The whole 8x8 square sits inside the redacted quarter, so
            // after the mask no sample anywhere still carries it.
            let expected = if inside { 255 } else { 240 };
            assert_eq!(samples[(y * 32 + x) as usize], expected, "alpha ({x},{y})");
        }
    }
    assert_eq!(
        saved_image_count(&saved),
        2,
        "the original alpha carrying the shape must not survive"
    );
}

#[test]
fn partial_image_colorkey_mask_is_dropped() {
    // Colour-key masking makes pixels transparent BY SAMPLE VALUE. This
    // fixture's key range covers pure black, which is the fill, so a
    // surviving /Mask would turn the whole painted block invisible.
    let pdf = build_partial_image_colorkey_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let dict = &page_image_stream(&parsed).dict;
    assert!(
        dict.get("Mask").is_none(),
        "colour-key /Mask must not survive on the masked copy, got {:?}",
        dict.get("Mask")
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("colour-key /Mask dropped")),
        "expected a dropped-colour-key warning, got: {:?}",
        report.warnings
    );
    let (_, _, pixels) = decode_flate_image(&saved);
    assert_rgb_gradient_masked_top_right(&pixels);
}

#[test]
fn undecodable_smask_errors_by_default() {
    use pdf_objects::PdfError;
    // The pre-flight reads the alpha spec too, so an image whose base is
    // maskable but whose /SMask is not still refuses the apply, and
    // refuses it before anything moves.
    let pdf = build_partial_image_smask_jpx_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let before = document.save().expect("save before the rejected apply");

    let error = document
        .apply_redactions(upper_right_quarter_plan())
        .expect_err("an unreadable alpha must refuse the apply by default");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    assert!(
        error.to_string().contains("alpha") && error.to_string().contains("JPXDecode"),
        "the error must name the alpha and the codec, got: {error}"
    );
    assert!(
        error.to_string().contains("page 0: image /Im1"),
        "expected the error to name the page and the image, got: {error}"
    );

    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "a rejected plan must leave the document byte-identical"
    );
}

#[test]
fn partial_image_undecodable_smask_falls_back() {
    use open_redact_pdf::UnsupportedImageFallback;
    // Masking the base while leaving the alpha untouched is the leak
    // this path closes, so an alpha the engine cannot decode has to take
    // the whole image group down with it.
    let pdf = build_partial_image_smask_jpx_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
            ..upper_right_quarter_plan()
        })
        .expect("apply should succeed");
    assert_eq!(report.image_draws_removed_unsupported, 1);
    assert_eq!(report.image_draws_masked, 0, "nothing may be masked");
    assert_eq!(report.image_draws_removed, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("alpha") && warning.contains("JPXDecode")),
        "the warning must name the alpha and the codec, got: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    // The base was dropped at invocation level, so its alpha lost its
    // last referent too: neither may survive as an orphan stream.
    assert_eq!(
        saved_image_count(&saved),
        0,
        "a dropped image must not leave its alpha behind"
    );
}

#[test]
fn partial_image_inverted_smask_masks_alpha_opaque() {
    // Opaque is the alpha's own maximum inverse mapped through its own
    // /Decode. Under [1 0] that stored sample is 0; a rewrite that wrote
    // a naive 255 would make the redacted region fully transparent and
    // uncover whatever the page paints beneath the image.
    let pdf = build_partial_image_smask_inverted_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, bpc, samples) = decode_alpha_samples(&saved, "Im1", "SMask");
    assert_eq!((width, height, bpc), (32, 32, 8));
    for y in 0..32u32 {
        for x in 0..32u32 {
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            let expected = if inside {
                0
            } else {
                255 - alpha_checkerboard_sample(x, y)
            };
            assert_eq!(samples[(y * 32 + x) as usize], expected, "alpha ({x},{y})");
        }
    }
    assert_eq!(saved_image_count(&saved), 2);
}

#[test]
fn partial_image_stencil_mask_is_painted_over_the_region() {
    // A stencil hides everything it does not mark, so leaving it alone
    // would keep the base image's masked block invisible and the shape
    // the stencil carries fully legible. Painting the region makes the
    // fill show through and destroys the shape.
    let pdf = build_partial_image_stencil_mask_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (width, height, bpc, samples) = decode_alpha_samples(&saved, "Im1", "Mask");
    assert_eq!((width, height, bpc), (32, 32, 1));
    for y in 0..32u32 {
        for x in 0..32u32 {
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            // 0 paints. The whole 8x8 square sat inside the redacted
            // quarter, so nothing outside it is painted any more.
            let expected = u16::from(!inside);
            assert_eq!(
                samples[(y * 32 + x) as usize],
                expected,
                "stencil ({x},{y})"
            );
        }
    }
    // The masked copy still declares a stencil, and the original stencil
    // stream is gone from the saved file.
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    assert!(matches!(
        page_image_stream(&parsed).dict.get("Mask"),
        Some(pdf_objects::PdfValue::Reference(_))
    ));
    assert_eq!(saved_image_count(&saved), 2);

    // The base image was masked in the same pass.
    let (_, _, pixels) = decode_flate_image(&saved);
    assert_rgb_gradient_masked_top_right(&pixels);
}

/// Two pages drawing the same Image XObject, which carries a checkerboard
/// `/SMask`. Copy-on-write exists so a shared image survives untouched
/// wherever it was not redacted, and an image that survives has to keep
/// its alpha: a pruned alpha would leave page 1 pointing at nothing.
fn build_shared_smask_two_page_pdf() -> Vec<u8> {
    let content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\n";
    let image_data = flate_fixture_bytes(&image_gradient_rgb(32, 32));
    let alpha_data = flate_fixture_bytes(&alpha_checkerboard(32, 32));

    let mut pdf: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");

    let object = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, number: usize, body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    object(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        2,
        b"<< /Type /Pages /Count 2 /Kids [3 0 R 7 0 R] >>",
    );
    object(
        &mut pdf,
        &mut offsets,
        3,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>",
    );
    let mut content_object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 4, &content_object);
    let mut image_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /SMask 6 0 R /Filter /FlateDecode /Length {} >>\nstream\n",
        image_data.len()
    )
    .into_bytes();
    image_object.extend_from_slice(&image_data);
    image_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 5, &image_object);
    let mut alpha_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceGray \
         /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        alpha_data.len()
    )
    .into_bytes();
    alpha_object.extend_from_slice(&alpha_data);
    alpha_object.extend_from_slice(b"\nendstream");
    object(&mut pdf, &mut offsets, 6, &alpha_object);
    object(
        &mut pdf,
        &mut offsets,
        7,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /XObject << /Im1 5 0 R >> >> /Contents 8 0 R >>",
    );
    object(&mut pdf, &mut offsets, 8, &content_object);

    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

#[test]
fn shared_image_keeps_its_alpha_on_the_page_that_was_not_redacted() {
    // The alpha sweep has to answer two questions at once: drop the alpha
    // a redaction replaced, keep the alpha of an image another page still
    // draws. Getting the second one wrong leaves page 1 with a dangling
    // /SMask reference.
    let pdf = build_shared_smask_two_page_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "only page 0 is redacted");

    let saved = document.save().expect("save");
    let (_, _, _, masked) = decode_alpha_samples_on_page(&saved, 0, "Im1", "SMask");
    let (_, _, _, untouched) = decode_alpha_samples_on_page(&saved, 1, "Im1", "SMask");
    for y in 0..32u32 {
        for x in 0..32u32 {
            let index = (y * 32 + x) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            let original = alpha_checkerboard_sample(x, y);
            assert_eq!(
                masked[index],
                if inside { 255 } else { original },
                "page 0 alpha ({x},{y})"
            );
            assert_eq!(untouched[index], original, "page 1 alpha ({x},{y})");
        }
    }
    // The original pair still serves page 1, and page 0 has its own pair.
    assert_eq!(saved_image_count(&saved), 4);
}

#[test]
fn partial_image_masks_both_alpha_channels_at_once() {
    // An image may carry a soft mask and a stencil mask at the same time.
    // Both are alpha, so both have to be copy-on-written and rewritten,
    // and neither original may survive.
    let pdf = build_partial_image_both_alphas_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");
    assert_eq!(report.image_draws_removed_unsupported, 0);

    let saved = document.save().expect("save");
    let (_, _, smask_bpc, smask) = decode_alpha_samples(&saved, "Im1", "SMask");
    let (_, _, stencil_bpc, stencil) = decode_alpha_samples(&saved, "Im1", "Mask");
    assert_eq!((smask_bpc, stencil_bpc), (8, 1));
    for y in 0..32u32 {
        for x in 0..32u32 {
            let index = (y * 32 + x) as usize;
            let inside = (16..32).contains(&x) && (0..16).contains(&y);
            // Opaque soft mask, painted stencil.
            assert_eq!(
                smask[index],
                if inside {
                    255
                } else {
                    alpha_checkerboard_sample(x, y)
                },
                "smask ({x},{y})"
            );
            assert_eq!(
                stencil[index],
                if inside { 0 } else { stencil_mask_sample(x, y) },
                "stencil ({x},{y})"
            );
        }
    }
    // Base, soft mask and stencil copies, and none of the three
    // originals.
    assert_eq!(
        saved_image_count(&saved),
        3,
        "one copy each, and no surviving original"
    );
    assert_rgb_gradient_masked_top_right(&decode_flate_image(&saved).2);
}

#[test]
fn partial_image_undecodable_second_alpha_leaves_the_group_untouched() {
    use open_redact_pdf::UnsupportedImageFallback;
    // The soft mask masks cleanly; the stencil behind it wears a codec
    // nothing reads. Every fallible step runs before the first insertion,
    // so the group falls back with NOTHING of it in the saved bytes: not
    // the base copy, and not the soft mask copy that was already
    // computed when the stencil failed.
    let pdf = build_partial_image_both_alphas_jpx_stencil_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
            ..upper_right_quarter_plan()
        })
        .expect("apply should succeed");
    assert_eq!(report.image_draws_removed_unsupported, 1);
    assert_eq!(report.image_draws_masked, 0, "nothing may be masked");
    assert_eq!(report.image_draws_removed, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("alpha") && warning.contains("JPXDecode")),
        "the warning must name the alpha and the codec, got: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    assert_eq!(
        saved_image_count(&saved),
        0,
        "a half-applied group must leave no image stream at all"
    );
}

/// The gradient plus its checkerboard `/SMask`, reached through an
/// INDIRECT `Resources /XObject` dictionary. Rewiring a name inside an
/// indirect dictionary clones it, so this is the fixture that exercises
/// the stale copy the clone leaves behind. `page_count` of 2 makes both
/// pages share that one dictionary; `indirect_resources` puts each page's
/// whole `/Resources` behind a reference too, which strands a second
/// dictionary still pointing at the first.
fn build_indirect_xobject_dict_pdf(page_count: usize, indirect_resources: bool) -> Vec<u8> {
    let content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\n";
    let mut content_object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    let image_data = flate_fixture_bytes(&image_gradient_rgb(32, 32));
    let mut image_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /SMask 6 0 R /Filter /FlateDecode /Length {} >>\nstream\n",
        image_data.len()
    )
    .into_bytes();
    image_object.extend_from_slice(&image_data);
    image_object.extend_from_slice(b"\nendstream");

    // 1 catalog, 2 pages, 3 page 0, 4 content 0, 5 image, 6 alpha, 7 the
    // shared indirect /XObject dict, then the indirect /Resources dict
    // when the fixture asks for one, then page 1 and its content.
    let resources_dict = "<< /XObject 7 0 R >>";
    let resources_entry = if indirect_resources {
        "8 0 R"
    } else {
        resources_dict
    };
    let second_page = if indirect_resources { 9 } else { 8 };
    let page = |number: usize| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources {resources_entry} /Contents {} 0 R >>",
            number + 1
        )
    };
    let kids = if page_count == 2 {
        format!("[3 0 R {second_page} 0 R]")
    } else {
        "[3 0 R]".to_string()
    };

    let mut bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!("<< /Type /Pages /Count {page_count} /Kids {kids} >>").into_bytes(),
        page(3).into_bytes(),
        content_object.clone(),
        image_object,
        alpha_image_object(32, 32, &alpha_checkerboard(32, 32)),
        b"<< /Im1 5 0 R >>".to_vec(),
    ];
    if indirect_resources {
        bodies.push(resources_dict.as_bytes().to_vec());
    }
    if page_count == 2 {
        bodies.push(page(second_page).into_bytes());
        bodies.push(content_object);
    }

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let mut offsets: Vec<usize> = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

/// Assert none of `object_numbers` survives in the saved file. The writer
/// emits every object it holds, reachable or not, so an object left
/// behind by a rewrite is an object shipped to the reader.
fn assert_objects_absent(saved: &[u8], object_numbers: &[u32]) {
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    for number in object_numbers {
        let object_ref = pdf_objects::ObjectRef {
            object_number: *number,
            generation: 0,
        };
        assert!(
            !document.file.objects.contains_key(&object_ref),
            "object {number} 0 must not survive in the saved file"
        );
    }
}

#[test]
fn indirect_xobject_dict_rewire_drops_the_stale_dict_and_the_original() {
    // Rewiring a name inside an indirect /XObject dict clones the dict.
    // The clone the page no longer uses still names the ORIGINAL image,
    // and through it the original alpha, so leaving it behind ships the
    // unmasked pixels in the saved bytes.
    let pdf = build_indirect_xobject_dict_pdf(1, false);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");

    let saved = document.save().expect("save");
    // 7 is the stale dict, 5 the image it named, 6 that image's alpha.
    assert_objects_absent(&saved, &[5, 6, 7]);
    assert_eq!(
        saved_image_count(&saved),
        2,
        "only the masked base and its masked alpha may survive"
    );
}

#[test]
fn indirect_page_resources_rewire_drops_the_whole_stale_chain() {
    // Same rewire with the page's /Resources indirect as well. The
    // stranded /Resources object still points at the stale /XObject
    // dict, which still points at the original image, so collecting only
    // the innermost dictionary would leave the chain intact.
    let pdf = build_indirect_xobject_dict_pdf(1, true);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "expected one partial mask");

    let saved = document.save().expect("save");
    // 8 is the stale /Resources dict, 7 the stale /XObject dict.
    assert_objects_absent(&saved, &[5, 6, 7, 8]);
    assert_eq!(saved_image_count(&saved), 2);
}

#[test]
fn shared_indirect_xobject_dict_survives_for_the_page_that_was_not_redacted() {
    // The other side of the same sweep: two pages share the indirect
    // dict and only one is redacted, so the dict, the original image and
    // its alpha all have to stay exactly as they were.
    let pdf = build_indirect_xobject_dict_pdf(2, false);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "only page 0 is redacted");

    let saved = document.save().expect("save");
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let page1_image = page_image_stream_on_page(&parsed, 1, "Im1");
    assert_eq!(
        pdf_objects::decode_stream(page1_image).expect("decode page 1 image"),
        image_gradient_rgb(32, 32),
        "page 1 must still draw the untouched gradient"
    );
    let (_, _, _, untouched) = decode_alpha_samples_on_page(&saved, 1, "Im1", "SMask");
    for y in 0..32u32 {
        for x in 0..32u32 {
            assert_eq!(
                untouched[(y * 32 + x) as usize],
                alpha_checkerboard_sample(x, y),
                "page 1 alpha ({x},{y})"
            );
        }
    }
    // The original pair still serves page 1, and page 0 has its own.
    assert_eq!(saved_image_count(&saved), 4);
}

/// A page whose indirect `/XObject` dictionary carries BOTH a Form that
/// intersects one target and an image partially overlapped by another.
/// Form redaction inlines that dictionary before the mask loop ever
/// runs, so this is the shape where the mask loop finds nothing indirect
/// left to record and the original image would ship unregistered.
fn build_form_and_partial_image_indirect_dict_pdf() -> Vec<u8> {
    let page_content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\nq\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n";
    let form_content = "BT\n/F1 12 Tf\n0 5 Td\n(Form secret) Tj\nET\n";

    let image_data = flate_fixture_bytes(&image_gradient_rgb(32, 32));
    let mut image_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /SMask 7 0 R /Filter /FlateDecode /Length {} >>\nstream\n",
        image_data.len()
    )
    .into_bytes();
    image_object.extend_from_slice(&image_data);
    image_object.extend_from_slice(b"\nendstream");

    let mut content_object = format!("<< /Length {} >>\nstream\n", page_content.len()).into_bytes();
    content_object.extend_from_slice(page_content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    let mut form_object = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 120 20] \
         /Resources << /Font << /F1 5 0 R >> >> /Length {} >>\nstream\n",
        form_content.len()
    )
    .into_bytes();
    form_object.extend_from_slice(form_content.as_bytes());
    form_object.extend_from_slice(b"\nendstream");

    // 1 catalog, 2 pages, 3 page, 4 content, 5 font, 6 image, 7 alpha,
    // 8 form, 9 the indirect /XObject dict naming the image and the form.
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject 9 0 R >> /Contents 4 0 R >>"
            .to_vec(),
        content_object,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
        image_object,
        alpha_image_object(32, 32, &alpha_checkerboard(32, 32)),
        form_object,
        b"<< /Im1 6 0 R /Fm1 8 0 R >>".to_vec(),
    ];
    assemble_numbered_pdf(&bodies)
}

/// Two pages that own no `/Resources` at all and inherit one from the
/// `/Pages` node. Redacting one of them cannot collect the inherited
/// dictionary: the ancestor still names it, and proving no other page
/// reads it needs cross-page analysis this engine does not do.
fn build_inherited_resources_two_page_pdf() -> Vec<u8> {
    let content = "q\n160 0 0 160 72 600 cm\n/Im1 Do\nQ\n";
    let mut content_object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    let image_data = flate_fixture_bytes(&image_gradient_rgb(32, 32));
    let mut image_object = format!(
        "<< /Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB \
         /BitsPerComponent 8 /SMask 9 0 R /Filter /FlateDecode /Length {} >>\nstream\n",
        image_data.len()
    )
    .into_bytes();
    image_object.extend_from_slice(&image_data);
    image_object.extend_from_slice(b"\nendstream");

    // 1 catalog, 2 pages (carrying the inherited /Resources), 3 page 0,
    // 4 content 0, 5 page 1, 6 content 1, 7 the /XObject dict,
    // 8 image, 9 alpha.
    let page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents ";
    let mut page0 = page.to_vec();
    page0.extend_from_slice(b"4 0 R >>");
    let mut page1 = page.to_vec();
    page1.extend_from_slice(b"6 0 R >>");
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 2 /Kids [3 0 R 5 0 R] /Resources << /XObject 7 0 R >> >>".to_vec(),
        page0,
        content_object.clone(),
        page1,
        content_object,
        b"<< /Im1 8 0 R >>".to_vec(),
        image_object,
        alpha_image_object(32, 32, &alpha_checkerboard(32, 32)),
    ];
    assemble_numbered_pdf(&bodies)
}

/// Wrap object bodies numbered 1..=n in a classic-xref PDF whose trailer
/// names object 1 as the catalog.
fn assemble_numbered_pdf(bodies: &[Vec<u8>]) -> Vec<u8> {
    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.7\n");
    let mut offsets: Vec<usize> = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let size = offsets.len() + 1;
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {size}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\n").as_bytes());
    pdf.extend_from_slice(format!("startxref\n{xref_offset}\n%%EOF\n").as_bytes());
    pdf
}

/// Assert every one of `object_numbers` is still in the saved file.
fn assert_objects_present(saved: &[u8], object_numbers: &[u32]) {
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    for number in object_numbers {
        let object_ref = pdf_objects::ObjectRef {
            object_number: *number,
            generation: 0,
        };
        assert!(
            document.file.objects.contains_key(&object_ref),
            "object {number} 0 must survive in the saved file"
        );
    }
}

/// The warning that says a masked image's original raster is still in the
/// saved file because something this apply could not rewrite names it.
/// Deliberately the image-specific half of the sentence: the Form warning
/// shares the tail, and an assertion that matched both could not tell
/// which kind of original survived.
const SURVIVING_ORIGINAL_WARNING: &str = "original image object remains referenced";

/// Assert page `page_index` still draws the untouched gradient with its
/// untouched checkerboard alpha.
fn assert_page_draws_the_original_image(saved: &[u8], page_index: usize) {
    let parsed = parse_pdf(saved).expect("saved PDF should reopen");
    let image = page_image_stream_on_page(&parsed, page_index, "Im1");
    assert_eq!(
        pdf_objects::decode_stream(image).expect("decode image"),
        image_gradient_rgb(32, 32),
        "page {page_index} must still draw the untouched gradient"
    );
    let (_, _, _, alpha) = decode_alpha_samples_on_page(saved, page_index, "Im1", "SMask");
    for y in 0..32u32 {
        for x in 0..32u32 {
            assert_eq!(
                alpha[(y * 32 + x) as usize],
                alpha_checkerboard_sample(x, y),
                "page {page_index} alpha ({x},{y})"
            );
        }
    }
}

#[test]
fn form_rewrite_does_not_strand_the_original_of_a_masked_image() {
    // Form redaction inlines the page's indirect /XObject dictionary
    // before the mask loop runs, so the mask loop finds a direct dict and
    // has nothing indirect of its own to record. The dictionary the Form
    // rewrite displaced still names the ORIGINAL image, so unless that
    // rewrite registers it too, the unmasked raster ships.
    let pdf = build_form_and_partial_image_indirect_dict_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 152.0,
                    y: 680.0,
                    width: 80.0,
                    height: 80.0,
                    label: None,
                },
                RedactionTarget::Rect {
                    page_index: 0,
                    x: 295.0,
                    y: 295.0,
                    width: 130.0,
                    height: 30.0,
                    label: None,
                },
            ],
            remove_intersecting_annotations: Some(false),
            strip_metadata: Some(false),
            strip_attachments: Some(false),
            ..Default::default()
        })
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1, "the Form was redacted");
    assert_eq!(report.image_draws_masked, 1, "the image was partly masked");

    let saved = document.save().expect("save");
    // 9 is the /XObject dict the Form rewrite inlined, 6 the image it
    // named and 7 that image's alpha.
    assert_objects_absent(&saved, &[6, 7, 9]);
    assert_eq!(
        saved_image_count(&saved),
        2,
        "only the masked base and its masked alpha may survive"
    );
    // Nothing retained the original, so nothing should claim otherwise.
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_ORIGINAL_WARNING)),
        "the original was collected, so no survival warning is due: {:?}",
        report.warnings
    );
}

#[test]
fn inherited_resources_keep_the_original_and_the_report_says_so() {
    // Both pages inherit one /Resources from the /Pages node. Redacting
    // one page cannot collect that dictionary: the ancestor still names
    // it, and rewriting an ancestor's resources needs proof no other page
    // reads them. So the original raster stays, and the caller is told.
    let pdf = build_inherited_resources_two_page_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "only page 0 is redacted");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_ORIGINAL_WARNING)),
        "a surviving original must be reported, got: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    // The inherited chain and everything it names is still live.
    assert_objects_present(&saved, &[7, 8, 9]);
    assert_page_draws_the_original_image(&saved, 1);
    let (_, _, _, masked) = decode_alpha_samples_on_page(&saved, 0, "Im1", "SMask");
    assert_eq!(masked[16], 255, "page 0 alpha is opaque over the redaction");
}

#[test]
fn shared_indirect_page_resources_survive_for_the_page_that_was_not_redacted() {
    // The other direction of the /Resources registration: two pages share
    // one indirect /Resources object, so it, the /XObject dict it names,
    // the original image and its alpha all have to stay.
    let pdf = build_indirect_xobject_dict_pdf(2, true);
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(upper_right_quarter_plan())
        .expect("redaction should succeed");
    assert_eq!(report.image_draws_masked, 1, "only page 0 is redacted");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_ORIGINAL_WARNING)),
        "a surviving original must be reported, got: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    // 8 is the shared /Resources, 7 the /XObject dict it names.
    assert_objects_present(&saved, &[5, 6, 7, 8]);
    assert_page_draws_the_original_image(&saved, 1);
    assert_eq!(saved_image_count(&saved), 4);
}

// ---------------------------------------------------------------------
// Form XObject copy-on-write originals.
//
// Redacting a Form allocates a per-page copy and repoints the page at
// it. The Form it replaced still holds the unredacted operations, and
// the writer emits every object whether or not anything reaches it, so
// an original nothing points at any more ships the very text the
// redaction removed. The fixtures below write their Form streams
// UNCOMPRESSED on purpose: a surviving original then shows up as its own
// plain text in the saved bytes, which is what makes the byte assertion
// mean what it reads as.
// ---------------------------------------------------------------------

const FORM_SECRET: &[u8] = b"Form secret";

const HELVETICA_FONT_OBJECT: &[u8] =
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// An uncompressed Form XObject object body drawing `text` through /F1.
fn plain_form_object(resources: &str, text: &str) -> Vec<u8> {
    let content = format!("BT\n/F1 12 Tf\n0 5 Td\n({text}) Tj\nET\n");
    let mut object = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 120 20] /Resources {resources} \
         /Length {} >>\nstream\n",
        content.len()
    )
    .into_bytes();
    object.extend_from_slice(content.as_bytes());
    object.extend_from_slice(b"\nendstream");
    object
}

fn plain_content_object(content: &str) -> Vec<u8> {
    let mut object = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    object.extend_from_slice(content.as_bytes());
    object.extend_from_slice(b"\nendstream");
    object
}

/// One page drawing one Form at (300, 300). Object 6 is the Form.
fn build_redacted_form_pdf() -> Vec<u8> {
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Form secret"),
    ];
    assemble_numbered_pdf(&bodies)
}

/// Two pages drawing the SAME Form. Object 6 is the Form; only page 0 is
/// redacted, so page 1 must keep drawing the original.
fn build_shared_form_two_page_pdf() -> Vec<u8> {
    let content = "q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n";
    let page = |contents: usize| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> \
             /Contents {contents} 0 R >>"
        )
        .into_bytes()
    };
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 2 /Kids [3 0 R 7 0 R] >>".to_vec(),
        page(4),
        plain_content_object(content),
        HELVETICA_FONT_OBJECT.to_vec(),
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Form secret"),
        page(8),
        plain_content_object(content),
    ];
    assemble_numbered_pdf(&bodies)
}

/// One page drawing an outer Form that draws an inner Form, both over the
/// same target. Object 6 is the outer Form, object 7 the inner one, and
/// only the outer one is named by the page.
fn build_nested_redacted_form_pdf() -> Vec<u8> {
    let outer_content =
        "BT\n/F1 12 Tf\n0 5 Td\n(Form secret) Tj\nET\nq\n1 0 0 1 0 0 cm\n/Fm2 Do\nQ\n";
    let mut outer = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 120 20] \
         /Resources << /Font << /F1 5 0 R >> /XObject << /Fm2 7 0 R >> >> \
         /Length {} >>\nstream\n",
        outer_content.len()
    )
    .into_bytes();
    outer.extend_from_slice(outer_content.as_bytes());
    outer.extend_from_slice(b"\nendstream");

    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        outer,
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Inner secret"),
    ];
    assemble_numbered_pdf(&bodies)
}

/// Strip-mode plan whose rect covers a Form placed at (300, 300) with a
/// 120x20 BBox, with a margin on every side. Strip keeps the saved bytes
/// free of an overlay, so a literal search for the Form's text answers
/// only the question the test is asking.
fn form_target_strip_plan() -> RedactionPlan {
    use open_redact_pdf::RedactionMode;
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 295.0,
            y: 295.0,
            width: 130.0,
            height: 30.0,
            label: None,
        }],
        mode: Some(RedactionMode::Strip),
        remove_intersecting_annotations: Some(false),
        strip_metadata: Some(false),
        strip_attachments: Some(false),
        ..Default::default()
    }
}

/// True when the saved bytes literally contain `needle`.
fn saved_bytes_contain(saved: &[u8], needle: &[u8]) -> bool {
    saved.windows(needle.len()).any(|window| window == needle)
}

/// The warning that says a redacted Form's original is still in the file.
const SURVIVING_FORM_WARNING: &str = "original Form object remains referenced";

#[test]
fn redacted_form_original_is_pruned_when_no_other_page_shares_it() {
    let pdf = build_redacted_form_pdf();
    assert!(
        saved_bytes_contain(&pdf, FORM_SECRET),
        "the fixture must carry its Form text in the clear"
    );
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1, "the Form was redacted");
    assert!(
        report.text_glyphs_removed > 0,
        "the Form's glyphs were actually removed"
    );

    let saved = document.save().expect("save");
    // Object 6 is the Form the copy replaced. Nothing else names it, so
    // it must not reach the saved file, and neither must its text.
    assert_objects_absent(&saved, &[6]);
    assert!(
        !saved_bytes_contain(&saved, FORM_SECRET),
        "the unredacted Form content must not survive in the saved bytes"
    );
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_FORM_WARNING)),
        "the original was collected, so no survival warning is due: {:?}",
        report.warnings
    );
}

#[test]
fn shared_form_original_survives_for_the_page_that_was_not_redacted() {
    // The other direction: page 1 still draws the Form, so the original
    // has to stay, and the report has to say the unredacted content is
    // still in the file.
    let pdf = build_shared_form_two_page_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1, "only page 0 is redacted");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_FORM_WARNING)),
        "a surviving Form original must be reported, got: {:?}",
        report.warnings
    );

    let saved = document.save().expect("save");
    assert_objects_present(&saved, &[6]);
    let parsed = parse_pdf(&saved).expect("saved PDF should reopen");
    let page1_form = parsed.pages[1]
        .resources
        .get("XObject")
        .and_then(|value| parsed.file.resolve_dict(value).ok())
        .and_then(|dict| dict.get("Fm1").cloned())
        .expect("page 1 keeps an /Fm1 entry");
    assert_eq!(
        page1_form,
        pdf_objects::PdfValue::Reference(pdf_objects::ObjectRef {
            object_number: 6,
            generation: 0,
        }),
        "page 1 must still draw the original Form"
    );
    assert!(
        saved_bytes_contain(&saved, FORM_SECRET),
        "page 1 legitimately still draws the original content"
    );
}

#[test]
fn nested_redacted_form_originals_cascade_out_of_the_file() {
    // The outer original is the only thing naming the inner original, so
    // once the sweep proves the outer dead it stops counting references
    // out of it, and the inner one falls on the next pass.
    let pdf = build_nested_redacted_form_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(
        report.form_xobjects_rewritten, 1,
        "one top-level Form invocation was rewritten"
    );
    // Both Forms had their text removed: 11 glyphs for the outer plus 12
    // for the inner. The inner count is what proves the recursion carried
    // the redaction all the way down, not just the copy.
    assert_eq!(report.text_glyphs_removed, 23);

    let saved = document.save().expect("save");
    // 6 is the outer Form, 7 the inner one it named.
    assert_objects_absent(&saved, &[6, 7]);
    assert!(
        !saved_bytes_contain(&saved, FORM_SECRET),
        "the unredacted outer Form content must not survive"
    );
    assert!(
        !saved_bytes_contain(&saved, b"Inner secret"),
        "the unredacted inner Form content must not survive"
    );
}

/// An uncompressed outer Form drawing `Form secret` and then invoking
/// /Fm2, with its `/Resources` entry supplied by the caller so the same
/// shape can be built with a direct dictionary or an indirect one.
fn nested_outer_form_object(resources_entry: &str) -> Vec<u8> {
    let content = "BT\n/F1 12 Tf\n0 5 Td\n(Form secret) Tj\nET\nq\n1 0 0 1 0 0 cm\n/Fm2 Do\nQ\n";
    let mut object = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 120 20] /Resources {resources_entry} \
         /Length {} >>\nstream\n",
        content.len()
    )
    .into_bytes();
    object.extend_from_slice(content.as_bytes());
    object.extend_from_slice(b"\nendstream");
    object
}

/// Page 0 draws outer Form 6, which draws inner Form 7. Page 1 draws
/// Form 7 DIRECTLY and is not redacted. So the outer original loses its
/// last referent and is collected while the inner original is legitimately
/// retained: the shape where reporting only the outer one reports nothing.
fn build_nested_form_with_shared_inner_pdf() -> Vec<u8> {
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 2 /Kids [3 0 R 8 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        nested_outer_form_object("<< /Font << /F1 5 0 R >> /XObject << /Fm2 7 0 R >> >>"),
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Inner secret"),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm2 7 0 R >> >> /Contents 9 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 100 100 cm\n/Fm2 Do\nQ\n"),
    ];
    assemble_numbered_pdf(&bodies)
}

/// One page, outer Form 6 whose own `/Resources` (8) and `/XObject` map
/// (9) are INDIRECT objects, reaching inner Form 7. Redacting the outer
/// Form inlines both dictionaries, so both are stranded; if they were
/// left in the file they would keep naming the inner original forever.
fn build_nested_form_indirect_resources_pdf() -> Vec<u8> {
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        nested_outer_form_object("8 0 R"),
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Inner secret"),
        b"<< /Font << /F1 5 0 R >> /XObject 9 0 R >>".to_vec(),
        b"<< /Fm2 7 0 R >>".to_vec(),
    ];
    assemble_numbered_pdf(&bodies)
}

/// The warning that names a retained nested Form original by object.
const SURVIVING_NESTED_FORM_WARNING: &str = "a nested Form original";

#[test]
fn retained_nested_form_original_is_reported_on_its_own() {
    // The outer original is collected and the inner one is not, because
    // an unredacted page draws the inner Form directly. Reporting only
    // the outer original would emit nothing at all here, and a consumer
    // who does not know the inner Form's unredacted text is still in the
    // file cannot decide what to do about it.
    let pdf = build_nested_form_with_shared_inner_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1, "only page 0 is redacted");

    let saved = document.save().expect("save");
    // 6 lost its last referent; 7 is still drawn by page 1.
    assert_objects_absent(&saved, &[6]);
    assert_objects_present(&saved, &[7]);
    assert!(
        !saved_bytes_contain(&saved, FORM_SECRET),
        "the collected outer original must not survive"
    );
    assert!(
        saved_bytes_contain(&saved, b"Inner secret"),
        "page 1 legitimately still draws the inner Form"
    );
    // The outer original is gone, so its own warning is correctly not
    // raised, and the nested one has to carry the report by itself.
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_FORM_WARNING)),
        "the outer original was collected, so no outer warning is due: {:?}",
        report.warnings
    );
    assert!(
        report.warnings.iter().any(|warning| {
            warning.contains(SURVIVING_NESTED_FORM_WARNING) && warning.contains("(7 0 R)")
        }),
        "the retained nested original must be reported by object number, got: {:?}",
        report.warnings
    );
}

#[test]
fn indirect_form_resources_do_not_strand_the_inner_original() {
    // The outer Form reaches the inner one through two indirect
    // dictionaries. Redacting the outer Form inlines both; left in the
    // file they would name the inner original forever, so the inner
    // Form's unredacted text would ship with nothing reporting it.
    let pdf = build_nested_form_indirect_resources_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1);
    // 11 glyphs for the outer Form plus 12 for the inner one, the same
    // count as the direct-resources sibling above. Whether the outer
    // Form's /Resources and its /XObject map are direct dictionaries or
    // indirect objects is a writer's choice that says nothing about the
    // page, so it must not change what extraction sees or what the
    // rewrite removes.
    assert_eq!(report.text_glyphs_removed, 23);

    let saved = document.save().expect("save");
    // 6 outer Form, 7 inner Form, 8 the outer's /Resources, 9 its
    // /XObject map. Nothing else names any of them, and without the
    // registration of 8 and 9 the sweep would keep naming 7 forever.
    assert_objects_absent(&saved, &[6, 7, 8, 9]);
    assert!(
        !saved_bytes_contain(&saved, FORM_SECRET),
        "the unredacted outer Form content must not survive"
    );
    assert!(
        !saved_bytes_contain(&saved, b"Inner secret"),
        "the inner Form's text must not survive in the copy either"
    );
    // Everything was collected, so nothing is due to be reported.
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.contains(SURVIVING_NESTED_FORM_WARNING)),
        "nothing was retained, so no nested warning is due: {:?}",
        report.warnings
    );
}

// ---------------------------------------------------------------------
// Indirect references on the extraction path.
//
// Every entry these fixtures reach for is legal as a direct object OR as
// an indirect reference, and a writer's choice between the two says
// nothing about the page. Extraction that reads only the direct spelling
// loses the text or the geometry behind the other one, silently: the
// redaction pass resolves the same entries through the file, so it finds
// the Form, copies it, counts it rewritten, and paints the overlay over
// text extraction never handed it. Each fixture below is the indirect
// spelling of a shape the direct-spelling tests above already cover.
// ---------------------------------------------------------------------

/// One page whose `Resources /XObject` map is an INDIRECT object (7),
/// naming Form 6, which draws `Form secret`. Same shape as
/// [`build_redacted_form_pdf`] with one reference added.
fn build_indirect_xobject_map_pdf() -> Vec<u8> {
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject 7 0 R >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        plain_form_object("<< /Font << /F1 5 0 R >> >>", "Form secret"),
        b"<< /Fm1 6 0 R >>".to_vec(),
    ];
    assemble_numbered_pdf(&bodies)
}

#[test]
fn text_in_a_form_behind_an_indirect_xobject_map_extracts() {
    let document =
        PdfDocument::open(&build_indirect_xobject_map_pdf()).expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(
        extracted.text.contains("Form secret"),
        "the Form's text must extract through an indirect /XObject map, got: {:?}",
        extracted.text
    );

    // The glyphs have to carry the Form's placement too, not just its
    // characters: the content stream puts the Form at (300, 300) and the
    // Form's own text at 5pt above its origin.
    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert_eq!(glyphs.len(), 11, "\"Form secret\" is eleven glyphs");
    let first = glyphs[0].quad.bounding_rect();
    assert!(
        (first.x - 300.0).abs() < 0.01 && (first.y - 303.56).abs() < 0.01,
        "the first glyph should sit at the Form's placement, got {first:?}"
    );
}

#[test]
fn text_in_a_form_behind_an_indirect_xobject_map_is_searchable() {
    let document =
        PdfDocument::open(&build_indirect_xobject_map_pdf()).expect("fixture should open");

    let matches = document
        .search_text(0, "Form secret")
        .expect("search should succeed");
    assert_eq!(
        matches.len(),
        1,
        "the Form's text must be findable, got {matches:?}"
    );
    let rect = matches[0]
        .quads
        .first()
        .expect("a match carries geometry")
        .bounding_rect();
    assert!(
        (rect.x - 300.0).abs() < 1.0,
        "the match must land on the Form's placement, got {rect:?}"
    );
}

#[test]
fn a_form_behind_an_indirect_xobject_map_is_actually_redacted() {
    // The whole point of the two tests above: what extraction cannot see
    // the rewrite cannot remove, and the overlay would then ship over
    // live text.
    let mut document =
        PdfDocument::open(&build_indirect_xobject_map_pdf()).expect("fixture should open");

    let report = document
        .apply_redactions(form_target_strip_plan())
        .expect("redaction should succeed");
    assert_eq!(report.form_xobjects_rewritten, 1);
    assert_eq!(report.text_glyphs_removed, 11);

    let saved = document.save().expect("save");
    assert!(
        !saved_bytes_contain(&saved, FORM_SECRET),
        "the Form's text must not survive the redaction"
    );
}

/// One page drawing Form 6 at (300, 300) with the Form stream dictionary's
/// `/Subtype` and `/Matrix` entries spelled by the caller, so the same
/// shape can be built with direct values or with references into `extra`,
/// whose objects are numbered from 7.
fn build_form_dict_entry_pdf(subtype: &str, matrix: &str, extra: &[&str]) -> Vec<u8> {
    let content = "BT\n/F1 12 Tf\n0 5 Td\n(Form secret) Tj\nET\n";
    let mut form = format!(
        "<< /Type /XObject /Subtype {subtype} /BBox [0 0 120 20] /Matrix {matrix} \
         /Resources << /Font << /F1 5 0 R >> >> /Length {} >>\nstream\n",
        content.len()
    )
    .into_bytes();
    form.extend_from_slice(content.as_bytes());
    form.extend_from_slice(b"\nendstream");

    let mut bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("q\n1 0 0 1 300 300 cm\n/Fm1 Do\nQ\n"),
        HELVETICA_FONT_OBJECT.to_vec(),
        form,
    ];
    bodies.extend(extra.iter().map(|body| body.as_bytes().to_vec()));
    assemble_numbered_pdf(&bodies)
}

#[test]
fn a_form_whose_subtype_is_indirect_still_reads_as_a_form() {
    // An XObject whose /Subtype does not read as /Form is skipped as an
    // image, silently, because images carry no text. A reference is not a
    // name, so an unresolved /Subtype turns every Form behind it into an
    // image and drops its glyphs on the floor.
    let document = PdfDocument::open(&build_form_dict_entry_pdf(
        "7 0 R",
        "[1 0 0 1 0 0]",
        &["/Form"],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(
        extracted.text.contains("Form secret"),
        "an indirect /Subtype must still identify a Form, got: {:?}",
        extracted.text
    );
}

#[test]
fn an_indirect_form_matrix_still_places_the_forms_text() {
    // /Matrix maps Form space into the space the Do sits in. Ignoring it
    // does not lose the text, it moves it: the glyphs land at coordinates
    // no target drawn over the visible ink would ever cover.
    let document = PdfDocument::open(&build_form_dict_entry_pdf(
        "/Form",
        "7 0 R",
        &["[1 0 0 1 40 0]"],
    ))
    .expect("fixture should open");

    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert_eq!(glyphs.len(), 11, "\"Form secret\" is eleven glyphs");
    assert!(
        (glyphs[0].bbox.x - 340.0).abs() < 0.01,
        "the Form's /Matrix must shift the text 40pt right of (300, 300), got {:?}",
        glyphs[0].bbox
    );
}

/// One page drawing `content` through `/F1`, whose font dictionary body is
/// `font` (object 5), plus any `extra` objects numbered from 6.
fn build_single_font_page_pdf(font: &str, content: &str, extra: &[&str]) -> Vec<u8> {
    let mut bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object(content),
        font.as_bytes().to_vec(),
    ];
    bodies.extend(extra.iter().map(|body| body.as_bytes().to_vec()));
    assemble_numbered_pdf(&bodies)
}

#[test]
fn an_indirect_font_subtype_still_selects_the_font_program() {
    // /Subtype decides which loader runs. A reference reads as the empty
    // name, which is no supported subtype at all, so the whole page fails
    // to extract rather than one entry falling back.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype 6 0 R /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        "BT\n/F1 12 Tf\n100 700 Td\n(Hi) Tj\nET\n",
        &["/Type1"],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(extracted.text, "Hi");
}

#[test]
fn indirect_first_char_and_widths_still_give_the_glyphs_their_advances() {
    // A /Widths entry read as absent gives the codes the widths of standard
    // Helvetica, which moves every glyph after the first one. Match geometry
    // is built from those advances, so a redaction rect derived from a
    // search lands next to the text instead of on it.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding \
          /FirstChar 6 0 R /LastChar 66 /Widths 7 0 R >>",
        "BT\n/F1 10 Tf\n100 700 Td\n(AB) Tj\nET\n",
        &["65", "[1000 1000]"],
    ))
    .expect("fixture should open");

    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert_eq!(glyphs.len(), 2);
    assert_eq!(
        glyphs[0].width_units, 1000.0,
        "the /Widths entry for the /FirstChar code must be the one that is read"
    );
    assert!(
        (glyphs[1].bbox.x - 110.0).abs() < 0.01,
        "the second glyph should sit a full 1000-unit em to the right, got {:?}",
        glyphs[1].bbox
    );
}

#[test]
fn an_encoding_name_behind_a_reference_still_decodes_its_bytes() {
    // /Encoding is a name or a dictionary, and either may sit behind a
    // reference. Reading a reference as neither leaves the identity
    // fallback in place, which answers every non-ASCII byte with U+FFFD:
    // text that is on the page, extracted as a character no query can
    // ever match.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 6 0 R >>",
        "BT\n/F1 12 Tf\n100 700 Td\n(Caff\\350) Tj\nET\n",
        &["/WinAnsiEncoding"],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(extracted.text, "Caff\u{E8}");
    assert!(
        document
            .search_text(0, "caff\u{E8}")
            .expect("search should succeed")
            .len()
            == 1,
        "the decoded word must be findable"
    );
}

#[test]
fn indirect_base_encoding_and_differences_still_decode_their_codes() {
    // Both entries of an /Encoding dictionary may be references. Losing
    // /BaseEncoding drops the page back to the identity fallback and
    // losing /Differences drops the per-code overrides, so the same byte
    // extracts as a different character than the one drawn.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 6 0 R >>",
        "BT\n/F1 12 Tf\n100 700 Td\n(A\\350) Tj\nET\n",
        &[
            "<< /Type /Encoding /BaseEncoding 7 0 R /Differences 8 0 R >>",
            "/WinAnsiEncoding",
            "[65 /bullet]",
        ],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(
        extracted.text, "\u{2022}\u{E8}",
        "the /Differences override decides code 65 and /BaseEncoding decides 0xE8"
    );
}

#[test]
fn an_indirect_extgstate_font_array_still_selects_a_font() {
    // A `gs` that carries /Font is the only thing selecting a font on
    // this page. When the array does not load, the page has no font at
    // the first Tj and extraction fails outright.
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /ExtGState << /GS1 5 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        plain_content_object("/GS1 gs\nBT\n100 700 Td\n(Hi) Tj\nET\n"),
        b"<< /Type /ExtGState /Font 6 0 R >>".to_vec(),
        b"[7 0 R 8 0 R]".to_vec(),
        HELVETICA_FONT_OBJECT.to_vec(),
        b"40".to_vec(),
    ];
    let document = PdfDocument::open(&assemble_numbered_pdf(&bodies)).expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(extracted.text, "Hi");

    // The size is the array's second element, and it may be a reference
    // too. The glyph box is 0.8 em tall, so 32pt at the size the array
    // names against 9.6pt at the 12pt fallback: the height says which
    // number was read.
    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert!(
        (glyphs[0].bbox.height - 32.0).abs() < 0.01,
        "the /Font array's size entry must be read through its reference, got {:?}",
        glyphs[0].bbox
    );
}

#[test]
fn an_indirect_descendant_font_chain_still_extracts_and_measures() {
    // Every entry a Type 0 font is reached through may be a reference:
    // the /DescendantFonts array, the descendant's /Subtype, its /DW and
    // its /W. Losing the array fails the page; losing the widths moves
    // every glyph after the first.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type0 /BaseFont /Test /Encoding /Identity-H \
          /DescendantFonts 6 0 R >>",
        "BT\n/F1 10 Tf\n100 700 Td\n<00410042> Tj\nET\n",
        &[
            "[7 0 R]",
            "<< /Type /Font /Subtype 8 0 R /BaseFont /Test \
              /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
              /DW 9 0 R /W 10 0 R >>",
            "/CIDFontType2",
            "500",
            "[65 [1000]]",
        ],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(extracted.text, "AB");

    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert_eq!(glyphs.len(), 2);
    assert_eq!(glyphs[0].width_units, 1000.0, "/W covers CID 65");
    assert_eq!(glyphs[1].width_units, 500.0, "/DW covers CID 66");
    assert!(
        (glyphs[1].bbox.x - 110.0).abs() < 0.01,
        "the second glyph advances by the /W entry, got {:?}",
        glyphs[1].bbox
    );
}

/// The Form of [`build_form_dict_entry_pdf`] shifted 130pt right of its
/// `Do`, so its text sits at x 430 rather than x 300 and the two
/// placements cannot be confused for one another.
const SHIFTED_FORM_MATRIX: &str = "[1 0 0 1 130 0]";

/// Covers the shifted Form's BBox with a margin: page-space x 425..555,
/// y 295..325 against a quad of x 430..550, y 300..320.
fn shifted_form_strip_plan() -> RedactionPlan {
    strip_plan(vec![RedactionTarget::Rect {
        page_index: 0,
        x: 425.0,
        y: 295.0,
        width: 130.0,
        height: 30.0,
        label: None,
    }])
}

#[test]
fn an_indirect_form_matrix_redacts_exactly_as_the_direct_one_does() {
    // Extraction resolves a Form's /Matrix through the file, so it knows
    // where the Form's text really is. If the apply path does not, the two
    // disagree about the placement, and they disagree in the direction
    // that ships text: the Form is found, copied and counted as
    // rewritten while not one of its glyphs is attributed to it, and the
    // overlay goes down over live text.
    let direct = build_form_dict_entry_pdf("/Form", SHIFTED_FORM_MATRIX, &[]);
    let indirect = build_form_dict_entry_pdf("/Form", "7 0 R", &[SHIFTED_FORM_MATRIX]);

    let mut reports = Vec::new();
    for (label, pdf) in [("direct", direct), ("indirect", indirect)] {
        let mut document = PdfDocument::open(&pdf).expect("fixture should open");
        let report = document
            .apply_redactions(shifted_form_strip_plan())
            .expect("redaction should succeed");
        let saved = document.save().expect("save");
        assert!(
            !saved_bytes_contain(&saved, FORM_SECRET),
            "{label}: the Form's text must not survive the redaction"
        );
        reports.push((label, report));
    }

    for (label, report) in &reports {
        assert_eq!(report.form_xobjects_rewritten, 1, "{label}");
        assert_eq!(report.text_glyphs_removed, 11, "{label}");
    }
}

#[test]
fn an_indirect_differences_code_does_not_shift_the_names_after_it() {
    // The codes in a /Differences array are positional: a name takes the
    // running code and bumps it. An element the reader skips without
    // touching that counter hands every DIRECT name after it to the wrong
    // code, so a byte the page draws as one character extracts as another
    // one entirely. Wrong text is worse than missing text: a query for
    // what the page says finds nothing, and a query for what extraction
    // invented returns a false positive carrying real geometry.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding 6 0 R >>",
        "BT\n/F1 12 Tf\n100 700 Td\n(AF) Tj\nET\n",
        &[
            "<< /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences 7 0 R >>",
            "[65 /bullet 8 0 R /dagger]",
            "70",
        ],
    ))
    .expect("fixture should open");

    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert_eq!(
        extracted.text, "\u{2022}\u{2020}",
        "code 65 is the bullet and code 70 the dagger, whichever way the \
         second code is spelled"
    );
}

#[test]
fn an_indirect_widths_entry_still_gives_its_code_the_right_advance() {
    // An element is as legal behind a reference as it is in place. Read as
    // unreadable, it would refuse a page that every viewer shows.
    let document = PdfDocument::open(&build_single_font_page_pdf(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding \
          /FirstChar 65 /LastChar 66 /Widths [6 0 R 1000] >>",
        "BT\n/F1 10 Tf\n100 700 Td\n(AB) Tj\nET\n",
        &["1000"],
    ))
    .expect("fixture should open");

    let glyphs = document.page_glyphs(0).expect("glyphs should extract");
    assert_eq!(glyphs.len(), 2);
    assert_eq!(
        glyphs[0].width_units, 1000.0,
        "an indirect width entry is still that code's width"
    );
    assert!(
        (glyphs[1].bbox.x - 110.0).abs() < 0.01,
        "the second glyph advances by a full em, got {:?}",
        glyphs[1].bbox
    );

    let matches = document
        .search_text(0, "AB")
        .expect("search should succeed");
    let rect = matches
        .first()
        .expect("the word is on the page")
        .quads
        .first()
        .expect("a match carries geometry")
        .bounding_rect();
    assert!(
        (rect.width - 20.0).abs() < 0.01,
        "the match quad spans both full-em glyphs, got {rect:?}"
    );
}

/// The samples of the fixture's inline image. Deliberately a fixed,
/// unmistakable pattern: the assertions look for these twelve bytes in a
/// saved page's decoded content stream, so they have to be bytes no
/// re-encoding of the surrounding operators would produce by accident.
const INLINE_IMAGE_PIXELS: [u8; 12] = [
    0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE, 0xF0, 0x0D, 0xFE, 0xED,
];

/// One page carrying `SECRET` near the top and, well below it, a 2x2 RGB
/// inline image drawn into the square (100,100)-(150,150). An inline
/// image keeps its samples inside the content stream rather than in an
/// XObject, so a page re-serialized from its parsed operations either
/// carries the whole `BI ... ID ... EI` run through verbatim or destroys
/// the image.
fn build_inline_image_pdf() -> Vec<u8> {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"BT\n/F1 24 Tf\n72 700 Td\n(SECRET) Tj\nET\n");
    content.extend_from_slice(b"q\n50 0 0 50 100 100 cm\n");
    content.extend_from_slice(b"BI /W 2 /H 2 /CS /RGB /BPC 8 ID ");
    content.extend_from_slice(&INLINE_IMAGE_PIXELS);
    content.extend_from_slice(b" EI\nQ\n");

    let mut content_object: Vec<u8> = Vec::new();
    content_object
        .extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
    content_object.extend_from_slice(&content);
    content_object.extend_from_slice(b"\nendstream");

    assemble_numbered_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        content_object,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ])
}

/// Every content stream of `page_index` in `saved`, decoded and
/// concatenated. The writer compresses page content on save, so the raw
/// object bytes say nothing about which operators survived.
fn saved_page_content_bytes(saved: &[u8], page_index: usize) -> Vec<u8> {
    use pdf_objects::{PdfObject, decode_stream};
    let document = parse_pdf(saved).expect("saved PDF should reopen");
    let page = &document.pages[page_index];
    let mut bytes = Vec::new();
    for content_ref in &page.content_refs {
        let stream = match document
            .file
            .get_object(*content_ref)
            .expect("content object should resolve")
        {
            PdfObject::Stream(stream) => stream.clone(),
            _ => panic!("page Contents should be a stream"),
        };
        bytes.extend_from_slice(&decode_stream(&stream).expect("content should decode"));
    }
    bytes
}

/// A rect over the fixture's `SECRET`, far above the inline image.
fn inline_image_text_plan() -> RedactionPlan {
    strip_plan(vec![RedactionTarget::Rect {
        page_index: 0,
        x: 60.0,
        y: 690.0,
        width: 200.0,
        height: 40.0,
        label: None,
    }])
}

/// A rect covering the fixture's inline image.
fn inline_image_cover_plan() -> RedactionPlan {
    strip_plan(vec![RedactionTarget::Rect {
        page_index: 0,
        x: 90.0,
        y: 90.0,
        width: 80.0,
        height: 80.0,
        label: None,
    }])
}

#[test]
fn inline_image_survives_redaction_elsewhere() {
    let pdf = build_inline_image_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let report = document
        .apply_redactions(inline_image_text_plan())
        .expect("a target that misses the inline image must not fail the apply");
    assert!(
        report.text_glyphs_removed > 0,
        "the target should have removed the SECRET glyphs"
    );

    let saved = document.save().expect("save after the apply");
    let content = saved_page_content_bytes(&saved, 0);
    // The page was re-serialized from its parsed operations. If the
    // parser dropped the inline image, this is where it disappears.
    assert!(
        content.windows(2).any(|window| window == b"BI"),
        "the saved page must still begin an inline image"
    );
    assert!(
        content
            .windows(INLINE_IMAGE_PIXELS.len())
            .any(|window| window == INLINE_IMAGE_PIXELS),
        "the saved page must still carry the inline image samples verbatim"
    );

    let reopened = PdfDocument::open(&saved).expect("saved PDF should reopen");
    let extracted = reopened.extract_text(0).expect("extraction should succeed");
    assert!(
        !extracted.text.contains("SECRET"),
        "the redacted text must be gone, got: {:?}",
        extracted.text
    );
}

#[test]
fn inline_image_under_target_is_refused() {
    use pdf_objects::PdfError;
    let pdf = build_inline_image_pdf();
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let before = document.save().expect("save before the rejected apply");

    let error = document
        .apply_redactions(inline_image_cover_plan())
        .expect_err("an inline image under a target must refuse the apply");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    assert!(
        error.to_string().contains("inline image"),
        "the refusal must name the blocker, got: {error}"
    );

    // Under the default policy the pre-flight refuses before anything is
    // mutated, so a rejected plan leaves the document untouched rather
    // than half redacted.
    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "a rejected plan must leave the document byte-identical"
    );

    // An intersecting inline image is not a codec fallback: there is no
    // policy under which it becomes a removal. Opting into `Remove` for
    // unsupported images buys nothing here, the neutralizer refuses the
    // same inline image itself.
    use open_redact_pdf::UnsupportedImageFallback;
    let mut document = PdfDocument::open(&pdf).expect("fixture should open");
    let error = document
        .apply_redactions(RedactionPlan {
            unsupported_image_fallback: Some(UnsupportedImageFallback::Remove),
            ..inline_image_cover_plan()
        })
        .expect_err("Remove must not turn an inline image into a removable one");
    assert!(
        matches!(error, PdfError::Unsupported(_)) && error.to_string().contains("inline image"),
        "expected the same inline-image refusal under Remove, got: {error:?}"
    );
}

#[test]
fn extraction_ignores_inline_images() {
    let pdf = build_inline_image_pdf();
    let document = PdfDocument::open(&pdf).expect("fixture should open");
    let extracted = document
        .extract_text(0)
        .expect("an inline image must not break extraction");
    assert!(
        extracted.text.contains("SECRET"),
        "extraction should read the page text, got: {:?}",
        extracted.text
    );
}

/// Builds a signed-shaped PDF as raw bytes. No cryptography: a
/// `/ByteRange` array and a hex `/Contents` are everything the engine
/// reads, and the hex is 128 digits of a repeated `AB` pattern rather
/// than a PKCS#7 blob.
///
/// The base shape is one merged widget field: catalog with `/AcroForm`
/// (object 1), page tree (2, 3), page content (4), font (5), the widget
/// field (6), the signature dictionary (7), and the widget's `/AP /N`
/// appearance stream (8). The four entry strings are spliced verbatim at
/// the end of their dictionary: `field_entries` into object 6,
/// `sig_entries` into object 7, `catalog_extra` into the catalog, and
/// `acroform_extra` into its `/AcroForm`.
///
/// **What the four parameters can express**, since a fragment lands last
/// and dictionary parsing is last-wins, so it can also override a key the
/// base shape already sets: the merged widget shape as built, an
/// invisible `/Rect [0 0 0 0]`, a `/Type /DocTimeStamp` timestamp *in the
/// field*, a signing-in-progress placeholder (`/ByteRange [0 0 0 0]` with
/// all-zero `/Contents`), a `/DocMDP` certification (`catalog_extra`
/// `/Perms`, `sig_entries` `/Reference`), a catalog `/DSS`, and an
/// `/AcroForm /XFA`. These compose freely in one call.
///
/// **What they cannot express**, because the object set is fixed at eight
/// and splicing can neither add an object nor unlink a reference: a split
/// field pointing at its own `/Kids` widget, a nested field tree with
/// `/FT` inherited from a parent field, a timestamp with no field
/// anywhere, and the xref-stream form (`assemble_numbered_pdf` always
/// writes a classic `xref` table). Each of those needs a sibling
/// assembler, which the task that first consumes one should add then: an
/// unused builder here would be `dead_code` under `clippy -D warnings`
/// and, worse, an unverified one.
///
/// One consequence of overriding by splice: the base key stays in the
/// bytes and the file carries the key twice, so **an assertion about an
/// overridden key must parse, never grep**. A byte search finds the base
/// value too.
///
/// The page carries ordinary text at (72, 600), well clear of the
/// widget's `/Rect`, so a redaction target can hit the text without
/// touching the signature.
fn build_signed_pdf(
    field_entries: &str,
    sig_entries: &str,
    catalog_extra: &str,
    acroform_extra: &str,
) -> Vec<u8> {
    let content = "BT\n/F1 24 Tf\n72 600 Td\n(Signed Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n";
    let hex_contents = "AB".repeat(64);

    let mut content_object: Vec<u8> = Vec::new();
    content_object
        .extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    // The widget's appearance: what a viewer draws over the signature's
    // /Rect. It draws a stamp outline and carries the signer's name as a
    // /PieceInfo string (PDF 32000-1 § 14.5) rather than as glyphs,
    // matching signed-approval.pdf and for the reason recorded there:
    // drawn appearance text is text pdftotext reads and this engine never
    // will. The marker exists so a strip test can prove the appearance
    // object itself is gone, which a string in the dictionary does as
    // well as a Tj would.
    let appearance = "q\n0.6 w\n4 4 192 32 re\nS\n4 4 m\n196 36 l\nS\nQ\n";
    let mut appearance_object: Vec<u8> = Vec::new();
    appearance_object.extend_from_slice(
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] \
             /LastModified (D:20260804120000Z) \
             /PieceInfo << /ORPFixture << /LastModified (D:20260804120000Z) \
             /Private (Signed by Test Signer) >> >> /Length {} >>\nstream\n",
            appearance.len()
        )
        .as_bytes(),
    );
    appearance_object.extend_from_slice(appearance.as_bytes());
    appearance_object.extend_from_slice(b"\nendstream");

    assemble_numbered_pdf(&[
        format!(
            "<< /Type /Catalog /Pages 2 0 R \
             /AcroForm << /Fields [6 0 R] /SigFlags 3 {acroform_extra} >> {catalog_extra} >>"
        )
        .into_bytes(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R /Annots [6 0 R] >>"
            .to_vec(),
        content_object,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V 7 0 R \
             /Rect [100 700 300 740] /P 3 0 R /F 4 /AP << /N 8 0 R >> {field_entries} >>"
        )
        .into_bytes(),
        format!(
            "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
             /ByteRange [0 1234 5678 910] /Contents <{hex_contents}> /Name (Test Signer) \
             {sig_entries} >>"
        )
        .into_bytes(),
        appearance_object,
    ])
}

#[test]
fn signed_corpus_fixtures_open() {
    // The signed shapes must be readable before anything can decide what
    // to do about them: a fixture the parser rejects would make every
    // later signature test pass for the wrong reason.
    for (name, expected_text) in [
        ("signed-approval.pdf", "Signed Secret"),
        ("unsigned-sig-field.pdf", "Unsigned Secret"),
        ("usage-rights-ur3.pdf", "Usage Rights Secret"),
    ] {
        let bytes = fixture(name);
        let document = PdfDocument::open(&bytes).unwrap_or_else(|error| {
            panic!("{name} should open, got: {error:?}");
        });
        assert_eq!(document.page_count(), 1, "{name} should have one page");
        let extracted = document
            .extract_text(0)
            .unwrap_or_else(|error| panic!("{name} should extract, got: {error:?}"));
        assert!(
            extracted.text.contains(expected_text),
            "{name} should carry redactable page text, got: {:?}",
            extracted.text
        );
    }
}

#[test]
fn signed_corpus_fixtures_carry_the_expected_signature_shapes() {
    // Pins what each fixture is for, so a regenerated corpus that quietly
    // lost a signature entry fails here rather than in whichever later
    // test happened to depend on it.
    let approval = fixture("signed-approval.pdf");
    for marker in [
        &b"/SigFlags 3"[..],
        b"/FT /Sig",
        b"/V 7 0 R",
        b"/Type /Sig",
        b"/ByteRange",
        b"(Test Signer)",
        // The widget's appearance and its marker: what a strip has to
        // remove for the signature to stop being drawn.
        b"/AP << /N 8 0 R >>",
        b"(Signed by Test Signer)",
    ] {
        assert!(
            contains_subslice(&approval, marker),
            "signed-approval.pdf should carry {:?}",
            String::from_utf8_lossy(marker)
        );
    }

    let unsigned = fixture("unsigned-sig-field.pdf");
    assert!(
        contains_subslice(&unsigned, b"/FT /Sig") && contains_subslice(&unsigned, b"/SigFlags 1"),
        "unsigned-sig-field.pdf should carry an unsigned /Sig field"
    );
    assert!(
        !contains_subslice(&unsigned, b"/Type /Sig"),
        "unsigned-sig-field.pdf must have no signature dictionary at all"
    );

    let usage_rights = fixture("usage-rights-ur3.pdf");
    assert!(
        contains_subslice(&usage_rights, b"/Perms << /UR3 6 0 R >>"),
        "usage-rights-ur3.pdf should hang its signature off the catalog /Perms"
    );
    assert!(
        !contains_subslice(&usage_rights, b"/AcroForm"),
        "usage-rights-ur3.pdf must have no form field, which is the point of it"
    );
    assert!(
        contains_subslice(&usage_rights, b"/TransformMethod /UR3"),
        "usage-rights-ur3.pdf should carry the UR transform a real \
         Reader-enabled document hangs off its signature"
    );
}

#[test]
fn built_signed_pdf_opens_and_splices_entries() {
    let merged = build_signed_pdf("", "", "", "");
    let document = PdfDocument::open(&merged).expect("the merged-widget shape should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(
        extracted.text.contains("Signed Secret"),
        "the built page should carry redactable text, got: {:?}",
        extracted.text
    );
    assert!(
        contains_subslice(&merged, b"/AP << /N 8 0 R >>")
            && contains_subslice(&merged, b"(Signed by Test Signer)"),
        "the default build should draw an appearance over the signature, \
         so a strip test has one to remove"
    );

    // A certification shape through the same builder: the catalog gains
    // /Perms /DocMDP, the signature gains its /Reference, and /SigFlags is
    // overridden by the spliced fragment rather than duplicated in effect.
    let certified = build_signed_pdf(
        "",
        "/Reference [<< /Type /SigRef /TransformMethod /DocMDP \
         /TransformParams << /Type /TransformParams /P 2 /V /1.2 >> >>]",
        "/Perms << /DocMDP 7 0 R >>",
        "/SigFlags 1",
    );
    PdfDocument::open(&certified).expect("the certification shape should open");
    assert!(
        contains_subslice(&certified, b"/TransformMethod /DocMDP")
            && contains_subslice(&certified, b"/Perms << /DocMDP 7 0 R >>"),
        "the spliced fragments should reach the bytes verbatim"
    );

    let parsed = parse_pdf(&certified).expect("the certification shape should parse");
    let catalog_ref = match parsed.file.trailer.get("Root") {
        Some(pdf_objects::PdfValue::Reference(reference)) => *reference,
        other => panic!("the trailer should name a Root, got: {other:?}"),
    };
    let catalog = parsed
        .file
        .get_dictionary(catalog_ref)
        .expect("catalog should resolve");
    let acroform = parsed
        .file
        .resolve_dict(
            catalog
                .get("AcroForm")
                .expect("catalog should have /AcroForm"),
        )
        .expect("/AcroForm should be a dictionary");
    assert_eq!(
        acroform
            .get("SigFlags")
            .and_then(|value| value.as_integer()),
        Some(1),
        "the spliced /SigFlags should win over the base shape's"
    );
    assert!(
        catalog.contains_key("Perms"),
        "the spliced catalog fragment should land in the parsed catalog"
    );
}

/// Scans a fixture end to end, from bytes through the parser to the
/// signature scan, so the walk is exercised against real parsed objects
/// rather than the hand-built dictionaries the unit tests use.
fn scan_fixture(name: &str) -> pdf_objects::SignatureScan {
    let bytes = fixture(name);
    let parsed = parse_pdf(&bytes).unwrap_or_else(|error| panic!("{name} should parse: {error:?}"));
    pdf_objects::scan_signatures(&parsed.file, &parsed.pages)
        .unwrap_or_else(|error| panic!("{name} should scan: {error:?}"))
}

#[test]
fn signed_approval_fixture_scans_as_a_signed_approval() {
    let scan = scan_fixture("signed-approval.pdf");

    assert_eq!(scan.entries.len(), 1, "got {:?}", scan.entries);
    let entry = &scan.entries[0];
    assert_eq!(entry.kind, pdf_objects::SignatureKind::Approval);
    assert!(entry.signed, "the fixture's /ByteRange is well formed");
    assert_eq!(entry.name.as_deref(), Some("Signature1"));
    assert_eq!(entry.field_ref, Some(pdf_objects::ObjectRef::new(6, 0)));
    assert_eq!(entry.value_ref, Some(pdf_objects::ObjectRef::new(7, 0)));
    assert_eq!(
        entry.widget_refs,
        vec![pdf_objects::ObjectRef::new(6, 0)],
        "the fixture merges the widget into the field dictionary"
    );
    assert_eq!(
        entry.page_index,
        Some(0),
        "the widget is in the first page's /Annots"
    );
    let bbox = entry.bbox.expect("the widget carries a /Rect");
    assert!(
        (bbox.x - 100.0).abs() < 0.01 && (bbox.width - 200.0).abs() < 0.01,
        "the bbox should be the widget /Rect in normalized page space, which for \
         this fixture's origin-anchored page box is the raw rectangle, got {bbox:?}"
    );
    assert_eq!(scan.sig_flags, Some(3));
    assert!(scan.is_signed());
    assert_eq!(scan.signed_count(), 1);
}

#[test]
fn unsigned_sig_field_fixture_scans_as_unsigned() {
    let scan = scan_fixture("unsigned-sig-field.pdf");

    assert_eq!(scan.entries.len(), 1, "got {:?}", scan.entries);
    let entry = &scan.entries[0];
    assert_eq!(entry.kind, pdf_objects::SignatureKind::Unsigned);
    assert!(!entry.signed);
    assert_eq!(entry.value_ref, None);
    assert_eq!(
        entry.page_index,
        Some(0),
        "an unsigned field still has a widget on the page"
    );
    assert!(
        !scan.is_signed(),
        "a signature field that was never signed protects nothing"
    );
    assert_eq!(scan.unsigned_field_count(), 1);
    assert_eq!(scan.sig_flags, Some(1));
}

#[test]
fn usage_rights_fixture_scans_from_the_catalog_perms() {
    let scan = scan_fixture("usage-rights-ur3.pdf");

    assert_eq!(scan.entries.len(), 1, "got {:?}", scan.entries);
    let entry = &scan.entries[0];
    assert_eq!(entry.kind, pdf_objects::SignatureKind::UsageRights);
    assert!(entry.signed);
    assert_eq!(
        entry.field_ref, None,
        "this document has no form field at all, which is the point of it"
    );
    assert_eq!(entry.value_ref, Some(pdf_objects::ObjectRef::new(6, 0)));
    assert_eq!(scan.perms_ur3, Some(pdf_objects::ObjectRef::new(6, 0)));
    assert_eq!(scan.acroform_ref, None);
    assert!(
        scan.is_signed(),
        "a scan that only walked /AcroForm /Fields would miss this entirely"
    );
}

#[test]
fn unsigned_corpus_fixture_scans_empty() {
    let scan = scan_fixture("simple-text.pdf");

    assert!(scan.entries.is_empty(), "got {:?}", scan.entries);
    assert!(!scan.is_signed());
    assert_eq!(scan.sig_flags, None);
    assert!(!scan.has_xfa);
    assert_eq!(scan.dss_ref, None);
}

/// The facade projection for a fixture: what a caller of the public API
/// reads, as opposed to the internal scan the tests above read. The two
/// are deliberately different types, so each fixture is asserted through
/// both.
fn signatures_of(name: &str) -> open_redact_pdf::DocumentSignatures {
    let document = PdfDocument::open(&fixture(name))
        .unwrap_or_else(|error| panic!("{name} should open, got: {error:?}"));
    document
        .signatures()
        .unwrap_or_else(|error| panic!("{name} should report signatures, got: {error:?}"))
}

#[test]
fn signed_approval_document_projects_its_signature_field() {
    let signatures = signatures_of("signed-approval.pdf");

    assert_eq!(signatures.signed_count, 1);
    assert_eq!(signatures.unsigned_field_count, 0);
    assert_eq!(signatures.fields.len(), 1, "got {:?}", signatures.fields);
    let field = &signatures.fields[0];
    assert_eq!(field.name.as_deref(), Some("Signature1"));
    assert!(field.signed);
    assert_eq!(field.kind, open_redact_pdf::SignatureKind::Approval);
    assert_eq!(field.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
    assert_eq!(field.doc_mdp_permissions, None);
    assert_eq!(field.page_index, Some(0));
    let bbox = field.bbox.expect("the merged widget carries a /Rect");
    assert!(
        (bbox.x - 100.0).abs() < 0.01
            && (bbox.y - 700.0).abs() < 0.01
            && (bbox.width - 200.0).abs() < 0.01
            && (bbox.height - 40.0).abs() < 0.01,
        "the bbox should be the widget /Rect in normalized page space, got {bbox:?}"
    );
    assert_eq!(signatures.sig_flags, Some(3));
    assert!(!signatures.has_perms_doc_mdp);
    assert!(!signatures.has_perms_ur3);
    assert!(!signatures.has_dss);
    assert!(!signatures.has_xfa);
}

#[test]
fn unsigned_sig_field_document_projects_an_unsigned_field() {
    let signatures = signatures_of("unsigned-sig-field.pdf");

    assert_eq!(
        signatures.signed_count, 0,
        "a field that was never signed protects nothing"
    );
    assert_eq!(signatures.unsigned_field_count, 1);
    assert_eq!(signatures.fields.len(), 1, "got {:?}", signatures.fields);
    let field = &signatures.fields[0];
    assert_eq!(field.kind, open_redact_pdf::SignatureKind::Unsigned);
    assert!(!field.signed);
    assert_eq!(field.sub_filter, None, "there is no /V to read one from");
    assert_eq!(
        field.page_index,
        Some(0),
        "an unsigned field still has a widget on the page"
    );
    assert_eq!(signatures.sig_flags, Some(1));
}

#[test]
fn usage_rights_document_projects_a_fieldless_signature() {
    let signatures = signatures_of("usage-rights-ur3.pdf");

    assert_eq!(signatures.signed_count, 1);
    assert_eq!(signatures.unsigned_field_count, 0);
    assert_eq!(signatures.fields.len(), 1, "got {:?}", signatures.fields);
    let field = &signatures.fields[0];
    assert_eq!(field.kind, open_redact_pdf::SignatureKind::UsageRights);
    assert!(field.signed);
    assert_eq!(
        field.name, None,
        "this signature hangs off /Perms and has no field to be named by"
    );
    assert_eq!(field.page_index, None);
    assert_eq!(field.bbox, None, "there is no widget to locate");
    assert!(signatures.has_perms_ur3);
    assert!(!signatures.has_perms_doc_mdp);
    assert_eq!(
        signatures.sig_flags, None,
        "this document has no /AcroForm at all"
    );
}

#[test]
fn unsigned_document_projects_no_signatures() {
    let signatures = signatures_of("simple-text.pdf");

    assert_eq!(signatures.signed_count, 0);
    assert_eq!(signatures.unsigned_field_count, 0);
    assert!(signatures.fields.is_empty(), "got {:?}", signatures.fields);
    assert_eq!(signatures.sig_flags, None);
    assert!(!signatures.has_perms_doc_mdp);
    assert!(!signatures.has_perms_ur3);
    assert!(!signatures.has_dss);
    assert!(!signatures.has_xfa);
}

// --- the signature gate, the strip pass, and the report ---

/// The signed-document scaffolding as a caller-assembled object list.
///
/// [`build_signed_pdf`] splices fragments into a fixed set of eight
/// objects, which covers every shape that changes a dictionary entry and
/// none of the shapes that change the object graph. This one takes
/// objects 6 and up verbatim, so a test can add objects, drop the widget,
/// or re-point a reference: a split field with its own `/Kids` widget, a
/// nested tree with an inherited `/FT`, a timestamp with no widget
/// anywhere, and a `/DSS` whose validation data lives in objects of its
/// own.
///
/// Objects 1 to 5 are the catalog, page tree, page, content stream and
/// font, identical to `build_signed_pdf`'s, so the page text sits at the
/// same coordinates and one redaction plan targets every shape built
/// either way. `acroform_entries` is the whole `/AcroForm` dictionary
/// body and an empty string means no form at all; `page_annots` is the
/// whole `/Annots` array and an empty string means the page lists none.
fn build_signed_pdf_from_objects(
    acroform_entries: &str,
    catalog_extra: &str,
    page_annots: &str,
    objects: &[Vec<u8>],
) -> Vec<u8> {
    let content = "BT\n/F1 24 Tf\n72 600 Td\n(Signed Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n";
    let mut content_object: Vec<u8> = Vec::new();
    content_object
        .extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
    content_object.extend_from_slice(content.as_bytes());
    content_object.extend_from_slice(b"\nendstream");

    let acroform = if acroform_entries.is_empty() {
        String::new()
    } else {
        format!("/AcroForm << {acroform_entries} >>")
    };
    let annots = if page_annots.is_empty() {
        String::new()
    } else {
        format!("/Annots {page_annots}")
    };

    let mut bodies = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {acroform} {catalog_extra} >>").into_bytes(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R {annots} >>"
        )
        .into_bytes(),
        content_object,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    bodies.extend(objects.iter().cloned());
    assemble_numbered_pdf(&bodies)
}

/// A signature dictionary body in the corpus fixtures' shape, with the
/// caller's extra entries spliced last so they can override a base key.
fn signature_object(extra: &str) -> Vec<u8> {
    let hex_contents = "AB".repeat(64);
    format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /ByteRange [0 1234 5678 910] /Contents <{hex_contents}> /Name (Test Signer) {extra} >>"
    )
    .into_bytes()
}

/// The widget appearance stream `build_signed_pdf` writes as object 8,
/// carrying the same signer-name marker so a strip test can prove the
/// appearance object itself is gone.
fn signature_appearance_object() -> Vec<u8> {
    let appearance = "q\n0.6 w\n4 4 192 32 re\nS\n4 4 m\n196 36 l\nS\nQ\n";
    let mut object: Vec<u8> = Vec::new();
    object.extend_from_slice(
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] \
             /LastModified (D:20260804120000Z) \
             /PieceInfo << /ORPFixture << /LastModified (D:20260804120000Z) \
             /Private (Signed by Test Signer) >> >> /Length {} >>\nstream\n",
            appearance.len()
        )
        .as_bytes(),
    );
    object.extend_from_slice(appearance.as_bytes());
    object.extend_from_slice(b"\nendstream");
    object
}

/// Redacts the page text every signed shape in this file carries, at
/// (72, 600). Deliberately clear of the widget `/Rect [100 700 300 740]`,
/// so a refusal cannot be confused with a target that happened to hit the
/// signature and a strip cannot be confused with the annotation sweep.
fn signed_text_plan() -> RedactionPlan {
    RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 70.0,
            y: 595.0,
            width: 320.0,
            height: 30.0,
            label: None,
        }],
        ..Default::default()
    }
}

/// The same plan with the opt-in set.
fn signed_text_plan_opted_in() -> RedactionPlan {
    RedactionPlan {
        allow_invalidating_signatures: Some(true),
        ..signed_text_plan()
    }
}

/// Applies a plan that is expected to be refused and returns the message,
/// after proving the refusal was read-only: the gate runs before any
/// mutation, so save-before and save-after must be byte-identical.
fn refusal_message(bytes: &[u8], plan: RedactionPlan) -> String {
    use open_redact_pdf::PdfError;
    let mut document = PdfDocument::open(bytes).expect("the signed shape should open");
    let before = document.save().expect("save before the rejected apply");
    let error = document
        .apply_redactions(plan)
        .expect_err("a signed document must refuse the apply");
    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "a signed input is a property of the file, so the refusal is Unsupported, got: {error:?}"
    );
    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "a rejected plan must leave the document byte-identical"
    );
    error.to_string()
}

/// Applies an opted-in plan and returns the report together with the
/// saved bytes, which is what every strip-completeness assertion reads.
fn strip_and_save(
    bytes: &[u8],
    plan: RedactionPlan,
) -> (Vec<open_redact_pdf::RemovedSignature>, usize, Vec<u8>) {
    let mut document = PdfDocument::open(bytes).expect("the signed shape should open");
    let report = document
        .apply_redactions(plan)
        .expect("the opt-in must let the apply through");
    let saved = document.save().expect("save after the strip");
    (report.signatures_removed, report.annotations_removed, saved)
}

/// The same document saved without applying anything.
///
/// Every absence assertion in these tests is measured against one of
/// these: a marker that was never in the saved bytes proves nothing by
/// being gone afterwards, and the markers are spelled the way the
/// *writer* emits them, not the way the builder wrote them, so a control
/// is also what catches a marker whose spelling only ever matched the
/// input.
fn control_save(bytes: &[u8]) -> Vec<u8> {
    PdfDocument::open(bytes)
        .expect("the control document should open")
        .save()
        .expect("the control save should succeed")
}

/// Every marker a stripped signature must take out of the saved bytes.
/// `\253` is how the serializer spells the `0xAB` bytes of the hex
/// `/Contents` blob: the parser reads the hex token into a string and
/// the writer emits every string in literal form, so the PKCS#7 payload
/// is octal-escaped in a save even though the input spelled it in hex.
/// That round trip is a known writer limitation, and one more reason no
/// signature survives a save; here it is only the spelling to grep for.
const SIGNATURE_BYTE_MARKERS: [&[u8]; 7] = [
    br"\253\253\253\253",
    b"Test Signer",
    b"/ByteRange",
    b"/Type /Sig",
    b"/adbe.pkcs7.detached",
    b"/SigFlags",
    b"/AcroForm",
];

/// Asserts every marker is present, which is what makes the absence
/// assertion afterwards mean something: a grep that could never have
/// matched proves nothing about the strip.
fn assert_markers_present(bytes: &[u8], markers: &[&[u8]], what: &str) {
    for marker in markers {
        assert!(
            contains_subslice(bytes, marker),
            "{what} should contain {:?} before the strip, otherwise the absence \
             assertion below is vacuous",
            String::from_utf8_lossy(marker)
        );
    }
}

fn assert_markers_absent(bytes: &[u8], markers: &[&[u8]], what: &str) {
    for marker in markers {
        assert!(
            !contains_subslice(bytes, marker),
            "{what} still contains {:?} after the strip",
            String::from_utf8_lossy(marker)
        );
    }
}

/// Asserts none of the given object numbers survive in the saved file,
/// and that nothing left in it still references them. The byte greps
/// prove the payload is gone; this proves the graph is consistent too,
/// which is the half a grep could not see if the objects were packed
/// into an object stream.
fn assert_signature_objects_swept(saved: &[u8], object_numbers: &[u32]) {
    assert_objects_absent(saved, object_numbers);
    let raw = String::from_utf8_lossy(saved);
    for number in object_numbers {
        assert!(
            !raw.contains(&format!("{number} 0 R")),
            "nothing should still reference the deleted object {number} 0"
        );
    }
}

#[test]
fn signed_document_refuses_redaction_by_default() {
    let message = refusal_message(&fixture("signed-approval.pdf"), signed_text_plan());

    // The refusal has to name the blocker and the way out, the bar the
    // image pre-flight's message set: a reader who sees this needs to
    // know which field cost them the apply and what to do about it.
    assert!(
        message.contains("Signature1"),
        "the refusal should name the signature field, got: {message}"
    );
    assert!(
        message.contains("1 signed signature field(s)"),
        "the refusal should say how many, got: {message}"
    );
    assert!(
        message.contains("allowInvalidatingSignatures"),
        "the refusal should name the option that gets past it, got: {message}"
    );
}

#[test]
fn signed_document_extraction_and_search_still_work() {
    // The refusal is apply-scoped. Opening, extracting and searching a
    // signed document read nothing and change nothing, and a caller who
    // cannot inspect a document cannot decide what to do about it.
    let document = PdfDocument::open(&fixture("signed-approval.pdf")).expect("should open");
    let extracted = document.extract_text(0).expect("extraction should succeed");
    assert!(
        extracted.text.contains("Signed Secret"),
        "got: {:?}",
        extracted.text
    );
    let matches = document
        .search_text(0, "Signed Secret")
        .expect("search should succeed");
    assert_eq!(matches.len(), 1);
    assert!(
        document
            .signatures()
            .expect("the pre-check should work")
            .signed_count
            == 1
    );
}

#[test]
fn signed_document_save_without_a_plan_is_permitted() {
    // Documented behaviour, locked in on purpose: a full save relocates
    // every byte a /ByteRange covers, so this output is an invalidated
    // signature rather than a preserved one. `signatures()` is the
    // documented pre-check. Refusing here instead would make the engine
    // unable to round-trip a signed document for inspection, and would
    // break the byte-identity idiom every refusal test above relies on.
    let document = PdfDocument::open(&fixture("signed-approval.pdf")).expect("should open");
    let saved = document.save().expect("save must stay permitted");
    PdfDocument::open(&saved).expect("the saved document should reopen");
}

#[test]
fn allow_invalidating_signatures_strips_fields_and_allows_redaction() {
    let mut document = PdfDocument::open(&fixture("signed-approval.pdf")).expect("should open");
    let report = document
        .apply_redactions(signed_text_plan_opted_in())
        .expect("the opt-in must let the apply through");

    assert_eq!(
        report.signatures_removed.len(),
        1,
        "got {:?}",
        report.signatures_removed
    );
    let removed = &report.signatures_removed[0];
    assert_eq!(removed.field_name.as_deref(), Some("Signature1"));
    assert_eq!(removed.kind, open_redact_pdf::SignatureKind::Approval);
    assert_eq!(removed.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
    assert_eq!(removed.widgets_removed, 1);
    assert!(
        report.text_glyphs_removed > 0,
        "the redaction itself must still have happened"
    );

    // And the document that comes out is no longer signed at all.
    let signatures = document
        .signatures()
        .expect("the stripped document should still scan");
    assert_eq!(signatures.signed_count, 0);
    assert!(signatures.fields.is_empty(), "got {:?}", signatures.fields);
    assert_eq!(signatures.sig_flags, None);
}

#[test]
fn stripped_signature_contents_absent_from_saved_bytes() {
    // The test the no-garbage-collector hazard demands. Unlinking is not
    // removing: the writer emits every object in the map, so a signature
    // dropped from /AcroForm /Fields would still ship its PKCS#7 blob,
    // its signer name and its appearance stream. This greps the SAVED
    // BYTES, and greps the untouched save first so the absence below
    // cannot pass vacuously.
    let bytes = fixture("signed-approval.pdf");
    let control = control_save(&bytes);
    let mut markers = SIGNATURE_BYTE_MARKERS.to_vec();
    markers.push(b"Signed by Test Signer");
    assert_markers_present(&control, &markers, "an unstripped save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1);
    assert_markers_absent(&saved, &markers, "the stripped save");
    // The hex spelling too, so a later fix to the string round trip
    // cannot quietly turn the blob assertion above into a no-op.
    assert_markers_absent(&saved, &[b"ABABABABAB"], "the stripped save");
    // Object 6 is the merged field/widget, 7 the signature dictionary,
    // 8 the appearance stream a viewer draws over the /Rect.
    assert_signature_objects_swept(&saved, &[6, 7, 8]);

    // The page it was on is still a page, and the redaction still ran.
    let reopened = PdfDocument::open(&saved).expect("the stripped file should reopen");
    let extracted = reopened.extract_text(0).expect("extraction should succeed");
    assert!(!extracted.text.contains("Signed Secret"));
    assert!(extracted.text.contains("Beta Gamma"));
}

#[test]
fn stripped_certification_clears_catalog_perms() {
    let bytes = build_signed_pdf(
        "",
        "/Reference [<< /Type /SigRef /TransformMethod /DocMDP \
         /TransformParams << /Type /TransformParams /P 2 /V /1.2 >> >>]",
        "/Perms << /DocMDP 7 0 R >>",
        "",
    );
    let markers: [&[u8]; 4] = [b"/Perms", b"/DocMDP", b"/TransformMethod", b"/SigRef"];
    let control = control_save(&bytes);
    assert_markers_present(&control, &markers, "an unstripped certification save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(
        removed[0].kind,
        open_redact_pdf::SignatureKind::Certification
    );
    assert_markers_absent(&saved, &markers, "the stripped certification save");
    assert_markers_absent(&saved, &SIGNATURE_BYTE_MARKERS, "the stripped save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
}

#[test]
fn stripped_signature_removes_dss() {
    // The validation store hangs off the catalog and is reachable from
    // nothing else, so a strip that only walked /AcroForm would leave the
    // signer's certificate chain and revocation data in the file.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 3",
        "/DSS 9 0 R",
        "[6 0 R]",
        &[
            b"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V 7 0 R \
              /Rect [100 700 300 740] /P 3 0 R /F 4 /AP << /N 8 0 R >> >>"
                .to_vec(),
            signature_object(""),
            signature_appearance_object(),
            b"<< /Certs [10 0 R] /VRI << /ABCD << /Type /VRI /Cert [10 0 R] >> >> >>".to_vec(),
            b"<< /Length 21 >>\nstream\nORP FIXTURE CERT BLOB\nendstream".to_vec(),
        ],
    );
    let markers: [&[u8]; 4] = [b"/VRI", b"/Certs", b"ORP FIXTURE CERT BLOB", b"/DSS"];
    let control = control_save(&bytes);
    assert_markers_present(&control, &markers, "an unstripped DSS save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_markers_absent(&saved, &markers, "the stripped DSS save");
    assert_signature_objects_swept(&saved, &[6, 7, 8, 9, 10]);
}

#[test]
fn usage_rights_only_document_refuses_and_strips() {
    // No /AcroForm and no field anywhere: the signature is reachable only
    // through the catalog's /Perms, which is what makes this shape the
    // control on a gate that only walked the field tree.
    let bytes = fixture("usage-rights-ur3.pdf");
    let message = refusal_message(&bytes, signed_text_plan());
    assert!(
        message.contains("1 signed signature field(s)")
            && message.contains("allowInvalidatingSignatures"),
        "got: {message}"
    );
    // This signature has no field, so it has no /T to be named by. The
    // refusal says what it is instead of leaving a blank slot in the
    // list, and the wording is a deliberate label rather than a derived
    // Debug spelling, so it is pinned here rather than left to a report.
    assert!(
        message.contains("<unnamed usage rights signature>"),
        "an unnamed signature should be named by what it is, got: {message}"
    );

    let markers: [&[u8]; 4] = [b"/Perms", b"/UR3", b"/ByteRange", b"Test Signer"];
    let control = control_save(&bytes);
    assert_markers_present(&control, &markers, "an unstripped UR3 save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(removed[0].kind, open_redact_pdf::SignatureKind::UsageRights);
    assert_eq!(
        removed[0].field_name, None,
        "there is no field for this one to be named by"
    );
    assert_eq!(removed[0].widgets_removed, 0);
    assert_markers_absent(&saved, &markers, "the stripped UR3 save");
    assert_signature_objects_swept(&saved, &[6]);
}

#[test]
fn invisible_signature_refuses_redaction() {
    // A zero-sized widget cannot intersect anything, so a gate keyed on
    // redaction geometry would call this document unsigned. Detection is
    // field-tree driven precisely so it cannot.
    let bytes = build_signed_pdf("/Rect [0 0 0 0]", "", "", "");
    let message = refusal_message(&bytes, signed_text_plan());
    assert!(message.contains("Signature1"), "got: {message}");

    let control = control_save(&bytes);
    assert_markers_present(&control, &SIGNATURE_BYTE_MARKERS, "an unstripped save");

    let (removed, annotations_removed, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(removed[0].widgets_removed, 1);
    assert_eq!(
        annotations_removed, 0,
        "the annotation sweep never saw the widget, degenerate rect or not"
    );
    assert_markers_absent(&saved, &SIGNATURE_BYTE_MARKERS, "the stripped save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
}

#[test]
fn doc_timestamp_refuses_redaction() {
    // A document timestamp with no widget at all: nothing is drawn, so
    // nothing about it is visible to a geometric check.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 3",
        "",
        "",
        &[
            b"<< /FT /Sig /T (Timestamp) /V 7 0 R >>".to_vec(),
            signature_object("/Type /DocTimeStamp /SubFilter /ETSI.RFC3161"),
        ],
    );
    let message = refusal_message(&bytes, signed_text_plan());
    assert!(message.contains("Timestamp"), "got: {message}");

    let markers: [&[u8]; 4] = [b"/ByteRange", b"/DocTimeStamp", b"/AcroForm", b"/SigFlags"];
    assert_markers_present(
        &control_save(&bytes),
        &markers,
        "an unstripped timestamp save",
    );

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(
        removed[0].kind,
        open_redact_pdf::SignatureKind::DocTimeStamp
    );
    assert_eq!(removed[0].widgets_removed, 0);
    assert_markers_absent(&saved, &markers, "the stripped timestamp save");
    assert_signature_objects_swept(&saved, &[6, 7]);
}

#[test]
fn nested_signature_field_is_detected_and_stripped() {
    // A two-level tree whose terminal field inherits /FT from its parent
    // and whose name is the joined /T chain. Stripping it empties the
    // parent's /Kids, which empties /AcroForm /Fields, which takes the
    // form with it.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 3 /DA (/Helv 0 Tf 0 g)",
        "",
        "[7 0 R]",
        &[
            b"<< /FT /Sig /T (Sigs) /Kids [7 0 R] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Widget /T (Alice) /Parent 6 0 R /V 8 0 R \
              /Rect [100 700 300 740] /P 3 0 R /F 4 /AP << /N 9 0 R >> >>"
                .to_vec(),
            signature_object(""),
            signature_appearance_object(),
        ],
    );
    let message = refusal_message(&bytes, signed_text_plan());
    assert!(
        message.contains("Sigs.Alice"),
        "the refusal should name the fully qualified field, got: {message}"
    );

    let markers: [&[u8]; 4] = [b"(Sigs)", b"(Alice)", b"/AcroForm", b"/SigFlags"];
    assert_markers_present(&control_save(&bytes), &markers, "an unstripped nested save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(removed[0].field_name.as_deref(), Some("Sigs.Alice"));
    // The parent's /Kids entry is no longer asserted through a literal
    // "/Kids [7 0 R]": that marker's spacing is a serializer detail, and
    // a bare "/Kids" cannot be asserted absent at all because the page
    // tree has one. `assert_signature_objects_swept` covers the same
    // ground and cannot go stale, since it proves no "7 0 R" is left
    // anywhere in the file, /Kids included.
    assert_markers_absent(&saved, &markers, "the stripped nested save");
    assert_signature_objects_swept(&saved, &[6, 7, 8, 9]);
}

#[test]
fn split_field_and_widget_are_both_removed() {
    // The other legal field/widget shape: the field holds /FT, /T and
    // /V, and its widget hangs off /Kids with a /Parent back-reference.
    // Removing one and not the other leaves a dangling pointer either
    // way round.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 3",
        "",
        "[7 0 R]",
        &[
            b"<< /FT /Sig /T (Signature1) /V 8 0 R /Kids [7 0 R] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Widget /Parent 6 0 R /Rect [100 700 300 740] \
              /P 3 0 R /F 4 /AP << /N 9 0 R >> >>"
                .to_vec(),
            signature_object(""),
            signature_appearance_object(),
        ],
    );
    let extra: [&[u8]; 2] = [b"/Annots", b"Signed by Test Signer"];
    let control = control_save(&bytes);
    assert_markers_present(
        &control,
        &SIGNATURE_BYTE_MARKERS,
        "an unstripped split save",
    );
    assert_markers_present(&control, &extra, "an unstripped split save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());

    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(removed[0].field_name.as_deref(), Some("Signature1"));
    assert_eq!(removed[0].widgets_removed, 1);
    assert_markers_absent(&saved, &SIGNATURE_BYTE_MARKERS, "the stripped split save");
    assert_markers_absent(&saved, &extra, "the stripped split save");
    assert_signature_objects_swept(&saved, &[6, 7, 8, 9]);
}

#[test]
fn unsigned_signature_field_document_redacts_unchanged() {
    // /FT /Sig with no /V protects nothing, so refusing on it would
    // reject every ordinary e-sign template and teach callers to set the
    // opt-in unconditionally. It is not stripped under the opt-in either:
    // there is nothing to invalidate.
    let bytes = fixture("unsigned-sig-field.pdf");
    for plan in [
        RedactionPlan {
            remove_intersecting_annotations: Some(false),
            ..signed_text_plan()
        },
        RedactionPlan {
            remove_intersecting_annotations: Some(false),
            ..signed_text_plan_opted_in()
        },
    ] {
        let (removed, _, saved) = strip_and_save(&bytes, plan);
        assert!(removed.is_empty(), "got {removed:?}");
        assert_markers_present(
            &saved,
            &[b"/FT /Sig", b"/AcroForm", b"/SigFlags"],
            "the saved unsigned-field document",
        );
        let reopened = PdfDocument::open(&saved).expect("should reopen");
        let extracted = reopened.extract_text(0).expect("extraction should succeed");
        assert!(!extracted.text.contains("Unsigned Secret"));
    }
}

#[test]
fn placeholder_byte_range_does_not_refuse() {
    // A signing-in-progress reservation: the range and the blob are both
    // all zero, so nothing is covered and refusing would be a false
    // positive on a document that is simply mid-workflow.
    let zero_contents = "0".repeat(128);
    let bytes = build_signed_pdf(
        "",
        &format!("/ByteRange [0 0 0 0] /Contents <{zero_contents}>"),
        "",
        "",
    );
    let (removed, _, _) = strip_and_save(&bytes, signed_text_plan());
    assert!(
        removed.is_empty(),
        "a reservation protects nothing, so there is nothing to remove: {removed:?}"
    );
}

#[test]
fn malformed_byte_range_refuses() {
    // A document that claims to be signed and contradicts itself is
    // exactly the case "fail explicitly" exists for: three entries is not
    // a byte range, and treating it as absent would be the silent
    // degradation the engine refuses everywhere else.
    let bytes = build_signed_pdf("", "/ByteRange [0 1234 5678]", "", "");
    let message = refusal_message(&bytes, signed_text_plan());
    assert!(message.contains("Signature1"), "got: {message}");

    let markers: [&[u8]; 3] = [b"Test Signer", b"/Type /Sig", b"/AcroForm"];
    let control = control_save(&bytes);
    assert_markers_present(&control, &markers, "an unstripped malformed-range save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_markers_absent(&saved, &markers, "the stripped malformed-range save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
}

#[test]
fn xfa_signed_document_refuses_even_when_opted_in() {
    // Form and signature state living in XML this engine cannot rewrite.
    // Stripping the field tree would still emit a document presenting as
    // signed at the XFA layer, so the opt-in does not reach this one.
    let bytes = build_signed_pdf("", "", "", "/XFA [(template) 8 0 R]");

    let default_message = refusal_message(&bytes, signed_text_plan());
    assert!(
        default_message.contains("Signature1"),
        "got: {default_message}"
    );

    let opted_in_message = refusal_message(&bytes, signed_text_plan_opted_in());
    assert!(
        opted_in_message.contains("XFA"),
        "the opt-in refusal should name XFA as the blocker, got: {opted_in_message}"
    );
    assert!(
        opted_in_message.contains("presents as signed"),
        "the refusal should say why stripping is not enough, got: {opted_in_message}"
    );
}

#[test]
fn signature_widget_is_not_double_counted() {
    // A plan that both opts in and covers the widget's own rectangle.
    // The strip runs before the per-page loop and takes the widget out of
    // the page dictionary and out of PageInfo::annotation_refs, so the
    // annotation sweep never sees it: the two report fields are disjoint
    // by construction rather than by arithmetic.
    let bytes = fixture("signed-approval.pdf");
    let plan = RedactionPlan {
        targets: vec![RedactionTarget::Rect {
            page_index: 0,
            x: 90.0,
            y: 690.0,
            width: 230.0,
            height: 60.0,
            label: None,
        }],
        allow_invalidating_signatures: Some(true),
        ..Default::default()
    };
    let control = control_save(&bytes);
    assert_markers_present(&control, &SIGNATURE_BYTE_MARKERS, "an unstripped save");

    let (removed, annotations_removed, saved) = strip_and_save(&bytes, plan);

    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(
        annotations_removed, 0,
        "the widget was already gone when the annotation sweep ran"
    );
    assert_markers_absent(&saved, &SIGNATURE_BYTE_MARKERS, "the stripped save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
}

#[test]
fn unsigned_document_redacts_unchanged() {
    // The regression guard: the gate runs on every apply, so an ordinary
    // document must be entirely unaffected by it, report field included.
    let mut document = PdfDocument::open(&fixture("simple-text.pdf")).expect("should open");
    let matches = document
        .search_text(0, "Secret")
        .expect("search should succeed");
    assert!(!matches.is_empty());
    let report = document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads: matches[0].quads.iter().map(|quad| quad.points).collect(),
                label: None,
            }],
            ..Default::default()
        })
        .expect("an unsigned document must redact exactly as it did before");
    assert!(report.signatures_removed.is_empty());
    assert!(report.text_glyphs_removed > 0);
}

#[test]
fn stripping_a_signature_leaves_the_rest_of_the_form_alone() {
    // The over-deletion guard. A form that carries a signed signature
    // field next to an ordinary text field shares its `/DR` resources and
    // `/DA` default appearance between the two, so a strip that deleted
    // everything the signature could reach would take the surviving
    // field's font with it. Unlink first, then sweep by reachability, and
    // only what nothing else names goes.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R 9 0 R] /SigFlags 3 /DR 10 0 R /DA (/Helv 0 Tf 0 g)",
        "",
        "[6 0 R 9 0 R]",
        &[
            b"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V 7 0 R \
              /Rect [100 700 300 740] /P 3 0 R /F 4 /AP << /N 8 0 R >> >>"
                .to_vec(),
            signature_object(""),
            // The appearance stream names the same resource dictionary
            // the form's /DR does, so object 10 lands in the sweep
            // candidate set through an object that is about to die, and
            // only reachability from the surviving /AcroForm keeps it.
            b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources 10 0 R \
              /Length 30 >>\nstream\nq 0.6 w 4 4 192 32 re S Q\nendstream"
                .to_vec(),
            b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (Name) /Rect [100 500 300 540] \
              /P 3 0 R /DA (/Helv 12 Tf 0 g) >>"
                .to_vec(),
            b"<< /Font << /Helv 5 0 R >> >>".to_vec(),
        ],
    );
    let doomed: [&[u8]; 5] = [
        br"\253\253\253\253",
        b"Test Signer",
        b"/ByteRange",
        b"/Type /Sig",
        // The flag goes even though the form stays: the document is no
        // longer signed and must not keep saying it is.
        b"/SigFlags",
    ];
    assert_markers_present(
        &control_save(&bytes),
        &doomed,
        "an unstripped mixed-form save",
    );

    let (removed, annotations_removed, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());

    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_eq!(annotations_removed, 0);
    assert_markers_absent(&saved, &doomed, "the stripped mixed-form save");
    assert_markers_present(
        &saved,
        &[b"/AcroForm", b"/FT /Tx", b"(Name)", b"/DR", b"/Helv"],
        "the stripped mixed-form save",
    );
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
    // The text field and the resource dictionary it shared with the
    // signature both survive.
    assert_objects_present(&saved, &[9, 10]);
}

/// The tagged-document shape: the same signed widget, plus a
/// `/StructTreeRoot` whose one structure element points back at the
/// widget through an `/OBJR`. That is what an accessibility-conscious
/// producer emits for a signature widget, and it is a reference this
/// engine does not rewrite, so it survives the strip and keeps the whole
/// signature subtree alive with it. `struct_tree` picks whether the
/// back-reference is there, so one builder gives the case and its
/// control.
fn build_tagged_signed_pdf(struct_tree: bool) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V 7 0 R \
          /Rect [100 700 300 740] /P 3 0 R /F 4 /StructParent 0 /AP << /N 8 0 R >> >>"
            .to_vec(),
        signature_object(""),
        signature_appearance_object(),
    ];
    let catalog_extra = if struct_tree {
        objects.push(b"<< /Type /StructTreeRoot /K [10 0 R] >>".to_vec());
        objects.push(
            b"<< /Type /StructElem /S /Form /P 9 0 R \
              /K [<< /Type /OBJR /Obj 6 0 R /Pg 3 0 R >>] >>"
                .to_vec(),
        );
        "/StructTreeRoot 9 0 R"
    } else {
        ""
    };
    build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 3",
        catalog_extra,
        "[6 0 R]",
        &objects,
    )
}

#[test]
fn signature_surviving_through_a_live_back_reference_refuses_instead_of_lying() {
    use open_redact_pdf::PdfError;
    // The strip unlinks the signature from the form and from the page,
    // then sweeps whatever the trailer can no longer reach. A tagged
    // document defeats that: the struct tree still names the widget, the
    // widget still names its /V, and the whole subtree stays reachable.
    // Reporting a RemovedSignature there would be the exact lie the opt-in
    // exists to make impossible, so the apply refuses instead.
    let mut document =
        PdfDocument::open(&build_tagged_signed_pdf(true)).expect("the tagged shape should open");
    let error = document
        .apply_redactions(signed_text_plan_opted_in())
        .expect_err("a signature the strip cannot remove must not be reported as removed");

    assert!(
        matches!(error, PdfError::Unsupported(_)),
        "expected Unsupported, got: {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("Signature1"),
        "the refusal should name the surviving structure, got: {message}"
    );
    assert!(
        message
            .contains("still reachable from a part of the document this engine does not rewrite"),
        "the refusal should say why it could not be removed, got: {message}"
    );

    // And nothing downstream may read a removal claim out of this apply.
    // The refusal is the only outcome; a re-save carries no report at all,
    // and the signature is still in it, which is the honest answer.
    let saved = document.save().expect("save after the failed apply");
    assert!(
        contains_subslice(&saved, b"Test Signer"),
        "the signature is still there, and the engine said so rather than \
         claiming otherwise"
    );
}

#[test]
fn tagged_document_without_the_back_reference_still_strips_clean() {
    // The control for the test above: the same document minus the
    // /StructTreeRoot. If this one refused too, the check would be
    // rejecting every tagged-shaped document rather than the ones it
    // genuinely cannot clean.
    let bytes = build_tagged_signed_pdf(false);
    let control = control_save(&bytes);
    assert_markers_present(&control, &SIGNATURE_BYTE_MARKERS, "an unstripped save");

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());
    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_markers_absent(&saved, &SIGNATURE_BYTE_MARKERS, "the stripped save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
}

#[test]
fn field_reachable_twice_is_refused_before_anything_is_mutated() {
    use open_redact_pdf::PdfError;
    // A field listed both as a top-level `/Fields` entry and as another
    // field's kid is malformed (ISO 32000-1 § 12.7.3.1) and producers
    // emit it anyway. Unlinking such a field from only one of the two
    // lists would leave it reachable, and reachable means its `/V` and
    // its PKCS#7 blob stay in the file.
    //
    // The strip never sees the shape, because the scan refuses a field
    // reachable twice outright. That is the behaviour worth pinning: it
    // is what makes the ambiguity a loud failure instead of a partial
    // unlink, and it is read-only, so the document is untouched.
    // `unlink_field` also drops the `/Fields` entry unconditionally, as
    // depth behind this, but no document can reach that line today.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R 7 0 R] /SigFlags 3",
        "",
        "[7 0 R]",
        &[
            b"<< /FT /Sig /T (Sigs) /Kids [7 0 R] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Widget /T (Alice) /Parent 6 0 R /V 8 0 R \
              /Rect [100 700 300 740] /P 3 0 R /F 4 /AP << /N 9 0 R >> >>"
                .to_vec(),
            signature_object(""),
            signature_appearance_object(),
        ],
    );

    let mut document = PdfDocument::open(&bytes).expect("the malformed shape should still open");
    let before = document.save().expect("save before the rejected apply");
    let error = document
        .apply_redactions(signed_text_plan_opted_in())
        .expect_err("a field reachable twice must not be half unlinked");
    assert!(
        matches!(error, PdfError::Corrupt(_)),
        "a form that contradicts itself is corrupt, not unsupported, got: {error:?}"
    );
    let after = document.save().expect("save after the rejected apply");
    assert_eq!(
        before, after,
        "the scan runs before any mutation, so this refusal is byte-identical too"
    );
}

#[test]
fn xfa_document_with_only_an_unsigned_field_redacts_normally() {
    // The mirror of `xfa_signed_document_refuses_even_when_opted_in`, and
    // the direction that gate could get wrong in silence. XFA is refused
    // because stripping a signature out of it would still leave the
    // document presenting as signed; an XFA form whose only signature
    // field was never signed presents as nothing and must go through.
    let bytes = build_signed_pdf_from_objects(
        "/Fields [6 0 R] /SigFlags 1 /XFA [(template) 7 0 R]",
        "",
        "[6 0 R]",
        &[
            b"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) \
              /Rect [100 700 300 740] /P 3 0 R /F 4 >>"
                .to_vec(),
            b"<< /Length 24 >>\nstream\n<template>x</template>\nendstream".to_vec(),
        ],
    );
    let (removed, _, saved) = strip_and_save(
        &bytes,
        RedactionPlan {
            remove_intersecting_annotations: Some(false),
            ..signed_text_plan_opted_in()
        },
    );
    assert!(removed.is_empty(), "got {removed:?}");
    assert_markers_present(
        &saved,
        &[b"/XFA", b"/FT /Sig", b"/AcroForm"],
        "the saved unsigned XFA document",
    );
    let reopened = PdfDocument::open(&saved).expect("should reopen");
    let extracted = reopened.extract_text(0).expect("extraction should succeed");
    assert!(!extracted.text.contains("Signed Secret"));
}

#[test]
fn perms_carrying_an_unrelated_key_survives_with_the_signature_one_gone() {
    // D11 says remove /DocMDP and /UR3, and remove /Perms only if it
    // empties. Every other /Perms test has a dictionary whose only key is
    // the signature one, so nothing pins the half where the dictionary
    // stays.
    let bytes = build_signed_pdf(
        "",
        "/Reference [<< /Type /SigRef /TransformMethod /DocMDP \
         /TransformParams << /Type /TransformParams /P 2 /V /1.2 >> >>]",
        "/Perms << /DocMDP 7 0 R /ORPFixtureUnrelated (keep me) >>",
        "",
    );
    let doomed: [&[u8]; 3] = [b"/DocMDP", b"/TransformMethod", b"Test Signer"];
    assert_markers_present(
        &control_save(&bytes),
        &doomed,
        "an unstripped mixed-perms save",
    );

    let (removed, _, saved) = strip_and_save(&bytes, signed_text_plan_opted_in());

    assert_eq!(removed.len(), 1, "got {removed:?}");
    assert_markers_absent(&saved, &doomed, "the stripped mixed-perms save");
    assert_signature_objects_swept(&saved, &[6, 7, 8]);
    assert_markers_present(
        &saved,
        &[b"/Perms", b"/ORPFixtureUnrelated", b"(keep me)"],
        "the stripped mixed-perms save",
    );
}
