//! Redaction coverage: text outside the glyphs of a page.
//! Fixtures come from `tests/fixtures/specs/other_text.mjs`.

mod common;

use common::{assert_absent_from_bytes, assert_redacted, fixture, rect};
use open_redact_pdf::{ApplyReport, PdfDocument, RedactionPlan, RedactionTarget};
use pdf_objects::{ObjectRef, ParsedDocument, PdfDictionary, PdfObject, PdfValue, parse_pdf};

/// A box over the name of the line at `y`. "Pay " ends at 80.02 and the
/// widest name, Nora, is 43.34 wide; nothing else is on the line.
fn over_name(page_index: usize, y: f64) -> RedactionTarget {
    rect(page_index, 80.5, y, 42.0, 14.0)
}

fn plan(targets: Vec<RedactionTarget>) -> RedactionPlan {
    RedactionPlan {
        targets,
        ..RedactionPlan::default()
    }
}

fn apply(original: &[u8], plan: RedactionPlan) -> (ApplyReport, Vec<u8>) {
    let mut document = PdfDocument::open(original).unwrap();
    let report = document.apply_redactions(plan).expect("the plan applies");
    (report, document.save().unwrap())
}

fn refusal(original: &[u8], plan: RedactionPlan) -> String {
    let mut document = PdfDocument::open(original).unwrap();
    let error = document.apply_redactions(plan).expect_err("a refusal");
    error.to_string()
}

fn dictionary(parsed: &ParsedDocument, number: u32) -> PdfDictionary {
    match &parsed.file.objects[&ObjectRef::new(number, 0)] {
        PdfObject::Value(PdfValue::Dictionary(entries)) => entries.clone(),
        PdfObject::Stream(stream) => stream.dict.clone(),
        other => panic!("object {number} is {other:?}"),
    }
}

fn has_object(parsed: &ParsedDocument, number: u32) -> bool {
    let object_ref = ObjectRef::new(number, 0);
    parsed.file.objects.contains_key(&object_ref)
}

fn text(value: Option<&PdfValue>) -> Option<String> {
    match value {
        Some(PdfValue::String(string)) => Some(string.to_lossy_string()),
        _ => None,
    }
}

fn page_operations(parsed: &ParsedDocument) -> Vec<pdf_content::Operation> {
    let page = &parsed.pages[0];
    let content = pdf_content::parse_page_contents(&parsed.file, page);
    content.unwrap().operations
}

/// The property list of each `BDC` of the first page.
fn property_lists(saved: &[u8]) -> Vec<PdfValue> {
    page_operations(&parse_pdf(saved).unwrap())
        .into_iter()
        .filter(|operation| operation.operator == "BDC")
        .map(|operation| operation.operands[1].clone())
        .collect()
}

fn keys(list: &PdfValue) -> Vec<&str> {
    let entries = list.as_dictionary().expect("an inline list");
    entries.keys().map(String::as_str).collect()
}

// --- navigation ---------------------------------------------------------

#[test]
fn navigation_that_quotes_a_removed_name_gives_a_warning_without_the_name() {
    let original = fixture("navigation-text.pdf");
    let (report, _) = apply(&original, plan(vec![over_name(0, 240.0)]));
    let [warning] = report.warnings.as_slice() else {
        panic!("one warning, not {:?}", report.warnings);
    };
    for kind in ["outline titles", "destination names", "page labels"] {
        assert!(warning.contains(kind), "{warning}");
    }
    assert!(!warning.to_lowercase().contains("nora"));

    // "Otto" is in a destination name only.
    let (report, _) = apply(&original, plan(vec![over_name(1, 240.0)]));
    assert!(report.warnings[0].contains("destination names"));
    assert!(!report.warnings[0].contains("outline titles"));

    let (report, _) = apply(&original, plan(vec![rect(0, 40.0, 240.0, 34.0, 14.0)]));
    assert!(report.warnings.is_empty(), "nothing quotes \"Pay\"");
}

#[test]
fn strip_navigation_removes_the_names_and_keeps_the_links() {
    let original = fixture("navigation-text.pdf");
    let redacted = assert_redacted(
        &original,
        RedactionPlan {
            strip_navigation: Some(true),
            ..plan(vec![over_name(0, 240.0)])
        },
        "Nora",
        &["Otto"],
    );
    assert!(redacted.report.warnings.is_empty());
    let parsed = parse_pdf(&redacted.saved).unwrap();
    let catalog = dictionary(&parsed, 1);
    let left: Vec<_> = catalog.keys().map(String::as_str).collect();
    assert_eq!(left, ["OpenAction", "Pages", "Type"]);
    for number in 20..=25 {
        assert!(!has_object(&parsed, number), "object {number}");
    }

    let destination = |page: u32, top: i64| {
        PdfValue::Array(vec![
            PdfValue::Reference(ObjectRef::new(page, 0)),
            PdfValue::Name("XYZ".into()),
            PdfValue::Integer(0),
            PdfValue::Integer(top),
            PdfValue::Null,
        ])
    };
    let action =
        |entries: &PdfDictionary, key: &str| entries[key].as_dictionary().unwrap()["D"].clone();
    assert_eq!(action(&catalog, "OpenAction"), destination(3, 260));
    assert_eq!(dictionary(&parsed, 30)["Dest"], destination(3, 260));
    assert_eq!(action(&dictionary(&parsed, 31), "A"), destination(6, 300));
}

#[test]
fn strip_navigation_works_without_a_target() {
    let original = fixture("navigation-text.pdf");
    let stripping = RedactionPlan {
        strip_navigation: Some(true),
        ..plan(vec![])
    };
    let (_, saved) = apply(&original, stripping);
    let parsed = parse_pdf(&saved).unwrap();
    assert!(!dictionary(&parsed, 1).contains_key("Outlines"));
}

// --- attachments and metadata -------------------------------------------

#[test]
fn stripping_attachments_leaves_destinations_and_shared_files() {
    let original = fixture("attached-files.pdf");
    let stripping = RedactionPlan {
        strip_attachments: Some(true),
        ..plan(vec![over_name(0, 240.0)])
    };
    let (_, saved) = apply(&original, stripping);
    let parsed = parse_pdf(&saved).unwrap();
    let catalog = dictionary(&parsed, 1);
    assert!(!catalog.contains_key("AF"));
    let names: Vec<_> = catalog["Names"].as_dictionary().unwrap().keys().collect();
    assert_eq!(names, ["Dests"]);
    assert!(!dictionary(&parsed, 3).contains_key("AF"));
    for number in [20, 21, 22, 25, 26, 27] {
        assert!(!has_object(&parsed, number), "object {number}");
    }
    assert!(has_object(&parsed, 24), "page 2 still attaches this file");
}

#[test]
fn stripping_metadata_reaches_the_metadata_of_a_page() {
    let mut parsed = parse_pdf(&fixture("page-extras.pdf")).unwrap();
    let page_ref = parsed.pages[0].page_ref;
    let xmp = parsed.file.allocate_object_ref();
    let stream = pdf_objects::PdfStream {
        dict: [("Type", "Metadata"), ("Subtype", "XML")]
            .map(|(key, name)| (key.to_string(), PdfValue::Name(name.into())))
            .into(),
        data: b"<dc:title>Pay Nora</dc:title>".to_vec(),
    };
    parsed.file.insert_object(xmp, PdfObject::Stream(stream));
    if let Ok(PdfObject::Value(PdfValue::Dictionary(page))) = parsed.file.get_object_mut(page_ref) {
        page.insert("Metadata".into(), PdfValue::Reference(xmp));
    }
    let original = pdf_objects::serialize_pdf(&parsed.file);
    let stripping = RedactionPlan {
        strip_metadata: Some(true),
        ..plan(vec![])
    };
    let (_, saved) = apply(&original, stripping);
    let parsed = parse_pdf(&saved).unwrap();
    assert!(!dictionary(&parsed, 3).contains_key("Metadata"));
    assert!(!has_object(&parsed, xmp.object_number));
}
