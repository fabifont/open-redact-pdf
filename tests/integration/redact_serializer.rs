//! Redaction coverage: names and strings as the writer spells them.
//! Fixtures come from `tests/fixtures/specs/serializer.mjs`.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};
use pdf_objects::{ObjectRef, PdfDictionary, PdfObject, PdfValue, parse_pdf, serialize_pdf};

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// "Secret" at (72, 600): six characters of 14.4 pt, 24 pt high. The box
/// stays inside the word on every side.
fn secret() -> RedactionPlan {
    let target: RedactionTarget = rect(0, 73.0, 601.0, 84.4, 12.0);
    RedactionPlan {
        targets: vec![target],
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    }
}

/// A classic PDF from hand-written object bodies, generations included.
fn assemble(objects: &[(u32, u16, String)]) -> Vec<u8> {
    let mut output = b"%PDF-1.4\n".to_vec();
    append_revision(&mut output, objects, None);
    output
}

/// Appends the objects, a cross-reference section for them and a trailer.
/// Returns the section's offset, for the next revision's `/Prev`.
fn append_revision(
    output: &mut Vec<u8>,
    objects: &[(u32, u16, String)],
    prev: Option<usize>,
) -> usize {
    let mut rows = String::new();
    for (number, generation, body) in objects {
        rows.push_str(&format!(
            "{number} 1\n{:010} {generation:05} n \n",
            output.len()
        ));
        output.extend_from_slice(format!("{number} {generation} obj\n{body}\nendobj\n").as_bytes());
    }
    let start = output.len();
    let prev = prev.map_or(String::new(), |offset| format!(" /Prev {offset}"));
    output.extend_from_slice(
        format!(
            "xref\n0 1\n0000000000 65535 f \n{rows}trailer\n<< /Size 20 /Root 1 0 R{prev} >>\nstartxref\n{start}\n%%EOF\n"
        )
        .as_bytes(),
    );
    start
}

fn stream(data: &str) -> String {
    format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len())
}

fn font() -> String {
    format!(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 126 /Widths [{}] >>",
        "600 ".repeat(95)
    )
}

fn page(contents: &str, font: &str) -> String {
    format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {contents} /Resources << /Font << /F1 {font} >> >> >>"
    )
}

fn catalog() -> (u32, u16, String) {
    (1, 0, "<< /Type /Catalog /Pages 2 0 R >>".to_string())
}

fn pages() -> (u32, u16, String) {
    (
        2,
        0,
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
    )
}

#[test]
fn resources_with_escaped_names_keep_resolving() {
    let redacted = assert_redacted(
        &fixture("escaped-names.pdf"),
        secret(),
        "Secret",
        &["Alpha", "Form Delta", "Quiet Beta", "Loud Gamma"],
    );
    // Page 2 is not rewritten, so its content stream still says /T#E8 and
    // /T#E9. The resource keys have to be spelled with the same bytes.
    for key in ["/F#201 ", "/X#2F#231 ", "/F#28x#29 ", "/T#E8 ", "/T#E9 "] {
        assert!(
            contains(&redacted.saved, key.as_bytes()),
            "{key} is not a key of the saved file"
        );
    }
}

#[test]
fn a_save_keeps_every_object_of_a_file_with_escaped_names() {
    let original = fixture("escaped-names.pdf");
    let saved = PdfDocument::open(&original)
        .expect("opens")
        .save()
        .expect("saves");
    let before = parse_pdf(&original).expect("parses").file;
    let after = parse_pdf(&saved).expect("the saved file parses").file;
    assert_eq!(before.objects, after.objects);

    let PdfObject::Value(PdfValue::Dictionary(tree)) = &after.objects[&ObjectRef::new(10, 0)]
    else {
        panic!("object 10 is the structure tree root");
    };
    let role_map = tree["RoleMap"].as_dictionary().expect("a dictionary");
    assert_eq!(role_map.len(), 8, "no two keys may fold into one");
    assert_eq!(role_map["Text body"].as_name(), Some("P"));
    assert_eq!(role_map["caf\u{e9}"].as_name(), Some("Span"));
}

/// ISO 32000-1 7.3.5: '#' and every byte outside '!'..'~' are written as
/// #xx, and so is a delimiter (7.2.2), which would end the name.
#[test]
fn every_byte_value_survives_in_a_name() {
    let entries: String = (0..=255u8)
        .map(|byte| format!("/K#{byte:02x} {byte} "))
        .collect();
    let names: String = (0..=255u8).map(|byte| format!("/V#{byte:02x} ")).collect();
    let original = assemble(&[
        (
            1,
            0,
            format!("<< /Type /Catalog /Pages 2 0 R /Keys << {entries}>> /Names [{names}] >>"),
        ),
        (2, 0, "<< /Type /Pages /Count 0 /Kids [] >>".to_string()),
    ]);
    let before = parse_pdf(&original).expect("parses").file;
    let saved = serialize_pdf(&before);
    let after = parse_pdf(&saved).expect("the saved file parses").file;
    assert_eq!(before.objects, after.objects);
    let catalog = after.get_dictionary(ObjectRef::new(1, 0)).unwrap();
    assert_eq!(
        catalog["Keys"].as_dictionary().unwrap().len(),
        256,
        "no two keys may fold into one"
    );

    for byte in 0..=255u8 {
        let plain = (b'!'..=b'~').contains(&byte) && !b"#()<>[]{}/%".contains(&byte);
        let spelled = if plain {
            (byte as char).to_string()
        } else {
            format!("#{byte:02X}")
        };
        for expected in [format!("/K{spelled} {byte} "), format!("/V{spelled}")] {
            assert!(
                contains(&saved, expected.as_bytes()),
                "byte {byte:#04x} should be spelled {expected:?}"
            );
        }
    }
}

#[test]
fn an_object_with_a_generation_is_found_again() {
    let original = assemble(&[
        catalog(),
        pages(),
        (3, 0, page("4 0 R", "5 2 R")),
        (4, 0, stream("BT /F1 24 Tf 72 600 Td (Secret Alpha) Tj ET")),
        (5, 2, font()),
    ]);
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    // 7.5.4: the entry carries the generation of the object it points at.
    assert!(contains(&redacted.saved, b" 00002 n \n"));
}

/// Object 4 was deleted and its number used again. Only the newer object is
/// in the document, so the older one must not travel along in the file.
#[test]
fn a_superseded_generation_is_not_written() {
    let mut original = b"%PDF-1.4\n".to_vec();
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, stream("BT /F1 24 Tf 72 600 Td (Older Draft) Tj ET")),
            (5, 0, font()),
        ],
        None,
    );
    append_revision(
        &mut original,
        &[
            (3, 0, page("4 1 R", "5 0 R")),
            (4, 1, stream("BT /F1 24 Tf 72 600 Td (Newer Text) Tj ET")),
        ],
        Some(first),
    );
    let saved = PdfDocument::open(&original)
        .expect("opens")
        .save()
        .expect("saves");
    let reopened = PdfDocument::open(&saved).expect("the saved file opens");
    assert_eq!(
        reopened.extract_text(0).expect("extracts").text.trim(),
        "Newer Text"
    );
    assert!(!contains(&saved, b"Older Draft"));
}

/// Cross-reference stream columns have to hold the largest object number and
/// generation as well as the largest offset (7.5.8.2). A document cut out of
/// a larger one is short and keeps its high numbers.
#[test]
fn an_xref_stream_holds_high_object_numbers_and_generations() {
    for added in [ObjectRef::new(70_000, 0), ObjectRef::new(90, 300)] {
        let mut file = parse_pdf(&fixture("xref-object-stream.pdf"))
            .expect("parses")
            .file;
        file.insert_object(
            added,
            PdfObject::Value(PdfValue::Dictionary(PdfDictionary::from([(
                "Marker".to_string(),
                PdfValue::Integer(1),
            )]))),
        );
        let saved = serialize_pdf(&file);
        assert!(saved.len() < 65_536, "the offsets need two bytes at most");
        let after = parse_pdf(&saved)
            .unwrap_or_else(|error| panic!("with object {added:?}: {error}"))
            .file;
        assert_eq!(after.objects.get(&added), file.objects.get(&added));
    }
}

/// 1/2048 is the scale of a font or drawing in 2048 units per em. Cut to six
/// decimals it is 0.000488, which moves everything by 0.06 %.
#[test]
fn a_small_scale_keeps_its_value() {
    let original = assemble(&[
        catalog(),
        pages(),
        (3, 0, page("4 0 R", "5 0 R")),
        (
            4,
            0,
            // 72 * 2048, 600 * 2048 and 24 * 2048.
            stream(
                "q 0.00048828125 0 0 0.00048828125 0 0 cm BT /F1 49152 Tf 147456 1228800 Td (Secret Alpha) Tj ET Q",
            ),
        ),
        (5, 0, font()),
    ]);
    assert_redacted(&original, secret(), "Secret", &["Alpha"]);
}
