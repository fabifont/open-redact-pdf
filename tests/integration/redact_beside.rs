//! What no target touches stays as it is: layers, stamps, masks, other pages,
//! and Forms with marks. Fixtures come from `tests/fixtures/specs/beside.mjs`.

mod common;

use common::{assert_absent_from_bytes, fixture, rect};
use open_redact_pdf::{ApplyReport, PdfDocument, RedactionPlan, RedactionTarget};
use pdf_content::{Operation, parse_content_stream, parse_page_contents};
use pdf_objects::{
    ObjectRef, ParsedDocument, PdfDictionary, PdfObject, PdfValue, decode_stream, parse_pdf,
};
use pdf_targets::UnsupportedImageFallback;

fn plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        ..RedactionPlan::default()
    }
}

/// "Nora" begins at 80.02 and is 43.34 wide.
fn over_name() -> RedactionTarget {
    rect(0, 80.5, 240.0, 42.0, 14.0)
}

fn apply(name: &str, plan: RedactionPlan) -> (ApplyReport, ParsedDocument, Vec<u8>) {
    let mut document = PdfDocument::open(&fixture(name)).expect("opens");
    let applied = document.apply_redactions(plan);
    let report = applied.unwrap_or_else(|error| panic!("{name}: {error}"));
    let saved = document.save().expect("saves");
    (report, parse_pdf(&saved).expect("opens again"), saved)
}

fn dictionary(document: &ParsedDocument, number: u32) -> &PdfDictionary {
    match &document.file.objects[&ObjectRef::new(number, 0)] {
        PdfObject::Value(PdfValue::Dictionary(entries)) => entries,
        PdfObject::Stream(stream) => &stream.dict,
        other => panic!("object {number} is {other:?}"),
    }
}

fn content_of(document: &ParsedDocument, number: u32) -> Vec<Operation> {
    let object = &document.file.objects[&ObjectRef::new(number, 0)];
    let PdfObject::Stream(stream) = object else {
        panic!("object {number} is no stream");
    };
    let content = parse_content_stream(&decode_stream(stream).unwrap());
    content.unwrap().operations
}

fn page_content(document: &ParsedDocument, page: usize) -> Vec<Operation> {
    let content = parse_page_contents(&document.file, &document.pages[page]);
    content.unwrap().operations
}

/// What `name` stands for in the resources of a page.
fn resource<'a>(
    document: &'a ParsedDocument,
    page: usize,
    category: &str,
    name: &str,
) -> &'a PdfValue {
    let entries = &document.pages[page].resources[category];
    &document.file.resolve_dict(entries).unwrap()[name]
}

fn reference(number: u32) -> PdfValue {
    PdfValue::Reference(ObjectRef::new(number, 0))
}

/// The group of the soft mask that the graphics state `name` sets.
fn group(document: &ParsedDocument, page: usize, name: &str) -> PdfValue {
    let state = resource(document, page, "ExtGState", name);
    let state = document.file.resolve_dict(state).unwrap();
    let mask = document.file.resolve_dict(&state["SMask"]).unwrap();
    mask["G"].clone()
}

fn layer_marks(operations: &[Operation]) -> Vec<&[PdfValue]> {
    let marks = operations.iter().filter(|mark| mark.operator == "BDC");
    marks.map(|mark| mark.operands.as_slice()).collect()
}

/// The name of a layer is what a reader switches it by and no text of the
/// page. With anything else in its place the content is in no layer.
#[test]
fn a_layer_named_like_the_removed_word_keeps_its_content() {
    let in_layer = [
        PdfValue::Name("OC".to_string()),
        PdfValue::Name("L0".to_string()),
    ];
    // With the squares of the layer beside the target, and with each under it.
    let first = rect(0, 210.0, 170.0, 10.0, 10.0);
    let second = rect(0, 310.0, 170.0, 10.0, 10.0);
    for more in [vec![], vec![first], vec![second]] {
        let targets = [vec![over_name()], more].concat();
        let (report, document, _) = apply("layers-named-like-text.pdf", plan(targets));
        let [warning] = &report.warnings[..] else {
            panic!("{:?}", report.warnings);
        };
        assert!(warning.contains("names of layers"), "{warning}");
        assert_eq!(layer_marks(&page_content(&document, 0)), [&in_layer[..]]);
        assert_eq!(
            resource(&document, 0, "Properties", "L0"),
            &reference(10),
            "the page still names its layer"
        );
        // The Form, or its redacted copy.
        let forms = page_content(&document, 0);
        let drawn = forms.iter().find(|entry| entry.operator == "Do").unwrap();
        let name = drawn.operands[0].as_name().unwrap();
        let PdfValue::Reference(form) = resource(&document, 0, "XObject", name) else {
            panic!("{name} is no reference");
        };
        let marks = content_of(&document, form.object_number);
        assert_eq!(layer_marks(&marks), [&in_layer[..]]);
        assert_eq!(dictionary(&document, 10)["Type"].as_name(), Some("OCG"));
    }
}

const PHOTO: u32 = 10;
const CELL: u32 = 11;
const GROUP: u32 = 13;

/// A pattern, a mask or an image under a target goes from the page's own
/// content. The stamps, the mask and the second page that are drawn with it by
/// the same name go on being drawn with it, and the report says that the
/// original stays.
#[test]
fn what_other_content_draws_by_a_name_of_the_page_stays() {
    for (x, said) in [
        (60.0, "tiling pattern: a picture in it"),
        (180.0, "soft mask: a picture in it"),
        (300.0, "original image object"),
    ] {
        let whole = rect(0, x - 1.0, 159.0, 62.0, 42.0);
        let (report, document, _) = apply("borrowed-paint.pdf", plan(vec![whole]));
        let stays = "remains referenced by content that was not redacted";
        let told = report.warnings.iter().filter(|text| text.contains(stays));
        let told: Vec<_> = told.collect();
        assert!(told.len() == 1 && told[0].contains(said), "{x}: {told:?}");
        for page in 0..2 {
            assert_eq!(resource(&document, page, "Pattern", "P1"), &reference(CELL));
            assert_eq!(
                resource(&document, page, "XObject", "Im1"),
                &reference(PHOTO)
            );
            assert_eq!(group(&document, page, "G1"), reference(GROUP));
        }
        assert_eq!(document.pages[0].annotation_refs.len(), 3);
    }
}

/// In part, the page draws a masked copy by a name of its own.
#[test]
fn a_masked_copy_does_not_take_a_name_that_a_stamp_uses() {
    let part = || plan(vec![rect(0, 305.0, 165.0, 20.0, 20.0)]);
    for (name, stamp) in [("borrowed-paint.pdf", 16), ("borrowed-by-glyphs.pdf", 12)] {
        let (report, document, _) = apply(name, part());
        assert_eq!(report.image_draws_masked, 1, "{name}");
        assert!(report.warnings[0].contains("original image object"));
        assert_eq!(
            resource(&document, 0, "XObject", "Im1"),
            &reference(PHOTO),
            "{name}"
        );
        let content = page_content(&document, 0);
        let draws = content.iter().filter(|entry| entry.operator == "Do");
        let names: Vec<_> = draws.map(|entry| entry.operands[0].as_name()).collect();
        assert_eq!(names, [Some("Im1-1")], "{name}");
        let drawn = content_of(&document, stamp);
        assert!(drawn.iter().any(|entry| entry.operator == "Do"));
    }
}

/// The mask cannot let nothing through on the page and stay a mask for the
/// stamp, so the option that lets go of pictures does not help.
#[test]
fn a_mask_that_a_stamp_borrows_is_refused_when_it_would_have_to_change() {
    let part = rect(0, 185.0, 165.0, 20.0, 20.0);
    let refused = |fallback| {
        let mut document = PdfDocument::open(&fixture("borrowed-paint.pdf")).unwrap();
        let plan = RedactionPlan {
            unsupported_image_fallback: Some(fallback),
            ..plan(vec![part.clone()])
        };
        let error = document.apply_redactions(plan).expect_err("a refusal");
        error.to_string()
    };
    let error = refused(UnsupportedImageFallback::Error);
    assert!(error.contains("set unsupportedImageFallback"), "{error}");
    let error = refused(UnsupportedImageFallback::Remove);
    assert!(error.contains("move the target off the picture"), "{error}");
}

/// Metadata, attached files and destinations can be named in the resources of
/// a page. That they go is what the option is for, and no loss of the page.
#[test]
fn each_option_that_strips_something_accepts_a_page_that_names_it() {
    let options: [fn(&mut RedactionPlan); 4] = [
        |plan| plan.strip_metadata = Some(true),
        |plan| plan.strip_attachments = Some(true),
        |plan| plan.strip_navigation = Some(true),
        |plan| {
            plan.strip_metadata = Some(true);
            plan.strip_attachments = Some(true);
            plan.strip_navigation = Some(true);
        },
    ];
    for (index, set) in options.into_iter().enumerate() {
        for targets in [vec![], vec![over_name()]] {
            let mut plan = plan(targets.clone());
            set(&mut plan);
            let (_, document, saved) = apply("strip-everything.pdf", plan);
            let has = |word: &str| {
                let found = saved.windows(word.len());
                found.into_iter().any(|part| part == word.as_bytes())
            };
            let is_stripped = |option: usize| index == option || index == 3;
            assert_eq!(has("/Metadata"), !is_stripped(0), "{index}");
            assert_eq!(has("/Filespec"), !is_stripped(1), "{index}");
            assert_eq!(has("/Outlines"), !is_stripped(2), "{index}");
            for page in &document.pages {
                let fonts = document.file.resolve_dict(&page.resources["Font"]);
                assert!(fonts.unwrap().contains_key("F1"));
                let states = document.file.resolve_dict(&page.resources["ExtGState"]);
                let states = states.unwrap();
                assert!(states["G0"].as_dictionary().unwrap().contains_key("CA"));
            }
            if !targets.is_empty() {
                assert_absent_from_bytes(&saved, "Nora");
            }
        }
    }
}

/// The page's own mark is cleaned, however deep it says the name. A Form that
/// no target touches is not the apply's to change: a warning says what is in
/// it.
#[test]
fn a_mark_in_a_form_beside_the_target_is_told_and_not_changed() {
    let (report, document, _) = apply("marks-in-forms.pdf", plan(vec![over_name()]));
    let told = "page 0: removed text is still said by the description or a property of marked \
                content in a Form XObject that no target touches";
    assert!(
        report.warnings.iter().any(|warning| warning == told),
        "{:?}",
        report.warnings
    );
    assert!(!report.warnings.iter().any(|text| text.contains("Nora")));
    let original = parse_pdf(&fixture("marks-in-forms.pdf")).unwrap();
    assert_eq!(content_of(&document, 10), content_of(&original, 10));
    let page = page_content(&document, 0);
    let [[_, PdfValue::Dictionary(list)]] = layer_marks(&page)[..] else {
        panic!("the page has one mark with a list");
    };
    assert_eq!(list.keys().collect::<Vec<_>>(), ["Lang"]);
}

/// A program can name a widget in the catalog under a key of its own.
#[test]
fn a_widget_that_the_catalog_names_is_an_annotation() {
    let widget = "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [80 240 100 250] >>";
    let objects = |entries: &str| {
        let content = "BT /F1 20 Tf 80 240 Td (Nora) Tj ET";
        common::numbered_pdf(&[
            (1, format!("<< /Type /Catalog /Pages 2 0 R {entries} >>")),
            (2, "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string()),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
                 /Annots [6 0 R] /Resources << /Font << /F1 5 0 R >> >> >>"
                    .to_string(),
            ),
            (4, common::stream_body("", content)),
            (
                5,
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            ),
            (6, widget.to_string()),
        ])
    };
    for entries in ["", "/MyProgram.Field 6 0 R"] {
        let mut document = PdfDocument::open(&objects(entries)).unwrap();
        let report = document.apply_redactions(plan(vec![over_name()]));
        let report = report.unwrap_or_else(|error| panic!("{entries}: {error}"));
        assert_eq!(report.annotations_removed, 1, "{entries}");
    }
}

const OVER: &str = "lies under a redaction target and is not removed from the file; nothing that a \
                    target touches is painted through the mask";

fn has_object(document: &ParsedDocument, number: u32) -> bool {
    let objects = &document.file.objects;
    objects.contains_key(&ObjectRef::new(number, 0))
}

/// The word lies over a part of a masked drawing where nothing is painted. The
/// mask shows nothing there, so the Form keeps it, whatever the plan says of
/// pictures.
#[test]
fn a_masked_drawing_with_nothing_under_the_target_stays() {
    use UnsupportedImageFallback::{Error, Remove};
    let original = parse_pdf(&fixture("masked-drawings.pdf")).unwrap();
    for (page, fallback) in [(0, Error), (0, Remove), (1, Error), (1, Remove)] {
        let plan = RedactionPlan {
            unsupported_image_fallback: Some(fallback),
            ..plan(vec![rect(page, 80.5, 240.0, 42.0, 14.0)])
        };
        let (report, document, _) = apply("masked-drawings.pdf", plan);
        let [warning] = &report.warnings[..] else {
            panic!("{page}: {:?}", report.warnings);
        };
        assert!(warning.contains(OVER), "{warning}");
        assert_eq!(report.text_glyphs_removed, 4);
        assert_eq!(
            document.pages[page].resources["XObject"],
            original.pages[page].resources["XObject"]
        );
        for number in 10..21 {
            assert_eq!(
                document.file.objects.get(&ObjectRef::new(number, 0)),
                original.file.objects.get(&ObjectRef::new(number, 0)),
                "{page}: {number}"
            );
        }
    }
}

/// Where something is painted through the mask under the target, the picture
/// was to be seen there: it is refused, or goes.
#[test]
fn a_mask_that_shows_a_picture_under_the_target_does_not_stay() {
    let plan = |fallback| RedactionPlan {
        unsupported_image_fallback: Some(fallback),
        ..plan(vec![rect(2, 80.0, 65.0, 42.0, 14.0)])
    };
    let mut document = PdfDocument::open(&fixture("masked-drawings.pdf")).unwrap();
    let error = document.apply_redactions(plan(UnsupportedImageFallback::Error));
    let error = error.expect_err("a refusal").to_string();
    assert!(error.contains("a picture in the soft mask"), "{error}");
    let plan = plan(UnsupportedImageFallback::Remove);
    let (report, document, _) = apply("masked-drawings.pdf", plan);
    assert!(report.warnings.join(" ").contains("is not shown any more"));
    assert!(!has_object(&document, 19) && !has_object(&document, 20));
}

/// One page with a font, a Form /X1 and what else is in `more`.
fn page_with(entries: &str, content: &str, more: &[(u32, String)]) -> Vec<u8> {
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R {entries} >>"
    );
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let mut objects = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
        (2, "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string()),
        (3, page),
        (4, common::stream_body("", content)),
        (5, font.to_string()),
    ];
    objects.extend_from_slice(more);
    common::numbered_pdf(&objects)
}

const NORA: &str = "BT /F1 20 Tf 80 240 Td (Nora) Tj ET\n";
const FORM: &str = "/Type /XObject /Subtype /Form /BBox [0 0 400 300]";
const PHOTO_ENTRIES: &str = "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
                             /ColorSpace /DeviceGray";

/// A list written in the content is no layer, whatever it calls itself.
#[test]
fn a_mark_that_calls_itself_a_layer_loses_its_replacement_text() {
    let plan = plan(vec![over_name()]);
    let (report, document, saved) = apply("mark-like-a-layer.pdf", plan);
    assert_eq!(report.warnings, Vec::<String>::new());
    assert_absent_from_bytes(&saved, "Nora");
    let page = page_content(&document, 0);
    let [[_, PdfValue::Dictionary(list)]] = layer_marks(&page)[..] else {
        panic!("the page has one mark with a list");
    };
    assert!(!list.contains_key("ActualText"));
}

/// The page and its Form each call a list of their own /MC0. Both lose content
/// and so both lists go: that the Form used the name before it was cleaned does
/// not count.
#[test]
fn two_lists_of_the_same_name_both_go() {
    let form = format!(
        "{FORM} /Resources << /Font << /F1 5 0 R >> /Properties << /MC0 << /Alt (Otto) >> >> >>"
    );
    let original = page_with(
        "/Resources << /XObject << /X1 6 0 R >> /Properties << /MC0 << /Alt (Vera) >> >> >>",
        "/Figure /MC0 BDC /X1 Do EMC",
        &[(
            6,
            common::stream_body(&form, &format!("/Span /MC0 BDC {NORA} EMC")),
        )],
    );
    let mut document = PdfDocument::open(&original).unwrap();
    let report = document.apply_redactions(plan(vec![over_name()])).unwrap();
    assert_eq!(report.warnings, Vec::<String>::new());
    let saved = document.save().unwrap();
    assert_absent_from_bytes(&saved, "Vera");
    assert_absent_from_bytes(&saved, "Otto");
}

/// The report does not say that a word cannot be seen which can.
#[test]
fn a_pattern_painted_beside_the_target_is_told_of_as_it_is() {
    let cell = "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 200 100] /XStep 200 \
                /YStep 100 /Resources << /Font << /F1 5 0 R >> >>";
    let original = page_with(
        "/Resources << /Font << /F1 5 0 R >> /Pattern << /P1 6 0 R >> >>",
        &format!("{NORA}/Pattern cs /P1 scn 200 0 200 100 re f"),
        &[(
            6,
            common::stream_body(cell, "BT /F1 9 Tf 9 9 Td (Nora) Tj ET"),
        )],
    );
    let mut document = PdfDocument::open(&original).unwrap();
    let report = document.apply_redactions(plan(vec![over_name()])).unwrap();
    let [warning] = &report.warnings[..] else {
        panic!("{:?}", report.warnings);
    };
    assert!(
        warning.ends_with("may be seen beside the targets"),
        "{warning}"
    );
}

/// A stamp that cannot be read may draw anything by a name of the page.
#[test]
fn an_original_kept_for_a_stamp_that_cannot_be_read_is_explained() {
    let stamp = "<< /Type /Annot /Subtype /Stamp /Rect [9 9 20 20] /AP << /N 8 0 R >> >>";
    let entries = "/Annots [7 0 R] /Resources << /Font << /F1 5 0 R >> /XObject << /Im 6 0 R >> >>";
    let explained = "could not be read, so an original that they may use by its name was kept";
    for (filter, is_read) in [("", true), ("/Filter /NoSuchFilter", false)] {
        let original = page_with(
            entries,
            "q 60 0 0 40 200 100 cm /Im Do Q",
            &[
                (6, common::stream_body(PHOTO_ENTRIES, "0")),
                (7, stamp.to_string()),
                (
                    8,
                    common::stream_body(&format!("{FORM} {filter}"), "0 0 9 9 re f"),
                ),
            ],
        );
        let mut document = PdfDocument::open(&original).unwrap();
        let whole = rect(0, 199.0, 99.0, 62.0, 42.0);
        let report = document.apply_redactions(plan(vec![whole])).unwrap();
        let said = report.warnings.join(" ");
        assert_eq!(said.contains(explained), !is_read, "{said}");
        let saved = parse_pdf(&document.save().unwrap()).unwrap();
        assert_eq!(has_object(&saved, 6), !is_read, "{filter}");
    }
}
