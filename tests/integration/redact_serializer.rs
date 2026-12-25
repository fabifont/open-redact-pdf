//! Redaction coverage: names and strings as the writer spells them.
//! Fixtures come from `tests/fixtures/specs/serializer.mjs`.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};
use pdf_objects::{ObjectRef, PdfObject, PdfValue, parse_pdf, serialize_pdf};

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

/// A classic PDF from hand-written object bodies, numbered from 1.
fn assemble(bodies: &[String]) -> Vec<u8> {
    let mut output = b"%PDF-1.4\n".to_vec();
    let mut rows = String::new();
    for (index, body) in bodies.iter().enumerate() {
        rows.push_str(&format!("{:010} 00000 n \n", output.len()));
        output.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let start = output.len();
    let size = bodies.len() + 1;
    output.extend_from_slice(
        format!(
            "xref\n0 {size}\n0000000000 65535 f \n{rows}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
        )
        .as_bytes(),
    );
    output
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
        format!("<< /Type /Catalog /Pages 2 0 R /Keys << {entries}>> /Names [{names}] >>"),
        "<< /Type /Pages /Count 0 /Kids [] >>".to_string(),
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
