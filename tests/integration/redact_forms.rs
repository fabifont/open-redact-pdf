//! Redaction coverage: Form XObjects, images, annotations and shared objects.
//! Fixtures come from `tests/fixtures/specs/forms.mjs`, which has the text
//! positions the targets here are worked out from.

mod common;

use common::{assert_absent_from_bytes, assert_redacted, fixture, rect};
use open_redact_pdf::{
    ApplyReport, GlyphInfo, PdfDocument, RedactionMode, RedactionPlan, RedactionTarget,
    UnsupportedImageFallback,
};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_objects::document::get_stream;
use pdf_objects::{
    ObjectRef, PageInfo, ParsedDocument, PdfDictionary, PdfObject, PdfStream, PdfValue,
    decode_stream, parse_pdf,
};

fn plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        mode: Some(RedactionMode::Erase),
        remove_intersecting_annotations: Some(true),
        ..Default::default()
    }
}

/// A box around "Harbor" (91.12..152.24) in the line at `baseline`: 1 pt
/// inside the ends, from the baseline to the height of the capital.
fn harbor(page_index: usize, baseline: f64) -> RedactionTarget {
    rect(page_index, 92.12, baseline, 59.12, 14.0)
}

fn apply(original: &[u8], plan: RedactionPlan) -> (ApplyReport, Vec<u8>) {
    let mut document = PdfDocument::open(original).expect("the original should open");
    let report = document.apply_redactions(plan).expect("the plan applies");
    (report, document.save().expect("the document saves"))
}

fn glyphs(pdf: &[u8]) -> Vec<(usize, GlyphInfo)> {
    let document = PdfDocument::open(pdf).expect("the file should open");
    (0..document.page_count())
        .flat_map(|page| {
            let glyphs = document.page_glyphs(page).expect("the page extracts");
            glyphs.into_iter().map(move |glyph| (page, glyph))
        })
        .collect()
}

/// Applies `plan` and asserts that the glyphs which went are those of
/// `words`, each given as page, text, start and baseline of a word at
/// 20 pt, and that every other glyph is still there within 0.05 pt. Unlike
/// `assert_redacted` this tells the copies of a repeated word apart.
fn assert_only_lost(
    original: &[u8],
    plan: RedactionPlan,
    words: &[(usize, &str, f64, f64)],
) -> (ApplyReport, Vec<u8>) {
    let (report, saved) = apply(original, plan);
    let mut survivors = glyphs(&saved).into_iter().peekable();
    let mut lost: Vec<(usize, String, f64, f64)> = Vec::new();
    for (page, glyph) in glyphs(original) {
        let is_same = |(other_page, other): &(usize, GlyphInfo)| {
            *other_page == page
                && other.text == glyph.text
                && other
                    .quad
                    .points
                    .iter()
                    .zip(&glyph.quad.points)
                    .all(|(a, b)| (a.x - b.x).abs() <= 0.05 && (a.y - b.y).abs() <= 0.05)
        };
        if survivors.next_if(is_same).is_some() {
            continue;
        }
        // The box starts 0.12 em under the baseline.
        let (x, y) = (glyph.quad.points[0].x, glyph.quad.points[0].y + 2.4);
        match lost.last_mut() {
            Some((last_page, text, _, baseline))
                if *last_page == page && (*baseline - y).abs() < 0.05 =>
            {
                text.push_str(&glyph.text)
            }
            _ => lost.push((page, glyph.text, x, y)),
        }
    }
    assert!(survivors.peek().is_none(), "a glyph is new or has moved");
    assert_eq!(lost.len(), words.len(), "lost {lost:?}");
    for (lost, word) in lost.iter().zip(words) {
        assert!(
            (lost.0, lost.1.as_str()) == (word.0, word.1)
                && (lost.2 - word.2).abs() < 0.05
                && (lost.3 - word.3).abs() < 0.05,
            "lost {lost:?}, not {word:?}"
        );
    }
    (report, saved)
}

fn parsed(saved: &[u8]) -> ParsedDocument {
    parse_pdf(saved).expect("the saved file should parse")
}

fn has_object(saved: &[u8], number: u32) -> bool {
    parsed(saved)
        .file
        .objects
        .contains_key(&ObjectRef::new(number, 0))
}

fn dictionary(document: &ParsedDocument, number: u32) -> &PdfDictionary {
    document
        .file
        .get_dictionary(ObjectRef::new(number, 0))
        .expect("the object is a dictionary")
}

/// Every image in the file, with its decoded samples.
fn images(saved: &[u8]) -> Vec<Vec<u8>> {
    let is_image = |stream: &PdfStream| {
        stream.dict.get("Subtype").and_then(PdfValue::as_name) == Some("Image")
    };
    parsed(saved)
        .file
        .objects
        .values()
        .filter_map(|object| match object {
            PdfObject::Stream(stream) if is_image(stream) => {
                Some(decode_stream(stream).expect("the image decodes"))
            }
            _ => None,
        })
        .collect()
}

/// Fails when a reference leads to an object that is not in the file.
fn assert_no_dangling_reference(saved: &[u8]) {
    fn check(value: &PdfValue, document: &ParsedDocument) {
        match value {
            PdfValue::Reference(target) => {
                assert!(
                    document.file.objects.contains_key(target),
                    "{target:?} is referenced and not there"
                );
            }
            PdfValue::Array(items) => items.iter().for_each(|item| check(item, document)),
            PdfValue::Dictionary(entries) => {
                entries.values().for_each(|entry| check(entry, document));
            }
            _ => {}
        }
    }
    let document = parsed(saved);
    for object in document.file.objects.values() {
        match object {
            PdfObject::Value(value) => check(value, &document),
            PdfObject::Stream(stream) => {
                stream
                    .dict
                    .values()
                    .for_each(|entry| check(entry, &document));
            }
        }
    }
}

// ---------------------------------------------------------------------
// Forms, one placement at a time.
// ---------------------------------------------------------------------

#[test]
fn a_target_on_one_placement_leaves_the_other_alone() {
    let original = fixture("form-twice.pdf");
    for baseline in [240.0, 140.0] {
        let (report, saved) = assert_only_lost(
            &original,
            plan(vec![harbor(0, baseline)]),
            &[(0, "Harbor", 91.12, baseline)],
        );
        assert_eq!(report.text_glyphs_removed, 6);
        assert_eq!(report.form_xobjects_rewritten, 1);
        // The other placement still draws the original, which is reported.
        assert!(has_object(&saved, 10));
        let warning = "original Form object remains referenced";
        assert!(report.warnings.iter().any(|entry| entry.contains(warning)));
    }
}

#[test]
fn targets_on_both_placements_leave_no_copy_of_the_word() {
    let original = fixture("form-twice.pdf");
    let targets = vec![harbor(0, 240.0), harbor(0, 140.0)];
    let redacted = assert_redacted(&original, plan(targets), "Harbor", &["Dock", "Nine"]);
    assert_eq!(redacted.report.form_xobjects_rewritten, 2);
    assert!(
        !has_object(&redacted.saved, 10),
        "nothing draws the original"
    );
    assert_no_dangling_reference(&redacted.saved);
}

#[test]
fn a_path_in_a_form_goes_at_the_targeted_placement_only() {
    // The bar is at (230, 240), 60 x 10, and 100 pt lower.
    let original = fixture("form-twice.pdf");
    let (report, saved) = assert_only_lost(
        &original,
        plan(vec![rect(0, 225.0, 135.0, 70.0, 20.0)]),
        &[],
    );
    assert_eq!(report.path_paints_removed, 1);
    assert_eq!(report.form_xobjects_rewritten, 1);
    let document = parsed(&saved);
    let fills = document
        .file
        .objects
        .values()
        .filter_map(|object| match object {
            PdfObject::Stream(stream) => parse_content_stream(&decode_stream(stream).ok()?).ok(),
            PdfObject::Value(_) => None,
        })
        .flat_map(|content| content.operations)
        .filter(|operation| operation.operator == "f")
        .count();
    assert_eq!(fills, 1, "one of the two Forms still paints its bar");
}

#[test]
fn a_form_no_target_removes_anything_from_is_not_copied() {
    // Between the line and the bar of the upper placement.
    let original = fixture("form-twice.pdf");
    let (report, saved) = assert_only_lost(
        &original,
        plan(vec![rect(0, 205.0, 240.0, 15.0, 10.0)]),
        &[],
    );
    assert_eq!(report.form_xobjects_rewritten, 0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(has_object(&saved, 10));
}

#[test]
fn a_nested_form_is_redacted_under_the_placement_that_was_targeted() {
    // The outer Form is drawn at its place and 100 pt lower; "Harbor" is in
    // the Form inside it.
    let original = fixture("form-invocations.pdf");
    for baseline in [240.0, 140.0] {
        let target = plan(vec![harbor(0, baseline)]);
        assert_only_lost(&original, target, &[(0, "Harbor", 91.12, baseline)]);
    }
    let both = plan(vec![harbor(0, 240.0), harbor(0, 140.0)]);
    let redacted = assert_redacted(&original, both, "Harbor", &["Dock", "Nine"]);
    assert!(!has_object(&redacted.saved, 10) && !has_object(&redacted.saved, 11));
}

#[test]
fn text_outside_the_box_of_its_form_is_removed() {
    let original = fixture("form-text-outside-bbox.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![harbor(0, 240.0)]),
        "Harbor",
        &["Dock", "Meadow"],
    );
    assert_eq!(redacted.report.form_xobjects_rewritten, 1);
}

#[test]
fn a_form_without_resources_uses_those_of_its_caller() {
    let original = fixture("form-without-resources.pdf");
    let harbor = plan(vec![harbor(0, 240.0)]);
    assert_redacted(&original, harbor, "Harbor", &["Dock", "Nine"]);
    // "Dock" is in the outer Form itself, 40..85.56.
    let dock = plan(vec![rect(0, 41.0, 240.0, 43.0, 14.0)]);
    assert_redacted(&original, dock, "Dock", &["Harbor", "Nine"]);
}

#[test]
fn a_form_that_draws_itself_is_refused() {
    // The outer Form's /Inner is the outer Form itself now. Drawing it from
    // a copy would bring back what was removed.
    let original = edited(
        &fixture("form-without-resources.pdf"),
        "/Inner 11 0 R",
        "/Inner 10 0 R",
    );
    let mut document = PdfDocument::open(&original).expect("the file opens");
    let error = document
        .apply_redactions(plan(vec![rect(0, 41.0, 240.0, 43.0, 14.0)]))
        .expect_err("the plan is refused");
    assert!(error.to_string().contains("draws itself"), "{error}");
    // Where no target is, it harms nobody.
    let elsewhere = plan(vec![rect(0, 41.0, 40.0, 43.0, 14.0)]);
    assert_only_lost(&original, elsewhere, &[]);
}

/// A one-page file whose /XObject dictionary and content are given, with
/// more objects from number 10 on.
fn page_drawing(xobjects: &str, content: &str, objects: &[(u32, String)]) -> Vec<u8> {
    let mut all = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
                 /Resources << /Font << /F1 5 0 R >> /XObject << {xobjects} >> >> >>"
            ),
        ),
        (4, stream_body("", content)),
        (
            5,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ),
    ];
    all.extend_from_slice(objects);
    numbered_pdf(&all)
}

fn stream_body(dict: &str, data: &str) -> String {
    let length = data.len();
    format!("<< {dict} /Length {length} >>\nstream\n{data}\nendstream")
}

/// A Form whose own /Resources name a font and `xobjects`.
fn form_body(xobjects: &str, content: &str) -> String {
    let dict = format!(
        "/Type /XObject /Subtype /Form /BBox [0 0 400 300] \
         /Resources << /Font << /F1 5 0 R >> /XObject << {xobjects} >> >>"
    );
    stream_body(&dict, content)
}

#[test]
fn a_form_that_draws_itself_by_a_name_of_its_caller_is_refused() {
    let word = "BT /F1 20 Tf 91.12 240 Td (Harbor) Tj ET ";
    // The page's /A is the Form with the word, or draws it; the Form asks
    // for /A and has no such entry itself.
    let itself = page_drawing(
        "/A 10 0 R",
        "/A Do",
        &[(10, form_body("", &format!("{word}/A Do")))],
    );
    let by_the_inner_one = page_drawing(
        "/A 10 0 R",
        "/A Do",
        &[
            (10, form_body("/B 11 0 R", "/B Do")),
            (11, form_body("", &format!("{word}/A Do"))),
        ],
    );
    // 13 draws the Form by the name /X, which means the Form with the word
    // under 12 and an empty one under 11.
    let by_one_of_two_ways = page_drawing(
        "/A 10 0 R",
        "/A Do",
        &[
            (
                10,
                form_body("/B 11 0 R /C 12 0 R", &format!("{word}/B Do /C Do")),
            ),
            (11, form_body("/D 13 0 R /X 14 0 R", "/D Do")),
            (12, form_body("/D 13 0 R /X 10 0 R", "/D Do")),
            (13, form_body("/E 15 0 R", "/E Do")),
            (14, form_body("", "n")),
            (15, form_body("", "/X Do")),
        ],
    );
    for original in [itself, by_the_inner_one, by_one_of_two_ways] {
        let mut document = PdfDocument::open(&original).expect("the file opens");
        let error = document
            .apply_redactions(plan(vec![harbor(0, 240.0)]))
            .expect_err("the plan is refused");
        assert!(error.to_string().contains("draws itself"), "{error}");
    }
}

#[test]
fn a_form_that_uses_an_xobject_of_the_page_is_redacted() {
    let original = fixture("form-xobject-of-the-page.pdf");
    let document = PdfDocument::open(&original).expect("the fixture opens");
    let found = document
        .search_text(0, "Harbor")
        .expect("the page extracts");
    let bounds = found[0].quads[0].bounding_rect();
    let target = rect(
        0,
        bounds.x + 1.0,
        bounds.y,
        bounds.width - 2.0,
        bounds.height,
    );
    assert_redacted(&original, plan(vec![target]), "Harbor", &["Dock"]);
}

#[test]
fn forms_may_nest_as_deep_as_extraction_reads_them() {
    let original = fixture("form-nested-deep.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    assert_redacted(&original, target, "Harbor", &["Dock", "Nine"]);
}

#[test]
fn a_form_only_the_redacted_page_draws_goes_although_others_name_it() {
    // Page 2 has the same resources and draws only the image.
    let original = fixture("form-in-shared-resources.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    let redacted = assert_redacted(&original, target, "Harbor", &["Dock", "Nine", "Meadow"]);
    assert!(redacted.report.warnings.is_empty());
    assert!(!has_object(&redacted.saved, 10));
    assert_eq!(images(&redacted.saved), [vec![b'@'; 64]]);
    assert_no_dangling_reference(&redacted.saved);
}

#[test]
fn the_structure_tree_follows_the_redacted_form() {
    let original = fixture("struct-mcr-stm.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    let redacted = assert_redacted(&original, target, "Harbor", &["Dock", "Nine"]);
    let document = parsed(&redacted.saved);
    let kid = dictionary(&document, 51)
        .get("K")
        .and_then(PdfValue::as_dictionary);
    let Some(PdfValue::Reference(stream)) = kid.and_then(|kid| kid.get("Stm")) else {
        panic!("the element lost its stream: {kid:?}");
    };
    let drawn = document
        .file
        .resolve_dict(&document.pages[0].resources["XObject"]);
    let drawn = drawn.expect("the page has XObjects");
    assert!(
        drawn
            .values()
            .any(|entry| *entry == PdfValue::Reference(*stream))
    );
}

// ---------------------------------------------------------------------
// Images and shared objects.
// ---------------------------------------------------------------------

#[test]
fn a_covered_image_goes_from_where_it_was_covered() {
    // The logo at (40, 40) on page 1; it is also at (240, 40), and on page 2.
    let original = fixture("shared-logo.pdf");
    let covered = rect(0, 30.0, 30.0, 100.0, 100.0);
    let (report, saved) = assert_only_lost(&original, plan(vec![covered]), &[]);
    assert_eq!(report.image_draws_removed, 1);
    assert_eq!(images(&saved), [vec![b'@'; 64]]);
    let logo = vec![b'@'; 64];
    assert_eq!(drawn_images(&saved), [vec![logo.clone()], vec![logo]]);
    assert_no_dangling_reference(&saved);
}

#[test]
fn a_partly_covered_image_is_masked_where_it_was_covered() {
    // The lower half of the logo at (240, 40), a hair less than 40 pt high.
    let original = fixture("shared-logo.pdf");
    let half = rect(0, 230.0, 30.0, 100.0, 49.9);
    let (report, saved) = assert_only_lost(&original, plan(vec![half]), &[]);
    assert_eq!(report.image_draws_masked, 1);
    let mut masked = vec![b'@'; 64];
    masked[32..].fill(0);
    let logo = vec![b'@'; 64];
    assert_eq!(
        drawn_images(&saved),
        [vec![logo.clone(), masked], vec![logo]]
    );
}

#[test]
fn an_image_is_masked_at_each_place_by_the_target_there() {
    // The left half of the logo at (40, 40) and the right half of the one at
    // (240, 40), a hair less than 40 pt wide.
    let original = fixture("shared-logo.pdf");
    let left = rect(0, 30.0, 30.0, 49.9, 100.0);
    let right = rect(0, 280.1, 30.0, 49.9, 100.0);
    let (report, saved) = assert_only_lost(&original, plan(vec![left, right]), &[]);
    assert_eq!(report.image_draws_masked, 2);
    let half = |kept: std::ops::Range<usize>| -> Vec<u8> {
        (0..64)
            .map(|at| if kept.contains(&(at % 8)) { b'@' } else { 0 })
            .collect()
    };
    let logo = vec![b'@'; 64];
    assert_eq!(
        drawn_images(&saved),
        [vec![half(4..8), half(0..4)], vec![logo]]
    );
    assert_no_dangling_reference(&saved);
}

#[test]
fn an_image_masked_alike_at_two_places_is_copied_once() {
    let original = fixture("shared-logo.pdf");
    let left = rect(0, 30.0, 30.0, 49.9, 100.0);
    let right = rect(0, 230.0, 30.0, 49.9, 100.0);
    let (_, saved) = assert_only_lost(&original, plan(vec![left, right]), &[]);
    // The copy, and the original for page 2.
    assert_eq!(images(&saved).len(), 2);
    let drawn = drawn_images(&saved);
    assert_eq!(drawn[0][0], drawn[0][1]);
    assert_eq!(drawn[0][0][0], 0);
}

const GREY_IMAGE: &str =
    "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /BitsPerComponent 8";

#[test]
fn a_form_that_uses_the_masked_image_by_the_pages_name_keeps_the_original() {
    // The page draws /Im1 itself, half covered, and a Form that has no entry
    // of that name draws it 200 pt to the right.
    let image = stream_body(&format!("{GREY_IMAGE} /Width 2 /Height 2"), "@@@@");
    let original = page_drawing(
        "/Im1 10 0 R /Fm1 11 0 R",
        "q 80 0 0 80 40 40 cm /Im1 Do Q /Fm1 Do",
        &[
            (10, image),
            (11, form_body("", "q 80 0 0 80 240 40 cm /Im1 Do Q")),
        ],
    );
    let (report, saved) = apply(&original, plan(vec![rect(0, 30.0, 30.0, 49.9, 100.0)]));
    assert_eq!(report.image_draws_masked, 1);
    let document = parsed(&saved);
    let named = document
        .file
        .resolve_dict(&document.pages[0].resources["XObject"])
        .expect("the page has XObjects");
    let Some(PdfValue::Reference(image)) = named.get("Im1") else {
        panic!("the Form's name is gone: {named:?}");
    };
    let image = get_stream(&document.file, *image).expect("the image is in the file");
    assert_eq!(decode_stream(image).expect("it decodes"), b"@@@@");
    assert!(images(&saved).contains(&vec![0, b'@', 0, b'@']));
}

#[test]
fn a_form_two_pages_share_keeps_what_each_page_calls_by_a_name() {
    // The Form asks for /Im1. That is image 10 on page 1 and image 11 on
    // page 2, and page 1 also draws image 11 itself, covered.
    let image = |sample: &str| {
        stream_body(
            &format!("{GREY_IMAGE} /Width 2 /Height 2"),
            &sample.repeat(4),
        )
    };
    let page = |id: u32, xobjects: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents {} 0 R \
             /Resources << /XObject << {xobjects} >> >> >>",
            id + 1
        )
    };
    let original = numbered_pdf(&[
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (
            2,
            "<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_string(),
        ),
        (3, page(3, "/Fm1 12 0 R /Im1 10 0 R /Im2 11 0 R")),
        (4, stream_body("", "/Fm1 Do q 80 0 0 80 40 40 cm /Im2 Do Q")),
        (
            5,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ),
        (6, page(6, "/Fm1 12 0 R /Im1 11 0 R")),
        (7, stream_body("", "/Fm1 Do")),
        (10, image("@")),
        (11, image("Q")),
        (12, form_body("", "q 80 0 0 80 240 40 cm /Im1 Do Q")),
    ]);
    let (report, saved) = apply(&original, plan(vec![rect(0, 30.0, 30.0, 100.0, 100.0)]));
    assert_eq!(report.image_draws_removed, 1);
    assert_eq!(images(&saved), [b"@@@@".to_vec(), b"QQQQ".to_vec()]);
    assert_no_dangling_reference(&saved);
}

#[test]
fn the_declared_height_of_an_image_costs_no_memory() {
    // Four bytes of samples and four billion rows, under a slanted target.
    let image = stream_body(&format!("{GREY_IMAGE} /Width 2 /Height 4000000000"), "@@@@");
    let original = page_drawing(
        "/Im1 10 0 R",
        "q 70 70 -70 70 200 100 cm /Im1 Do Q",
        &[(10, image)],
    );
    for fallback in [
        UnsupportedImageFallback::Error,
        UnsupportedImageFallback::Remove,
    ] {
        let mut plan = plan(vec![rect(0, 190.0, 150.0, 20.0, 20.0)]);
        plan.unsupported_image_fallback = Some(fallback);
        let mut document = PdfDocument::open(&original).expect("the file opens");
        let error = document
            .apply_redactions(plan)
            .expect_err("the samples are missing");
        assert!(error.to_string().contains("less than expected"), "{error}");
    }
}

/// The samples of the image each `Do` draws, page by page.
fn drawn_images(saved: &[u8]) -> Vec<Vec<Vec<u8>>> {
    let document = parsed(saved);
    let samples = |page: &PageInfo, operation: &Operation| {
        let entries = document.file.resolve_dict(&page.resources["XObject"]);
        let name = operation.operands[0].as_name().expect("a name");
        let Some(PdfValue::Reference(image)) = entries.expect("a dictionary").get(name) else {
            panic!("/{name} is not in the resources");
        };
        let image = get_stream(&document.file, *image).expect("the image is in the file");
        decode_stream(image).expect("the image decodes")
    };
    document
        .pages
        .iter()
        .map(|page| {
            let content = parse_page_contents(&document.file, page).expect("the content parses");
            let draws = content.operations.iter();
            draws
                .filter(|operation| operation.operator == "Do")
                .map(|operation| samples(page, operation))
                .collect()
        })
        .collect()
}

#[test]
fn a_removed_image_takes_its_soft_mask_along() {
    let original = fixture("image-smask.pdf");
    let covered = rect(0, 30.0, 30.0, 100.0, 100.0);
    let (report, saved) = assert_only_lost(&original, plan(vec![covered]), &[]);
    assert_eq!(report.image_draws_removed, 1);
    assert!(images(&saved).is_empty(), "neither the image nor its mask");
    assert_no_dangling_reference(&saved);
}

#[test]
fn a_redacted_copy_leaves_out_what_repeats_the_original() {
    // One page with an image that has an alternate (12), and a Form that has
    // private data of the application that wrote it (13).
    let stream = |id: u32, dict: &str, data: &str| {
        let length = data.len();
        let body = format!("<< {dict} /Length {length} >>\nstream\n{data}\nendstream");
        (id, body)
    };
    let image = "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray \
                 /BitsPerComponent 8";
    let plain = |id: u32, body: &str| (id, body.to_string());
    let original = numbered_pdf(&[
        plain(1, "<< /Type /Catalog /Pages 2 0 R >>"),
        plain(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        plain(
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
             /Resources << /XObject << /Im1 10 0 R /Fm1 11 0 R >> >> >>",
        ),
        stream(4, "", "q 80 0 0 80 40 40 cm /Im1 Do Q /Fm1 Do"),
        plain(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        stream(
            10,
            &format!("{image} /Alternates [<< /Image 12 0 R /DefaultForPrinting true >>]"),
            &"@".repeat(64),
        ),
        stream(
            11,
            "/Type /XObject /Subtype /Form /BBox [0 0 400 300] \
             /Resources << /Font << /F1 5 0 R >> >> \
             /PieceInfo << /Editor << /Private 13 0 R >> >>",
            "BT /F1 20 Tf 40 240 Td (Dock Harbor Nine) Tj ET",
        ),
        stream(12, image, &"A".repeat(64)),
        plain(13, "<< /Text (Harbor) >>"),
    ]);

    let half = rect(0, 30.0, 30.0, 100.0, 49.9);
    let (report, saved) = assert_only_lost(&original, plan(vec![half]), &[]);
    assert_eq!(report.image_draws_masked, 1);
    assert!(
        !has_object(&saved, 12),
        "the alternate shows what was masked"
    );

    assert_redacted(
        &original,
        plan(vec![harbor(0, 240.0)]),
        "Harbor",
        &["Dock", "Nine"],
    );
}

#[test]
fn a_content_stream_two_pages_share_stays_for_the_other_page() {
    let original = fixture("shared-contents.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    let (report, saved) = assert_only_lost(&original, target, &[(0, "Harbor", 91.12, 240.0)]);
    let warning = "original content of a redacted page";
    assert!(report.warnings.iter().any(|entry| entry.contains(warning)));
    assert!(has_object(&saved, 10));

    let both = plan(vec![harbor(0, 240.0), harbor(1, 240.0)]);
    let redacted = assert_redacted(&original, both, "Harbor", &["Dock", "Nine"]);
    assert!(redacted.report.warnings.is_empty());
    // The stream and the array that named it.
    assert!(!has_object(&redacted.saved, 10) && !has_object(&redacted.saved, 11));
}

#[test]
fn an_annotation_two_pages_share_stays_for_the_other_page() {
    let original = fixture("shared-contents.pdf");
    let note = |page| rect(page, 50.0, 105.0, 10.0, 5.0);
    let (report, saved) = apply(&original, plan(vec![note(0)]));
    assert_eq!(report.annotations_removed, 1);
    let warning = "a removed annotation is also shown on another page";
    assert!(report.warnings.iter().any(|entry| entry.contains(warning)));
    let pages = parsed(&saved).pages;
    let listed = [
        pages[0].annotation_refs.len(),
        pages[1].annotation_refs.len(),
    ];
    assert_eq!(listed, [0, 1]);

    let (_, saved) = apply(&original, plan(vec![note(0), note(1)]));
    assert_absent_from_bytes(&saved, "Quartz");
}

#[test]
fn an_xobject_that_is_not_there_draws_nothing() {
    let original = fixture("dangling-xobject.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    assert_redacted(&original, target, "Harbor", &["Dock", "Nine"]);
}

#[test]
fn an_object_an_older_revision_left_behind_is_not_written() {
    let original = fixture("unreachable-object.pdf");
    let target = plan(vec![harbor(0, 240.0)]);
    let redacted = assert_redacted(&original, target, "Harbor", &["Dock", "Nine"]);
    assert_absent_from_bytes(&redacted.saved, "Lantern");
}

#[test]
fn geometry_may_be_behind_references() {
    let original = fixture("indirect-geometry.pdf");
    // The Form is moved to (40, 200) and its line is 40 pt above that.
    let target = plan(vec![harbor(0, 240.0)]);
    assert_redacted(&original, target, "Harbor", &["Dock", "Nine", "Meadow"]);

    // The lower half of the image at (240, 40), 80 pt square.
    let half = plan(vec![rect(0, 230.0, 30.0, 100.0, 49.9)]);
    let (report, saved) = assert_only_lost(&original, half, &[]);
    assert_eq!(report.image_draws_masked, 1);
    let mut masked = vec![b'@'; 64];
    masked[32..].fill(0);
    assert_eq!(images(&saved), [masked]);

    // The note at (40, 100)..(120, 120).
    let note = plan(vec![rect(0, 100.0, 110.0, 10.0, 5.0)]);
    let (report, saved) = assert_only_lost(&original, note, &[]);
    assert_eq!(report.annotations_removed, 1);
    assert_absent_from_bytes(&saved, "Quartz");
}

// ---------------------------------------------------------------------
// Annotations and form fields.
// ---------------------------------------------------------------------

/// A text field and its widget in one dictionary (10), a field (11) whose
/// only widget is a kid (12), a field (13) shown twice (14, 15), and a note
/// (16) with its popup (17). The structure tree names the first widget.
///
/// Built here because the differential harness wants every fixture's text
/// extracted, and the engine does not extract that of annotations.
fn form_fields() -> Vec<u8> {
    let widget = |id: u32, x: u32, y: u32, entries: &str| {
        let body = format!(
            "<< /Type /Annot /Subtype /Widget /Rect [{x} {y} {} {}] /P 3 0 R \
             /DA (0 g /F1 20 Tf) /AP << /N {} 0 R >> {entries} >>",
            x + 100,
            y + 26,
            id + 20
        );
        (id, body)
    };
    let stream = |id: u32, dict: &str, text: &str| {
        let content = format!("BT /F1 20 Tf 2 6 Td ({text}) Tj ET");
        let length = content.len();
        let body = format!("<< {dict} /Length {length} >>\nstream\n{content}\nendstream");
        (id, body)
    };
    let appearance = "/Type /XObject /Subtype /Form /BBox [0 0 100 26] \
                      /Resources << /Font << /F1 5 0 R >> >>";
    let plain = |id: u32, body: &str| (id, body.to_string());
    numbered_pdf(&[
        plain(
            1,
            "<< /Type /Catalog /Pages 2 0 R /AcroForm 18 0 R /StructTreeRoot 50 0 R >>",
        ),
        plain(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        plain(
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> \
             /Annots [10 0 R 12 0 R 14 0 R 15 0 R 16 0 R 17 0 R] >>",
        ),
        stream(4, "", "Dock"),
        plain(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        widget(10, 40, 250, "/FT /Tx /T (city) /V (Harbor)"),
        plain(11, "<< /FT /Tx /T (street) /V (Meadow) /Kids [12 0 R] >>"),
        widget(12, 40, 200, "/Parent 11 0 R"),
        plain(
            13,
            "<< /FT /Tx /T (code) /V (Quartz) /Kids [14 0 R 15 0 R] >>",
        ),
        widget(14, 40, 150, "/Parent 13 0 R"),
        widget(15, 240, 150, "/Parent 13 0 R"),
        plain(
            16,
            "<< /Type /Annot /Subtype /Text /Rect [40 100 60 120] /Contents (Lantern) \
             /Popup 17 0 R >>",
        ),
        plain(
            17,
            "<< /Type /Annot /Subtype /Popup /Rect [240 60 380 120] /Parent 16 0 R   >>",
        ),
        plain(
            18,
            "<< /Fields [10 0 R 11 0 R 13 0 R] /DR << /Font << /F1 5 0 R >> >> \
             /DA (0 g /F1 20 Tf) >>",
        ),
        stream(30, appearance, "Harbor"),
        stream(32, appearance, "Meadow"),
        stream(34, appearance, "Quartz"),
        stream(35, appearance, "Quartz"),
        plain(50, "<< /Type /StructTreeRoot /K 51 0 R >>"),
        plain(
            51,
            "<< /Type /StructElem /S /Form /P 50 0 R \
             /K << /Type /OBJR /Pg 3 0 R /Obj 10 0 R >> >>",
        ),
    ])
}

/// A file with these objects, by number and body. The first is the catalog.
fn numbered_pdf(objects: &[(u32, String)]) -> Vec<u8> {
    let mut output = String::from("%PDF-1.7\n");
    let mut rows = String::new();
    for (number, body) in objects {
        rows.push_str(&format!("{number} 1\n{:010} 00000 n \n", output.len()));
        output.push_str(&format!("{number} 0 obj\n{body}\nendobj\n"));
    }
    let xref = output.len();
    let size = objects.iter().map(|(number, _)| number + 1).max();
    output.push_str(&format!(
        "xref\n0 1\n0000000000 65535 f \n{rows}trailer\n<< /Size {} /Root 1 0 R >>\n\
         startxref\n{xref}\n%%EOF\n",
        size.expect("there are objects")
    ));
    output.into_bytes()
}

/// How many entries of `/AcroForm /Fields` and of page 1's `/Annots` the
/// saved form-fields file has.
fn fields_and_annotations(saved: &[u8]) -> (usize, usize) {
    let document = parsed(saved);
    let fields = dictionary(&document, 18)["Fields"].as_array();
    (
        fields.map_or(0, <[PdfValue]>::len),
        document.pages[0].annotation_refs.len(),
    )
}

#[test]
fn a_removed_widget_takes_its_field_and_value_along() {
    let original = form_fields();
    // Field and widget are one dictionary, which the structure tree names.
    let (report, saved) = apply(&original, plan(vec![rect(0, 50.0, 255.0, 20.0, 10.0)]));
    assert_eq!(report.annotations_removed, 1);
    assert_eq!(fields_and_annotations(&saved), (2, 5));
    assert_absent_from_bytes(&saved, "Harbor");
    assert!(!dictionary(&parsed(&saved), 51).contains_key("K"));
    assert_no_dangling_reference(&saved);

    // The widget is a kid of the field that holds the value.
    let (report, saved) = apply(&original, plan(vec![rect(0, 50.0, 205.0, 20.0, 10.0)]));
    assert_eq!(report.annotations_removed, 1);
    assert_eq!(fields_and_annotations(&saved), (2, 5));
    assert_absent_from_bytes(&saved, "Meadow");
    assert_no_dangling_reference(&saved);
}

#[test]
fn a_field_whose_widget_does_not_name_it_goes_with_the_widget() {
    // Only the /Kids of the field say that the widget belongs to it.
    let original = edited(&form_fields(), "/Parent 11 0 R", "");
    let (_, saved) = apply(&original, plan(vec![rect(0, 50.0, 205.0, 20.0, 10.0)]));
    assert_eq!(fields_and_annotations(&saved), (2, 5));
    assert_absent_from_bytes(&saved, "Meadow");
    assert_no_dangling_reference(&saved);

    // The same with one of two widgets: the value stays, and it is said.
    let original = edited(&form_fields(), "/Parent 13 0 R", "");
    let (report, saved) = apply(&original, plan(vec![rect(0, 50.0, 155.0, 20.0, 10.0)]));
    assert_eq!(fields_and_annotations(&saved), (3, 5));
    let warning = "a form field keeps its value";
    assert!(report.warnings.iter().any(|entry| entry.contains(warning)));
}

#[test]
fn a_field_shown_twice_keeps_its_value_until_both_widgets_go() {
    let original = form_fields();
    let left = rect(0, 50.0, 155.0, 20.0, 10.0);
    let right = rect(0, 250.0, 155.0, 20.0, 10.0);
    let (report, saved) = apply(&original, plan(vec![left.clone()]));
    assert_eq!(fields_and_annotations(&saved), (3, 5));
    let warning = "a form field keeps its value";
    assert!(report.warnings.iter().any(|entry| entry.contains(warning)));
    let document = parsed(&saved);
    let kids = dictionary(&document, 13)["Kids"].as_array();
    assert_eq!(kids.map(<[PdfValue]>::len), Some(1));
    assert_no_dangling_reference(&saved);

    let (report, saved) = apply(&original, plan(vec![left, right]));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(fields_and_annotations(&saved), (2, 4));
    assert_absent_from_bytes(&saved, "Quartz");
}

#[test]
fn a_popup_goes_with_its_note() {
    let original = form_fields();
    let (report, saved) = apply(&original, plan(vec![rect(0, 45.0, 105.0, 5.0, 5.0)]));
    assert_eq!(report.annotations_removed, 2);
    assert_eq!(fields_and_annotations(&saved), (3, 4));
    assert_absent_from_bytes(&saved, "Lantern");

    // A target on the closed popup takes only that.
    let (report, saved) = apply(&original, plan(vec![rect(0, 300.0, 70.0, 5.0, 5.0)]));
    assert_eq!(report.annotations_removed, 1);
    assert!(!dictionary(&parsed(&saved), 16).contains_key("Popup"));
}

/// `original` with the first `from` replaced by `to`, padded to the same
/// length so that every offset stays right.
fn edited(original: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = original
        .windows(from.len())
        .position(|window| window == from.as_bytes())
        .unwrap_or_else(|| panic!("{from:?} is not in the fixture"));
    let mut output = original.to_vec();
    output[at..at + from.len()]
        .copy_from_slice(format!("{to:<width$}", width = from.len()).as_bytes());
    output
}

#[test]
fn an_open_popup_under_a_target_takes_the_note_whose_text_it_shows() {
    let original = edited(
        &form_fields(),
        "/Type /Annot /Subtype /Popup",
        "/Subtype /Popup /Open true",
    );
    let (report, saved) = apply(&original, plan(vec![rect(0, 300.0, 70.0, 5.0, 5.0)]));
    assert_eq!(report.annotations_removed, 2);
    assert_absent_from_bytes(&saved, "Lantern");
}

#[test]
fn a_popup_only_its_note_names_goes_with_it() {
    let original = edited(&form_fields(), "/Parent 16 0 R  ", "/Contents (Pier)");
    let (report, saved) = apply(&original, plan(vec![rect(0, 45.0, 105.0, 5.0, 5.0)]));
    assert_eq!(report.annotations_removed, 2);
    assert_absent_from_bytes(&saved, "Lantern");
    assert_absent_from_bytes(&saved, "Pier");

    let open = edited(&original, "/Contents (Pier)", "/Open true");
    let (report, saved) = apply(&open, plan(vec![rect(0, 300.0, 70.0, 5.0, 5.0)]));
    assert_eq!(report.annotations_removed, 2);
    assert_absent_from_bytes(&saved, "Lantern");
}

#[test]
fn the_xfa_copy_of_a_redacted_form_goes() {
    let with_xfa = edited(
        &form_fields(),
        "/DA (0 g /F1 20 Tf) >>",
        "/XFA (Harbor)       >>",
    );
    // A form whose /Fields leaves its widgets out holds the value as well.
    let unlisted = edited(&with_xfa, "/Fields [10 0 R 11 0 R 13 0 R]", "/Fields []");
    for original in [with_xfa, unlisted] {
        let (report, saved) = apply(&original, plan(vec![rect(0, 50.0, 255.0, 20.0, 10.0)]));
        assert!(report.warnings.iter().any(|entry| entry.contains("XFA")));
        assert_absent_from_bytes(&saved, "Harbor");
    }
}

#[test]
fn an_annotation_that_stays_upright_is_hit_where_it_is_drawn() {
    // On a page turned by 90 degrees the point (x, y) is shown at
    // (y, 400 - x). The note's upper left corner (40, 120) is at (120, 360);
    // upright, it covers (120, 340)..(140, 360).
    let original = form_fields();
    let turned = edited(
        &original,
        "/Type /Pages /Kids [3 0 R] /Count 1",
        "/Type/Pages /Kids [3 0 R]/Rotate 90",
    );
    let upright = edited(
        &turned,
        "/Type /Annot /Subtype /Text",
        "/F 16 /Subtype /Text",
    );
    let target = plan(vec![rect(0, 130.0, 345.0, 5.0, 5.0)]);
    assert_eq!(apply(&turned, target.clone()).0.annotations_removed, 0);
    assert_eq!(apply(&upright, target).0.annotations_removed, 2);
}

#[test]
fn a_second_apply_finds_the_document_as_the_first_left_it() {
    let original = form_fields();
    let mut document = PdfDocument::open(&original).expect("the fixture opens");
    let target = plan(vec![rect(0, 50.0, 255.0, 20.0, 10.0)]);
    let first = document
        .apply_redactions(target.clone())
        .expect("the first");
    let second = document.apply_redactions(target).expect("the second");
    assert_eq!(
        (first.annotations_removed, second.annotations_removed),
        (1, 0)
    );
}
