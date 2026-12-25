//! Redaction coverage: page boxes, rotation, user units and target geometry.
//! Fixtures come from `tests/fixtures/specs/page_space.mjs`.
//!
//! Positions are worked out by hand from the fixture's `/Widths`. "Rossi"
//! follows "Pay Mario " (4779 units) and is 2500 units wide, so at 14 pt
//! from x 40 it advances from 106.906 to 141.906. Every box below lies over
//! the capital height of the word, in user space x 107.9 to 140.9 and
//! y 200 to 209, taken through the page entries of its fixture:
//!
//! | page          | x' , y'              |
//! |---------------|----------------------|
//! | `/Rotate 90`  | `y`, `W - x`         |
//! | `/Rotate 180` | `W - x`, `H - y`     |
//! | `/Rotate 270` | `H - y`, `x`         |
//!
//! with `x`, `y` counted from the corner of the visible area, `W` and `H`
//! its size, and `/UserUnit` multiplying the result. Those are the places
//! Ghostscript and pdf.js show the word at. `pdftotext -cropbox -bbox` agrees
//! except where poppler displays another page: it ignores `/UserUnit`, shows
//! nothing for a crop box off the page, and ignores a crop box along an axis
//! where it is longer than the media box.

mod common;

use common::{assert_redacted, fixture, rect, search_targets};
use open_redact_pdf::{
    ApplyReport, PdfDocument, PdfError, Point, RedactionMode, RedactionPlan, RedactionTarget,
};
use pdf_objects::{ObjectRef, PdfObject, PdfValue, decode_stream, parse_pdf};

fn erase(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    }
}

fn apply(name: &str, plan: RedactionPlan) -> (ApplyReport, Vec<u8>) {
    let mut document = PdfDocument::open(&fixture(name)).expect("the fixture opens");
    let report = document.apply_redactions(plan).expect("the plan applies");
    (report, document.save().expect("the document saves"))
}

fn count(saved: &[u8], text: &str) -> usize {
    let document = PdfDocument::open(saved).expect("the saved file opens");
    document.search_text(0, text).expect("searches").len()
}

/// `(fixture, page width, page height, the box over "Rossi")`.
type Displayed = (&'static str, f64, f64, [f64; 4]);

const DISPLAYED: &[Displayed] = &[
    (
        "page-rotate-90.pdf",
        300.0,
        400.0,
        [200.0, 259.1, 9.0, 33.0],
    ),
    (
        "page-rotate-180.pdf",
        400.0,
        300.0,
        [259.1, 91.0, 33.0, 9.0],
    ),
    (
        "page-rotate-270.pdf",
        300.0,
        400.0,
        [91.0, 107.9, 9.0, 33.0],
    ),
    // `/Rotate -90` on the `/Pages` node is 270.
    (
        "page-rotate-inherited.pdf",
        300.0,
        400.0,
        [91.0, 107.9, 9.0, 33.0],
    ),
    // Visible area 20..380 x 30..260.
    (
        "page-rotate-crop.pdf",
        230.0,
        360.0,
        [170.0, 239.1, 9.0, 33.0],
    ),
    ("crop-inherited.pdf", 360.0, 230.0, [87.9, 170.0, 33.0, 9.0]),
    // Clipped to the media box: all of it here,
    (
        "crop-larger-than-media.pdf",
        400.0,
        300.0,
        [107.9, 200.0, 33.0, 9.0],
    ),
    // and 20..400 x 100..300 here.
    (
        "crop-partly-outside-media.pdf",
        380.0,
        200.0,
        [87.9, 100.0, 33.0, 9.0],
    ),
    ("crop-disjoint.pdf", 400.0, 300.0, [107.9, 200.0, 33.0, 9.0]),
    ("user-unit.pdf", 800.0, 600.0, [215.8, 400.0, 66.0, 18.0]),
    (
        "user-unit-third.pdf",
        1200.0,
        900.0,
        [323.7, 600.0, 99.0, 27.0],
    ),
    (
        "user-unit-rotate-crop.pdf",
        460.0,
        720.0,
        [340.0, 478.2, 18.0, 66.0],
    ),
];

#[test]
fn page_size_is_the_size_of_the_displayed_page() {
    for (name, width, height, _) in DISPLAYED {
        let document = PdfDocument::open(&fixture(name)).expect("opens");
        let size = document.page_size(0).expect("has a page");
        assert_eq!((size.width, size.height), (*width, *height), "{name}");
    }
}

#[test]
fn a_box_on_the_displayed_page_removes_the_word_under_it() {
    for (name, _, _, [x, y, width, height]) in DISPLAYED {
        println!("{name}");
        for mode in [RedactionMode::Redact, RedactionMode::Erase] {
            let mut plan = erase(vec![rect(0, *x, *y, *width, *height)]);
            plan.mode = Some(mode);
            let redacted = assert_redacted(
                &fixture(name),
                plan,
                "Rossi",
                &["Pay Mario", "4711 today", "Other line stays here"],
            );
            let report = redacted.report;
            assert_eq!(report.text_glyphs_removed, 5);
            assert_eq!(report.path_paints_removed, 0);
            assert_eq!(report.image_draws_masked + report.image_draws_removed, 0);
            assert_eq!(report.annotations_removed, 0);
        }
    }
}

#[test]
fn search_finds_the_word_where_the_page_shows_it() {
    for (name, _, _, [x, y, width, height]) in DISPLAYED {
        let document = PdfDocument::open(&fixture(name)).expect("opens");
        let matches = document.search_text(0, "Rossi").expect("searches");
        assert_eq!(matches.len(), 1, "{name}");
        let found = matches[0].quads[0].bounding_rect();
        // The box is inset by 1 pt along the word and lies inside the
        // glyphs' height, which is 11.2 pt.
        assert!(
            found.x <= *x
                && found.y <= *y
                && found.max_x() >= x + width
                && found.max_y() >= y + height,
            "{name}: {found:?}"
        );
        assert!(
            found.width * found.height < 2.0 * width * height,
            "{name}: {found:?}"
        );
    }
}

/// Boxes over the lower left quarter of the image, the middle of the path
/// and the middle of the note: x 201-219 y 101-119, x 305-315 y 105-115
/// and x 330-350 y 225-235 in user space.
#[test]
fn images_paths_and_annotations_are_met_where_the_page_shows_them() {
    let cases: [(&str, [[f64; 4]; 3]); 6] = [
        (
            "page-rotate-90.pdf",
            [
                [101.0, 181.0, 18.0, 18.0],
                [105.0, 85.0, 10.0, 10.0],
                [225.0, 50.0, 10.0, 20.0],
            ],
        ),
        (
            "page-rotate-180.pdf",
            [
                [181.0, 181.0, 18.0, 18.0],
                [85.0, 185.0, 10.0, 10.0],
                [50.0, 65.0, 20.0, 10.0],
            ],
        ),
        (
            "page-rotate-270.pdf",
            [
                [181.0, 201.0, 18.0, 18.0],
                [185.0, 305.0, 10.0, 10.0],
                [65.0, 330.0, 10.0, 20.0],
            ],
        ),
        (
            "crop-inherited.pdf",
            [
                [181.0, 71.0, 18.0, 18.0],
                [285.0, 75.0, 10.0, 10.0],
                [310.0, 195.0, 20.0, 10.0],
            ],
        ),
        (
            "user-unit.pdf",
            [
                [402.0, 202.0, 36.0, 36.0],
                [610.0, 210.0, 20.0, 20.0],
                [660.0, 450.0, 40.0, 20.0],
            ],
        ),
        (
            "user-unit-rotate-crop.pdf",
            [
                [142.0, 322.0, 36.0, 36.0],
                [150.0, 130.0, 20.0, 20.0],
                [390.0, 60.0, 20.0, 40.0],
            ],
        ),
    ];
    for (name, boxes) in cases {
        let targets = boxes
            .iter()
            .map(|[x, y, width, height]| rect(0, *x, *y, *width, *height))
            .collect();
        let (report, saved) = apply(name, erase(targets));
        assert_eq!(report.text_glyphs_removed, 0, "{name}");
        assert_eq!(report.path_paints_removed, 1, "{name}");
        assert_eq!(report.image_draws_masked, 1, "{name}");
        assert_eq!(report.annotations_removed, 1, "{name}");
        // The lower left sample is the third; the others keep their values.
        assert_eq!(image_samples(&saved), [10, 60, 0, 160], "{name}");
    }
}

fn image_samples(saved: &[u8]) -> Vec<u8> {
    let parsed = parse_pdf(saved).expect("parses");
    let mut images = parsed
        .file
        .objects
        .values()
        .filter_map(|object| match object {
            PdfObject::Stream(stream)
                if stream.dict.get("Subtype").and_then(PdfValue::as_name) == Some("Image") =>
            {
                Some(decode_stream(stream).expect("the image decodes"))
            }
            _ => None,
        });
    let samples = images.next().expect("an image");
    assert!(images.next().is_none(), "the original image is gone");
    samples
}

#[test]
fn the_mark_covers_the_word_whatever_the_user_unit() {
    // 1/3 has no short decimal form; four digits would move a mark at
    // x 1200 by more than a tenth of a point.
    let (_, saved) = apply(
        "user-unit-third.pdf",
        RedactionPlan {
            targets: vec![rect(0, 1100.0, 800.0, 90.0, 90.0)],
            ..Default::default()
        },
    );
    let parsed = parse_pdf(&saved).expect("parses");
    let content = pdf_content::parse_page_contents(&parsed.file, &parsed.pages[0]).expect("parses");
    let scale = content
        .operations
        .iter()
        .rev()
        .find(|operation| operation.operator == "cm")
        .and_then(|operation| operation.operands[0].as_number())
        .expect("the mark is drawn through a matrix");
    assert!((scale * 3.0 - 1.0).abs() < 1e-8, "{scale}");
}

#[test]
fn an_indirect_annotation_array_is_read() {
    // The note's middle, x 330-350 y 225-235.
    let (report, saved) = apply(
        "annots-indirect.pdf",
        erase(vec![rect(0, 330.0, 225.0, 20.0, 10.0)]),
    );
    assert_eq!(report.annotations_removed, 1);
    let parsed = parse_pdf(&saved).expect("parses");
    assert!(parsed.pages[0].annotation_refs.is_empty());
}

#[test]
fn a_direct_annotation_is_read_and_removed() {
    let original = parse_pdf(&fixture("annots-direct.pdf")).expect("the file opens");
    assert_eq!(original.pages[0].annotation_refs.len(), 2);

    // The second note's middle, x 60-80 y 275-285.
    let (report, saved) = apply(
        "annots-direct.pdf",
        erase(vec![rect(0, 60.0, 275.0, 20.0, 10.0)]),
    );
    assert_eq!(report.annotations_removed, 1);
    let parsed = parse_pdf(&saved).expect("parses");
    // The note the target does not meet is still object 7.
    assert_eq!(parsed.pages[0].annotation_refs, [ObjectRef::new(7, 0)]);
}

#[test]
fn annotation_entries_that_are_no_annotation_are_passed_over() {
    // Next to the note, x 300-380 y 220-240, the array holds a reference to
    // null, one to a missing object, a null and a number.
    let original = parse_pdf(&fixture("annots-empty-entries.pdf")).expect("the file opens");
    assert_eq!(original.pages[0].annotation_refs, [ObjectRef::new(7, 0)]);

    let redacted = assert_redacted(
        &fixture("annots-empty-entries.pdf"),
        erase(vec![rect(0, 107.9, 200.0, 33.0, 9.0)]),
        "Rossi",
        &["Pay Mario", "4711 today", "Other line stays here"],
    );
    assert_eq!(redacted.report.annotations_removed, 0);

    let (report, saved) = apply(
        "annots-empty-entries.pdf",
        erase(vec![rect(0, 330.0, 225.0, 20.0, 10.0)]),
    );
    assert_eq!(report.annotations_removed, 1);
    let parsed = parse_pdf(&saved).expect("parses");
    assert!(parsed.pages[0].annotation_refs.is_empty());
}

#[test]
fn a_stroke_is_as_wide_as_the_user_unit_makes_it() {
    // A line 20 units wide on y 250 paints y 240 to 260. The box lies over
    // x 200-220 y 256-259, all of it times 2.
    let (report, _) = apply(
        "user-unit-stroke.pdf",
        erase(vec![rect(0, 400.0, 512.0, 40.0, 6.0)]),
    );
    assert_eq!(report.path_paints_removed, 1);
    // Clear of it: y 261-264.
    let (report, _) = apply(
        "user-unit-stroke.pdf",
        erase(vec![rect(0, 400.0, 522.0, 40.0, 6.0)]),
    );
    assert_eq!(report.path_paints_removed, 0);
}

#[test]
fn a_triangle_with_a_nearly_repeated_corner_removes_what_it_covers() {
    // At y 210, above the letters, the triangle still spans x 78.9 to 178.9,
    // so all of "Rossi" (106.906 to 141.906) is inside.
    for (dx, dy) in [
        (0.0, 0.0),
        (-1e-13, -1e-13),
        (1e-12, -1e-12),
        (-1e-10, -3e-10),
        (-1e-9, -1e-9),
        (-1e-8, -2e-8),
        (-1e-6, -1e-6),
    ] {
        let (_, saved) = apply(
            "crop-disjoint.pdf",
            erase(vec![RedactionTarget::Quad {
                page_index: 0,
                points: [
                    Point::new(60.0, 190.0),
                    Point::new(200.0, 190.0),
                    Point::new(200.0 + dx, 190.0 + dy),
                    Point::new(126.0, 260.0),
                ],
                label: None,
            }]),
        );
        for letter in ["os", "ss", "si"] {
            assert_eq!(count(&saved, letter), 0, "{letter} with {dx} {dy}");
        }
    }
}

#[test]
fn page_contents_may_be_a_reference_to_an_array() {
    let redacted = assert_redacted(
        &fixture("contents-indirect-array.pdf"),
        erase(vec![rect(0, 107.9, 200.0, 33.0, 9.0)]),
        "Rossi",
        &["Pay Mario", "4711 today", "Other line stays here"],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 5);
}

/// A box on the 45 degree line of `slanted-lines.pdf`: `along` and `across`
/// are measured from the start of the middle line's baseline.
fn slanted(along: [f64; 2], across: [f64; 2]) -> RedactionTarget {
    let turn = std::f64::consts::FRAC_1_SQRT_2;
    let place = |a: f64, b: f64| Point::new(150.0 + (a - b) * turn, 40.0 + (a + b) * turn);
    RedactionTarget::Quad {
        page_index: 0,
        points: [
            place(along[0], across[0]),
            place(along[1], across[0]),
            place(along[1], across[1]),
            place(along[0], across[1]),
        ],
        label: None,
    }
}

#[test]
fn a_box_along_slanted_text_leaves_the_neighbours_alone() {
    // "Rossi" advances from 66.906 to 101.906 along its line.
    let redacted = assert_redacted(
        &fixture("slanted-lines.pdf"),
        erase(vec![slanted([67.9, 100.9], [0.0, 9.0])]),
        "Rossi",
        &[
            "Pay Mario",
            "4711 today",
            "UPPER LINE WITH TEXT",
            "LOWER LINE WITH TEXT",
        ],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 5);
}

#[test]
fn an_upright_box_takes_only_the_slanted_glyphs_it_covers() {
    // A 6 pt square in the middle of the middle line's "R", whose centre is
    // 66.906 + 5.054 along and 5 across: (198.35 - 1, 94.42).
    let centre = (
        150.0 + (71.96 - 5.0) * std::f64::consts::FRAC_1_SQRT_2,
        40.0 + (71.96 + 5.0) * std::f64::consts::FRAC_1_SQRT_2,
    );
    let (report, saved) = apply(
        "slanted-lines.pdf",
        erase(vec![rect(0, centre.0 - 3.0, centre.1 - 3.0, 6.0, 6.0)]),
    );
    assert_eq!(report.text_glyphs_removed, 1);
    assert_eq!(count(&saved, "ossi"), 1);
    assert_eq!(count(&saved, "Mario"), 1);
}

/// `tight-leading.pdf` sets "Pay Mario Rossi 4711 today" at 10 pt on a
/// baseline of 200, between lines 11 pt above and below. "Rossi" advances
/// from 87.79 to 112.79. The glyph boxes of the three lines are
/// 187.8-195.8, 198.8-206.8 and 209.8-217.8, so this box reaches 1.2 pt of
/// the 8 into the line above and 0.8 pt into the line below.
fn loose_box(min_glyph_overlap: Option<f64>) -> RedactionPlan {
    RedactionPlan {
        min_glyph_overlap,
        ..erase(vec![rect(0, 88.5, 195.0, 23.5, 16.0)])
    }
}

#[test]
fn a_loose_box_removes_what_it_grazes_unless_told_otherwise() {
    let (report, saved) = apply("tight-leading.pdf", loose_box(None));
    assert!(report.text_glyphs_removed > 5);
    assert_eq!(count(&saved, "Bianchi"), 0);
    assert_eq!(count(&saved, "3805"), 0);

    let redacted = assert_redacted(
        &fixture("tight-leading.pdf"),
        loose_box(Some(0.2)),
        "Rossi",
        &[
            "Ann Verdi 3805 sent",
            "Pay Mario",
            "4711 today",
            "Lou Bianchi 9264 due",
        ],
    );
    assert_eq!(redacted.report.text_glyphs_removed, 5);
}

#[test]
fn min_glyph_overlap_is_range_checked() {
    for value in [-0.1, 0.51, f64::NAN, f64::INFINITY] {
        let mut document = PdfDocument::open(&fixture("tight-leading.pdf")).expect("opens");
        let error = document
            .apply_redactions(loose_box(Some(value)))
            .expect_err("out of range");
        assert!(matches!(error, PdfError::UnsupportedOption(_)), "{error}");
        assert!(error.to_string().contains("minGlyphOverlap"), "{error}");
    }
}

#[test]
fn a_match_outside_the_visible_area_is_removed_with_a_warning() {
    // The second "Rossi" is on a baseline 20 pt below the visible area.
    let original = fixture("text-outside-crop.pdf");
    let targets = search_targets(&original, "Rossi");
    assert_eq!(targets.len(), 2);
    let redacted = assert_redacted(
        &original,
        erase(targets),
        "Rossi",
        &["Pay Mario", "4711 today", "hidden margin"],
    );
    let warnings = &redacted.report.warnings;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("target 1 lies outside the visible page area")),
        "{warnings:?}"
    );
    // "hiddenmargin" is twelve letters.
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("12 character(s) outside the visible page area")),
        "{warnings:?}"
    );
}

#[test]
fn text_that_stays_outside_the_visible_area_is_reported() {
    let (report, saved) = apply(
        "text-outside-crop.pdf",
        erase(vec![rect(0, 87.9, 170.0, 33.0, 9.0)]),
    );
    assert_eq!(count(&saved, "Rossi hidden margin"), 1);
    // "Rossihiddenmargin" is seventeen letters. The warning must not quote
    // them.
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("17 character(s)"));
    assert!(!report.warnings[0].contains("margin"));
}
