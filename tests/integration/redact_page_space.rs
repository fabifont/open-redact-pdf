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

/// Values of `minGlyphOverlap` up to the highest one it takes.
const OVERLAPS: [f64; 4] = [0.05, 0.08, 0.12, 0.2];

/// The words of `small-signs.pdf` without its signs, for the asserts.
const AROUND_THE_SIGNS: &[&str] = &[
    "Quay pages Ajax",
    "Ada",
    "Nolan 4711 due",
    "LOWER ROW BELOW",
    "Zoe",
    "Kant",
    "Kim",
    "Lund",
];

/// A box in the text space of a line, given its text matrix.
fn on_line([a, b, c, d, x, y]: [f64; 6], [left, bottom, right, top]: [f64; 4]) -> RedactionTarget {
    let place = |along: f64, up: f64| Point::new(x + a * along + c * up, y + b * along + d * up);
    RedactionTarget::Quad {
        page_index: 0,
        points: [
            place(left, bottom),
            place(right, bottom),
            place(right, top),
            place(left, top),
        ],
        label: None,
    }
}

const COMMA_LINE: [f64; 6] = [0.0, 1.0, -1.0, 0.0, 300.0, 60.0];
const ASTERISK_LINE: [f64; 6] = [1.0, 0.0, 0.3, 1.0, 60.0, 60.0];

#[test]
fn a_tight_box_removes_a_small_sign_whatever_the_overlap() {
    // From the AFM, at 10 pt. "Ada" advances 17.79 and "_" has its ink from
    // 0 to 5.56 across and -1.25 to -0.75 up. "Zoe" advances 17.23 and ","
    // lies at 0.87 to 1.91 and -1.47 to 1.06. "Kim" advances 17.22 and "*"
    // lies at 0.39 to 3.49 and 4.31 to 7.18.
    let boxes = [
        ("_", rect(0, 57.79, 198.75, 5.56, 0.5)),
        (",", on_line(COMMA_LINE, [18.10, -1.47, 19.14, 1.06])),
        ("*", on_line(ASTERISK_LINE, [17.61, 4.31, 20.71, 7.18])),
    ];
    for min_glyph_overlap in OVERLAPS {
        for (sign, target) in &boxes {
            let plan = RedactionPlan {
                min_glyph_overlap: Some(min_glyph_overlap),
                ..erase(vec![target.clone()])
            };
            let redacted =
                assert_redacted(&fixture("small-signs.pdf"), plan, sign, AROUND_THE_SIGNS);
            assert_eq!(redacted.report.text_glyphs_removed, 1, "{sign}");
        }
    }
}

#[test]
fn a_box_from_the_next_row_takes_the_sign_it_covers_and_spares_the_letters() {
    // Along the whole row, from 0.4 em below the baseline to the top of the
    // underscore. The letters of the row reach down to -0.12 em, so it covers
    // 0.045 of their 0.8 em; the capitals below reach up to 196.6, 0.6 of
    // their 8.8 pt. That is less than 0.08 of either.
    let row = rect(0, 30.0, 196.0, 120.0, 3.25);
    // The same on the turned line: 0.07 of 0.8 em, 0.0875.
    let turned_row = on_line(COMMA_LINE, [-10.0, -5.0, 60.0, -0.5]);
    for min_glyph_overlap in [0.12, 0.2] {
        for (sign, target) in [("_", &row), (",", &turned_row)] {
            let plan = RedactionPlan {
                min_glyph_overlap: Some(min_glyph_overlap),
                ..erase(vec![target.clone()])
            };
            let redacted =
                assert_redacted(&fixture("small-signs.pdf"), plan, sign, AROUND_THE_SIGNS);
            assert_eq!(redacted.report.text_glyphs_removed, 1, "{sign}");
        }
    }
}

/// The ink of the signs of `all-signs.pdf` in 1/1000 em, in their order in
/// the file: `B` of Adobe's Helvetica AFM.
const SIGN_INK: [[f64; 4]; 32] = [
    [90.0, 0.0, 187.0, 718.0],    // !
    [70.0, 463.0, 285.0, 718.0],  // "
    [28.0, 0.0, 529.0, 688.0],    // #
    [32.0, -115.0, 520.0, 775.0], // $
    [39.0, -19.0, 850.0, 703.0],  // %
    [44.0, -15.0, 645.0, 718.0],  // &
    [59.0, 463.0, 132.0, 718.0],  // '
    [68.0, -207.0, 299.0, 733.0], // (
    [34.0, -207.0, 265.0, 733.0], // )
    [39.0, 431.0, 349.0, 718.0],  // *
    [39.0, 0.0, 545.0, 505.0],    // +
    [87.0, -147.0, 191.0, 106.0], // ,
    [44.0, 232.0, 289.0, 322.0],  // -
    [87.0, 0.0, 191.0, 106.0],    // .
    [-17.0, -19.0, 295.0, 737.0], // /
    [87.0, 0.0, 191.0, 516.0],    // :
    [87.0, -147.0, 191.0, 516.0], // ;
    [48.0, 11.0, 536.0, 495.0],   // <
    [39.0, 115.0, 545.0, 390.0],  // =
    [48.0, 11.0, 536.0, 495.0],   // >
    [56.0, 0.0, 492.0, 727.0],    // ?
    [147.0, -19.0, 868.0, 737.0], // @
    [63.0, -196.0, 250.0, 722.0], // [
    [-17.0, -19.0, 295.0, 737.0], // \
    [28.0, -196.0, 215.0, 722.0], // ]
    [-14.0, 264.0, 483.0, 688.0], // ^
    [0.0, -125.0, 556.0, -75.0],  // _
    [14.0, 593.0, 211.0, 734.0],  // `
    [42.0, -196.0, 292.0, 722.0], // {
    [94.0, -19.0, 167.0, 737.0],  // |
    [42.0, -196.0, 292.0, 722.0], // }
    [61.0, 180.0, 523.0, 326.0],  // ~
];

#[test]
fn no_sign_stays_under_a_box_that_covers_its_ink() {
    let glyphs = |bytes: &[u8]| {
        let document = PdfDocument::open(bytes).expect("opens");
        document.page_glyphs(0).expect("extracts").len()
    };
    let original = fixture("all-signs.pdf");
    assert_eq!(glyphs(&original), SIGN_INK.len());
    // Just the ink; from 1 em below to the top of the ink; from the bottom
    // of the ink to 1.5 em above.
    for (below, above) in [(None, None), (Some(-1000.0), None), (None, Some(1500.0))] {
        for min_glyph_overlap in [0.0].into_iter().chain(OVERLAPS) {
            for (index, [left, bottom, right, top]) in SIGN_INK.into_iter().enumerate() {
                let (bottom, top) = (below.unwrap_or(bottom), above.unwrap_or(top));
                let x = 30.0 + 45.0 * (index % 8) as f64 + left * 0.02;
                let y = 60.0 + 60.0 * (index / 8) as f64 + bottom * 0.02;
                let target = rect(0, x, y, (right - left) * 0.02, (top - bottom) * 0.02);
                let plan = RedactionPlan {
                    min_glyph_overlap: Some(min_glyph_overlap),
                    ..erase(vec![target])
                };
                let (report, saved) = apply("all-signs.pdf", plan);
                let case = format!("sign {index}, {below:?}, {above:?}, {min_glyph_overlap}");
                assert_eq!(report.text_glyphs_removed, 1, "{case}");
                assert_eq!(glyphs(&saved), SIGN_INK.len() - 1, "{case}");
            }
        }
    }
}

/// The ink of the glyphs of `renamed-glyphs.pdf` in 1/1000 em, in their order
/// in the file: `B` of Adobe's Helvetica AFM.
const RENAMED_INK: [[f64; 4]; 14] = [
    [24.0, 405.0, 346.0, 737.0],  // ordfeminine, called "a"
    [25.0, 405.0, 341.0, 737.0],  // ordmasculine, called "o"
    [43.0, 281.0, 222.0, 703.0],  // onesuperior, called "1"
    [4.0, 281.0, 323.0, 703.0],   // twosuperior, called "2"
    [5.0, 270.0, 325.0, 714.0],   // threesuperior, called "3"
    [0.0, -125.0, 556.0, -75.0],  // underscore, called "a" like the rest
    [87.0, -147.0, 191.0, 106.0], // comma
    [53.0, -149.0, 157.0, 106.0], // quotesinglbase
    [59.0, 463.0, 132.0, 718.0],  // quotesingle
    [53.0, 463.0, 157.0, 718.0],  // quoteright
    [14.0, 593.0, 211.0, 734.0],  // grave
    [122.0, 593.0, 319.0, 734.0], // acute
    [40.0, 604.0, 293.0, 706.0],  // dieresis
    [45.0, -225.0, 259.0, 0.0],   // cedilla
];
/// The ones that really are a letter or a digit.
const RAISED: usize = 5;

/// Applies `plan`, a box over glyph `index` of `renamed-glyphs.pdf` from
/// `bottom` to `top` in 1/1000 em. The number of glyphs removed, or `None`
/// when the engine does not take the overlap.
fn remove_renamed(index: usize, bottom: f64, top: f64, min_glyph_overlap: f64) -> Option<usize> {
    let [left, _, right, _] = RENAMED_INK[index];
    let x = 30.0 + 45.0 * (index % 8) as f64 + left * 0.02;
    let y = 60.0 + 60.0 * (index / 8) as f64 + bottom * 0.02;
    let plan = RedactionPlan {
        min_glyph_overlap: Some(min_glyph_overlap),
        ..erase(vec![rect(
            0,
            x,
            y,
            (right - left) * 0.02,
            (top - bottom) * 0.02,
        )])
    };
    let mut document = PdfDocument::open(&fixture("renamed-glyphs.pdf")).expect("opens");
    match document.apply_redactions(plan) {
        Ok(report) => {
            let saved = document.save().expect("saves");
            let left = PdfDocument::open(&saved).expect("opens");
            let left = left.page_glyphs(0).expect("extracts").len();
            assert_eq!(left + report.text_glyphs_removed, RENAMED_INK.len());
            Some(report.text_glyphs_removed)
        }
        Err(PdfError::UnsupportedOption(_)) => None,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn no_raised_letter_or_digit_stays_under_a_box_that_covers_its_ink() {
    for step in 0..=50 {
        let min_glyph_overlap = f64::from(step) / 100.0;
        for (index, [_, bottom, _, top]) in RENAMED_INK.into_iter().enumerate().take(RAISED) {
            for (bottom, top) in [(bottom, top), (-1000.0, top), (bottom, 1500.0)] {
                let removed = remove_renamed(index, bottom, top, min_glyph_overlap);
                assert!(
                    removed.is_none_or(|count| count == 1),
                    "glyph {index}, {bottom} to {top}, {min_glyph_overlap}"
                );
            }
        }
    }
}

#[test]
fn a_box_drawn_on_the_row_removes_a_sign_that_is_called_a_letter() {
    for min_glyph_overlap in OVERLAPS {
        for (index, [_, bottom, _, top]) in RENAMED_INK.into_iter().enumerate().skip(RAISED) {
            assert_eq!(
                remove_renamed(index, bottom, top, min_glyph_overlap),
                Some(1),
                "glyph {index}, {min_glyph_overlap}"
            );
        }
    }
}

/// The limit that `docs/reference/target-model.md` states. By its character
/// the underscore is an "a", whose box starts at -0.12 em and is 0.8 em high.
/// A box from the row below that ends at the top of its ink, -0.075 em,
/// covers 0.045 em of it, a share of 0.056.
#[test]
fn an_underscore_that_is_called_a_letter_can_stay_under_a_box_from_the_next_row() {
    let underscore = 5;
    for (min_glyph_overlap, removed) in [(0.0, 1), (0.05, 1), (0.06, 0), (0.2, 0)] {
        assert_eq!(
            remove_renamed(underscore, -1000.0, -75.0, min_glyph_overlap),
            Some(removed),
            "{min_glyph_overlap}"
        );
    }
}

#[test]
fn min_glyph_overlap_is_range_checked() {
    for value in [-0.1, 0.21, f64::NAN, f64::INFINITY] {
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
