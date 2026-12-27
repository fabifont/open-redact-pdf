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

// --- marked content -----------------------------------------------------

#[test]
fn a_removed_name_leaves_the_property_list_around_it() {
    let original = fixture("replacement-text.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![over_name(0, 240.0)]),
        "Nora",
        &["Otto", "Ivan", "Vera", "Emil"],
    );
    let lists = property_lists(&redacted.saved);
    assert_eq!(keys(&lists[0]), ["Lang"]);
    // The next one covers nothing that went.
    assert_eq!(keys(&lists[1]), ["ActualText"]);
    assert_eq!(lists[2], PdfValue::Name("P0".into()));
}

#[test]
fn a_named_property_list_goes_with_the_text_it_repeats() {
    let original = fixture("replacement-text.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![over_name(0, 160.0)]),
        "Ivan",
        &["Nora", "Otto", "Vera", "Emil"],
    );
    let parsed = parse_pdf(&redacted.saved).unwrap();
    assert!(!has_object(&parsed, 10), "the list was an object");
    let lists = parsed.pages[0].resources["Properties"].as_dictionary();
    let names: Vec<_> = lists.unwrap().keys().cloned().collect();
    assert_eq!(names, ["P1", "P2"]);
    assert_eq!(keys(&property_lists(&redacted.saved)[2]), ["Lang"]);
}

#[test]
fn marked_content_around_a_form_covers_what_the_form_draws() {
    let original = fixture("replacement-text.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![over_name(0, 120.0)]),
        "Vera",
        &["Nora", "Otto", "Ivan", "Emil"],
    );
    let lists = property_lists(&redacted.saved);
    assert!(keys(&lists[3]).is_empty(), "/Alt of the outer mark");
    // A list in a content stream cannot hold the reference the named one did.
    assert!(keys(&lists[4]).is_empty(), "/ActualText of the inner mark");
}

#[test]
fn marked_content_around_a_removed_drawing_loses_its_description() {
    let original = fixture("replacement-text.pdf");
    let (_, saved) = apply(&original, plan(vec![rect(0, 195.0, 75.0, 30.0, 30.0)]));
    let lists = property_lists(&saved);
    assert!(keys(&lists[5]).is_empty());
    assert_eq!(keys(&lists[3]), ["Alt"], "the figure above is untouched");
}

#[test]
fn marked_content_around_a_partly_covered_image_loses_its_description() {
    let original = fixture("replacement-text.pdf");
    let (report, saved) = apply(&original, plan(vec![rect(0, 300.0, 80.0, 10.0, 10.0)]));
    assert_eq!(report.image_draws_masked, 1);
    let lists = property_lists(&saved);
    assert!(keys(&lists[6]).is_empty());
    assert_eq!(keys(&lists[5]), ["Alt"]);
}

#[test]
fn a_second_apply_does_not_bring_a_named_list_back() {
    let mut document = PdfDocument::open(&fixture("replacement-text.pdf")).unwrap();
    for y in [160.0, 240.0] {
        document
            .apply_redactions(plan(vec![over_name(0, y)]))
            .unwrap();
    }
    let saved = document.save().unwrap();
    assert_absent_from_bytes(&saved, "Ivan");
    assert_absent_from_bytes(&saved, "Nora");
}

// --- structure tree -----------------------------------------------------

#[test]
fn the_element_of_a_removed_name_and_its_ancestors_lose_their_text() {
    let original = fixture("structure-text.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![over_name(0, 240.0)]),
        "Nora",
        &["Otto", "Ivan", "Vera"],
    );
    let parsed = parse_pdf(&redacted.saved).unwrap();
    let (section, span) = (dictionary(&parsed, 21), dictionary(&parsed, 24));
    assert!(!section.contains_key("Alt"), "it stood for the name too");
    assert!(!section.contains_key("T"), "a title that quotes the name");
    assert_eq!(text(span.get("T")).as_deref(), Some("Recipient"));
    assert_eq!(span["K"], PdfValue::Integer(0), "the element still exists");
    // The section beside it is as it was.
    assert_same_elements(&original, &redacted.saved, &[22, 23, 25, 26, 27]);
    assert!(redacted.report.warnings.is_empty());
}

#[test]
fn a_mark_of_a_form_leads_to_its_element_and_to_the_redacted_copy() {
    let original = fixture("structure-text.pdf");
    let redacted = assert_redacted(
        &original,
        plan(vec![over_name(0, 160.0)]),
        "Ivan",
        &["Nora", "Otto", "Vera"],
    );
    let parsed = parse_pdf(&redacted.saved).unwrap();
    assert!(!has_object(&parsed, 12), "the original Form is gone");
    let xobjects = parsed.pages[0].resources["XObject"].as_dictionary();
    let mark = dictionary(&parsed, 26)["K"]
        .as_dictionary()
        .unwrap()
        .clone();
    assert_eq!(mark["Stm"], xobjects.unwrap()["X1"]);
    assert!(redacted.report.warnings.is_empty());
}

#[test]
fn an_element_that_only_the_parent_tree_knows_is_cleaned() {
    assert_redacted(
        &fixture("structure-text.pdf"),
        plan(vec![over_name(0, 120.0)]),
        "Vera",
        &["Nora", "Otto", "Ivan"],
    );
}

#[test]
fn a_mark_without_an_element_anywhere_costs_every_replacement_text() {
    // The parent tree has no entry for the page, and no element names the
    // last mark.
    let original = replaced("structure-text.pdf", "/Nums [0 [", "/Nums [7 [");
    let (report, saved) = apply(&original, plan(vec![over_name(0, 120.0)]));
    assert_absent_from_bytes(&saved, "Vera");
    let parsed = parse_pdf(&saved).unwrap();
    assert!(!dictionary(&parsed, 25).contains_key("ActualText"));
    let warning = &report.warnings[0];
    assert!(warning.contains("structure tree"), "{warning}");
    assert!(!warning.contains("Vera"));
}

#[test]
fn a_page_the_apply_does_not_change_keeps_its_replacement_text() {
    let original = fixture("structure-text.pdf");
    let (_, saved) = apply(&original, plan(vec![rect(0, 300.0, 20.0, 10.0, 10.0)]));
    assert_same_elements(&original, &saved, &[21, 22, 23, 24, 25, 26, 27]);
}

/// Every entry but the `/Stm` of object 26, which has to name the copy of
/// the Form that the box of the Form had rewritten.
fn assert_same_elements(original: &[u8], saved: &[u8], numbers: &[u32]) {
    let elements = |bytes: &[u8]| -> Vec<PdfDictionary> {
        let parsed = parse_pdf(bytes).unwrap();
        let element = |number: &u32| {
            let mut element = dictionary(&parsed, *number);
            if let Some(PdfValue::Dictionary(mark)) = element.get_mut("K") {
                mark.remove("Stm");
            }
            element
        };
        numbers.iter().map(element).collect()
    };
    assert_eq!(elements(saved), elements(original));
}

/// The fixture with `from`, which it holds once, replaced by text of the
/// same length, so that the offsets still hold.
fn replaced(name: &str, from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut bytes = fixture(name);
    let places: Vec<usize> = (0..bytes.len() - from.len())
        .filter(|start| bytes[*start..].starts_with(from.as_bytes()))
        .collect();
    assert_eq!(places.len(), 1, "{from:?} in {name}");
    bytes[places[0]..places[0] + to.len()].copy_from_slice(to.as_bytes());
    bytes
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

// --- the page's own extras ----------------------------------------------

#[test]
fn a_touched_page_loses_its_thumbnail_and_private_data() {
    let original = fixture("page-extras.pdf");
    let (_, saved) = apply(&original, plan(vec![over_name(0, 240.0)]));
    let parsed = parse_pdf(&saved).unwrap();
    let page = dictionary(&parsed, 3);
    assert!(!page.contains_key("Thumb") && !page.contains_key("PieceInfo"));
    assert!(!has_object(&parsed, 20) && !has_object(&parsed, 21));
}

#[test]
fn a_removed_annotation_is_not_held_by_its_popup_or_a_reply() {
    let original = fixture("page-extras.pdf");
    let (report, saved) = apply(&original, plan(vec![over_name(0, 240.0)]));
    assert_eq!(report.annotations_removed, 1);
    let parsed = parse_pdf(&saved).unwrap();
    let left = [32, 33].map(|number| PdfValue::Reference(ObjectRef::new(number, 0)));
    assert_eq!(
        dictionary(&parsed, 3)["Annots"],
        PdfValue::Array(left.into())
    );
    let reply = dictionary(&parsed, 32);
    assert!(!reply.contains_key("IRT"));
    assert_eq!(text(reply.get("Contents")).as_deref(), Some("Agreed"));
}

#[test]
fn an_annotation_that_is_kept_loses_its_copy_of_the_removed_name() {
    let original = fixture("page-extras.pdf");
    let keeping = RedactionPlan {
        remove_intersecting_annotations: Some(false),
        ..plan(vec![over_name(0, 240.0)])
    };
    let redacted = assert_redacted(&original, keeping, "Nora", &["Otto"]);
    let parsed = parse_pdf(&redacted.saved).unwrap();
    let highlight = dictionary(&parsed, 30);
    assert!(!highlight.contains_key("Contents") && !highlight.contains_key("RC"));
    let other = dictionary(&parsed, 33);
    assert_eq!(text(other.get("Contents")).as_deref(), Some("Otto"));
}

// --- patterns and soft masks --------------------------------------------

#[test]
fn text_in_a_pattern_under_a_target_is_refused_by_name() {
    let original = fixture("pattern-text.pdf");
    let error = refusal(&original, plan(vec![rect(0, 60.0, 150.0, 20.0, 10.0)]));
    assert!(error.contains("tiling pattern /P1"), "{error}");
    assert!(!error.contains("Ivan"));

    // The pattern beside it shows no text, and the line is beside both.
    apply(&original, plan(vec![rect(0, 220.0, 150.0, 20.0, 10.0)]));
    let on_the_line = plan(vec![over_name(0, 240.0)]);
    assert_redacted(&original, on_the_line, "Nora", &["Pay"]);
}

/// A Form starts with the colour that is current where it is drawn
/// (ISO 32000-1 8.10.1), so its own stream need not name the pattern.
#[test]
fn a_form_that_inherits_a_pattern_with_text_is_refused() {
    let drawn_with = |pattern: &str| {
        let mut parsed = parse_pdf(&fixture("pattern-text.pdf")).unwrap();
        let page = parsed.pages[0].clone();
        let stream = |dict: PdfDictionary, data: &str| {
            let data = data.as_bytes().to_vec();
            PdfObject::Stream(pdf_objects::PdfStream { dict, data })
        };
        let form_ref = parsed.file.allocate_object_ref();
        let number = PdfValue::Integer;
        let form = [
            ("Type", PdfValue::Name("XObject".into())),
            ("Subtype", PdfValue::Name("Form".into())),
            (
                "BBox",
                PdfValue::Array([40, 140, 160, 200].map(number).into()),
            ),
            ("Resources", PdfValue::Dictionary(PdfDictionary::new())),
        ];
        let form = form.map(|(key, value)| (key.to_string(), value)).into();
        let square = stream(form, "40 140 120 60 re f");
        parsed.file.insert_object(form_ref, square);
        let mut resources = page.resources.clone();
        let names = [("Square".to_string(), PdfValue::Reference(form_ref))].into();
        resources.insert("XObject".into(), PdfValue::Dictionary(names));
        if let Ok(PdfObject::Value(PdfValue::Dictionary(entries))) =
            parsed.file.get_object_mut(page.page_ref)
        {
            entries.insert("Resources".into(), PdfValue::Dictionary(resources));
        }
        let content = format!("q /Pattern cs /{pattern} scn /Square Do Q");
        let content = stream(PdfDictionary::new(), &content);
        parsed.file.insert_object(page.content_refs[0], content);
        pdf_objects::serialize_pdf(&parsed.file)
    };
    let inside = || plan(vec![rect(0, 60.0, 150.0, 20.0, 10.0)]);

    let error = refusal(&drawn_with("P1"), inside());
    assert!(error.contains("tiling pattern /P1"), "{error}");
    // The cell of /P2 has no text, and a target beside the Form meets none.
    apply(&drawn_with("P2"), inside());
    let beside = plan(vec![rect(0, 300.0, 50.0, 20.0, 10.0)]);
    apply(&drawn_with("P1"), beside);
}

#[test]
fn text_in_a_soft_mask_under_a_target_is_refused_by_name() {
    let mut original = fixture("smask-text.pdf");
    let over_mask = || plan(vec![over_name(0, 200.0)]);
    // As committed the page selects /G1 and the mask in /G0 masks nothing.
    apply(&original, over_mask());
    let used = original.windows(6).position(|bytes| bytes == b"/G1 gs");
    original[used.expect("the page sets /G1") + 2] = b'0';

    let error = refusal(&original, over_mask());
    assert!(error.contains("soft mask of graphics state /G0"), "{error}");
    assert!(!error.contains("Nora"));

    // Painted through the mask, but where the mask has no text.
    apply(&original, plan(vec![rect(0, 300.0, 160.0, 20.0, 10.0)]));
    let on_the_line = plan(vec![over_name(0, 100.0)]);
    assert_redacted(&original, on_the_line, "Otto", &["Pay"]);
}

// --- built here: shapes a producer rarely writes ------------------------

/// A page of 400 x 300 with Helvetica as /F1 and "Pay" at y = 240, and what
/// a test adds: object 1 is the catalog, 3 the page, 4 its content, 5 the
/// font, and the test's own start at 10.
#[derive(Default)]
struct Sheet<'a> {
    catalog: &'a str,
    page: &'a str,
    resources: &'a str,
    content: &'a str,
    objects: Vec<(u32, String)>,
    /// The trailer's `/Size`, when it is to be wrong; "" leaves it out.
    size: Option<&'a str>,
}

const FORM: &str = "/Type /XObject /Subtype /Form /BBox [0 0 400 300]";
const FONT: &str = "/Resources << /Font << /F1 5 0 R >> >>";

fn stream(entries: &str, data: &str) -> String {
    let length = data.len();
    format!("<< {entries} /Length {length} >>\nstream\n{data}\nendstream")
}

/// "Nora" where [`over_name`] looks for it.
fn nora(y: u32) -> String {
    format!("BT /F1 20 Tf 80.02 {y} Td (Nora) Tj ET ")
}

impl Sheet<'_> {
    fn build(&self) -> Vec<u8> {
        let content = format!("BT /F1 20 Tf 40 240 Td (Pay) Tj ET {}", self.content);
        let mut objects = vec![
            (
                1,
                format!("<< /Type /Catalog /Pages 2 0 R {} >>", self.catalog),
            ),
            (2, "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string()),
            (
                3,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
                     /Resources << /Font << /F1 5 0 R >> {} >> {} >>",
                    self.resources, self.page
                ),
            ),
            (4, stream("", &content)),
            (
                5,
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
                 /Encoding /WinAnsiEncoding >>"
                    .to_string(),
            ),
        ];
        objects.extend(self.objects.iter().cloned());
        let mut bytes = "%PDF-1.7\n".to_string();
        let mut table = "xref\n0 1\n0000000000 65535 f \n".to_string();
        for (number, object) in &objects {
            table += &format!("{number} 1\n{:010} 00000 n \n", bytes.len());
            bytes += &format!("{number} 0 obj\n{object}\nendobj\n");
        }
        let largest = objects.iter().map(|(number, _)| number).max().unwrap();
        let right = format!("/Size {}", largest + 1);
        let size = self.size.unwrap_or(&right);
        let start = bytes.len();
        bytes += &format!("{table}trailer\n<< /Root 1 0 R {size} >>\nstartxref\n{start}\n%%EOF\n");
        bytes.into_bytes()
    }
}

// Soft masks.

const MASK: &str = "/ExtGState << /G0 << /SMask << /S /Luminosity /G 10 0 R >> >> >>";

fn mask_with(content: &str) -> (u32, String) {
    let entries = format!("{FORM} {FONT} /Group << /S /Transparency /CS /DeviceGray >>");
    (10, stream(&entries, content))
}

fn assert_mask_refused(sheet: &Sheet<'_>, y: f64) {
    let error = refusal(&sheet.build(), plan(vec![over_name(0, y)]));
    assert!(error.contains("soft mask of graphics state /G0"), "{error}");
    assert!(!error.contains("Nora"));
}

/// A Form without a name of its own uses that of its caller, as poppler and
/// Ghostscript do (ISO 32000-1 7.8.3).
#[test]
fn a_mask_a_form_finds_in_the_resources_of_its_callers_is_refused() {
    let paint = "/G0 gs 0 g 0 150 400 100 re f";
    let outer = |own: &str| format!("{FORM} /Resources << /XObject << /X2 12 0 R >> {own} >>");
    let (page, names) = ("/X1 Do", format!("/XObject << /X1 11 0 R >> {MASK}"));
    let forms = [
        vec![(11, stream(FORM, paint))],
        vec![(11, stream(&format!("{FORM} /Resources << >>"), paint))],
        // The name is the page's, past a Form that has other resources.
        vec![
            (11, stream(&outer(""), "/X2 Do")),
            (12, stream(FORM, paint)),
        ],
    ];
    for mut objects in forms {
        objects.push(mask_with(&format!("1 g {}", nora(200))));
        let sheet = Sheet {
            resources: &names,
            content: page,
            objects,
            ..Sheet::default()
        };
        assert_mask_refused(&sheet, 200.0);
    }
    // The outer Form has it.
    let sheet = Sheet {
        resources: "/XObject << /X1 11 0 R >>",
        content: page,
        objects: vec![
            mask_with(&nora(200)),
            (11, stream(&outer(MASK), "/X2 Do")),
            (12, stream(FORM, paint)),
        ],
        ..Sheet::default()
    };
    assert_mask_refused(&sheet, 200.0);
}

/// Poppler extracts the text of a mask wherever it is, so the target need
/// not meet the Form that sets it.
#[test]
fn a_mask_with_text_outside_the_form_that_sets_it_is_refused() {
    let small = format!("/Type /XObject /Subtype /Form /BBox [0 0 60 60] /Resources << {MASK} >>");
    let sheet = Sheet {
        resources: "/XObject << /X1 11 0 R >>",
        content: "/X1 Do",
        objects: vec![
            mask_with(&nora(200)),
            (11, stream(&small, "/G0 gs 0 g 0 0 60 60 re f")),
        ],
        ..Sheet::default()
    };
    assert_mask_refused(&sheet, 200.0);
    let beside = plan(vec![rect(0, 300.0, 100.0, 20.0, 10.0)]);
    apply(&sheet.build(), beside);
}

#[test]
fn a_mask_inside_a_mask_is_judged_by_where_its_own_text_is() {
    let entries = format!(
        "{FORM} /Resources << /Font << /F1 5 0 R >> {} >>",
        MASK.replace("10", "11")
    );
    let sheet = Sheet {
        resources: MASK,
        content: "/G0 gs 0 g 0 0 400 200 re f",
        objects: vec![
            (
                10,
                stream(&entries, "/G0 gs BT /F1 20 Tf 40 100 Td (Otto) Tj ET"),
            ),
            (11, stream(&format!("{FORM} {FONT}"), &nora(200))),
        ],
        ..Sheet::default()
    };
    assert_mask_refused(&sheet, 200.0);
    apply(
        &sheet.build(),
        plan(vec![rect(0, 300.0, 200.0, 20.0, 10.0)]),
    );
}

// Patterns.

fn pattern(content: &str) -> (u32, String) {
    let entries = format!(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 60 20] \
         /XStep 60 /YStep 20 {FONT}"
    );
    (10, stream(&entries, content))
}

fn painted(content: &str, cell: &str) -> Vec<u8> {
    let mut objects = vec![pattern(cell)];
    objects.push((
        11,
        stream(
            "/Type /XObject /Subtype /Image /ImageMask true /Width 8 /Height 8 \
             /BitsPerComponent 1",
            "00000000",
        ),
    ));
    let sheet = Sheet {
        resources: "/Pattern << /P1 10 0 R >> /XObject << /Im1 11 0 R >> \
                    /ExtGState << /Wide << /LW 60 >> >>",
        content,
        objects,
        ..Sheet::default()
    };
    sheet.build()
}

const NAMED_CELL: &str = "BT /F1 12 Tf 5 5 Td (Nora) Tj ET";

/// Everything that is painted with the pattern reaches y = 150 to 160.
#[test]
fn text_in_a_pattern_is_refused_for_every_way_to_paint_with_it() {
    let contents = [
        // 60 wide around y = 175 is y = 145 to 205.
        "/Pattern CS /P1 SCN 60 w 40 175 m 160 175 l S",
        "/Pattern CS /P1 SCN /Wide gs 40 175 m 160 175 l S",
        "/Pattern CS /P1 SCN q 1 0 0 30 0 0 cm 2 w 40 5.8333 m 160 5.8333 l S Q",
        // The capitals of 80 pt text are 57 high.
        "/Pattern cs /P1 scn BT /F1 80 Tf 40 140 Td (III) Tj ET",
        "/Pattern CS /P1 SCN BT 1 Tr /F1 80 Tf 40 140 Td (III) Tj ET",
        "/Pattern cs /P1 scn q 120 0 0 60 40 140 cm /Im1 Do Q",
    ];
    let inside = || RedactionPlan {
        unsupported_image_fallback: Some(pdf_targets::UnsupportedImageFallback::Remove),
        ..plan(vec![rect(0, 60.0, 150.0, 20.0, 10.0)])
    };
    for content in contents {
        let error = refusal(&painted(content, NAMED_CELL), inside());
        assert!(error.contains("tiling pattern /P1"), "{content}: {error}");
        assert!(!error.contains("Nora"));
        // Without text in the cell, or with the target elsewhere, it applies.
        apply(&painted(content, "0 0 30 10 re f"), inside());
        let beside = plan(vec![rect(0, 300.0, 50.0, 20.0, 10.0)]);
        apply(&painted(content, NAMED_CELL), beside);
    }
    // Text that paints nothing uses no colour.
    let invisible = "/Pattern cs /P1 scn BT 3 Tr /F1 80 Tf 40 140 Td (III) Tj ET";
    apply(&painted(invisible, NAMED_CELL), inside());
}

/// A cell is read once, however many paths are filled with it. Reading this
/// one for each fill took over a minute in a release build.
#[test]
fn a_pattern_is_read_once_for_all_its_fills() {
    let content = format!("/Pattern cs /P1 scn {}", "40 140 120 60 re f ".repeat(3000));
    let original = painted(&content, &"0 0 5 5 re f ".repeat(20_000));
    let start = std::time::Instant::now();
    apply(&original, plan(vec![rect(0, 60.0, 150.0, 20.0, 10.0)]));
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}
