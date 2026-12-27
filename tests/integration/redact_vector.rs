//! Redaction coverage: paths, fills, strokes and clips under a target.
//! Fixtures come from `tests/fixtures/specs/vector.mjs`.
//!
//! "Rossi" at 12 points is 30 points wide (its `/Widths` add up to 2.5 em).
//! A cut runs 0.001 points outside the target, which is where the odd last
//! digits of the expected coordinates come from; everything else in them is
//! the fixture's own number.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{
    ApplyReport, PdfDocument, PdfError, RedactionMode, RedactionPlan, RedactionTarget,
};
use pdf_content::{Operation, parse_content_stream};
use pdf_objects::{PdfObject, PdfValue, decode_stream, parse_pdf, serialize_value};

fn erase(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    }
}

fn apply(original: &[u8], targets: Vec<RedactionTarget>) -> (ApplyReport, Vec<u8>) {
    let mut document = PdfDocument::open(original).expect("the original opens");
    let report = document
        .apply_redactions(erase(targets))
        .expect("the plan applies");
    (report, document.save().expect("the document saves"))
}

fn refusal(original: &[u8], targets: Vec<RedactionTarget>) -> String {
    let mut document = PdfDocument::open(original).expect("the original opens");
    match document.apply_redactions(erase(targets)) {
        Err(PdfError::Unsupported(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A 400 x 300 page with `content`, whose resources are `resources` and
/// whose other objects start at number 5.
fn page(content: &str, resources: &str, others: &[String]) -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
             /Resources << {resources} >> >>"
        ),
        stream("", content),
    ];
    objects.extend_from_slice(others);
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let start = bytes.len();
    let size = objects.len() + 1;
    bytes.extend(format!("xref\n0 {size}\n0000000000 65535 f \n").bytes());
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    bytes.extend(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n").bytes(),
    );
    bytes
}

fn stream(entries: &str, data: &str) -> String {
    format!(
        "<< {entries} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// Every operation of every content stream in the file.
fn operations(saved: &[u8]) -> Vec<Operation> {
    let parsed = parse_pdf(saved).expect("the saved file parses");
    parsed
        .file
        .objects
        .values()
        .filter_map(|object| match object {
            PdfObject::Stream(stream) => {
                parse_content_stream(&decode_stream(stream).expect("decodes")).ok()
            }
            PdfObject::Value(_) => None,
        })
        .flat_map(|content| content.operations)
        .collect()
}

/// The path and state operators as they would be written, without text.
fn drawing(saved: &[u8]) -> String {
    let mut in_text = false;
    let mut lines = Vec::new();
    for operation in operations(saved) {
        in_text |= operation.operator == "BT";
        if !in_text {
            let mut words: Vec<String> = operation.operands.iter().map(serialize_value).collect();
            words.push(operation.operator.clone());
            lines.push(words.join(" "));
        }
        in_text &= operation.operator != "ET";
    }
    lines.join("\n")
}

fn assert_draws(saved: &[u8], expected: &str) {
    let expected = expected.trim().lines().map(str::trim);
    let expected = expected.collect::<Vec<_>>().join("\n");
    let drawing = drawing(saved);
    assert!(
        drawing.contains(&expected),
        "missing:\n{expected}\n\nin:\n{drawing}"
    );
}

/// No path operator of the file names a point in the box, given in the user
/// space of a page without `cm`.
fn assert_no_point_in(saved: &[u8], [x, y, width, height]: [f64; 4]) {
    for operation in operations(saved) {
        let numbers: Vec<f64> = operation
            .operands
            .iter()
            .filter_map(PdfValue::as_number)
            .collect();
        let points: Vec<[f64; 2]> = match operation.operator.as_str() {
            "m" | "l" | "c" => numbers.chunks_exact(2).map(|p| [p[0], p[1]]).collect(),
            "v" | "y" => panic!("a cut path is written with c"),
            "re" => [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
                .map(|[a, b]| [numbers[0] + a * numbers[2], numbers[1] + b * numbers[3]])
                .to_vec(),
            _ => continue,
        };
        for [px, py] in points {
            assert!(
                !(px > x && px < x + width && py > y && py < y + height),
                "({px}, {py}) is left"
            );
        }
    }
}

#[test]
fn the_cells_beside_a_redacted_header_cell_keep_their_background() {
    let redacted = assert_redacted(
        &fixture("vector-header-cells.pdf"),
        erase(vec![rect(0, 141.0, 206.0, 28.0, 10.0)]),
        "Rossi",
        &["Mario", "Friend", "Paid in March"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    assert_eq!(redacted.report.warnings, [""; 0]);
    // The box lies inside the second cell: it becomes a hole, drawn the
    // other way round.
    assert_draws(
        &redacted.saved,
        "30 200 100 24 re
         130 200 m
         230 200 l
         230 224 l
         130 224 l
         h
         140.999 205.999 m
         140.999 216.001 l
         169.001 216.001 l
         169.001 205.999 l
         h
         230 200 140 24 re
         f",
    );
}

#[test]
fn a_filled_rectangle_keeps_what_lies_beside_the_target() {
    // Over the lower edge of the cell, which begins at y 200.
    let (report, saved) = apply(
        &fixture("vector-header-cells.pdf"),
        vec![rect(0, 141.0, 196.0, 28.0, 22.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    // To the right of the target, above it and to its left, all drawn in
    // the direction of the original.
    assert_draws(
        &saved,
        "30 200 100 24 re
         169.001 200 m
         230 200 l
         230 224 l
         169.001 224 l
         h
         169.001 218.001 m
         169.001 224 l
         130 224 l
         130 218.001 l
         h
         130 200 m
         140.999 200 l
         140.999 218.001 l
         130 218.001 l
         h
         230 200 140 24 re
         f",
    );
    assert_no_point_in(&saved, [141.0, 196.0, 28.0, 22.0]);
}

#[test]
fn a_target_next_to_a_path_leaves_it_alone() {
    // Flush with the right edge of the last cell, and with its top.
    let original = fixture("vector-header-cells.pdf");
    for target in [
        rect(0, 370.0, 200.0, 10.0, 24.0),
        rect(0, 240.0, 224.0, 60.0, 10.0),
    ] {
        let (report, saved) = apply(&original, vec![target]);
        assert_eq!(report.path_paints_removed, 0);
        assert_eq!(drawing(&saved).matches(" re").count(), 3);
    }
}

#[test]
fn a_table_loses_only_the_part_of_the_rule_under_the_target() {
    // From below the word to over the rule at y 110; 3 points clear of the
    // vertical one at x 200.
    let redacted = assert_redacted(
        &fixture("vector-table-grid.pdf"),
        erase(vec![rect(0, 58.0, 95.0, 36.0, 17.0)]),
        "Rossi",
        &["Milan", "Lodi"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    assert_draws(
        &redacted.saved,
        "40 90 m
         360 90 l
         40 130 m
         360 130 l
         200 90 m
         200 130 l
         40 110 m
         57.999 110 l
         94.001 110 m
         360 110 l
         S",
    );
    assert_draws(&redacted.saved, "2 w\n36 86 328 48 re\nS");
}

#[test]
fn a_frame_stays_joined_where_no_target_is() {
    let original = fixture("vector-table-grid.pdf");
    // Across the left side of the frame: one line is left, which still turns
    // the corner it began at.
    let (_, saved) = apply(&original, vec![rect(0, 30.0, 96.0, 9.0, 10.0)]);
    assert_draws(
        &saved,
        "2 w
         36 95.999 m
         36 86 l
         364 86 l
         364 134 l
         36 134 l
         36 106.001 l
         S",
    );
}

#[test]
fn a_corner_under_a_target_does_not_stick_out() {
    // The frame is 2 points wide, so its lower left corner reaches 1 point
    // beyond (36, 86). The target covers only that outer corner.
    let (report, saved) = apply(
        &fixture("vector-table-grid.pdf"),
        vec![rect(0, 34.0, 84.0, 1.5, 1.5)],
    );
    assert_eq!(report.path_paints_removed, 1);
    // Both sides now end square at the corner point.
    assert_draws(
        &saved,
        "2 w
         36 86 m
         364 86 l
         364 134 l
         36 134 l
         36 86 l
         S",
    );
}

#[test]
fn a_round_panel_keeps_its_shape_around_a_target() {
    let redacted = assert_redacted(
        &fixture("vector-rounded-panel.pdf"),
        erase(vec![rect(0, 101.0, 205.0, 28.0, 10.0)]),
        "Rossi",
        &["Mario", "balance"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    assert_eq!(redacted.report.warnings, [""; 0]);
    assert_draws(
        &redacted.saved,
        "358 180 l
         364.627 180 370 185.373 370 192 c",
    );
    assert_draws(
        &redacted.saved,
        "100.999 204.999 m
         100.999 215.001 l
         129.001 215.001 l
         129.001 204.999 l
         h
         f",
    );
}

#[test]
fn a_cover_beside_the_target_still_covers() {
    // The cover begins at x 86, the word ends at x 90.
    let redacted = assert_redacted(
        &fixture("vector-opaque-cover.pdf"),
        erase(vec![rect(0, 60.5, 95.0, 29.0, 10.0)]),
        "Rossi",
        &["Hidden", "Paid in March"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    // Below the target the cover is whole, beside it the part to the right
    // stays, and above it the rest.
    assert_draws(
        &redacted.saved,
        "86 88 m
         196 88 l
         196 94.999 l
         86 94.999 l
         h
         196 94.999 m
         196 112 l
         89.501 112 l
         89.501 94.999 l
         h
         89.501 112 m
         86 112 l
         86 105.001 l
         89.501 105.001 l
         h
         f",
    );
}

#[test]
fn a_line_is_as_wide_as_the_matrix_and_the_graphics_state_make_it() {
    let original = fixture("vector-scaled-stroke.pdf");
    let paints = |x: f64, y: f64, height: f64| {
        let (report, saved) = apply(&original, vec![rect(0, x, y, 20.0, height)]);
        (report.path_paints_removed, saved)
    };
    // One unit wide under a scale of 20: y 104 to 124, from x 40 to 300.
    assert_eq!(paints(100.0, 101.0, 2.9).0, 0);
    let (count, saved) = paints(100.0, 101.0, 3.5);
    assert_eq!(count, 1);
    assert_draws(
        &saved,
        "2 5.7 m
         4.99995 5.7 l
         6.00005 5.7 m
         15 5.7 l
         S",
    );
    // Beside the target, from y 104.501 on, the band goes on: 19.499 points
    // wide around y 114.2505, and half a point into what is left of the line
    // on both sides.
    assert_draws(
        &saved,
        "q
         0.97495 w
         0 J
         4.97495 5.712525 m
         6.02505 5.712525 l
         S
         Q",
    );
    assert_eq!(paints(100.0, 124.1, 10.0).0, 0);
    // Twelve points by /LW: y 208 to 220.
    assert_eq!(paints(100.0, 205.0, 2.9).0, 0);
    assert_eq!(paints(100.0, 219.9, 5.0).0, 1);
    assert_eq!(paints(100.0, 220.1, 5.0).0, 0);
}

#[test]
fn dashes_stay_in_step_behind_a_cut() {
    let redacted = assert_redacted(
        &fixture("vector-dashed-rule.pdf"),
        erase(vec![rect(0, 60.0, 95.0, 30.0, 10.0)]),
        "Rossi",
        &["Milan"],
    );
    // The line starts at x 40.3 with a phase of 2. The second piece starts
    // 49.701 points further on.
    assert_draws(
        &redacted.saved,
        "q
         [7 3] 2 d
         40.3 100 m
         59.999 100 l
         S
         Q
         q
         [7 3] 51.701 d
         90.001 100 m
         360 100 l
         S
         Q",
    );
}

#[test]
fn a_word_drawn_as_outlines_goes_as_a_whole() {
    // LOD stands on y 200 from x 60 to 132 and is 30 points high. The box
    // leaves 2 points of it above and below.
    let (report, saved) = apply(
        &fixture("vector-outlined-text.pdf"),
        vec![rect(0, 59.0, 202.0, 74.0, 26.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_no_point_in(&saved, [50.0, 190.0, 100.0, 50.0]);
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].contains("covers only in part"));
    assert!(!drawing(&saved).contains("0.2 0.2 0.6 rg\nf"));

    // Its middle letter alone, from x 80 to 106: the hole in it goes too,
    // and the letters beside it stay.
    let (report, saved) = apply(
        &fixture("vector-outlined-text.pdf"),
        vec![rect(0, 79.0, 199.0, 28.0, 32.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_no_point_in(&saved, [77.0, 195.0, 31.0, 40.0]);
    assert_draws(
        &saved,
        "60 200 m
         76 200 l
         76 204 l
         64 204 l
         64 230 l
         60 230 l
         h
         110 200 m",
    );
}

#[test]
fn a_clip_in_the_shape_of_letters_goes_too() {
    // The clip holds LOD on y 120. With all of it gone nothing may show
    // through, which takes a clip without an area, not a missing one.
    let (report, saved) = apply(
        &fixture("vector-outlined-text.pdf"),
        vec![rect(0, 45.0, 105.0, 110.0, 60.0)],
    );
    assert_no_point_in(&saved, [45.0, 105.0, 110.0, 60.0]);
    assert_draws(&saved, "0 0 0 0 re\nW\nn\n0.6 0.2 0.2 rg\nQ");
    assert_eq!(report.path_paints_removed, 1);
}

#[test]
fn a_rectangular_clip_stays() {
    let original = page("q 50 50 100 100 re W n 0 g 0 0 400 300 re f Q", "", &[]);
    let (report, saved) = apply(&original, vec![rect(0, 40.0, 60.0, 30.0, 10.0)]);
    assert_eq!(report.path_paints_removed, 1);
    assert_draws(&saved, "q\n50 50 100 100 re\nW\nn");
}

#[test]
fn a_path_that_also_clips_loses_its_paint_and_still_clips() {
    let original = page("50 50 100 100 re W f 1 0 0 rg 60 60 200 10 re f", "", &[]);
    let (_, saved) = apply(&original, vec![rect(0, 45.0, 45.0, 110.0, 110.0)]);
    assert_draws(
        &saved,
        "50 50 100 100 re
         W
         n
         1 0 0 rg
         155.001 60 m
         260 60 l
         260 70 l
         155.001 70 l
         h
         f",
    );
}

#[test]
fn a_path_under_the_target_leaves_no_operator_behind() {
    // Filled, stroked, both, and not painted at all; the last one is built
    // while the matrix changes, and all of it is drawn with the new one. The
    // path at the end of the stream is never painted.
    let original = page(
        "60 60 m 71.7 93.3 l 77.7 61.1 l h f 61 61 m 72.7 80 l S \
         62 62 m 73.7 81 74 82 75 63 c b* 63 63 m 74.7 82 l 78 64 l n \
         32 32 m 2 0 0 2 0 0 cm 40 32 l 35 45 l f 0.5 0 0 0.5 0 0 cm \
         200 60 m 210 60 l S 65 65 m 70 70 l",
        "",
        &[],
    );
    let (report, saved) = apply(&original, vec![rect(0, 50.0, 50.0, 60.0, 50.0)]);
    assert_eq!(report.path_paints_removed, 4);
    assert_eq!(
        drawing(&saved),
        "2 0 0 2 0 0 cm\n0.5 0 0 0.5 0 0 cm\n200 60 m\n210 60 l\nS"
    );
}

#[test]
fn fill_and_stroke_are_cut_each_by_its_own_edges() {
    // The target lies inside the box: the fill gets a hole, the outline
    // stays whole and on top.
    let original = page("4 w 50 50 100 100 re B", "", &[]);
    let (report, saved) = apply(&original, vec![rect(0, 60.0, 60.0, 10.0, 10.0)]);
    assert_eq!(report.path_paints_removed, 1);
    assert_draws(&saved, "h\nf\n50 50 100 100 re\nS");
    // Over the outer half of the outline alone: the fill stays whole.
    let (_, saved) = apply(&original, vec![rect(0, 80.0, 40.0, 10.0, 9.0)]);
    assert_draws(&saved, "50 50 100 100 re\nf\n90.001 50 m\n150 50 l");
}

#[test]
fn a_hole_in_a_shape_is_not_paint() {
    // A frame drawn as two rectangles, one in the other.
    let frame = "20 20 300 200 re 24 24 292 192 re";
    let target = || vec![rect(0, 100.0, 100.0, 50.0, 20.0)];
    let (report, _) = apply(&page(&format!("{frame} f*"), "", &[]), target());
    assert_eq!(report.path_paints_removed, 0);
    // With the other rule the inside is painted.
    let (report, _) = apply(&page(&format!("{frame} f"), "", &[]), target());
    assert_eq!(report.path_paints_removed, 1);
}

/// The sides of the outlines in the saved file, which has only upright ones.
fn sides(saved: &[u8]) -> Vec<[[f64; 2]; 2]> {
    let mut sides = Vec::new();
    let (mut start, mut at) = ([0.0; 2], [0.0; 2]);
    for operation in operations(saved) {
        let numbers: Vec<f64> = operation
            .operands
            .iter()
            .filter_map(PdfValue::as_number)
            .collect();
        let next = match operation.operator.as_str() {
            "m" => {
                start = [numbers[0], numbers[1]];
                at = start;
                continue;
            }
            "l" => [numbers[0], numbers[1]],
            "h" => start,
            "c" | "re" => panic!("the page has one outline and it is cut"),
            _ => continue,
        };
        sides.push([at, next]);
        at = next;
    }
    sides
}

/// How often upright sides wind around a point.
fn turns(sides: &[[[f64; 2]; 2]], [x, y]: [f64; 2]) -> i32 {
    let mut turns = 0;
    for [from, to] in sides {
        if from[0] > x && (from[1] > y) != (to[1] > y) {
            turns += if to[1] > y { 1 } else { -1 };
        }
    }
    turns
}

/// Every side has paint next to it all along. Two sides that cancel out
/// where nothing is painted show as a hairline.
fn assert_sides_border_paint(sides: &[[[f64; 2]; 2]], context: &str) {
    for [from, to] in sides {
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        assert!(dx == 0.0 || dy == 0.0, "{context}: a slanted side");
        let length = dx.abs() + dy.abs();
        if length < 0.05 {
            continue;
        }
        let (ox, oy) = (0.0002 * dy / length, 0.0002 * dx / length);
        for step in 0..23 {
            let share = 0.013 + f64::from(step) / 23.0;
            let (x, y) = (from[0] + share * dx, from[1] + share * dy);
            assert!(
                turns(sides, [x + ox, y + oy]) != 0 || turns(sides, [x - ox, y - oy]) != 0,
                "{context}: {from:?} to {to:?} runs through nothing at ({x}, {y})"
            );
        }
    }
}

#[test]
fn an_arm_is_cut_without_a_line_across_the_gap() {
    // A U with its arms from x 100 to 160 and from x 240 to 300. The cut
    // through the left one runs along lines that meet the right one too.
    let original = page(
        "100 50 m 300 50 l 300 250 l 240 250 l 240 100 l 160 100 l 160 250 l 100 250 l h f",
        "",
        &[],
    );
    let (report, saved) = apply(&original, vec![rect(0, 90.0, 150.0, 30.0, 20.0)]);
    assert_eq!(report.path_paints_removed, 1);
    let sides = sides(&saved);
    assert_sides_border_paint(&sides, "U");
    for (point, expected) in [
        ([110.0, 160.0], 0),
        ([140.0, 160.0], 1),
        ([200.0, 160.0], 0),
        ([270.0, 160.0], 1),
        ([110.0, 200.0], 1),
        ([200.0, 75.0], 1),
    ] {
        assert_eq!(turns(&sides, point), expected, "{point:?}");
    }
}

#[test]
fn many_targets_leave_no_line_where_nothing_is_painted() {
    // Boxes inside a shape, over its edges, overlapping, and in rows with
    // the same upper and lower edge, as search makes them.
    let shapes = [
        ("20 20 360 260 re f", vec![[20.0, 20.0, 380.0, 280.0]]),
        (
            "20 20 m 380 20 l 380 280 l 280 280 l 280 80 l 240 80 l 240 280 l \
             140 280 l 140 60 l 100 60 l 100 280 l 20 280 l h f",
            vec![
                [20.0, 20.0, 380.0, 60.0],
                [20.0, 60.0, 100.0, 280.0],
                [140.0, 60.0, 380.0, 80.0],
                [140.0, 80.0, 240.0, 280.0],
                [280.0, 80.0, 380.0, 280.0],
            ],
        ),
    ];
    let mut seed = 7u64;
    let mut next = |from: f64, to: f64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        from + (to - from) * (seed >> 40) as f64 / (1u64 << 24) as f64
    };
    for round in 0..80 {
        let (content, painted) = &shapes[round % 2];
        let in_rows = round % 4 > 1;
        let boxes: Vec<[f64; 4]> = (0..2 + round / 8)
            .map(|_| {
                let (x, y) = (next(0.0, 360.0), next(0.0, 280.0));
                let (width, height) = (next(8.0, 80.0), next(5.0, 40.0));
                if in_rows {
                    let y = (y / 14.0).floor() * 14.0;
                    [x, y, x + width, y + 12.0]
                } else {
                    [x, y, x + width, y + height]
                }
            })
            .collect();
        let targets = boxes
            .iter()
            .map(|[x0, y0, x1, y1]| rect(0, *x0, *y0, x1 - x0, y1 - y0));
        let (report, saved) = apply(&page(content, "", &[]), targets.collect());
        if report.path_paints_removed == 0 {
            continue;
        }
        let context = format!("round {round}, {boxes:?}");
        let sides = sides(&saved);
        assert_sides_border_paint(&sides, &context);
        for [from, to] in &sides {
            for [x0, y0, x1, y1] in &boxes {
                assert!(
                    from[0].max(to[0]) <= *x0
                        || from[0].min(to[0]) >= *x1
                        || from[1].max(to[1]) <= *y0
                        || from[1].min(to[1]) >= *y1,
                    "{context}: {from:?} to {to:?} runs through a target"
                );
            }
        }
        for _ in 0..200 {
            let point = [next(0.0, 400.0), next(0.0, 300.0)];
            let within = |[x0, y0, x1, y1]: &[f64; 4], margin: f64| {
                point[0] > x0 - margin
                    && point[0] < x1 + margin
                    && point[1] > y0 - margin
                    && point[1] < y1 + margin
            };
            let is_covered = boxes.iter().any(|area| within(area, 0.0));
            if !is_covered && boxes.iter().any(|area| within(area, 0.01)) {
                continue;
            }
            let is_painted = !is_covered && painted.iter().any(|area| within(area, 0.0));
            assert_eq!(
                turns(&sides, point),
                i32::from(is_painted),
                "{context}: {point:?}"
            );
        }
    }
}

#[test]
fn a_target_is_cut_out_through_a_turned_matrix() {
    // The square stands on its corner at (200, 100); its centre is
    // (200, 170.7). The box around that centre meets no edge.
    let turned = "0.70710678 0.70710678 -0.70710678 0.70710678 200 100 cm";
    let original = page(&format!("{turned} 0 0 100 100 re f"), "", &[]);
    let (report, saved) = apply(&original, vec![rect(0, 190.0, 165.0, 20.0, 10.0)]);
    assert_eq!(report.path_paints_removed, 1);
    // (189.999, 164.999) is 65.018 above and 10.001 left of the corner, so
    // (64.998 - 10.001) / sqrt 2 and (64.999 + 10.001) / sqrt 2 along the
    // sides.
    let drawing = drawing(&saved);
    let corner: Vec<f64> = drawing
        .lines()
        .filter_map(|line| line.strip_suffix(" m"))
        .nth(1)
        .expect("a hole")
        .split(' ')
        .map(|number| number.parse().expect("a number"))
        .collect();
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let corners = [
        [(64.999 - 10.001) * half, (64.999 + 10.001) * half],
        [(64.999 + 10.001) * half, (64.999 - 10.001) * half],
        [(75.001 + 10.001) * half, (75.001 - 10.001) * half],
        [(75.001 - 10.001) * half, (75.001 + 10.001) * half],
    ];
    assert!(
        corners
            .iter()
            .any(|[x, y]| (x - corner[0]).abs() < 1e-4 && (y - corner[1]).abs() < 1e-4),
        "{corner:?} is no corner of the target"
    );
}

#[test]
fn a_matrix_that_flattens_the_path_leaves_nothing_to_cut() {
    let original = page("q 1 0 0 0 0 100 cm 50 0 200 10 re S Q", "", &[]);
    let (report, saved) = apply(&original, vec![rect(0, 100.0, 95.0, 10.0, 10.0)]);
    assert_eq!(report.path_paints_removed, 1);
    assert_eq!(drawing(&saved), "q\n1 0 0 0 0 100 cm\nQ");
}

#[test]
fn a_second_apply_of_the_same_plan_finds_nothing() {
    for (name, target) in [
        ("vector-header-cells.pdf", [141.0, 196.0, 28.0, 22.0]),
        ("vector-table-grid.pdf", [30.0, 80.0, 40.0, 40.0]),
        ("vector-rounded-panel.pdf", [25.0, 170.0, 60.0, 40.0]),
        ("vector-scaled-stroke.pdf", [100.0, 90.0, 40.0, 20.0]),
        ("vector-dashed-rule.pdf", [60.0, 95.0, 30.0, 10.0]),
    ] {
        let target = || vec![rect(0, target[0], target[1], target[2], target[3])];
        let (report, saved) = apply(&fixture(name), target());
        assert!(report.path_paints_removed > 0, "{name}");
        let (report, _) = apply(&saved, target());
        assert_eq!(report.path_paints_removed, 0, "{name}");
    }
}

#[test]
fn paint_that_shows_text_of_its_own_is_refused() {
    let words = "BT /F1 6 Tf 1 1 Td (Rossi) Tj ET";
    let font =
        "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
    let tile = |kind: &str| {
        stream(
            &format!(
                "/PatternType 1 {kind} /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9 {font}"
            ),
            words,
        )
    };
    let shading = "<< /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceGray \
                   /Coords [0 0 400 0] /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >> >>";
    let target = || vec![rect(0, 100.0, 100.0, 20.0, 10.0)];
    let elsewhere = || vec![rect(0, 300.0, 200.0, 20.0, 10.0)];

    let resources = "/Pattern << /P1 5 0 R >>";
    let fill = "/Pattern cs /P1 scn 50 50 200 100 re f";
    let tiled = page(fill, resources, &[tile("/PaintType 1")]);
    assert!(refusal(&tiled, target()).contains("/P1"));
    // Only where the pattern is painted.
    assert_eq!(apply(&tiled, elsewhere()).0.path_paints_removed, 0);
    let plain = "/Pattern cs /P1 scn 0 g 50 50 200 100 re f";
    let plain = page(plain, resources, &[tile("/PaintType 1")]);
    assert_eq!(apply(&plain, target()).0.path_paints_removed, 1);
    // An uncoloured pattern stroked over the target.
    let line = "/CS1 CS 1 0 0 /P1 SCN 8 w 50 105 m 200 105 l S";
    let line = page(
        line,
        "/ColorSpace << /CS1 [/Pattern /DeviceRGB] >> /Pattern << /P1 5 0 R >>",
        &[tile("/PaintType 2")],
    );
    assert!(refusal(&line, target()).contains("/P1"));
    // A shading has no text to hide.
    let shaded = page(fill, resources, &[shading.to_string()]);
    assert_eq!(apply(&shaded, target()).0.path_paints_removed, 1);

    let masked = |content: &str| {
        page(
            content,
            "/ExtGState << /On << /SMask << /S /Luminosity /G 5 0 R >> >> \
             /Off << /SMask /None >> >>",
            &[stream(
                &format!(
                    "/Type /XObject /Subtype /Form /BBox [0 0 400 300] \
                     /Group << /S /Transparency /CS /DeviceGray >> {font}"
                ),
                "1 g BT /F1 14 Tf 98 100 Td (Rossi) Tj ET",
            )],
        )
    };
    let on = masked("/On gs 50 50 200 100 re f");
    assert!(refusal(&on, target()).contains("/On"));
    let off = masked("q /On gs Q /On gs /Off gs 50 50 200 100 re f");
    // Clear of the text in the mask nobody uses.
    let target = vec![rect(0, 60.0, 120.0, 20.0, 10.0)];
    assert_eq!(apply(&off, target).0.path_paints_removed, 1);
}

#[test]
fn a_path_inside_a_form_is_cut_where_the_form_is_drawn() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 50] /Matrix [2 0 0 2 0 0]",
        "0 0 100 50 re f",
    );
    let original = page(
        "q 1 0 0 1 100 100 cm /Fm Do Q",
        "/XObject << /Fm 5 0 R >>",
        &[form],
    );
    // The Form covers x 100 to 300, y 100 to 200.
    let (_, saved) = apply(&original, vec![rect(0, 280.0, 90.0, 40.0, 120.0)]);
    assert_draws(&saved, "0 0 m\n89.9995 0 l\n89.9995 50 l\n0 50 l\nh\nf");
}

#[test]
fn a_line_of_no_width_is_cut_too() {
    let redacted = assert_redacted(
        &fixture("vector-hairline.pdf"),
        erase(vec![rect(0, 60.0, 143.0, 30.0, 12.0)]),
        "Rossi",
        &["Paid in March"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    // The target reaches from x -140.3 to -110.3 in the space of the lines.
    // The slanted one rises 9.36 over 290, so it is at -5.2 + 29.699 * 9.36 /
    // 290 on one side and at -5.2 + 59.701 * 9.36 / 290 on the other.
    assert_draws(
        &redacted.saved,
        "0 w
         -170 -5.2 m
         -140.301 -4.241439 l
         -110.299 -3.273099 m
         120 4.16 l
         -170 -2.13 m
         -140.301 -2.13 l
         -110.299 -2.13 m
         120 -2.13 l
         S",
    );
}

#[test]
fn a_signature_of_no_width_leaves_no_point_in_the_target() {
    // Twenty points up and down through the target, once in page space and
    // once behind a turned and moved matrix.
    let points: Vec<[f64; 2]> = (0..20)
        .map(|step| {
            let x = 100.0 + 8.13 * f64::from(step);
            [x, 150.0 + 17.7 * (2.3 * f64::from(step)).sin()]
        })
        .collect();
    let line = |at: &dyn Fn([f64; 2]) -> [f64; 2]| {
        let mut content = String::from("0 w");
        for (index, point) in points.iter().enumerate() {
            let [x, y] = at(*point);
            let operator = if index == 0 { "m" } else { "l" };
            content += &format!(" {x} {y} {operator}");
        }
        content + " S"
    };
    let [x, y, width, height] = [150.0, 140.0, 60.0, 20.0];
    let target = || vec![rect(0, x, y, width, height)];
    let (cos, sin) = (0.8, 0.6);
    let to_page = |[a, b]: [f64; 2]| [cos * a - sin * b + 33.3, sin * a + cos * b + 7.7];
    let turned = line(&|[a, b]| {
        let (a, b) = (a - 33.3, b - 7.7);
        [cos * a + sin * b, cos * b - sin * a]
    });
    for (content, is_turned) in [
        (line(&|point| point), false),
        (format!("0.8 0.6 -0.6 0.8 33.3 7.7 cm {turned}"), true),
    ] {
        let (report, saved) = apply(&page(&content, "", &[]), target());
        assert_eq!(report.path_paints_removed, 1);
        let mut last = [0.0; 2];
        for operation in operations(&saved) {
            let numbers: Vec<f64> = operation
                .operands
                .iter()
                .filter_map(PdfValue::as_number)
                .collect();
            if !matches!(operation.operator.as_str(), "m" | "l") {
                continue;
            }
            let point = [numbers[0], numbers[1]];
            let point = if is_turned { to_page(point) } else { point };
            for step in 0..=50 {
                let share = f64::from(step) / 50.0;
                let at = [0, 1].map(|axis| last[axis] + share * (point[axis] - last[axis]));
                assert!(
                    operation.operator == "m"
                        || !(at[0] > x && at[0] < x + width && at[1] > y && at[1] < y + height),
                    "{at:?} is left"
                );
            }
            last = point;
        }
    }
}

#[test]
fn a_letter_knocked_out_of_a_panel_goes_as_a_whole() {
    // The O is a hole from x 80 to 106 and y 200 to 230, and the target covers
    // 22 of its 30 points. The panel is far larger.
    let (report, saved) = apply(
        &fixture("vector-knocked-out.pdf"),
        vec![rect(0, 79.0, 204.0, 28.0, 22.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_eq!(report.warnings.len(), 1);
    // The panel gets the target as a hole, and the L and the D follow whole:
    // two outlines before, the L and the D with its counter behind.
    assert_draws(
        &saved,
        "40 200 l
         40 194.477 44.477 190 50 190 c
         h
         78.999 203.999 m
         78.999 226.001 l
         107.001 226.001 l
         107.001 203.999 l
         h
         60 200 m
         76 200 l
         76 204 l
         64 204 l
         64 230 l
         60 230 l
         h
         110 200 m",
    );
}

#[test]
fn a_shape_is_not_filled_when_its_hole_goes() {
    // A frame with round corners. The target covers a part of the edge of its
    // hole and more than a quarter of the hole, but less of the frame: with
    // the hole alone gone the frame would be a solid block.
    let round = |x: f64, y: f64, width: f64, height: f64| {
        let (right, top) = (x + width, y + height);
        format!(
            "{} {y} m {right} {y} {right} {y} {right} {} c {right} {top} l {x} {top} l {x} {y} l h",
            right - 4.0,
            y + 4.0
        )
    };
    let frame = format!(
        "{} {} f*",
        round(100.0, 100.0, 60.0, 60.0),
        round(110.0, 110.0, 40.0, 40.0)
    );
    let (report, saved) = apply(
        &page(&frame, "", &[]),
        vec![rect(0, 109.0, 120.0, 30.0, 20.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(drawing(&saved), "");

    // The thin border of a cell is no letter. The target covers 78 * 18 of
    // the 198 * 28 inside, and 79 * 18 of the 200 * 30 with the border, which
    // is less than a quarter: only its left side goes.
    let border = format!(
        "{} {} f*",
        round(100.0, 100.0, 200.0, 30.0),
        round(101.0, 101.0, 198.0, 28.0)
    );
    let (report, saved) = apply(
        &page(&border, "", &[]),
        vec![rect(0, 95.0, 106.0, 84.0, 18.0)],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_eq!(report.warnings, [""; 0]);
    assert_draws(&saved, "296 100 m\n300 100 300 100 300 104 c");
    assert_draws(&saved, "295 101 m\n299 101 299 101 299 105 c");

    // In a square tile a shape of that size is judged by itself.
    let tile = format!("100 100 50 50 re {} f*", round(103.0, 103.0, 44.0, 44.0));
    let (report, saved) = apply(
        &page(&tile, "", &[]),
        vec![rect(0, 102.0, 115.0, 30.0, 20.0)],
    );
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(drawing(&saved), "");
}

#[test]
fn a_column_of_targets_on_one_thick_line_leaves_a_band_between_two() {
    let targets = (0..13).map(|row| rect(0, 60.0, 57.0 + 14.0 * f64::from(row), 30.0, 11.0));
    let redacted = assert_redacted(
        &fixture("vector-thick-line.pdf"),
        erase(targets.collect()),
        "Rossi",
        &["Paid in March"],
    );
    assert_eq!(redacted.report.path_paints_removed, 1);
    // What is left of the line, twelve bands between two names, one below
    // them all and one above.
    let drawing = drawing(&redacted.saved);
    let strokes = drawing.lines().filter(|line| *line == "S").count();
    assert_eq!(strokes, 1 + 12 + 2);
    // Between the first two, from y 68.001 to 70.999.
    assert_draws(
        &redacted.saved,
        "2.998 w
         0 J
         59.499 69.5 m
         90.501 69.5 l
         S",
    );
}

#[test]
fn a_new_end_has_no_cap_where_the_line_had_none() {
    // A closed line 20 points wide has corners and no ends. Its lower side is
    // under the target from x 180 to 200.
    let closed = "20 w 1 J 100 100 m 300 100 l 300 200 l 100 200 l h S";
    let (_, saved) = apply(
        &page(closed, "", &[]),
        vec![rect(0, 180.0, 85.0, 20.0, 30.0)],
    );
    assert_draws(
        &saved,
        "20 w
         1 J
         q
         0 J
         200.001 100 m
         300 100 l
         300 200 l
         100 200 l
         100 100 l
         179.999 100 l
         S
         Q",
    );
    // An open one keeps the caps at its own ends. Pieces with one of those
    // leave room for it at the new end too, half the width; the piece between
    // two targets has none.
    let open = "20 w 1 J 50 100 m 350 100 l S";
    let (_, saved) = apply(
        &page(open, "", &[]),
        vec![
            rect(0, 100.0, 85.0, 20.0, 30.0),
            rect(0, 200.0, 85.0, 20.0, 30.0),
        ],
    );
    let drawing = drawing(&saved);
    for piece in [
        "50 100 m\n89.999 100 l",
        "230.001 100 m\n350 100 l",
        "q\n0 J\n120.001 100 m\n199.999 100 l\nS\nQ",
    ] {
        assert!(drawing.contains(piece), "{piece} is not in\n{drawing}");
    }
}

#[test]
fn dashes_on_a_curve_stay_in_step_behind_a_cut() {
    // With its first three points in one place this curve is at 100 + 200 t^3
    // along x, so its length up to a point is x - 100, unlike t.
    let curve = "[7 3] 0 d 100 100 m 100 100 100 100 300 100 c S";
    let (_, saved) = apply(
        &page(curve, "", &[]),
        vec![rect(0, 180.0, 95.0, 20.0, 10.0)],
    );
    let lines = drawing(&saved);
    let last = |suffix: &str| {
        let line = lines.lines().rfind(|line| line.ends_with(suffix));
        let words: Vec<&str> = line.expect("the operator").split(' ').collect();
        words
    };
    let phase: f64 = last(" d")[2].parse().expect("a phase");
    let start: f64 = last(" m")[0].parse().expect("a number");
    assert!(start > 200.0 && start < 201.5, "{start}");
    assert!((phase - (start - 100.0)).abs() < 0.01, "{phase} at {start}");
}

#[test]
fn a_line_in_a_form_has_the_width_the_page_sets() {
    // Both lines reach from 10 points below their y to 10 above.
    let original = fixture("vector-form-line-width.pdf");
    for (y, line) in [(103.0, 100.0), (203.0, 200.0)] {
        let (report, saved) = apply(&original, vec![rect(0, 150.0, y, 50.0, 5.0)]);
        assert_eq!(report.path_paints_removed, 1);
        assert_draws(&saved, &format!("50 {line} m\n149.999 {line} l"));
    }
}

/// A Form can use a name that only the page defines, as poppler and
/// Ghostscript let it. Its own resources do not hide that.
#[test]
fn a_form_finds_line_widths_and_patterns_in_the_resources_of_its_caller() {
    let form = |content: &str| {
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 400 300] \
             /Resources << /ExtGState << /Thin << /LW 1 >> >> >>",
            content,
        )
    };
    let resources = "/XObject << /Fm 5 0 R >> /ExtGState << /Wide << /LW 20 >> >> \
                     /Pattern << /P1 6 0 R >>";
    let target = || vec![rect(0, 150.0, 103.0, 50.0, 5.0)];

    // 10 points to each side of y 100.
    let wide = form("/Wide gs 50 100 m 350 100 l S");
    let (report, saved) = apply(&page("/Fm Do", resources, &[wide]), target());
    assert_eq!(report.path_paints_removed, 1);
    assert_draws(&saved, "50 100 m\n149.999 100 l");
    let thin = form("/Thin gs 50 100 m 350 100 l S");
    let (report, _) = apply(&page("/Fm Do", resources, &[thin]), target());
    assert_eq!(report.path_paints_removed, 0);

    // Without text in its cell the pattern is no reason to refuse.
    let tiled = form("/Pattern cs /P1 scn 50 50 200 100 re f");
    let cell = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9 \
         /Resources << >>",
        "0 0 5 5 re f",
    );
    let (report, _) = apply(&page("/Fm Do", resources, &[tiled, cell]), target());
    assert_eq!(report.path_paints_removed, 1);
}
