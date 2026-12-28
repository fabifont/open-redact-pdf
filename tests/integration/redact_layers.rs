//! Redaction coverage: page content divided over several streams, and hidden
//! optional content wherever it is drawn. Fixtures come from
//! `tests/fixtures/specs/layers.mjs`, which has the coordinates.

mod common;

use common::{assert_absent_from_bytes, assert_redacted, fixture, numbered_pdf, rect, stream_body};
use open_redact_pdf::{ApplyReport, PdfDocument, PdfError, RedactionMode, RedactionPlan};
use pdf_objects::{
    ObjectRef, PageInfo, PdfFile, PdfObject, PdfResult, PdfStream, PdfValue, decode_stream,
    parse_pdf, serialize_pdf,
};
use pdf_redact::apply_with_fault;
use pdf_targets::{RedactionTarget, normalize_plan};

const FONT: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

fn sanitizing(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        sanitize_hidden_ocgs: Some(true),
        ..Default::default()
    }
}

/// "Dock" of the first line of every page: from (40, 240), 45.56 wide.
fn over_dock(pages: usize) -> Vec<RedactionTarget> {
    let target = |page| rect(page, 40.5, 239.0, 44.0, 16.0);
    (0..pages).map(target).collect()
}

/// The visible letters of a page with the lower left corner of each.
type Shown = Vec<(String, f64, f64)>;

fn shown(document: &PdfDocument, page: usize) -> Shown {
    let glyphs = document.page_glyphs(page).expect("extracts");
    let glyphs = glyphs.iter().filter(|glyph| !glyph.text.trim().is_empty());
    glyphs
        .map(|glyph| {
            let [corner, ..] = glyph.quad.points;
            (glyph.text.clone(), corner.x, corner.y)
        })
        .collect()
}

fn text(shown: &Shown) -> String {
    shown.iter().map(|(character, ..)| &**character).collect()
}

fn assert_same_places(before: &Shown, after: &Shown, page: usize) {
    assert_eq!(text(before), text(after), "page {page}");
    for ((_, x, y), (_, new_x, new_y)) in before.iter().zip(after) {
        let moved = (x - new_x).hypot(y - new_y);
        assert!(moved < 0.05, "page {page}: a letter moved by {moved}");
    }
}

/// Without the letters of each "Harbor", which is hidden.
fn without_harbor(shown: &Shown) -> Shown {
    let mut left = shown.clone();
    while let Some(at) = text(&left).find("Harbor") {
        left.drain(at..at + "Harbor".len());
    }
    left
}

/// The images and painted paths of a page: the operator and its numbers.
fn painted(saved: &[u8], page: usize) -> Vec<String> {
    let parsed = parse_pdf(saved).expect("opens");
    let content = pdf_content::parse_page_contents(&parsed.file, &parsed.pages[page]);
    let operations = content.expect("parses").operations;
    let operators = operations
        .iter()
        .map(|operation| operation.operator.clone());
    operators
        .filter(|operator| matches!(&**operator, "f" | "S" | "Do" | "BI" | "W" | "n"))
        .collect()
}

/// Every word on every page, and what the page paints, however its content
/// is divided.
#[test]
fn a_page_is_read_and_redacted_as_one_content() {
    let original = fixture("contents-divided.pdf");
    // At 40, or behind the 14 pt of page 2: 61.12 wide.
    let over_harbor = |page| {
        let x = if page == 2 { 54.0 } else { 40.0 };
        rect(page, x + 0.5, 199.0, 60.0, 16.0)
    };
    // The second time that page 8 draws the same stream.
    let again = rect(8, 40.5, 99.0, 60.0, 16.0);
    let plan = RedactionPlan {
        targets: (0..9).map(over_harbor).chain([again]).collect(),
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    };
    let redacted = assert_redacted(&original, plan, "Harbor", &["Dock", "Nine"]);
    assert_eq!(redacted.report.pages_touched, 9);
    assert_eq!(painted(&redacted.saved, 6), ["S"]);
    assert_eq!(painted(&redacted.saved, 7), ["BI"]);
}

/// Where the content of the first page of `original` can be divided, with
/// whether that is inside a string: before each white space. Inline images
/// are left out.
fn divisions(content: &[u8]) -> Vec<(usize, bool)> {
    let (mut depth, mut escaped, mut in_hex) = (0usize, false, false);
    let mut found = Vec::new();
    for (index, byte) in content.iter().enumerate() {
        if byte.is_ascii_whitespace() {
            found.push((index, depth > 0 || in_hex));
        }
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'<' if depth == 0 => in_hex = content[index - 1] != b'<' && content[index + 1] != b'<',
            b'>' => in_hex = false,
            _ => {}
        }
    }
    found
}

/// Divided between any two tokens, a page gives the same result as whole.
#[test]
fn it_does_not_matter_where_a_page_is_divided() {
    let mut accepted = 0;
    for (name, target) in [
        ("quote-operators.pdf", rect(0, 72.0, 690.0, 60.0, 20.0)),
        ("replacement-text.pdf", rect(0, 80.5, 240.0, 42.0, 14.0)),
        ("form-twice.pdf", rect(0, 40.0, 40.0, 60.0, 30.0)),
        ("vector-table-grid.pdf", rect(0, 60.0, 100.0, 60.0, 90.0)),
        ("spacing-array.pdf", rect(0, 60.0, 190.0, 60.0, 30.0)),
        ("unbalanced-content.pdf", rect(0, 91.5, 200.0, 60.0, 14.4)),
        ("ocg-hidden-content.pdf", rect(0, 72.0, 700.0, 30.0, 10.0)),
        ("layers-state.pdf", over_dock(1).remove(0)),
        ("layers-drawn.pdf", over_dock(1).remove(0)),
    ] {
        let mut parsed = parse_pdf(&fixture(name)).expect("opens");
        let content = parsed.pages[0].content_refs.iter().map(|part| {
            let Ok(PdfObject::Stream(stream)) = parsed.file.get_object(*part) else {
                panic!("{name}: not a stream");
            };
            [&decode_stream(stream).expect("decodes")[..], b"\n"].concat()
        });
        let content = content.collect::<Vec<_>>().concat();
        let [first, second] = [(); 2].map(|()| parsed.file.allocate_object_ref());
        let page = parsed.pages[0].page_ref;
        let mut saved = |at: usize| -> PdfResult<Vec<u8>> {
            for (part, data) in [(first, &content[..at]), (second, &content[at..])] {
                let stream = PdfStream {
                    dict: Default::default(),
                    data: data.to_vec().into(),
                };
                parsed.file.insert_object(part, PdfObject::Stream(stream));
            }
            let Ok(PdfObject::Value(PdfValue::Dictionary(page))) = parsed.file.get_object_mut(page)
            else {
                panic!("{name}: the page is no dictionary");
            };
            let parts = [first, second].map(PdfValue::Reference);
            page.insert("Contents".into(), PdfValue::Array(parts.into()));
            let mut document = PdfDocument::open(&serialize_pdf(&parsed.file))?;
            document.apply_redactions(sanitizing(vec![target.clone()]))?;
            Ok(document.save().expect("saves"))
        };
        let whole = saved(content.len()).expect("applies");
        for (at, in_string) in divisions(&content) {
            match saved(at) {
                Ok(parts) => {
                    assert!(!in_string, "{name} at {at}");
                    assert!(parts == whole, "{name} at {at}: another result");
                    accepted += 1;
                }
                Err(error) => {
                    let is_cut = error.to_string().contains("begins in one content stream");
                    assert!(in_string && is_cut, "{name} at {at}: {error}");
                }
            }
        }
    }
    assert!(accepted > 350, "{accepted}");
}

/// Applies with a target on every page and without any, in every mode, and
/// checks that "Harbor" is gone from the file and all else is where it was.
fn assert_layers_go(name: &str, count: usize) -> Vec<u8> {
    let original = fixture(name);
    let refused = PdfDocument::open(&original)
        .expect("opens")
        .apply_redactions(RedactionPlan::default());
    assert!(matches!(refused, Err(PdfError::Unsupported(_))), "{name}");

    let before = PdfDocument::open(&original).expect("opens");
    let mut without_targets = Vec::new();
    for (mode, targets) in [
        (RedactionMode::Redact, vec![]),
        (RedactionMode::Redact, over_dock(count)),
        (RedactionMode::Erase, over_dock(count)),
    ] {
        let goes = if targets.is_empty() { "" } else { "Dock" };
        let mut document = PdfDocument::open(&original).expect("opens");
        let plan = RedactionPlan {
            mode: Some(mode),
            ..sanitizing(targets)
        };
        let report = document.apply_redactions(plan).expect("applies");
        assert_eq!(report.text_glyphs_removed, goes.len() * count);
        let saved = document.save().expect("saves");
        for text in ["Harbor", goes] {
            if !text.is_empty() {
                assert_absent_from_bytes(&saved, text);
            }
        }
        let after = PdfDocument::open(&saved).expect("opens again");
        for page in 0..count {
            let mut expected = without_harbor(&shown(&before, page));
            let first = text(&expected).find("Dock").expect("on every page");
            expected.drain(first..first + goes.len());
            assert!(text(&expected).ends_with("LaneNine"), "page {page}");
            assert_same_places(&expected, &shown(&after, page), page);
        }
        // Nothing is hidden any more.
        let mut after = after;
        after
            .apply_redactions(RedactionPlan::default())
            .expect("no layer is left to refuse");
        if goes.is_empty() {
            without_targets = saved;
        }
    }
    without_targets
}

#[test]
fn a_hidden_layer_goes_through_all_streams_of_the_page() {
    let original = fixture("layers-divided.pdf");
    // Page 8 shows the stream that page 7 hides a part of.
    let mut parsed = parse_pdf(&original).expect("opens");
    let kids = |parsed: &pdf_objects::ParsedDocument| {
        let pages = parsed.file.get_dictionary(ObjectRef::new(2, 0)).unwrap();
        pages["Kids"].as_array().unwrap().to_vec()
    };
    assert_eq!(kids(&parsed).len(), 11);
    let mut document = PdfDocument::open(&original).expect("opens");
    let before = [7, 8].map(|page| shown(&document, page));
    let report = document
        .apply_redactions(sanitizing(vec![]))
        .expect("applies");
    let [warning] = &report.warnings[..] else {
        panic!("one warning, not {:?}", report.warnings);
    };
    assert!(warning.contains("also drawn by another page"), "{warning}");
    assert_same_places(&without_harbor(&before[0]), &shown(&document, 7), 7);
    assert_same_places(&before[1], &shown(&document, 8), 8);
    let saved = document.save().expect("saves");
    for page in (0..11).filter(|page| *page != 8) {
        assert!(!text(&shown(&document, page)).contains("Harbor"));
        assert_eq!(painted(&saved, page), [""; 0], "page {page}");
    }

    // The other pages, without that stream in the file.
    let mut left = kids(&parsed);
    left.remove(8);
    if let Ok(PdfObject::Value(PdfValue::Dictionary(pages))) =
        parsed.file.get_object_mut(ObjectRef::new(2, 0))
    {
        pages.insert("Count".into(), PdfValue::Integer(10));
        pages.insert("Kids".into(), PdfValue::Array(left));
    }
    let mut document = PdfDocument::open(&serialize_pdf(&parsed.file)).expect("opens");
    document
        .apply_redactions(sanitizing(over_dock(10)))
        .expect("applies");
    let saved = document.save().expect("saves");
    assert_absent_from_bytes(&saved, "Harbor");
    assert_absent_from_bytes(&saved, "Dock");
}

#[test]
fn what_a_hidden_layer_sets_stays_set() {
    let saved = assert_layers_go("layers-state.pdf", 7);
    let after = PdfDocument::open(&saved).expect("opens");
    // Where "Nine" begins, by the matrix in force.
    for (page, x) in [(0, 40.0), (1, 60.0), (2, 40.0)] {
        assert_begins(&shown(&after, page), "Nine", x);
    }
    for (page, left) in [
        (2, &[][..]),
        (3, &["W", "n", "f"]),
        (4, &["W", "n", "f"]),
        (5, &["f"]),
        (6, &["f"]),
    ] {
        assert_eq!(painted(&saved, page), left, "page {page}");
    }
}

fn assert_begins(letters: &Shown, word: &str, x: f64) {
    let at = text(letters).find(word).expect("the word is there");
    let found = letters[at].1;
    assert!((found - x).abs() < 0.05, "{word} at {found}, not {x}");
}

/// Hidden text moves the pen as in poppler and pdf.js, and nothing says how
/// far where no text goes on after it.
#[test]
fn text_after_hidden_text_stays_where_it_is() {
    // The /Widths of Helvetica: "Harbor " is 3334 and "Nine" 2056.
    for (content, nine, moves) in [
        ("(Harbor ) Tj EMC (Nine) Tj", 40.0 + 66.68, 1),
        ("[(Har) -100 (bor )] TJ EMC (Nine) Tj", 40.0 + 68.68, 1),
        ("20 TL (Harbor ) ' EMC (Nine) Tj", 40.0 + 66.68, 1),
        // One point for each letter and five for the space.
        ("5 1 (Harbor ) \" EMC (Nine) Tj", 40.0 + 66.68 + 12.0, 1),
        ("(Harbor ) Tj 0 -20 Td EMC (Nine) Tj", 40.0, 0),
        ("(Harbor ) Tj EMC 0 -20 Td (Nine) Tj", 40.0, 0),
        ("(Harbor ) Tj EMC", 0.0, 0),
    ] {
        let content = format!(
            "BT /F1 20 Tf 40 220 Td /OC /M BDC {content} ET BT /F1 9 Tf 40 40 Td (Otto) Tj ET"
        );
        let mut parsed = parse_pdf(&layered(OFF, &[GROUP], "20 0 R", "", &[])).expect("opens");
        let stream = PdfStream {
            dict: Default::default(),
            data: content.clone().into_bytes().into(),
        };
        let at = parsed.pages[0].content_refs[0];
        parsed.file.insert_object(at, PdfObject::Stream(stream));
        let original = serialize_pdf(&parsed.file);
        for targets in [vec![], vec![rect(0, 40.0, 38.0, 20.0, 9.0)]] {
            let mut document = PdfDocument::open(&original).expect("opens");
            let before = without_harbor(&shown(&document, 0));
            let is_target = !targets.is_empty();
            document
                .apply_redactions(sanitizing(targets))
                .expect("applies");
            let after = shown(&document, 0);
            if nine > 0.0 {
                assert_begins(&after, "Nine", nine);
            }
            if !is_target {
                assert_same_places(&before, &after, 0);
                let parsed = parse_pdf(&document.save().expect("saves")).expect("opens");
                let page = pdf_content::parse_page_contents(&parsed.file, &parsed.pages[0]);
                let operations = page.expect("parses").operations;
                let arrays = operations.iter().filter(|op| op.operator == "TJ").count();
                assert_eq!(arrays, moves, "{content}");
            }
        }
    }
}

#[test]
fn layers_go_from_whatever_a_page_draws() {
    let saved = assert_layers_go("layers-drawn.pdf", 11);
    let parsed = parse_pdf(&saved).expect("opens");
    // The hidden Form and images, and the one image that is shown as well.
    let objects = parsed.file.objects.values();
    let kinds = objects.filter_map(|object| match object {
        PdfObject::Stream(stream) => stream.dict.get("Subtype")?.as_name(),
        _ => None,
    });
    let kinds: Vec<_> = kinds.collect();
    let count = |kind: &str| kinds.iter().filter(|found| **found == kind).count();
    assert_eq!((count("Image"), count("Form")), (1, 6));
    assert_eq!(painted(&saved, 7), ["Do"]);
    // Each stream that painted a hidden square or word paints the other one.
    for object in parsed.file.objects.values() {
        let PdfObject::Stream(stream) = object else {
            continue;
        };
        let content = decode_stream(stream).expect("decodes");
        let content = String::from_utf8_lossy(&content).into_owned();
        assert!(!content.contains("/OC") && !content.contains("240 40 40 40"));
    }
}

/// What a hidden layer draws through something else, though the page lists it
/// among its resources too.
#[test]
fn what_only_hidden_content_draws_leaves_the_file() {
    let saved = assert_layers_go("layers-listed.pdf", 10);
    let parsed = parse_pdf(&saved).expect("opens");
    let is_there = |number| {
        let object_ref = ObjectRef::new(number, 0);
        parsed.file.objects.contains_key(&object_ref)
    };
    // The Form and the stamp around a hidden section, and the stamp with both
    // its looks.
    let left: Vec<u32> = (50..=63).filter(|number| is_there(*number)).collect();
    assert_eq!(left, [55, 59, 60, 61, 62, 63]);
    let Ok(PdfObject::Stream(pressed)) = parsed.file.get_object(ObjectRef::new(62, 0)) else {
        panic!("the pressed look is a stream");
    };
    assert!(pressed.data.is_empty() && !pressed.dict.contains_key("Resources"));
    // The colour that a hidden section sets goes when nothing needs it.
    assert_eq!(painted(&saved, 4), [""; 0]);
}

/// What the page above does not draw is not the business of the pass, and
/// what it draws elsewhere stays.
#[test]
fn what_something_visible_draws_as_well_stays() {
    let original = fixture("layers-listed.pdf");
    let mut parsed = parse_pdf(&original).expect("opens");
    // The last page draws the inner Form, the pattern, the mask and the image.
    let page = parsed.pages[9].clone();
    let resources = numbered_pdf(&[
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
        (2, "<< /Type /Pages /Kids [] /Count 0 >>".into()),
        (
            3,
            "<< /Font << /F1 3 0 R >> /XObject << /In 50 0 R /Im 57 0 R >> /Pattern << /Tile \
             54 0 R >> /ExtGState << /Mask << /SMask << /S /Luminosity /G 56 0 R >> >> >> >>"
                .into(),
        ),
        (4, "<< /Keep 3 0 R >>".into()),
    ]);
    let resources = parse_pdf(&resources).expect("opens");
    let resources = resources.file.get_object(ObjectRef::new(3, 0));
    let resources = match resources.expect("is there") {
        PdfObject::Value(value) => value.clone(),
        PdfObject::Stream(_) => panic!("a dictionary"),
    };
    if let Ok(PdfObject::Value(PdfValue::Dictionary(page))) =
        parsed.file.get_object_mut(page.page_ref)
    {
        page.insert("Resources".into(), resources);
    }
    let content = "/In Do q 60 0 0 15 200 100 cm /Im Do Q /Pattern cs /Tile scn /Mask gs \
                   40 190 100 30 re f";
    prepend(&mut parsed.file, page.content_refs[0], content);
    // The /OC of an XObject is about its `Do` (8.11.3.3), and poppler and
    // Ghostscript draw the group of a mask whatever it says.
    if let Ok(PdfObject::Stream(group)) = parsed.file.get_object_mut(ObjectRef::new(56, 0)) {
        let layer = PdfValue::Reference(ObjectRef::new(20, 0));
        group.dict.insert("OC".into(), layer);
    }
    let mut document = PdfDocument::open(&serialize_pdf(&parsed.file)).expect("opens");
    let report = document.apply_redactions(sanitizing(vec![]));
    assert!(report.expect("applies").warnings.is_empty());
    let after = parse_pdf(&document.save().expect("saves")).expect("opens");
    for (number, stays) in [
        (50, true),
        (51, false),
        (52, false),
        (53, false),
        (54, true),
        (56, true),
        (57, true),
        (58, true),
    ] {
        let object_ref = ObjectRef::new(number, 0);
        assert_eq!(
            after.file.objects.contains_key(&object_ref),
            stays,
            "{number}"
        );
    }
    assert!(text(&shown(&document, 9)).contains("Harbor"));
    let Ok(PdfObject::Stream(group)) = after.file.get_object(ObjectRef::new(56, 0)) else {
        panic!("the group is a stream");
    };
    let content = decode_stream(group).expect("decodes");
    assert!(String::from_utf8_lossy(&content).contains("Harbor") && !group.dict.contains_key("OC"));
}

/// A target takes the one visible place of a Form that a hidden section draws
/// as well. The page still uses it, in the soft mask of a graphics state.
#[test]
fn a_target_can_take_what_a_hidden_layer_draws_too() {
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 400 300] /Group << /S /Transparency \
                /CS /DeviceGray >>";
    let original = layered(
        OFF,
        &[GROUP],
        "20 0 R",
        "",
        &[(6, stream_body(form, "9 9 9 9 re f"))],
    );
    let mut parsed = parse_pdf(&original).expect("opens");
    let page = parsed.pages[0].clone();
    prepend(
        &mut parsed.file,
        page.content_refs[0],
        "/Fm Do /OC /M BDC /Fm Do EMC /G gs ",
    );
    let entry = |key: &str, value| PdfValue::Dictionary([(key.to_string(), value)].into());
    let mask = entry("G", PdfValue::Reference(ObjectRef::new(6, 0)));
    if let Ok(PdfObject::Value(PdfValue::Dictionary(page))) =
        parsed.file.get_object_mut(page.page_ref)
        && let Some(PdfValue::Dictionary(resources)) = page.get_mut("Resources")
    {
        resources.insert("ExtGState".into(), entry("G", entry("SMask", mask)));
    }
    let mut document = PdfDocument::open(&serialize_pdf(&parsed.file)).expect("opens");
    let report = document.apply_redactions(sanitizing(vec![rect(0, 0.0, 0.0, 30.0, 30.0)]));
    let report = report.expect("applies");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("original Form object")),
        "{:?}",
        report.warnings
    );
}

/// `count` Forms with a layer in the names of each, all of which draw object
/// 6 with `inner`. The page draws none of them.
fn forms_around(count: u32, inner: &str) -> Vec<u8> {
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 9 9]";
    let outer =
        format!("{form} /Resources << /XObject << /B 6 0 R >> /Properties << /M 20 0 R >> >>");
    let mut extra = vec![(6, stream_body(form, inner))];
    extra.extend((0..count).map(|index| (100 + index, stream_body(&outer, "/B Do"))));
    let all: Vec<_> = (0..count)
        .map(|index| format!("{} 0 R", 100 + index))
        .collect();
    let page = format!("/Others [{}]", all.join(" "));
    layered(OFF, &[GROUP], "20 0 R", &page, &extra)
}

/// A stream is read once, however many sets of names it is drawn with: each
/// time costs seconds here in a debug build.
#[test]
fn a_stream_with_many_callers_is_read_once() {
    let started = common::cpu_time();
    let original = forms_around(400, &"q Q ".repeat(50_000));
    let mut document = PdfDocument::open(&original).expect("opens");
    document
        .apply_redactions(sanitizing(vec![]))
        .expect("applies");

    // Here every caller could mean something else.
    let original = forms_around(400, &"/N Do ".repeat(20_000));
    let mut document = PdfDocument::open(&original).expect("opens");
    let error = document.apply_redactions(sanitizing(vec![]));
    let error = error.expect_err("takes too long");
    assert!(error.to_string().contains("too often"), "{error}");
    let taken = common::cpu_time() - started;
    assert!(taken.as_secs() < 40, "{taken:?}");
}

/// Headers and stamps with a layer, shared by all pages of a report.
#[test]
fn pages_that_share_many_forms_are_read_once() {
    let (forms, pages) = (30, 200);
    let started = common::cpu_time();
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 400 300] /Resources << /Font << /F1 5 0 R \
                >> /Properties << /M 20 0 R >> >>";
    let mut objects = vec![
        (
            1,
            format!("<< /Type /Catalog /Pages 2 0 R /OCProperties << {OFF} >> >>"),
        ),
        (5, FONT.to_string()),
        (20, GROUP.to_string()),
    ];
    let numbers =
        |from: u32, count: u32| (from..from + count).map(|number| format!("{number} 0 R"));
    let kids: Vec<_> = numbers(1000, pages).collect();
    let kids = kids.join(" ");
    objects.push((
        2,
        format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>"),
    ));
    let names = numbers(100, forms).enumerate();
    let names: String = names.map(|(at, form)| format!("/X{at} {form} ")).collect();
    let draws: String = (0..forms).map(|at| format!("/X{at} Do ")).collect();
    objects.push((8, stream_body("", &draws)));
    for at in 0..forms {
        let content = format!(
            "BT /F1 9 Tf 20 {} Td /OC /M BDC (Harbor ) Tj EMC (Lane) Tj ET",
            10 + at * 8
        );
        objects.push((100 + at, stream_body(form, &content)));
    }
    for at in 0..pages {
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 8 0 R /Resources << \
             /XObject << {names} >> >> >>"
        );
        objects.push((1000 + at, page));
    }
    objects.sort();
    let mut document = PdfDocument::open(&numbered_pdf(&objects)).expect("opens");
    document
        .apply_redactions(sanitizing(vec![]))
        .expect("applies");
    assert_begins(&shown(&document, 199), "Lane", 20.0 + 9.0 * 3.334);
    // It is some 6000 readings of a page if each Form asks for its own.
    let taken = common::cpu_time() - started;
    assert!(taken.as_secs() < 40, "{taken:?}");
}

#[test]
fn a_membership_dictionary_hides_and_shows() {
    let saved = assert_layers_go("layers-membership.pdf", 8);
    // No mark is left that a layer which was hidden decides on. On page 4 the
    // other layer has it shown.
    let parsed = parse_pdf(&saved).expect("opens");
    for (index, page) in parsed.pages.iter().enumerate() {
        let content = pdf_content::parse_page_contents(&parsed.file, page).expect("parses");
        let has_mark = content.operations.iter().any(|op| op.operator == "BDC");
        assert_eq!(has_mark, index == 4, "page {index}");
    }
}

/// One page with "Nine" at (40, 40), and "Harbor" at (40, 200) in the mark
/// `/OC /M`. `config` is the inside of `/OCProperties`, `groups` the bodies of
/// objects 20 and up, and `extra` more objects.
fn layered(
    config: &str,
    groups: &[&str],
    member: &str,
    page: &str,
    extra: &[(u32, String)],
) -> Vec<u8> {
    let mut objects = vec![
        (
            1,
            format!("<< /Type /Catalog /Pages 2 0 R /OCProperties << {config} >> >>"),
        ),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
                 /Resources << /Font << /F1 5 0 R >> /Properties << /M {member} >> \
                 /XObject << /Fm 6 0 R >> >> {page} >>"
            ),
        ),
        (
            4,
            stream_body(
                "",
                "/OC /M BDC BT /F1 20 Tf 40 200 Td (Harbor) Tj ET EMC \
                 BT /F1 20 Tf 40 40 Td (Nine) Tj ET",
            ),
        ),
        (5, FONT.to_string()),
    ];
    for (index, group) in groups.iter().enumerate() {
        objects.push((20 + index as u32, group.to_string()));
    }
    objects.extend_from_slice(extra);
    objects.sort();
    numbered_pdf(&objects)
}

const GROUP: &str = "<< /Type /OCG /Name (Draft) >>";

/// What a reader may not have seen is hidden: by the configuration, by
/// `/Usage`, which pdf.js goes by, or in poppler and pdf.js for want of a
/// group. What only a printer leaves out is on the screen.
#[test]
fn a_layer_is_hidden_when_some_viewer_does_not_show_it() {
    let usage = |state: &str| format!("<< /Type /OCG /Name (Draft) /Usage << {state} >> >>");
    let unseen = usage("/View << /ViewState /OFF >> /Print << /PrintState /ON >>");
    let seen = usage("/View << /ViewState /ON >> /Print << /PrintState /OFF >>");
    let auto = "/AS [<< /Event /View /Category [/View] /OCGs [20 0 R] >>]";
    let member = |entries: &str| format!("<< /Type /OCMD {entries} >>");
    let deep = "[/And ".repeat(40) + "20 0 R" + &"]".repeat(40);
    for (config, group, name, is_hidden) in [
        ("/D << >>", GROUP, "20 0 R", false),
        ("/D << /OFF [20 0 R] >>", GROUP, "20 0 R", true),
        ("/D << /BaseState /OFF >>", GROUP, "20 0 R", true),
        ("/D << /OFF [20 0 R] >>", &seen, "20 0 R", true),
        (
            "/D << /BaseState /OFF /ON [20 0 R] /OFF [20 0 R] >>",
            GROUP,
            "20 0 R",
            true,
        ),
        ("/D << >>", &unseen, "20 0 R", true),
        (&format!("/D << {auto} >>"), &unseen, "20 0 R", true),
        ("/D << >>", &seen, "20 0 R", false),
        ("/D << >>", GROUP, &member("/OCGs [20 0 R]"), false),
        (
            "/D << >>",
            GROUP,
            &member("/OCGs [20 0 R] /P /AllOff"),
            true,
        ),
        ("/D << >>", GROUP, &member("/VE [/Not 20 0 R]"), true),
        (
            "/D << >>",
            GROUP,
            &member("/VE [/Or [/Not 20 0 R] [/And 20 0 R]]"),
            false,
        ),
        ("/D << >>", GROUP, &member("/VE []"), false),
        ("/D << >>", GROUP, &member("/OCGs []"), true),
        ("/D << >>", GROUP, &member("/OCGs [] /P /AllOn"), false),
        // Nobody can say what this one shows.
        ("/D << >>", GROUP, &member(&format!("/VE {deep}")), true),
    ] {
        let config = format!("/OCGs [20 0 R] {config}");
        let original = layered(&config, &[group], name, "", &[]);
        let mut document = PdfDocument::open(&original).expect("opens");
        let refused = document.apply_redactions(RedactionPlan::default());
        assert_eq!(refused.is_err(), is_hidden, "{config} {group} {name}");
        let mut document = PdfDocument::open(&original).expect("opens");
        document
            .apply_redactions(sanitizing(vec![]))
            .expect("applies");
        let left = text(&shown(&document, 0));
        let expected = if is_hidden { "Nine" } else { "HarborNine" };
        assert_eq!(left, expected, "{config} {group} {name}");
        if is_hidden {
            assert_absent_from_bytes(&document.save().expect("saves"), "Harbor");
        }
    }
}

const OFF: &str = "/OCGs [20 0 R] /D << /OFF [20 0 R] >>";

/// Streams that are read by themselves, because no page draws them with a
/// `Do`, and a Form that draws itself.
#[test]
fn text_goes_on_after_hidden_text_in_any_stream() {
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 400 300] /Resources << /Font << \
                /F1 5 0 R >> /XObject << /Me 6 0 R >> /Properties << /M 20 0 R >> >>";
    let content = "/Me Do BT /F1 20 Tf 40 100 Td /OC /M BDC (Harbor ) Tj EMC (Lane) Tj ET";
    let extra = [
        (6, stream_body(form, content)),
        (30, stream_body(form, content)),
        (
            31,
            "<< /Type /Annot /Subtype /Stamp /Rect [0 0 400 300] /AP << /N 30 0 R >> >>".into(),
        ),
        // Named by the page and drawn by nothing, and its inner Form has the
        // font from it.
        (
            32,
            stream_body(&form.replace("/Me 6 0 R", "/In 33 0 R"), "/In Do"),
        ),
        (
            33,
            stream_body(
                "/Type /XObject /Subtype /Form /BBox [0 0 400 300]",
                &content["/Me Do ".len()..],
            ),
        ),
    ];
    let page = "/Annots [31 0 R] /Others [32 0 R]";
    let original = layered(OFF, &[GROUP], "20 0 R", page, &extra);
    let mut parsed = parse_pdf(&original).expect("opens");
    let page = parsed.pages[0].content_refs[0];
    let data = b"/Fm Do BT /F1 20 Tf 40 40 Td (Nine) Tj ET".to_vec();
    let dict = Default::default();
    let stream = PdfObject::Stream(PdfStream {
        dict,
        data: data.into(),
    });
    parsed.file.insert_object(page, stream);
    let mut document = PdfDocument::open(&serialize_pdf(&parsed.file)).expect("opens");
    document
        .apply_redactions(sanitizing(vec![]))
        .expect("applies");
    let after = shown(&document, 0);
    assert_eq!(text(&after), "LaneNine");
    assert_begins(&after, "Lane", 40.0 + 66.68);
    let saved = document.save().expect("saves");
    assert_absent_from_bytes(&saved, "Harbor");
    let saved = parse_pdf(&saved).expect("opens");
    for number in [6, 30, 33] {
        let stream = saved.file.get_object(ObjectRef::new(number, 0));
        let Ok(PdfObject::Stream(stream)) = stream else {
            panic!("{number} is there");
        };
        let content = decode_stream(stream).expect("decodes");
        assert!(String::from_utf8_lossy(&content).contains("[-3334] TJ"));
    }
}

/// A Form that the page names and does not draw, without names of its own.
/// Its marks mean what the page says.
#[test]
fn a_form_that_is_only_listed_loses_its_layer() {
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 400 300]";
    let content = "0 0 5 5 re f /OC /M BDC BT /F1 9 Tf (Harbor) Tj ET EMC";
    let original = layered(
        OFF,
        &[GROUP],
        "20 0 R",
        "",
        &[(6, stream_body(form, content))],
    );
    let mut document = PdfDocument::open(&original).expect("opens");
    document
        .apply_redactions(sanitizing(vec![]))
        .expect("applies");
    let saved = document.save().expect("saves");
    assert_absent_from_bytes(&saved, "Harbor");
    let saved = parse_pdf(&saved).expect("opens");
    let left = saved.file.objects.contains_key(&ObjectRef::new(6, 0));
    assert!(left, "the rest of it stays");
}

/// An image that a hidden layer draws leaves the file, also when a Form
/// that nothing draws has it as well.
#[test]
fn a_form_that_nothing_draws_keeps_nothing_hidden() {
    let image = "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
                 /ColorSpace /DeviceGray";
    let form = "/Type /XObject /Subtype /Form /BBox [0 0 9 9] /Resources << /XObject << /In 6 0 R \
                >> /Properties << /M 20 0 R >> >>";
    let extra = [
        (6, stream_body(image, "\x40")),
        (32, stream_body(form, "/In Do")),
    ];
    let original = layered(OFF, &[GROUP], "20 0 R", "/Others [32 0 R]", &extra);
    let mut parsed = parse_pdf(&original).expect("opens");
    let page = parsed.pages[0].content_refs[0];
    let data = b"/OC /M BDC /Fm Do EMC BT /F1 20 Tf 40 40 Td (Nine) Tj ET".to_vec();
    let dict = Default::default();
    let stream = PdfObject::Stream(PdfStream {
        dict,
        data: data.into(),
    });
    parsed.file.insert_object(page, stream);
    let mut document = PdfDocument::open(&serialize_pdf(&parsed.file)).expect("opens");
    let report = document.apply_redactions(sanitizing(vec![]));
    assert!(report.expect("applies").warnings.is_empty());
    let saved = parse_pdf(&document.save().expect("saves")).expect("opens");
    let has = |number| {
        let object_ref = ObjectRef::new(number, 0);
        saved.file.objects.contains_key(&object_ref)
    };
    assert!(has(32) && !has(6));
}

/// An annotation goes with its layer: the note, its pop-up, its text, and
/// the value of a form field.
#[test]
fn a_hidden_annotation_goes_with_what_it_says() {
    let annotation = |entries: &str| format!("<< /Type /Annot /Rect [40 100 90 120] {entries} >>");
    let appearance = "/Type /XObject /Subtype /Form /BBox [0 0 50 20]";
    let extra = [
        (
            30,
            annotation(
                "/Subtype /Text /OC 20 0 R /Popup 31 0 R /Contents (Harbor) /AP << /N 40 0 R >>",
            ),
        ),
        // Its look draws a Form that the page lists as well.
        (
            40,
            stream_body(
                &format!("{appearance} /Resources << /XObject << /In 6 0 R >> >>"),
                "/In Do",
            ),
        ),
        (6, stream_body(appearance, "BT (Harbor) Tj ET")),
        (31, annotation("/Subtype /Popup /Parent 30 0 R")),
        (
            32,
            annotation("/Subtype /Widget /FT /Tx /T (field) /V (Harbor) /OC 20 0 R"),
        ),
        // Hidden by the stream it is drawn with.
        (
            33,
            annotation("/Subtype /Stamp /Contents (Harbor) /AP << /N 34 0 R >>"),
        ),
        (34, stream_body(&format!("{appearance} /OC 20 0 R"), "")),
        (35, annotation("/Subtype /Text /Contents (Otto)")),
        // Two that show something else than the look which is hidden.
        (
            36,
            annotation(
                "/Subtype /Widget /FT /Tx /T (other) /V (Otto) /AP << /N 37 0 R /D 38 0 R >>",
            ),
        ),
        (37, stream_body(appearance, "0 0 5 5 re f")),
        (
            38,
            stream_body(&format!("{appearance} /OC 20 0 R"), "(Harbor) Tj"),
        ),
        (
            39,
            annotation(
                "/Subtype /Widget /FT /Btn /T (box) /V /Off /AS /Off /AP << /N << /Off 37 0 R \
                 /Yes 38 0 R >> >>",
            ),
        ),
    ];
    let mut original = layered(
        OFF,
        &[GROUP],
        "20 0 R",
        "/Annots [30 0 R 31 0 R 32 0 R 33 0 R 35 0 R 36 0 R 39 0 R]",
        &extra,
    );
    let mut parsed = parse_pdf(&original).expect("opens");
    let form = parse_pdf(&numbered_pdf(&[
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /F << /Fields [32 0 R 36 0 R 39 0 R] >> >>".into(),
        ),
        (2, "<< /Type /Pages /Kids [] /Count 0 >>".into()),
    ]))
    .expect("opens");
    let form = form.file.get_dictionary(ObjectRef::new(1, 0)).unwrap()["F"].clone();
    if let Ok(PdfObject::Value(PdfValue::Dictionary(catalog))) =
        parsed.file.get_object_mut(ObjectRef::new(1, 0))
    {
        catalog.insert("AcroForm".into(), form);
    }
    original = serialize_pdf(&parsed.file);

    // A target elsewhere has the page rewritten once more, which must not
    // bring any of them back.
    for targets in [vec![], vec![rect(0, 200.0, 200.0, 20.0, 20.0)]] {
        let mut document = PdfDocument::open(&original).expect("opens");
        let report = document
            .apply_redactions(sanitizing(targets))
            .expect("applies");
        assert_eq!(report.annotations_removed, 0);
        let saved = document.save().expect("saves");
        assert_absent_from_bytes(&saved, "Harbor");
        let saved = parse_pdf(&saved).expect("opens");
        let page = saved.file.get_dictionary(saved.pages[0].page_ref).unwrap();
        let left = [35, 36, 39].map(|number| PdfValue::Reference(ObjectRef::new(number, 0)));
        assert_eq!(page.get("Annots"), Some(&PdfValue::Array(left.into())));
        let field = saved.file.get_dictionary(ObjectRef::new(36, 0)).unwrap();
        assert_eq!(
            field["V"],
            PdfValue::String(pdf_objects::PdfString(b"Otto".to_vec()))
        );
        let states = saved.file.get_dictionary(ObjectRef::new(39, 0)).unwrap()["AP"].clone();
        let states = states.as_dictionary().unwrap()["N"]
            .as_dictionary()
            .unwrap();
        assert_eq!(states.keys().collect::<Vec<_>>(), ["Off", "Yes"]);
    }
}

#[test]
fn what_cannot_be_right_is_refused() {
    let form = |more: &str, content: &str| {
        let dict = format!("/Type /XObject /Subtype /Form /BBox [0 0 400 300] {more}");
        (6, stream_body(&dict, content))
    };
    let page = |content: &str| (4, stream_body("", content));
    let type3 = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] \
                 /CharProcs << /a 7 0 R >> /Encoding << /Differences [97 /a] >> \
                 /FirstChar 97 /LastChar 97 /Widths [1] /Resources << >> >>";
    let layer = "/OC /M BDC 0 0 5 5 re f EMC";
    for (objects, expected) in [
        // Viewers disagree about where it ends.
        (
            vec![page("/Fm Do 0 0 5 5 re f"), form("", "/OC /M BDC")],
            "does not end there",
        ),
        // The same bytes cannot be both.
        (
            vec![
                page("/Fm Do /Outer Do"),
                form("", layer),
                (
                    8,
                    stream_body(
                        "/Type /XObject /Subtype /Form /BBox [0 0 400 300] /Resources << \
                         /XObject << /Fm 6 0 R >> /Properties << /M 21 0 R >> >>",
                        "/Fm Do",
                    ),
                ),
            ],
            "where it is shown",
        ),
        (
            vec![(7, stream_body("", layer)), (8, type3.to_string())],
            "Type3",
        ),
        // The same font written out where the page names it, one whose glyph
        // draws a Form that has its names from the font, and one that cannot
        // be read.
        (
            vec![
                (7, stream_body("", layer)),
                (8, format!("<< /Font << /T {type3} >> >>")),
            ],
            "Type3",
        ),
        (
            vec![
                (7, stream_body("", "/Fm Do")),
                form("", layer),
                (
                    8,
                    type3.replace(
                        "/Resources << >>",
                        "/Resources << /XObject << /Fm 6 0 R >> /Properties << /M 20 0 R >> >>",
                    ),
                ),
            ],
            "Type3",
        ),
        (
            vec![(7, stream_body("", "(")), (8, type3.to_string())],
            "Type3",
        ),
        // A Form may be drawn with the pattern, or paint in its own colour.
        (
            vec![
                page("/OC /M BDC /Pattern cs /P scn EMC /Fm Do"),
                form("", "0 0 5 5 re f"),
                (7, stream_body("/PatternType 1", "0 0 5 5 re f")),
            ],
            "may be drawn with",
        ),
        (
            vec![(
                9,
                "<< /Type /Template /Contents 7 0 R /Resources << /Properties << /M 20 0 R >> >> >>"
                    .to_string(),
            )],
            "template",
        ),
        (
            vec![page(
                "/OC /M BDC BT /F1 9 Tf 7 Tr (a) Tj ET EMC 0 0 5 5 re f",
            )],
            "clips",
        ),
        // One number cannot take the place of two widths.
        (
            vec![
                page("/F1 9 Tf /Fm Do 2 Tw /Fm Do"),
                form("", "BT /OC /M BDC (a b) Tj EMC (c) Tj ET"),
            ],
            "different fonts or spacings",
        ),
        // Four codes of one byte and two of two bytes, each 500 wide.
        (
            vec![
                page("/F1 9 Tf /Fm Do /F2 9 Tf /Fm Do"),
                form("", "BT /OC /M BDC (aaaa) Tj EMC (cc) Tj ET"),
                (
                    5,
                    FONT.replace(
                        "/BaseFont /Helvetica",
                        "/BaseFont /Other /FirstChar 0 /LastChar \
                     255 /Widths 10 0 R",
                    ),
                ),
                (10, format!("[{}]", "500 ".repeat(256))),
                (
                    11,
                    "<< /Type /Font /Subtype /Type0 /BaseFont /Wide /Encoding /Identity-H \
                      /DescendantFonts [12 0 R] >>"
                        .to_string(),
                ),
                (
                    12,
                    "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Wide /CIDSystemInfo << \
                      /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 500 >>"
                        .to_string(),
                ),
            ],
            "different fonts or spacings",
        ),
    ] {
        let mut objects = objects;
        // `/Outer` is not among the resources that `layered` writes.
        let original = layered(OFF, &[GROUP, GROUP], "20 0 R", "", &[]);
        let mut parsed = parse_pdf(&original).expect("opens");
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()));
        objects.push((2, "<< /Type /Pages /Kids [] /Count 0 >>".to_string()));
        objects.sort();
        let more = parse_pdf(&numbered_pdf(&objects)).expect("opens");
        for (at, object) in &more.file.objects {
            if at.object_number > 2 {
                parsed.file.insert_object(*at, object.clone());
            }
        }
        if let Ok(PdfObject::Value(PdfValue::Dictionary(page))) =
            parsed.file.get_object_mut(ObjectRef::new(3, 0))
        {
            let Some(PdfValue::Dictionary(resources)) = page.get_mut("Resources") else {
                panic!("resources");
            };
            let Some(PdfValue::Dictionary(names)) = resources.get_mut("XObject") else {
                panic!("names");
            };
            names.insert("Outer".into(), PdfValue::Reference(ObjectRef::new(8, 0)));
            let entry = |name: &str, number| {
                let entry = PdfValue::Reference(ObjectRef::new(number, 0));
                PdfValue::Dictionary([(name.to_string(), entry)].into())
            };
            resources.insert("Pattern".into(), entry("P", 7));
            if let Some(PdfValue::Dictionary(fonts)) = resources.get_mut("Font") {
                fonts.insert("F2".into(), PdfValue::Reference(ObjectRef::new(11, 0)));
            }
            // The document has to lead to them.
            let others = [7, 8, 9].map(|number| PdfValue::Reference(ObjectRef::new(number, 0)));
            page.insert("Others".into(), PdfValue::Array(others.into()));
        }
        let original = serialize_pdf(&parsed.file);
        let mut document = PdfDocument::open(&original).expect("opens");
        let before = document.save().expect("saves");
        let error = document
            .apply_redactions(sanitizing(vec![]))
            .expect_err(expected);
        assert!(matches!(error, PdfError::Unsupported(_)), "{error}");
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(document.save().expect("saves"), before);
    }
}

// The check of the output.

fn apply_with(
    original: &[u8],
    targets: Vec<RedactionTarget>,
    fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
) -> PdfResult<ApplyReport> {
    let mut document = parse_pdf(original).expect("opens");
    let sizes: Vec<_> = document.pages.iter().map(|p| p.page_box.size()).collect();
    let plan = normalize_plan(sanitizing(targets), &sizes).expect("a plan");
    let before = serialize_pdf(&document.file);
    let outcome = apply_with_fault(&mut document.file, &mut document.pages, &plan, &plan, fault);
    if outcome.is_err() {
        assert_eq!(serialize_pdf(&document.file), before);
    }
    outcome
}

fn assert_noticed(
    name: &str,
    targets: Vec<RedactionTarget>,
    expected: &str,
    fault: impl FnOnce(&mut PdfFile, &mut [PageInfo]),
) {
    let original = fixture(name);
    apply_with(&original, targets.clone(), |_, _| {}).expect("passes without the fault");
    let error = apply_with(&original, targets, fault).expect_err("the fault must be noticed");
    let PdfError::VerificationFailed { check, .. } = &error else {
        panic!("not a failed verification: {error}");
    };
    assert_eq!(*check, expected, "{error}");
    assert!(!error.to_string().contains("Harbor"));
}

/// Puts `content` in front of what a stream has.
fn prepend(file: &mut PdfFile, stream: ObjectRef, content: &str) {
    let Ok(PdfObject::Stream(stream)) = file.get_object_mut(stream) else {
        panic!("not a stream");
    };
    let old = decode_stream(stream).expect("decodes");
    stream.data = [content.as_bytes(), &old].concat().into();
    stream.dict.remove("Filter");
}

#[test]
fn a_hidden_layer_that_was_left_is_noticed() {
    let word = "BT /F1 20 Tf 40 200 Td (Harbor) Tj ET ";
    // On page 4 of this fixture the layer paints a triangle, and on page 1 a
    // rule at the end.
    let triangle = "40 200 m 100 200 l 100 210 l h f ";
    for targets in [vec![], over_dock(5)] {
        let on_page = |page: usize, content: &'static str| {
            move |file: &mut PdfFile, pages: &mut [PageInfo]| {
                prepend(file, pages[page].content_refs[0], content);
            }
        };
        assert_noticed(
            "layers-divided.pdf",
            targets.clone(),
            "ledger",
            on_page(0, word),
        );
        assert_noticed(
            "layers-divided.pdf",
            targets.clone(),
            "layers",
            on_page(4, triangle),
        );
        // An image that the page shows elsewhere as well.
        let image = "q 60 0 0 15 40 200 cm /Im Do Q ";
        assert_noticed(
            "layers-drawn.pdf",
            targets.clone(),
            "layers",
            on_page(7, image),
        );

        // In a Form, in a pattern, in a mask and in an appearance.
        let in_stream = |number: u32, content: &'static str| {
            move |file: &mut PdfFile, _: &mut [PageInfo]| {
                prepend(file, ObjectRef::new(number, 0), content);
            }
        };
        assert_noticed(
            "layers-drawn.pdf",
            targets.clone(),
            "ledger",
            in_stream(30, word),
        );
        for number in [39, 40, 42] {
            let marked = "/OC /Off BDC 240 40 40 40 re f EMC ";
            let fault = in_stream(number, marked);
            assert_noticed("layers-drawn.pdf", targets.clone(), "layers", fault);
        }

        // What only a layer drew, with a name that nothing uses.
        let original = parse_pdf(&fixture("layers-listed.pdf")).expect("opens");
        for number in [50, 54, 56, 58] {
            let at = ObjectRef::new(number, 0);
            let object = original.file.get_object(at).expect("is there").clone();
            let fault = move |file: &mut PdfFile, pages: &mut [PageInfo]| {
                file.insert_object(at, object);
                let page = file.get_object_mut(pages[2].page_ref);
                let Ok(PdfObject::Value(PdfValue::Dictionary(page))) = page else {
                    panic!("a page");
                };
                page.insert("Old".into(), PdfValue::Reference(at));
            };
            assert_noticed("layers-listed.pdf", targets.clone(), "layers", fault);
        }

        // Whatever still names a layer would be shown now.
        assert_noticed("layers-drawn.pdf", targets.clone(), "layers", |file, _| {
            let Ok(PdfObject::Stream(form)) = file.get_object_mut(ObjectRef::new(30, 0)) else {
                panic!("not a stream");
            };
            let layer = PdfValue::Reference(ObjectRef::new(20, 0));
            form.dict.insert("OC".into(), layer);
        });
    }
}
