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
    assert!(!span.contains_key("T"), "the title of what was removed");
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
    let draws = |operation: &pdf_content::Operation| operation.operator == "Do";
    let operations = page_operations(&parsed);
    let drawn = operations.iter().find(|operation| draws(operation));
    let name = drawn.unwrap().operands[0].as_name().unwrap();
    let mark = dictionary(&parsed, 26)["K"]
        .as_dictionary()
        .unwrap()
        .clone();
    assert_eq!(mark["Stm"], xobjects.unwrap()[name]);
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
        data: b"<dc:title>Pay Nora</dc:title>".to_vec().into(),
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
    // The note and its pop-up.
    assert_eq!(report.annotations_removed, 2);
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
            PdfObject::Stream(pdf_objects::PdfStream {
                dict,
                data: data.into(),
            })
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
        let mut resources = PdfDictionary::clone(&page.resources);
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

/// `sheet` without the name at y = 240, which must be nowhere in the file.
fn without_nora(sheet: &Sheet<'_>, plan: RedactionPlan) -> (ApplyReport, ParsedDocument) {
    let (report, saved) = apply(&sheet.build(), plan);
    assert_absent_from_bytes(&saved, "Nora");
    assert!(!report.warnings.iter().any(|text| text.contains("Nora")));
    (report, parse_pdf(&saved).unwrap())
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
    let start = common::cpu_time();
    apply(&original, plan(vec![rect(0, 60.0, 150.0, 20.0, 10.0)]));
    let taken = common::cpu_time() - start;
    assert!(taken.as_secs() < 60, "{taken:?}");
}

/// An apply over the whole page took the page tree for an annotation and out
/// of the file.
#[test]
fn a_page_that_lists_the_page_tree_as_its_annotation_keeps_it() {
    for entry in ["1 0 R", "2 0 R", "3 0 R"] {
        let page = format!("/Annots [{entry}]");
        let sheet = Sheet {
            page: &page,
            ..Sheet::default()
        };
        let all = vec![rect(0, 0.0, 0.0, 400.0, 300.0)];
        let (report, saved) = apply(&sheet.build(), plan(all));
        assert_eq!(report.annotations_removed, 0);
        assert_eq!(PdfDocument::open(&saved).expect("opens").page_count(), 1);
    }
}

/// Errors end up in logs. Where a table is wrong the parser reads the text of
/// a page as a number, and it used to say what it read.
#[test]
fn an_error_does_not_quote_the_page() {
    let page = |content: &str| {
        let sheet = Sheet {
            content,
            ..Sheet::default()
        };
        sheet.build()
    };
    let read = |original: &[u8]| {
        let document = PdfDocument::open(original);
        let text = document.and_then(|document| document.extract_text(0));
        text.expect_err("a refusal").to_string()
    };
    let mut wrong = String::from_utf8(page("BT /F1 9 Tf (Nora Quill) Tj ET")).expect("text");
    let quill = wrong.find("Quill").expect("the word");
    let row = wrong.find("\n1 1\n").expect("the row of the catalog") + 5;
    wrong.replace_range(row..row + 10, &format!("{quill:010}"));
    for error in [
        read(wrong.as_bytes()),
        read(&page("12345678901234567890123 Tc")),
        read(&page("1234567890.12.3 Tc")),
        refusal(&page("Quillenfeather"), plan(vec![over_name(0, 1.0)])),
    ] {
        let quotes = error.contains("Quill") || error.contains("1234");
        assert!(!quotes, "{error}");
    }
}

// The structure tree.

const MARKED: &str = "/Span << /MCID 0 >> BDC BT /F1 20 Tf 80.02 240 Td (Nora) Tj ET EMC";
const TREE: &str = "/StructTreeRoot 20 0 R";

fn element(entries: &str) -> (u32, String) {
    let text = "/ActualText (Nora)";
    (
        21,
        format!("<< /Type /StructElem /S /Span /P 20 0 R {text} {entries} >>"),
    )
}

fn tree_root(entries: &str) -> (u32, String) {
    (
        20,
        format!("<< /Type /StructTreeRoot /K [21 0 R 23 0 R] {entries} >>"),
    )
}

#[test]
fn a_structure_tree_written_in_the_catalog_is_cleaned() {
    let sheet = Sheet {
        catalog: "/StructTreeRoot << /Type /StructTreeRoot /K 21 0 R \
                  /ParentTree << /Nums [0 [21 0 R]] >> >>",
        page: "/StructParents 0",
        content: MARKED,
        objects: vec![element("/K 0 /Pg 3 0 R")],
        ..Sheet::default()
    };
    let (report, parsed) = without_nora(&sheet, plan(vec![over_name(0, 240.0)]));
    assert!(report.warnings.is_empty());
    let catalog = dictionary(&parsed, 1);
    let root = catalog["StructTreeRoot"].as_dictionary().unwrap();
    assert!(root.contains_key("K") && root.contains_key("ParentTree"));
}

/// Neither lookup leads from the mark to an element here, so what quotes the
/// removed text goes, and only that.
#[test]
fn a_mark_without_an_owner_costs_the_text_that_quotes_it() {
    let cases = [
        ("", "", "/K [] /Pg 3 0 R"),
        (
            "/StructParents 0",
            "/ParentTree << /Nums [0 [null]] >>",
            "/K 5 /Pg 3 0 R",
        ),
        (
            "/StructParents 0",
            "/ParentTree << /Nums [0 []] >>",
            "/K 5 /Pg 3 0 R",
        ),
        // Nothing says what this one belongs to, and the report says so.
        (
            "/StructParents 0",
            "/ParentTree << /Nums [0 [null]] >>",
            "/K 5",
        ),
    ];
    for (page, root, entries) in cases {
        let mut quoting = element(entries);
        quoting.1 = quoting.1.replace("(Nora)", "22 0 R");
        let sheet = Sheet {
            catalog: TREE,
            page,
            content: MARKED,
            objects: vec![
                tree_root(root),
                quoting,
                (22, "(To NORA)".to_string()),
                (
                    23,
                    "<< /Type /StructElem /S /Figure /P 20 0 R /Alt (A lake) >>".to_string(),
                ),
            ],
            ..Sheet::default()
        };
        let (report, saved) = apply(&sheet.build(), plan(vec![over_name(0, 240.0)]));
        let parsed = parse_pdf(&saved).unwrap();
        assert!(!dictionary(&parsed, 21).contains_key("ActualText"));
        assert!(!has_object(&parsed, 22));
        assert_eq!(
            text(dictionary(&parsed, 23).get("Alt")).as_deref(),
            Some("A lake")
        );
        // An element that names the page is looked at anyway.
        assert_eq!(report.warnings.len(), usize::from(!entries.contains("/Pg")));
        for warning in &report.warnings {
            assert!(warning.contains("structure tree"), "{warning}");
            assert!(!warning.contains("Nora"));
        }
    }
}

/// The page draws a tagged Form and the tree counts its marks as marks of
/// the page.
#[test]
fn a_mark_of_a_form_that_the_tree_gives_to_the_page_leads_to_its_element() {
    let lookups = [
        ("/ParentTree << /Nums [0 [21 0 R]] >>", "/K []"),
        ("", "/K 0 /Pg 3 0 R"),
    ];
    for (root, entries) in lookups {
        let sheet = |content| Sheet {
            catalog: TREE,
            page: "/StructParents 0",
            resources: "/XObject << /X1 11 0 R >>",
            content,
            objects: vec![
                tree_root(root),
                element(entries),
                (11, stream(&format!("{FORM} {FONT}"), MARKED)),
            ],
            ..Sheet::default()
        };
        let target = || plan(vec![over_name(0, 240.0)]);
        let (report, _) = without_nora(&sheet("/X1 Do"), target());
        assert!(report.warnings.is_empty());
        // A mark of the page with the same number is the one the tree means;
        // then nothing owns the Form's, and the text goes as a quotation. The
        // element that names the page loses it without a warning.
        let both = sheet("/X1 Do /Span << /MCID 0 >> BDC 0 0 5 5 re f EMC");
        let (report, _) = without_nora(&both, target());
        assert_eq!(report.warnings.len(), usize::from(!entries.contains("/Pg")));
    }
}

/// A hidden layer is taken out before any target is looked at, on pages
/// without a target as well.
#[test]
fn the_text_of_a_hidden_layer_leaves_its_marks_and_elements() {
    let content = format!(
        "/P /MC1 BDC /OC /MC0 BDC /Span << /MCID 0 >> BDC {} EMC EMC EMC",
        nora(200)
    );
    let sheet = Sheet {
        catalog: "/StructTreeRoot 20 0 R \
                  /OCProperties << /OCGs [30 0 R] /D << /OFF [30 0 R] >> >>",
        page: "/StructParents 0",
        resources: "/Properties << /MC0 30 0 R /MC1 << /MCID 1 /Alt (Nora) >> >>",
        content: &content,
        objects: vec![
            tree_root("/ParentTree << /Nums [0 [21 0 R 22 0 R]] >>"),
            element("/K 0 /Pg 3 0 R"),
            (
                22,
                "<< /S /P /P 20 0 R /K 1 /Pg 3 0 R /Alt (Nora) >>".to_string(),
            ),
            (30, "<< /Type /OCG /Name (Layer) >>".to_string()),
        ],
        ..Sheet::default()
    };
    let elsewhere = vec![rect(0, 40.0, 240.0, 34.0, 14.0)];
    for targets in [vec![], elsewhere] {
        let sanitizing = RedactionPlan {
            sanitize_hidden_ocgs: Some(true),
            ..plan(targets)
        };
        without_nora(&sheet, sanitizing);
    }
}

/// The marks of one content stream say nothing about the names the page's
/// other streams use.
#[test]
fn a_hidden_layer_leaves_the_named_lists_of_other_streams() {
    let mut parsed = parse_pdf(
        &Sheet {
            catalog: "/OCProperties << /OCGs [30 0 R] /D << /OFF [30 0 R] >> >>",
            resources: "/Properties << /MC0 30 0 R /P1 << /MCID 7 /ActualText (Otto) >> >>",
            content: "/OC /MC0 BDC 0 0 5 5 re f EMC",
            objects: vec![
                (30, "<< /Type /OCG /Name (Layer) >>".to_string()),
                (31, stream("", "/Span /P1 BDC 0 0 5 5 re f EMC")),
            ],
            ..Sheet::default()
        }
        .build(),
    )
    .unwrap();
    let streams = [4, 31].map(|number| PdfValue::Reference(ObjectRef::new(number, 0)));
    let page_ref = parsed.pages[0].page_ref;
    if let Ok(PdfObject::Value(PdfValue::Dictionary(page))) = parsed.file.get_object_mut(page_ref) {
        page.insert("Contents".into(), PdfValue::Array(streams.into()));
    }
    let sanitizing = RedactionPlan {
        sanitize_hidden_ocgs: Some(true),
        ..plan(vec![])
    };
    let (_, saved) = apply(&pdf_objects::serialize_pdf(&parsed.file), sanitizing);
    let parsed = parse_pdf(&saved).unwrap();
    let lists = parsed.pages[0].resources["Properties"].as_dictionary();
    assert!(lists.unwrap().contains_key("P1"));
}

// Marked content.

/// The page gets resources of its own; what it inherited stays for others.
#[test]
fn a_named_list_that_shared_resources_keep_is_reported() {
    let parsed = |resources: &str| {
        let content = format!("/Span /P0 BDC {} EMC", nora(240));
        let sheet = Sheet {
            page: "/Extra 10 0 R",
            content: &content,
            objects: vec![(
                10,
                format!(
                    "<< /Font << /F1 5 0 R >> /Properties << /P0 << /ActualText ({resources}) >> \
                     >> >>"
                ),
            )],
            ..Sheet::default()
        };
        let mut parsed = parse_pdf(&sheet.build()).unwrap();
        let shared = PdfValue::Reference(ObjectRef::new(10, 0));
        for (number, key) in [(2, "Resources"), (3, "Extra")] {
            let object_ref = ObjectRef::new(number, 0);
            if let Ok(PdfObject::Value(PdfValue::Dictionary(entries))) =
                parsed.file.get_object_mut(object_ref)
            {
                entries.remove("Extra");
                entries.remove("Resources");
                if key == "Resources" {
                    entries.insert(key.into(), shared.clone());
                }
            }
        }
        pdf_objects::serialize_pdf(&parsed.file)
    };
    let target = || plan(vec![over_name(0, 240.0)]);
    // The second does not repeat the text, and still says what it was.
    for replacement in ["Nora", "The recipient"] {
        let (report, _) = apply(&parsed(replacement), target());
        let [warning] = report.warnings.as_slice() else {
            panic!("one warning, not {:?}", report.warnings);
        };
        assert!(warning.contains("property list"), "{warning}");
        assert!(!warning.contains(replacement));
    }
}

/// A point (`DP`), or a mark with nothing in it, covers no text that could
/// tell whose replacement it holds.
#[test]
fn a_property_list_that_covers_nothing_goes_when_it_quotes_the_name() {
    let list = "/Span << /ActualText (Nora) >>";
    let inside = format!("/Span << /MCID 0 >> BDC {} {list} DP EMC", nora(240));
    let beside = format!("{list} BDC EMC {list} DP {}", nora(240));
    for content in [inside, beside] {
        let content = format!("{content} /Span << /ActualText (Otto) >> DP");
        let sheet = Sheet {
            content: &content,
            ..Sheet::default()
        };
        let (_, parsed) = without_nora(&sheet, plan(vec![over_name(0, 240.0)]));
        let points = page_operations(&parsed);
        let last = points.iter().rfind(|operation| operation.operator == "DP");
        assert_eq!(keys(&last.unwrap().operands[1]), ["ActualText"]);
    }
}

#[test]
fn a_partly_covered_image_is_told_whatever_the_trailer_says() {
    for size in [None, Some(""), Some("/Size 1000")] {
        let sheet = Sheet {
            resources: "/XObject << /Im1 11 0 R >>",
            content: "/Figure << /Alt (Nora) >> BDC q 40 0 0 40 300 80 cm /Im1 Do Q EMC",
            objects: vec![(
                11,
                stream(
                    "/Type /XObject /Subtype /Image /Width 4 /Height 4 /BitsPerComponent 8 \
                     /ColorSpace /DeviceGray",
                    "@@@@pppp@@@@pppp",
                ),
            )],
            size,
            ..Sheet::default()
        };
        let part = plan(vec![rect(0, 300.0, 80.0, 10.0, 10.0)]);
        let (report, _) = without_nora(&sheet, part);
        assert_eq!(report.image_draws_masked, 1);
    }
}

// Annotations and navigation.

#[test]
fn the_subject_of_a_kept_annotation_and_an_ownerless_popup_go() {
    let entries = "/Type /Annot /Rect [80 236 123 256]";
    let highlight = |more: &str| (30, format!("<< {entries} /Subtype /Highlight {more} >>"));
    let subject = Sheet {
        page: "/Annots [30 0 R]",
        content: &nora(240),
        objects: vec![highlight("/Subj (Nora)")],
        ..Sheet::default()
    };
    let keeping = RedactionPlan {
        remove_intersecting_annotations: Some(false),
        ..plan(vec![over_name(0, 240.0)])
    };
    without_nora(&subject, keeping);

    // Without /Parent only the annotation knows whose pop-up it is.
    let popup = "<< /Type /Annot /Subtype /Popup /Rect [300 20 320 40] /Contents (Nora) >>";
    let popup = Sheet {
        page: "/Annots [30 0 R 31 0 R]",
        content: &nora(240),
        objects: vec![highlight("/Popup 31 0 R"), (31, popup.to_string())],
        ..Sheet::default()
    };
    without_nora(&popup, plan(vec![over_name(0, 240.0)]));
}

#[test]
fn an_outline_in_the_catalog_and_the_titles_of_threads_are_navigation() {
    let content = nora(240);
    let outline = Sheet {
        catalog: "/Outlines << /First 21 0 R /Last 21 0 R /Count 1 >>",
        content: &content,
        objects: vec![(21, "<< /Title (Nora) /Dest [3 0 R /Fit] >>".to_string())],
        ..Sheet::default()
    };
    let threads = Sheet {
        catalog: "/Threads [21 0 R]",
        page: "/B [22 0 R]",
        content: &content,
        objects: vec![
            (21, "<< /F 22 0 R /I << /Title (Nora) >> >>".to_string()),
            (
                22,
                "<< /T 21 0 R /N 22 0 R /V 22 0 R /P 3 0 R /R [0 0 9 9] >>".to_string(),
            ),
        ],
        ..Sheet::default()
    };
    for (sheet, kind) in [(outline, "outline titles"), (threads, "thread titles")] {
        let (report, _) = apply(&sheet.build(), plan(vec![over_name(0, 240.0)]));
        assert!(report.warnings[0].contains(kind), "{:?}", report.warnings);
        let stripping = RedactionPlan {
            strip_navigation: Some(true),
            ..plan(vec![over_name(0, 240.0)])
        };
        let (report, _) = without_nora(&sheet, stripping);
        assert!(report.warnings.is_empty());
    }
}

#[test]
fn stripping_metadata_removes_the_private_data_of_the_document() {
    let content = nora(240);
    let sheet = Sheet {
        catalog: "/PieceInfo << /Demo << /Private (Nora) >> >>",
        content: &content,
        ..Sheet::default()
    };
    let stripping = RedactionPlan {
        strip_metadata: Some(true),
        ..plan(vec![over_name(0, 240.0)])
    };
    without_nora(&sheet, stripping);
}

// Findings of the final review.

fn warns(report: &ApplyReport, words: &str) -> bool {
    report
        .warnings
        .iter()
        .any(|warning| warning.contains(words))
}

const SHARED_LIST: &str = "is still in a property list of shared or inherited resources";

/// The description of what was removed need not repeat a letter of it. The
/// lists are in resources that both pages have, so they stay and are told of.
#[test]
fn a_shared_description_of_removed_content_is_told_of() {
    let original = fixture("shared-descriptions.pdf");
    let (initials, first, second) = (
        over_name(0, 240.0),
        rect(0, 75.0, 155.0, 60.0, 45.0),
        rect(0, 75.0, 75.0, 60.0, 45.0),
    );
    let (report, saved) = apply(&original, plan(vec![initials, first.clone()]));
    assert!(warns(&report, SHARED_LIST), "{:?}", report.warnings);
    // The page has resources of its own now, without them.
    let parsed = parse_pdf(&saved).unwrap();
    let lists = parsed.pages[0].resources["Properties"].as_dictionary();
    assert_eq!(lists.unwrap().keys().collect::<Vec<_>>(), ["M2"]);
    for list in &property_lists(&saved)[..2] {
        assert_eq!(keys(list), Vec::<&str>::new());
    }
    // The other page draws the third by the same list.
    let (report, saved) = apply(&original, plan(vec![second]));
    assert!(warns(&report, SHARED_LIST), "{:?}", report.warnings);
    assert!(has_object(&parse_pdf(&saved).unwrap(), 12));
    // And a list that only another page uses is no reason for a warning.
    let elsewhere = rect(1, 80.5, 40.0, 40.0, 14.0);
    let (report, saved) = apply(&original, plan(vec![elsewhere]));
    assert_eq!(report.warnings, Vec::<String>::new());
    assert!(has_object(&parse_pdf(&saved).unwrap(), 10));
}

const LISTED: &str = "removed text is still said by a Form XObject, a pattern or a soft mask that \
                      the resources of the page list; it is not removed from the file and may \
                      be seen beside the targets";

/// Who draws it cannot be said for sure, so it stays, with a warning. That is
/// so for what a Form of the page lists as well.
#[test]
fn a_copy_that_the_page_lists_and_does_not_show_is_told_of() {
    for name in ["undrawn-resources.pdf", "undrawn-in-forms.pdf"] {
        let original = fixture(name);
        let (report, saved) = apply(&original, plan(vec![over_name(0, 240.0)]));
        let [warning] = &report.warnings[..] else {
            panic!("{name}: {:?}", report.warnings);
        };
        assert!(warning.contains(LISTED), "{warning}");
        let (old, new) = (parse_pdf(&original).unwrap(), parse_pdf(&saved).unwrap());
        for number in 10..14 {
            assert!(has_object(&new, number), "{name}: {number}");
        }
        assert_eq!(old.pages[0].resources, new.pages[0].resources, "{name}");
        // About another text there is nothing to say.
        let (report, _) = apply(&original, plan(vec![rect(0, 40.0, 240.0, 30.0, 14.0)]));
        assert_eq!(report.warnings, Vec::<String>::new(), "{name}");
    }
    // Each kind by itself.
    let listed = |resources: &str, entries: &str| {
        Sheet {
            resources,
            content: &nora(240),
            objects: vec![(10, stream(&format!("{entries} {FONT}"), &nora(200)))],
            ..Sheet::default()
        }
        .build()
    };
    let cell = "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 400 300] \
                /XStep 400 /YStep 300";
    for (resources, entries) in [
        ("/XObject << /Old 10 0 R >>", FORM),
        ("/Pattern << /Old 10 0 R >>", cell),
        (MASK, FORM),
    ] {
        let (report, _) = apply(&listed(resources, entries), plan(vec![over_name(0, 240.0)]));
        assert!(warns(&report, LISTED), "{resources}: {:?}", report.warnings);
        let otto = String::from_utf8(listed(resources, entries)).unwrap();
        let otto = otto.replacen("200 Td (Nora)", "200 Td (Otto)", 1);
        let (report, _) = apply(otto.as_bytes(), plan(vec![over_name(0, 240.0)]));
        assert_eq!(report.warnings, Vec::<String>::new(), "{resources}");
    }
}

/// The places a removed name can be repeated in, each with the name in
/// PDFDocEncoding, in which half of Europe has letters above 0x92.
#[test]
fn a_name_is_found_in_the_encoding_of_the_document() {
    let letters = "/Encoding << /Differences [1 /Lslash /Scaron /Zcaron] >>";
    for (code, doc) in [("\\001", "\\225"), ("\\002", "\\227"), ("\\003", "\\231")] {
        let name = format!("{doc}ukasz");
        let build = |page: &str, catalog: &str, object: String| {
            let content = format!("BT /F2 20 Tf 80.02 240 Td ({code}ukasz) Tj ET");
            let sheet = Sheet {
                catalog,
                page,
                resources: "/ExtGState << >>",
                content: &content,
                objects: vec![(10, object)],
                ..Sheet::default()
            };
            let built = String::from_utf8(sheet.build()).unwrap();
            // A second font beside the one every sheet has.
            let font = format!(
                "/F1 5 0 R /F2 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica {letters} >>"
            );
            let changed = built.replacen("/F1 5 0 R", &font, 1);
            with_new_offsets(&changed)
        };
        let over = || plan(vec![rect(0, 80.5, 240.0, 60.0, 14.0)]);
        let note =
            format!("<< /Type /Annot /Subtype /Text /Rect [9 9 29 29] /Contents ({name}) >>");
        let error = refusal(&build("/Annots [10 0 R]", "", note), over());
        assert!(error.contains("comment of an annotation"), "{error}");
        let field = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [9 9 29 29] /V ({name}) >>"
        );
        let form = "/AcroForm << /Fields [10 0 R] >>";
        let error = refusal(&build("/Annots [10 0 R]", form, field), over());
        assert!(error.contains("value of a form field"), "{error}");
        let element =
            format!("<< /Type /StructTreeRoot /K << /S /P /P 10 0 R /Pg 3 0 R /Alt ({name}) >> >>");
        let original = build("", "/StructTreeRoot 10 0 R", element);
        let (_, saved) = apply(&original, over());
        assert!(!saved.windows(5).any(|part| part == b"ukasz"));
    }
}

/// `text`, a file whose objects were changed, with the offsets they have now.
fn with_new_offsets(text: &str) -> Vec<u8> {
    let table = text.rfind("xref\n0 1").expect("a table");
    let mut output = text[..table].to_string();
    for line in text[table..].lines() {
        match line.strip_suffix(" 1").filter(|number| *number != "0") {
            Some(number) => {
                let object = format!("\n{number} 0 obj");
                let at = text.find(&object).expect("the object") + 1;
                output += &format!("{line}\n{at:010} 00000 n \n");
            }
            None if line.ends_with(" n ") => {}
            None if line.parse::<usize>().is_ok() => output += &format!("{table}\n"),
            None => output += &format!("{line}\n"),
        }
    }
    output.into_bytes()
}

/// "Quillen-" and "feather" on two lines, and what search makes of them.
#[test]
fn a_name_divided_at_a_line_end_is_found_in_a_comment() {
    let sheet = Sheet {
        page: "/Annots [10 0 R]",
        content: "BT /F1 12 Tf 80 200 Td (Quillen-) Tj -25 -20 Td (feather) Tj ET",
        objects: vec![(
            10,
            "<< /Type /Annot /Subtype /Text /Rect [9 9 29 29] /Contents (Call Quillenfeather) >>"
                .to_string(),
        )],
        ..Sheet::default()
    };
    let original = sheet.build();
    let targets = common::search_targets(&original, "Quillenfeather");
    let error = refusal(&original, plan(targets));
    assert!(error.contains("comment of an annotation"), "{error}");
}

/// Codes without a character cannot be looked for anywhere else.
#[test]
fn text_that_cannot_be_read_is_said_to_be_so() {
    let build = |font: &str| {
        let sheet = Sheet {
            content: "BT /F2 20 Tf 80.02 240 Td (\\001\\002) Tj ET",
            ..Sheet::default()
        };
        let text = String::from_utf8(sheet.build()).unwrap();
        with_new_offsets(&text.replacen("/F1 5 0 R", &format!("/F1 5 0 R /F2 {font}"), 1))
    };
    let font = |names: &str| {
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Demo /FirstChar 1 /LastChar 2 \
             /Widths [600 600] /Encoding << /Differences [1 {names}] >> >>"
        )
    };
    for (names, is_unknown) in [("/g1 /g2", true), ("/N /o", false)] {
        let (report, _) = apply(&build(&font(names)), plan(vec![over_name(0, 240.0)]));
        assert_eq!(
            warns(&report, "have no Unicode value"),
            is_unknown,
            "{names}"
        );
    }
}

const NAME: &str = "Nora Quill";

/// "Nora Quill" removed, and said again in `page`, `catalog` or object 10.
fn said_again(page: &str, catalog: &str, object: &str) -> Vec<u8> {
    let sheet = Sheet {
        catalog,
        page,
        content: "BT /F1 20 Tf 80.02 240 Td (Nora Quill) Tj ET",
        objects: vec![(10, object.to_string())],
        ..Sheet::default()
    };
    sheet.build()
}

fn over_both() -> RedactionPlan {
    plan(vec![rect(0, 80.5, 240.0, 95.0, 14.0)])
}

#[test]
fn every_other_string_that_says_the_text_is_warned_of() {
    let annotation = |entries: &str| format!("<< /Type /Annot /Rect [9 9 29 29] {entries} >>");
    let widget = |entries: &str| annotation(&format!("/Subtype /Widget /T (a) {entries}"));
    let cases = [
        (
            annotation("/Subtype /Link /A << /S /URI /URI (mailto:nora.quill@example.com) >>"),
            "links",
        ),
        (widget("/FT /Tx /TU (Nora Quill)"), "names of form fields"),
        (
            widget("/FT /Ch /Opt [(Otto) (Nora Quill)] /V (Otto)"),
            "choices of form fields",
        ),
        (widget("/FT /Btn /MK << /CA (Nora Quill) >>"), "captions"),
        (
            widget("/AA << /F << /S /JavaScript /JS (show\\('Nora Quill'\\)) >> >>"),
            "scripts",
        ),
        (
            annotation("/Subtype /Square /Subj (Nora Quill)"),
            "subjects",
        ),
        (annotation("/Subtype /Square /T (Nora Quill)"), "titles"),
        (
            annotation("/Subtype /Redact /OverlayText (Nora Quill)"),
            "labels",
        ),
        (
            annotation("/Subtype /Square /NM (Nora Quill)"),
            "other entries",
        ),
    ];
    for (object, kind) in cases {
        let (report, saved) = apply(&said_again("/Annots [10 0 R]", "", &object), over_both());
        assert!(warns(&report, kind), "{kind}: {:?}", report.warnings);
        assert!(
            !report
                .warnings
                .iter()
                .any(|warning| warning.contains("Quill"))
        );
        assert!(parse_pdf(&saved).is_ok());
        // Without a name in it there is nothing to say.
        let other = object
            .replace("Nora Quill", "Otto Vale")
            .replace("nora.quill", "otto");
        let (report, _) = apply(&said_again("/Annots [10 0 R]", "", &other), over_both());
        assert_eq!(report.warnings, Vec::<String>::new(), "{kind}");
    }
    let layer = "/OCProperties << /OCGs [10 0 R] /D << >> >>";
    let names = "/Names << /JavaScript << /Names [(Nora Quill) << /S /JavaScript /JS () >>] >> >>";
    let template = "/Names << /Templates << /Names [(a) 10 0 R] >> >>";
    let page = "<< /Type /Template /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>";
    for (catalog, object, kind) in [
        (
            layer,
            "<< /Type /OCG /Name (Nora Quill) >>",
            "names of layers",
        ),
        (names, "null", "names of destinations"),
        (template, page, "pages outside the page tree"),
        (
            "/OpenAction 10 0 R",
            "<< /S /JavaScript /JS (Nora Quill) >>",
            "scripts",
        ),
        ("/AcroForm << /XFA (<a/>) /Fields [] >>", "null", "XFA"),
    ] {
        let (report, _) = apply(&said_again("", catalog, object), over_both());
        assert!(warns(&report, kind), "{kind}: {:?}", report.warnings);
    }
}

/// The value of a choice can be a code, with the text beside it.
#[test]
fn the_chosen_text_of_a_list_is_its_value() {
    let field = |value: &str| {
        let entries = format!("/FT /Ch /T (a) /Opt [[(1) ({NAME})] [(2) (Otto)]] /V {value}");
        let object = format!("<< /Type /Annot /Subtype /Widget /Rect [9 9 29 29] {entries} >>");
        said_again(
            "/Annots [10 0 R]",
            "/AcroForm << /Fields [10 0 R] >>",
            &object,
        )
    };
    for value in ["(1)", "[(2) (1)]"] {
        let error = refusal(&field(value), over_both());
        assert!(error.contains("chosen value of a form field"), "{error}");
    }
    let (report, _) = apply(&field("(2)"), over_both());
    assert!(
        warns(&report, "choices of form fields"),
        "{:?}",
        report.warnings
    );
}

#[test]
fn a_kept_annotation_over_the_mark_is_told_or_refused() {
    let build = |shown: &str| {
        let form = format!("/Type /XObject /Subtype /Form /BBox [0 0 95 14] {FONT}");
        let sheet = Sheet {
            page: "/Annots [10 0 R]",
            content: "BT /F1 20 Tf 80.02 240 Td (Nora Quill) Tj ET",
            objects: vec![
                (
                    10,
                    "<< /Type /Annot /Subtype /Stamp /Rect [80 240 175 254] /AP << /N 11 0 R >> >>"
                        .to_string(),
                ),
                (11, stream(&form, &format!("BT /F1 12 Tf ({shown}) Tj ET"))),
            ],
            ..Sheet::default()
        };
        sheet.build()
    };
    let keeping = || RedactionPlan {
        remove_intersecting_annotations: Some(false),
        ..over_both()
    };
    let error = refusal(&build(NAME), keeping());
    assert!(error.contains("which the plan keeps"), "{error}");
    let (report, _) = apply(&build("Draft"), keeping());
    assert!(warns(
        &report,
        "1 annotation(s) that the plan keeps lie on a target"
    ));
}

/// What programs add to a Form on their own, and the title of the figure that
/// was removed.
#[test]
fn a_redacted_copy_has_only_what_it_is_drawn_with() {
    let form = format!("{FORM} {FONT} /PTEX.InfoDict << /Title (Letter to {NAME}) >>");
    let sheet = Sheet {
        catalog: "/StructTreeRoot 12 0 R",
        resources: "/XObject << /X1 11 0 R >>",
        content: "/X1 Do /Figure << /MCID 0 >> BDC 80 100 m 95 130 l 110 100 l S EMC",
        objects: vec![
            (11, stream(&form, &nora(240))),
            (12, "<< /Type /StructTreeRoot /K 13 0 R >>".to_string()),
            (
                13,
                "<< /S /Sect /P 12 0 R /T (Part One) /K << /S /Figure /P 13 0 R /Pg 3 0 R \
                         /T 14 0 R /K 0 >> >>"
                    .to_string(),
            ),
            (14, format!("(Signature of {NAME})")),
        ],
        ..Sheet::default()
    };
    let targets = vec![over_name(0, 240.0), rect(0, 75.0, 95.0, 50.0, 50.0)];
    let (_, saved) = apply(&sheet.build(), plan(targets));
    assert_absent_from_bytes(&saved, NAME);
    // The title of the part around it says nothing about it.
    assert!(!parse_pdf(&saved).unwrap().file.objects.is_empty());
    assert!(saved.windows(8).any(|part| part == b"Part One"));
}

// Pictures in patterns and soft masks.

const PHOTO: u32 = 15;

fn pictures(target: RedactionTarget, removes: bool) -> (Vec<u8>, RedactionPlan) {
    let fallback = removes.then_some(pdf_targets::UnsupportedImageFallback::Remove);
    let plan = RedactionPlan {
        unsupported_image_fallback: fallback,
        ..plan(vec![target])
    };
    (fixture("pictures-in-paint.pdf"), plan)
}

#[test]
fn a_picture_in_a_pattern_goes_with_its_paint() {
    for (x, number) in [(40.0, 10), (140.0, 11)] {
        let whole = rect(0, x - 1.0, 239.0, 62.0, 42.0);
        let (original, plan) = pictures(whole, false);
        let (report, saved) = apply(&original, plan);
        assert_eq!(report.warnings, Vec::<String>::new());
        assert!(!has_object(&parse_pdf(&saved).unwrap(), number), "{x}");
        // In part it cannot be cut out of the cell.
        let part = rect(0, x + 5.0, 245.0, 30.0, 20.0);
        let (original, plan) = pictures(part.clone(), false);
        let error = refusal(&original, plan);
        assert!(
            error.contains("set unsupportedImageFallback to \"remove\""),
            "{error}"
        );
        let (original, plan) = pictures(part, true);
        let (report, saved) = apply(&original, plan);
        assert!(warns(
            &report,
            "with a picture in a tiling pattern went whole"
        ));
        assert!(!has_object(&parse_pdf(&saved).unwrap(), number), "{x}");
    }
}

/// Two by two tiles: beside a box on one of them the others show the same.
#[test]
fn a_texture_stays_where_a_whole_tile_of_it_is_seen() {
    let (original, plan) = pictures(rect(0, 245.0, 205.0, 40.0, 20.0), false);
    let (report, saved) = apply(&original, plan);
    assert_eq!(report.warnings, Vec::<String>::new());
    assert!(has_object(&parse_pdf(&saved).unwrap(), 12));
    // On all four none is whole.
    let (original, plan) = pictures(rect(0, 290.0, 230.0, 20.0, 20.0), false);
    refusal(&original, plan);
}

#[test]
fn a_picture_in_a_soft_mask_goes_with_what_is_painted_through_it() {
    for (x, number) in [(40.0, 13), (140.0, 14)] {
        let whole = rect(0, x - 1.0, 139.0, 62.0, 42.0);
        let (original, plan) = pictures(whole, false);
        let (_, saved) = apply(&original, plan);
        assert!(!has_object(&parse_pdf(&saved).unwrap(), number), "{x}");
        let part = rect(0, x + 5.0, 145.0, 30.0, 20.0);
        let (original, plan) = pictures(part.clone(), false);
        let error = refusal(&original, plan);
        assert!(error.contains("a picture in the soft mask"), "{error}");
        let (original, plan) = pictures(part, true);
        let (report, saved) = apply(&original, plan);
        assert!(warns(&report, "is not shown any more"));
        assert!(!has_object(&parse_pdf(&saved).unwrap(), number), "{x}");
    }
    // All of them, and the photo goes too.
    let all = rect(0, 0.0, 100.0, 400.0, 200.0);
    let (original, plan) = pictures(all, false);
    let (_, saved) = apply(&original, plan);
    assert!(!has_object(&parse_pdf(&saved).unwrap(), PHOTO));
}

/// The picture can be a step further away: in a pattern or a mask that the
/// mask is painted with.
#[test]
fn a_picture_behind_a_soft_mask_goes_like_one_in_it() {
    // The objects that have to go with it.
    for (x, numbers) in [(40.0, [10, 16]), (140.0, [11, 13]), (240.0, [12, 17])] {
        let run = |target, removes| {
            let (_, plan) = pictures(target, removes);
            (fixture("pictures-behind-masks.pdf"), plan)
        };
        let is_gone = |saved: &[u8]| {
            let parsed = parse_pdf(saved).unwrap();
            !numbers.iter().any(|number| has_object(&parsed, *number))
        };
        let (original, plan) = run(rect(0, x - 1.0, 139.0, 62.0, 42.0), false);
        let (report, saved) = apply(&original, plan);
        assert_eq!(report.warnings, Vec::<String>::new(), "{x}");
        assert!(is_gone(&saved), "{x}");
        let part = rect(0, x + 5.0, 145.0, 30.0, 20.0);
        let (original, plan) = run(part.clone(), false);
        let error = refusal(&original, plan);
        assert!(error.contains("a picture in the soft mask"), "{error}");
        let (original, plan) = run(part, true);
        let (report, saved) = apply(&original, plan);
        assert!(warns(&report, "is not shown any more"));
        assert!(is_gone(&saved), "{x}");
        // Beside it nothing happens to it.
        let (original, plan) = run(rect(0, 40.0, 40.0, 35.0, 14.0), false);
        let (_, saved) = apply(&original, plan);
        let parsed = parse_pdf(&saved).unwrap();
        assert!(numbers.iter().all(|number| has_object(&parsed, *number)));
    }
}

/// Appearances and soft masks without resources of their own use those of the
/// page, and then the page does not draw what they name.
#[test]
fn what_only_inheriting_content_names_is_in_use() {
    let original = fixture("inherited-resources.pdf");
    let (report, saved) = apply(&original, plan(vec![over_name(0, 240.0)]));
    assert_eq!(report.warnings, Vec::<String>::new());
    let parsed = parse_pdf(&saved).unwrap();
    for page in &parsed.pages {
        let named = |category: &str| {
            let entries = page.resources.get(category);
            let entries = entries.and_then(|entries| parsed.file.resolve_dict(entries).ok());
            entries.map_or(0, PdfDictionary::len)
        };
        let counts = ["XObject", "Pattern", "ExtGState"].map(named);
        assert_eq!(counts, [1, 1, 1]);
    }
    for number in [12, 15, 16] {
        assert!(has_object(&parsed, number), "{number}");
    }
}

/// The glyph procedures of a Type3 font on another page, which has no target.
#[test]
fn what_only_a_glyph_draws_is_in_use() {
    let photo = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /BitsPerComponent 8 \
         /ColorSpace /DeviceGray",
        "@Pp@",
    );
    let resources = "<< /Font << /F1 5 0 R /T3 12 0 R >> /XObject << /Im1 14 0 R >> >>";
    let sheet = Sheet {
        content: &nora(240),
        objects: vec![
            (
                10,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 11 0 R \
                 /Resources 15 0 R >>"
                    .to_string(),
            ),
            (11, stream("", "BT /T3 40 Tf 40 60 Td (a) Tj ET")),
            (
                12,
                "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] \
                 /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 13 0 R >> \
                 /Encoding << /Differences [97 /a] >> /FirstChar 97 /LastChar 97 \
                 /Widths [1000] >>"
                    .to_string(),
            ),
            (13, stream("", "1000 0 d0 q 900 0 0 900 0 0 cm /Im1 Do Q")),
            (14, photo),
            (15, resources.to_string()),
        ],
        ..Sheet::default()
    };
    let built = String::from_utf8(sheet.build()).unwrap();
    // Both pages have the same resources.
    let own = "/Resources << /Font << /F1 5 0 R >>  >>";
    assert!(built.contains(own));
    let built = built.replacen(own, "/Resources 15 0 R", 1);
    let built = built.replacen("/Count 1 /Kids [3 0 R]", "/Count 2 /Kids [3 0 R 10 0 R]", 1);
    let (report, saved) = apply(&with_new_offsets(&built), plan(vec![over_name(0, 240.0)]));
    assert_eq!(report.warnings, Vec::<String>::new());
    let parsed = parse_pdf(&saved).unwrap();
    assert!(has_object(&parsed, 14));
    let named = &parsed.pages[1].resources["XObject"];
    assert!(parsed.file.resolve_dict(named).unwrap().contains_key("Im1"));
}

/// A layer that no content of the page uses is still one a reader can switch,
/// here a comment.
#[test]
fn a_layer_stays_in_the_list_of_layers() {
    let layers = "/OCProperties << /OCGs [10 0 R 11 0 R] /D << /Order [10 0 R 11 0 R] >> >>";
    let sheet = Sheet {
        catalog: layers,
        page: "/Annots [12 0 R]",
        resources: "/Properties << /L0 10 0 R /L1 11 0 R >>",
        content: &nora(240),
        objects: vec![
            (10, "<< /Type /OCG /Name (Notes) >>".to_string()),
            (11, "<< /Type /OCG /Name (Grid) >>".to_string()),
            (
                12,
                "<< /Type /Annot /Subtype /Square /Rect [9 9 29 29] /OC 10 0 R >>".to_string(),
            ),
        ],
        ..Sheet::default()
    };
    let (report, parsed) = without_nora(&sheet, plan(vec![over_name(0, 240.0)]));
    assert_eq!(report.warnings, Vec::<String>::new());
    assert!(has_object(&parsed, 10) && has_object(&parsed, 11));
    assert!(dictionary(&parsed, 12).contains_key("OC"));
}

/// Any array can be an object of its own, and so can each one in it.
#[test]
fn a_string_is_found_behind_references_to_arrays() {
    let widget = "/Type /Annot /Rect [9 9 29 29] /Subtype /Widget /FT /Ch /T (a) /V (Otto)";
    let form = "/AcroForm << /Fields [10 0 R] >>";
    let direct = "[(Otto) [(b) (Nora Quill)]]";
    for (catalog, first, second, kind) in [
        (
            form,
            format!("<< {widget} /Opt 11 0 R >>"),
            direct.to_string(),
            "choices of form fields",
        ),
        (
            form,
            format!("<< {widget} /Opt {direct} >>"),
            "null".to_string(),
            "choices of form fields",
        ),
        (
            "/Names << /JavaScript 10 0 R >>",
            "<< /Names 11 0 R >>".to_string(),
            "[(Nora Quill) << /S /JavaScript /JS () >>]".to_string(),
            "scripts and files",
        ),
        (
            "/Private [10 0 R]",
            "[11 0 R]".to_string(),
            "[1 (Nora Quill)]".to_string(),
            "other entries",
        ),
    ] {
        let annotations = if catalog == form {
            "/Annots [10 0 R]"
        } else {
            ""
        };
        let content = "BT /F1 20 Tf 80.02 240 Td (Nora Quill) Tj ET";
        let build = |first: &str, second: &str| {
            Sheet {
                catalog,
                page: annotations,
                content,
                objects: vec![(10, first.to_string()), (11, second.to_string())],
                ..Sheet::default()
            }
            .build()
        };
        let (report, _) = apply(&build(&first, &second), over_both());
        let [warning] = &report.warnings[..] else {
            panic!("{kind}: {:?}", report.warnings);
        };
        assert!(warning.contains(kind), "{warning}");
        let other = [&first, &second].map(|text| text.replace("Nora Quill", "Otto Vale"));
        let (report, _) = apply(&build(&other[0], &other[1]), over_both());
        assert_eq!(report.warnings, Vec::<String>::new(), "{kind}");
    }
}

/// An array in the value of a field is no value a list can have, and is told of
/// like any other string.
#[test]
fn a_string_in_an_array_of_a_value_is_told_of() {
    for value in ["[[(Nora Quill)]]", "[11 0 R]"] {
        let field = format!("<< /FT /Ch /T (a) /V {value} >>");
        let sheet = Sheet {
            catalog: "/AcroForm << /Fields [10 0 R] >>",
            content: "BT /F1 20 Tf 80.02 240 Td (Nora Quill) Tj ET",
            objects: vec![(10, field), (11, "[(Nora Quill)]".to_string())],
            ..Sheet::default()
        };
        let (report, _) = apply(&sheet.build(), over_both());
        assert!(warns(&report, "other entries"), "{:?}", report.warnings);
    }
}

/// The document information should be an object of its own and need not be.
#[test]
fn a_direct_document_information_is_searched() {
    let sheet = said_again("", "", "null");
    let built = String::from_utf8(sheet).unwrap();
    let info = "/Root 1 0 R /Info << /Title (Letter to Nora Quill) >>";
    let changed = built.replacen("/Root 1 0 R", info, 1);
    let (report, _) = apply(changed.as_bytes(), over_both());
    assert!(
        warns(&report, "document information"),
        "{:?}",
        report.warnings
    );
}

/// A script can have the name of a destination.
#[test]
fn a_destination_does_not_hide_a_script_of_the_same_name() {
    let names = "/Names << /Dests << /Names [(Nora Quill) [3 0 R /Fit]] >> \
                 /JavaScript << /Names [(Nora Quill) << /S /JavaScript /JS () >>] >> >>";
    let (report, _) = apply(&said_again("", names, "null"), over_both());
    assert!(warns(&report, "destination names"), "{:?}", report.warnings);
    assert!(warns(&report, "scripts and files"), "{:?}", report.warnings);
}

/// A mark beside the target can say the name under any key.
#[test]
fn every_string_of_a_mark_is_cleaned() {
    let content = format!(
        "{}/Artifact << /Type /Pagination /Contents (To Nora) >> BDC 40 40 20 20 re f EMC",
        nora(240)
    );
    let sheet = Sheet {
        content: &content,
        ..Sheet::default()
    };
    let (report, parsed) = without_nora(&sheet, plan(vec![over_name(0, 240.0)]));
    assert_eq!(report.warnings, Vec::<String>::new());
    let marks = page_operations(&parsed);
    assert!(marks.iter().any(|mark| mark.operator == "BDC"));
}

/// What a file calls an annotation can be the resources of another page, and
/// the parent of a widget can be its page.
#[test]
fn what_is_no_annotation_and_no_field_stays() {
    let font = "<< /Font << /F1 5 0 R >> >>";
    let widget = |parent: u32| {
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [80 240 100 250] \
             /Parent {parent} 0 R >>"
        )
    };
    let form = "/AcroForm 12 0 R";
    for (listed, field) in [
        ("[11 0 R]", widget(10)),
        ("[12 0 R 5 0 R 10 0 R]", widget(10)),
        ("[13 0 R]", widget(3)),
        ("[13 0 R]", widget(11)),
        ("[13 0 R]", widget(1)),
    ] {
        let page = format!("/Annots {listed}");
        let sheet = Sheet {
            catalog: form,
            page: &page,
            content: &nora(240),
            objects: vec![
                (
                    10,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Contents 4 0 R \
                     /Resources 11 0 R >>"
                        .to_string(),
                ),
                (11, font.to_string()),
                (12, "<< /Fields [13 0 R] /DA (/F1 9 Tf) >>".to_string()),
                (13, field.clone()),
            ],
            ..Sheet::default()
        };
        let built = String::from_utf8(sheet.build()).unwrap();
        let built = built.replacen("/Count 1 /Kids [3 0 R]", "/Count 2 /Kids [3 0 R 10 0 R]", 1);
        let (_, saved) = apply(&with_new_offsets(&built), plan(vec![over_name(0, 240.0)]));
        let parsed = parse_pdf(&saved).unwrap_or_else(|error| panic!("{listed} {field}: {error}"));
        let resources = &parsed.pages[1].resources;
        let fonts = parsed.file.resolve_dict(&resources["Font"]).unwrap();
        assert!(fonts.contains_key("F1"), "{listed} {field}");
        assert!(dictionary(&parsed, 12).contains_key("DA"));
        let is_listed = listed.contains("13 0 R");
        assert_eq!(has_object(&parsed, 13), !is_listed, "{listed} {field}");
    }
}

/// Chromium puts whatever has an `opacity` into a Form, with the repeating
/// background behind its text. What clips the Form decides whether a whole tile
/// is seen.
#[test]
fn a_texture_in_a_form_stays_where_a_whole_tile_of_it_is_seen() {
    let photo = stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /BitsPerComponent 8 \
         /ColorSpace /DeviceGray",
        "@Pp@",
    );
    let cell = stream(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 40 40] /XStep 40 \
         /YStep 40 /Resources << /XObject << /Im1 12 0 R >> >>",
        "q 40 0 0 40 0 0 cm /Im1 Do Q",
    );
    let run = |entries: &str, before: &str| {
        let drawn = format!("/Pattern cs /P1 scn 0 200 400 100 re f 0 g {}", nora(240));
        let resources = "/Resources << /Font << /F1 5 0 R >> /Pattern << /P1 11 0 R >> >>";
        let form = format!("/Type /XObject /Subtype /Form {entries} {resources}");
        Sheet {
            resources: "/XObject << /X1 10 0 R >>",
            content: &format!("q {before} /X1 Do Q"),
            objects: vec![
                (10, stream(&form, &drawn)),
                (11, cell.clone()),
                (12, photo.clone()),
            ],
            ..Sheet::default()
        }
        .build()
    };
    let whole = "/BBox [0 0 400 300]";
    let over = || plan(vec![over_name(0, 240.0)]);
    for (entries, before) in [
        (whole, ""),
        (whole, "0 200 200 100 re W n"),
        ("/BBox [0 200 200 300]", ""),
    ] {
        let (report, saved) = apply(&run(entries, before), over());
        assert_eq!(report.warnings, Vec::<String>::new(), "{entries} {before}");
        assert_absent_from_bytes(&saved, "Nora");
        assert!(has_object(&parse_pdf(&saved).unwrap(), 11));
    }
    // One row of tiles, which begins a rounding error outside the path.
    let built = String::from_utf8(run(whole, "")).unwrap();
    for (from, to) in [
        ("0 200 400 100 re f", "0 200 400 60 re f "),
        ("/BBox [0 0 40 40]", "/BBox [0 -.0000001 40 39.9999999]"),
    ] {
        assert!(built.contains(from));
        let built = built.replace("0 200 400 100 re f", "0 200 400 60 re f ");
        let (report, saved) = apply(&with_new_offsets(&built.replace(from, to)), over());
        assert_eq!(report.warnings, Vec::<String>::new(), "{to}");
        assert!(has_object(&parse_pdf(&saved).unwrap(), 11));
    }
    // Only the tiles under the name are seen, or nothing says which are.
    for (entries, before) in [
        (whole, "82 236 38 24 re W n"),
        ("/BBox [82 236 120 260]", ""),
        (whole, "0 200 m 400 200 l 200 300 l h W n"),
        (whole, "BT 7 Tr /F1 20 Tf 40 40 Td (Otto) Tj ET"),
    ] {
        let error = refusal(&run(entries, before), over());
        assert!(error.contains("such as a whole background"), "{error}");
    }
}
