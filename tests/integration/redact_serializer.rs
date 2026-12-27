//! Redaction coverage: names and strings as the writer spells them.
//! Fixtures come from `tests/fixtures/specs/serializer.mjs`.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfObject, PdfValue, XrefForm, parse_pdf, serialize_pdf,
};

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
    append_revision(&mut output, objects, &[], "");
    output
}

/// Appends the objects, a cross-reference section for them and a trailer
/// with the `links` (`/Prev`, `/XRefStm`) to other sections. `freed` lists
/// the numbers the revision deletes, with the generation their next use
/// would have. Returns the section's offset.
fn append_revision(
    output: &mut Vec<u8>,
    objects: &[(u32, u16, String)],
    freed: &[(u32, u16)],
    links: &str,
) -> usize {
    let mut rows = String::new();
    for (number, generation) in freed {
        rows.push_str(&format!("{number} 1\n0000000000 {generation:05} f \n"));
    }
    for (number, generation, body) in objects {
        rows.push_str(&format!(
            "{number} 1\n{:010} {generation:05} n \n",
            output.len()
        ));
        output.extend_from_slice(format!("{number} {generation} obj\n{body}\nendobj\n").as_bytes());
    }
    let start = output.len();
    output.extend_from_slice(
        format!(
            "xref\n0 1\n0000000000 65535 f \n{rows}trailer\n<< /Size 20 /Root 1 0 R {links} >>\nstartxref\n{start}\n%%EOF\n"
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

/// One line of 24 pt text with its origin at (72, 600).
fn line(text: &str) -> String {
    stream(&format!("BT /F1 24 Tf 72 600 Td ({text}) Tj ET"))
}

/// Object 4 was deleted and its number used again (7.5.4). The redaction
/// replaces the newer object, and the deleted one, which holds the word too,
/// must not take its place in the file.
#[test]
fn a_deleted_object_does_not_return_when_its_number_is_used_again() {
    for freed_in_between in [false, true] {
        let mut original = b"%PDF-1.4\n".to_vec();
        let mut previous = append_revision(
            &mut original,
            &[
                catalog(),
                pages(),
                (3, 0, page("4 0 R", "5 0 R")),
                (4, 0, line("Secret Draft")),
                (5, 0, font()),
            ],
            &[],
            "",
        );
        if freed_in_between {
            previous = append_revision(
                &mut original,
                &[(3, 0, page("[]", "5 0 R"))],
                &[(4, 1)],
                &format!("/Prev {previous}"),
            );
        }
        append_revision(
            &mut original,
            &[(3, 0, page("4 1 R", "5 0 R")), (4, 1, line("Secret Alpha"))],
            &[],
            &format!("/Prev {previous}"),
        );
        let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
        assert!(!contains(&redacted.saved, b"Draft"));
    }
}

/// The free entry of a deleted object has the generation of its next use, one
/// higher than the object's own. It hides the object all the same (7.5.4).
#[test]
fn a_deleted_object_is_not_written() {
    let mut original = b"%PDF-1.4\n".to_vec();
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, line("Secret Draft")),
            (5, 0, font()),
        ],
        &[],
        "",
    );
    append_revision(
        &mut original,
        &[(3, 0, page("6 0 R", "5 0 R")), (6, 0, line("Secret Alpha"))],
        &[(4, 1)],
        &format!("/Prev {first}"),
    );
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(!contains(&redacted.saved, b"Draft"));
}

/// Object 7 was deleted, and references to it stayed behind. They are null
/// (7.3.10): the document still opens and is still redacted.
#[test]
fn references_to_a_deleted_object_do_not_refuse_the_document() {
    let page_with = |contents: &str, resources: &str, extra: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {contents} /Resources << /Font << /F1 5 0 R {resources} >> >> {extra} >>"
        )
    };
    let form = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [7 0 R] >> >>";
    let (_, _, plain) = catalog();
    for (catalog, page) in [
        (form, page("4 0 R", "5 0 R")),
        (&plain, page("[7 0 R 4 0 R]", "5 0 R")),
        (&plain, page_with("4 0 R", "/F2 7 0 R", "")),
        (&plain, page_with("4 0 R", "", "/Annots [7 0 R]")),
        (&plain, page_with("4 0 R", "", "/Annots 7 0 R")),
    ] {
        let mut original = b"%PDF-1.4\n".to_vec();
        let first = append_revision(
            &mut original,
            &[
                (1, 0, catalog.to_string()),
                pages(),
                (3, 0, page.clone()),
                (4, 0, line("Secret Alpha")),
                (5, 0, font()),
                (7, 0, "<< /Contents (Secret Draft) >>".to_string()),
            ],
            &[],
            "",
        );
        append_revision(&mut original, &[], &[(7, 1)], &format!("/Prev {first}"));
        let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
        assert!(!contains(&redacted.saved, b"Draft"), "{page}");
        assert!(!contains(&redacted.saved, b"7 0 R"), "{page}");
    }
}

/// Dropping a deleted page from `/Kids` would renumber the pages after it.
#[test]
fn a_deleted_page_in_the_page_tree_is_an_error() {
    let mut original = b"%PDF-1.4\n".to_vec();
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            (
                2,
                0,
                "<< /Type /Pages /Count 2 /Kids [7 0 R 3 0 R] >>".to_string(),
            ),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, line("Secret Alpha")),
            (5, 0, font()),
            (7, 0, page("4 0 R", "5 0 R")),
        ],
        &[],
        "",
    );
    append_revision(&mut original, &[], &[(7, 1)], &format!("/Prev {first}"));
    let error = PdfDocument::open(&original)
        .err()
        .expect("page 7 0 is gone");
    assert!(error.to_string().contains("missing object: 7 0"), "{error}");
}

/// The newest revision decides, not the highest generation.
#[test]
fn a_newer_object_with_a_lower_generation_is_the_live_one() {
    let mut original = b"%PDF-1.4\n".to_vec();
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            pages(),
            (3, 0, page("4 1 R", "5 0 R")),
            (4, 1, line("Older Draft")),
            (5, 0, font()),
        ],
        &[],
        "",
    );
    append_revision(
        &mut original,
        &[(3, 0, page("4 0 R", "5 0 R")), (4, 0, line("Secret Alpha"))],
        &[],
        &format!("/Prev {first}"),
    );
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(!contains(&redacted.saved, b"Draft"));
}

/// The page asks for `4 0 R`, and the newest revision made that number
/// `4 1`. The object is missing from the start, not only after a save.
#[test]
fn a_reference_to_a_superseded_generation_is_missing_before_a_save() {
    let mut original = b"%PDF-1.4\n".to_vec();
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, line("Secret Draft")),
            (5, 0, font()),
        ],
        &[],
        "",
    );
    append_revision(
        &mut original,
        &[(4, 1, line("Newer Text"))],
        &[],
        &format!("/Prev {first}"),
    );
    let error = PdfDocument::open(&original)
        .and_then(|document| document.extract_text(0))
        .expect_err("object 4 0 is not in the document");
    assert!(error.to_string().contains("missing object: 4 0"), "{error}");
}

/// Appends object 6, an object stream holding `member` as object 7, and
/// object 8, a cross-reference stream that lists 6, 7 and itself. Returns the
/// offset of the cross-reference stream.
fn append_object_stream(output: &mut Vec<u8>, member: &str) -> usize {
    let container = output.len() as u32;
    output.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /ObjStm /N 1 /First 4 /Length {} >>\nstream\n7 0 {member}\nendstream\nendobj\n",
            member.len() + 4
        )
        .as_bytes(),
    );
    let section = output.len();
    output.extend_from_slice(
        b"8 0 obj\n<< /Type /XRef /Size 20 /Index [6 3] /W [1 4 1] /Root 1 0 R /Length 18 >>\nstream\n",
    );
    for (kind, field) in [(1u8, container), (2, 6), (1, section as u32)] {
        output.push(kind);
        output.extend_from_slice(&field.to_be_bytes());
        output.push(0);
    }
    output.extend_from_slice(b"\nendstream\nendobj\n");
    section
}

/// A hybrid-reference file (7.5.8.4) hides the objects of its cross-reference
/// stream from old readers with free entries, either in the previous section
/// or in the section that names the stream. Neither deletes the object.
#[test]
fn the_free_entries_of_a_hybrid_file_do_not_delete_its_objects() {
    let objects = [
        catalog(),
        pages(),
        (3, 0, page("4 0 R", "7 0 R")),
        (4, 0, line("Secret Alpha")),
    ];
    for generation in [0, 65535] {
        let hidden = [(6, generation), (7, generation), (8, generation)];

        let mut previous_section = b"%PDF-1.5\n".to_vec();
        let first = append_revision(&mut previous_section, &objects, &hidden, "");
        let section = append_object_stream(&mut previous_section, &font());
        append_revision(
            &mut previous_section,
            &[],
            &[],
            &format!("/Prev {first} /XRefStm {section}"),
        );
        assert_redacted(&previous_section, secret(), "Secret", &["Alpha"]);

        let mut same_section = b"%PDF-1.5\n".to_vec();
        let section = append_object_stream(&mut same_section, &font());
        append_revision(
            &mut same_section,
            &objects,
            &hidden,
            &format!("/XRefStm {section}"),
        );
        assert_redacted(&same_section, secret(), "Secret", &["Alpha"]);
    }
}

/// Every object of the object stream has a newer version, so nothing in the
/// document needs the stream, which still holds the old version.
#[test]
fn an_object_stream_of_superseded_objects_is_not_written() {
    let mut original = b"%PDF-1.5\n".to_vec();
    let section = append_object_stream(&mut original, "<< /Note (Secret Draft) >>");
    let first = append_revision(
        &mut original,
        &[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, line("Secret Alpha")),
            (5, 0, font()),
        ],
        &[],
        &format!("/XRefStm {section}"),
    );
    append_revision(
        &mut original,
        &[(7, 0, "<< /Note (Final) >>".to_string())],
        &[],
        &format!("/Prev {first}"),
    );
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(!contains(&redacted.saved, b"Draft"));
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

/// Bytes this thread asked the allocator for. A count of the work done that
/// does not depend on the machine: a parser that reads one part of the file
/// for every entry of a table shows here before it shows as time.
mod allocated {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static BYTES: Cell<usize> = const { Cell::new(0) };
    }

    /// One test may ask for this much in all. Past it the allocation fails and
    /// the test binary ends, so a parser that has lost its limits fails here
    /// and does not take the memory of the machine.
    const HARD_LIMIT: usize = 2 << 30;

    struct Counting;

    // SAFETY: every call goes to `System` unchanged, or fails as an
    // allocation may.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let total = BYTES.try_with(|bytes| {
                bytes.set(bytes.get().saturating_add(layout.size()));
                bytes.get()
            });
            if total.is_ok_and(|total| total > HARD_LIMIT) {
                return std::ptr::null_mut();
            }
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    pub fn during<T>(work: impl FnOnce() -> T) -> (T, usize) {
        let before = BYTES.get();
        let result = work();
        (result, BYTES.get() - before)
    }
}

/// Opens the document, reads its page and saves it, and returns the error or
/// the saved bytes. Fails when that takes more than `limit` bytes of memory
/// in all, or does not end: each of these takes well under a second, and two
/// minutes are for a debug build on a machine that is busy.
fn open_and_save(original: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let bytes = original.to_vec();
    std::thread::spawn(move || {
        let outcome = allocated::during(|| {
            let document = PdfDocument::open(&bytes).map_err(|error| error.to_string())?;
            document
                .extract_text(0)
                .map_err(|error| error.to_string())?;
            document.save().map_err(|error| error.to_string())
        });
        let _ = sender.send(outcome);
    });
    let (result, allocated) = receiver
        .recv_timeout(std::time::Duration::from_secs(120))
        .expect("the engine panicked or did not end within two minutes");
    assert!(
        allocated <= limit,
        "{allocated} bytes allocated for a file of {}",
        original.len()
    );
    result
}

/// A page whose only text, "Secret Alpha", is in a Form with this `/Matrix`.
fn form_with_matrix(matrix: &str) -> Vec<u8> {
    let content = "BT /F1 24 Tf 0 0 Td (Secret Alpha) Tj ET";
    assemble(&[
        catalog(),
        pages(),
        (
            3,
            0,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /X 6 0 R >> >> >>"
                .to_string(),
        ),
        (4, 0, stream("/X Do")),
        (5, 0, font()),
        (
            6,
            0,
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 -10 600 50] /Matrix [{matrix}] /Resources << /Font << /F1 5 0 R >> >> /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ),
    ])
}

/// 7.3.3: PDF has no exponents, no infinity and no "not a number". For `1e2`
/// Ghostscript takes 100, poppler and pdf.js 1 and a stray `e2`. The engine
/// read 100, so the box around the word as pdf.js draws it removed nothing.
/// `inf` and `NaN` were written back as such.
#[test]
fn a_number_pdf_does_not_have_is_refused() {
    let nines = "9".repeat(400);
    for token in [
        "1e2",
        "1E2",
        "1e+2",
        "1.5e2",
        "7e-05",
        "1e999",
        "-1e999",
        "inf",
        "-inf",
        "nan",
        "NaN",
        "Infinity",
        &nines,
        &format!("{nines}.5"),
    ] {
        let error = PdfDocument::open(&form_with_matrix(&format!("1 0 0 1 {token} 600")))
            .err()
            .unwrap_or_else(|| panic!("{token:.20} is no number"))
            .to_string();
        assert!(error.contains("not a number in PDF"), "{error}");
        assert!(error.len() < 200, "the token is cut short in the message");
    }
    for (token, x) in [
        ("72", 72.0),
        ("+72", 72.0),
        ("72.", 72.0),
        ("00072.000", 72.0),
    ] {
        assert_redacted(
            &form_with_matrix(&format!("1.0 0 -.0 1 {token} 600")),
            RedactionPlan {
                targets: vec![rect(0, x + 1.0, 601.0, 84.4, 12.0)],
                mode: Some(RedactionMode::Erase),
                ..Default::default()
            },
            "Secret",
            &["Alpha"],
        );
    }
}

#[test]
fn a_content_number_too_long_to_hold_is_refused() {
    let nines = "9".repeat(400);
    let original = assemble(&[
        catalog(),
        pages(),
        (3, 0, page("4 0 R", "5 0 R")),
        (4, 0, stream(&format!("{nines}.0 0 0 1 0 0 cm"))),
        (5, 0, font()),
    ]);
    let error = PdfDocument::open(&original)
        .expect("opens")
        .extract_text(0)
        .expect_err("the number is infinite")
        .to_string();
    assert!(error.contains("invalid content number"), "{error}");
}

/// The content stream is object 3,000,000. A row for every number up to it
/// takes 60 MB.
#[test]
fn a_high_object_number_does_not_make_the_file_large() {
    let original = fixture("sparse-object-numbers.pdf");
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(redacted.saved.len() < 2 * original.len());
    // 7.5.4: a subsection is a first number and a count.
    assert!(contains(
        &redacted.saved,
        b"xref\n0 4\n0000000000 65535 f \n"
    ));
}

/// The same in the form with a cross-reference stream, whose `/Index` lists
/// the subsections (7.5.8.2), and with the highest number there may be.
#[test]
fn a_high_object_number_survives_in_both_forms() {
    for name in ["simple-text.pdf", "xref-object-stream.pdf"] {
        let mut file = parse_pdf(&fixture(name)).expect("parses").file;
        let ordinary = serialize_pdf(&file).len();
        let high = ObjectRef::new(8_388_607, 0);
        let marker = PdfObject::Value(PdfValue::Array(vec![PdfValue::Integer(7)]));
        file.insert_object(high, marker.clone());
        let (saved, allocated) = allocated::during(|| serialize_pdf(&file));
        assert!(saved.len() < ordinary + 500, "{name}: {}", saved.len());
        assert!(allocated < 4_000_000, "{name}: {allocated}");
        // The object streams of the other form are numbered after the highest
        // object, so a file at the very limit is saved past it.
        if name == "simple-text.pdf" {
            let after = parse_pdf(&saved).expect("parses").file;
            assert_eq!(after.objects, file.objects);
        }
    }
}

/// 7.5.4 wants one subsection in a file without updates, so the ordinary gaps
/// that removed objects leave are filled with free entries.
#[test]
fn an_ordinary_gap_stays_in_one_subsection() {
    let mut file = parse_pdf(&fixture("simple-text.pdf")).expect("parses").file;
    file.insert_object(ObjectRef::new(90_000, 0), PdfObject::Value(PdfValue::Null));
    assert!(contains(&serialize_pdf(&file), b"xref\n0 90001\n"));
}

/// Annex C, Table C.1. Poppler reads up to twice the number, Ghostscript less
/// than half of it.
#[test]
fn an_object_number_no_reader_accepts_is_refused() {
    for number in [8_388_608, 20_000_000, u32::MAX] {
        let original = assemble(&[
            catalog(),
            pages(),
            (3, 0, page(&format!("{number} 0 R"), "5 0 R")),
            (number, 0, line("Secret Alpha")),
            (5, 0, font()),
        ]);
        let error = open_and_save(&original, 1_000_000).expect_err("too high");
        assert!(
            error.contains(&format!("object number {number} is above 8388607")),
            "{error}"
        );
    }
}

/// A document with the highest number there is can be saved, in either form.
/// It has no number left for the content stream of a redaction, and a file
/// that no reader has to open is not written.
#[test]
fn a_document_without_free_numbers_is_saved_or_refused() {
    let highest = ObjectRef::new(8_388_607, 0);
    for name in ["simple-text.pdf", "xref-object-stream.pdf"] {
        let mut file = parse_pdf(&fixture(name)).expect("parses").file;
        file.insert_object(highest, PdfObject::Value(PdfValue::Bool(true)));
        // The classic form adds no object of its own.
        file.xref_form = XrefForm::Classic;
        let mut original = serialize_pdf(&file);
        file.xref_form = XrefForm::Stream;
        let packed = serialize_pdf(&file);
        assert_eq!(packed, original, "{name}: no numbers for object streams");
        for _ in 0..2 {
            let document = PdfDocument::open(&original).expect("opens");
            original = document.save().expect("saves");
            let again = parse_pdf(&original).expect("reads its own file").file;
            assert_eq!(again.objects, file.objects, "{name}");
        }

        let mut document = PdfDocument::open(&original).expect("opens");
        document.apply_redactions(secret()).expect("applies");
        let error = document.save().expect_err("above the limit").to_string();
        assert!(error.contains("no object numbers left"), "{error}");
    }
}

/// The saved file is not linearized (Annex F).
#[test]
fn the_linearization_dictionary_is_not_saved() {
    let original = fixture("linearized.pdf");
    assert!(contains(&original, b"/Linearized") && contains(&original, b"placeholder hint"));
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(!contains(&redacted.saved, b"/Linearized"));
    assert!(!contains(&redacted.saved, b"placeholder hint"));
}

/// Only what Annex F describes goes: a dictionary with a type is something
/// else, and so is a stream that has no `/S` of a hint table.
#[test]
fn a_key_named_linearized_removes_no_other_object() {
    let mut original = fixture("linearized.pdf");
    let at = |needle: &[u8], bytes: &[u8]| {
        bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap()
    };
    let hint_key = at(b"/S 20", &original);
    original[hint_key..hint_key + 5].copy_from_slice(b"/Q 20");
    let saved = serialize_pdf(&parse_pdf(&original).expect("parses").file);
    assert!(contains(&saved, b"placeholder hint"));

    let catalog = "<< /Type /Catalog /Pages 2 0 R /Linearized 1 >>";
    let typed = assemble(&[
        (1, 0, catalog.to_string()),
        pages(),
        (3, 0, page("4 0 R", "5 0 R")),
        (4, 0, line("Secret Alpha")),
        (5, 0, font()),
    ]);
    assert_redacted(&typed, secret(), "Secret", &["Alpha"]);
}

/// Every element of `/W` is a reference (9.7.4.3, 7.3.10). "Secret" in the
/// advances of Helvetica: 667 + 556 + 500 + 333 + 556 + 278 = 2890, 69.36 pt.
/// "Alpha" begins after another 278, at 148.03, where poppler puts it; with
/// the default width of 1000 the box would cover less than half of the word.
#[test]
fn indirect_elements_of_the_cid_widths_are_read() {
    assert_redacted(
        &fixture("type0-indirect-widths.pdf"),
        RedactionPlan {
            targets: vec![rect(0, 73.0, 601.0, 67.36, 12.0)],
            mode: Some(RedactionMode::Erase),
            ..Default::default()
        },
        "Secret",
        &["Alpha"],
    );
}

/// "AB" in a composite font with this `/W`.
fn composite(widths: &str) -> Vec<u8> {
    assemble(&[
        catalog(),
        pages(),
        (3, 0, page("4 0 R", "5 0 R")),
        (4, 0, stream("BT /F1 10 Tf 72 600 Td <00410042> Tj ET")),
        (
            5,
            0,
            "<< /Type /Font /Subtype /Type0 /BaseFont /Demo /Encoding /Identity-H /DescendantFonts [6 0 R] >>"
                .to_string(),
        ),
        (
            6,
            0,
            format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Demo /W [{widths}] >>"),
        ),
    ])
}

/// CIDs were cut to 16 bits: 65601 set the width of 65, and -1 that of 65535.
#[test]
fn a_cid_out_of_range_sets_no_width() {
    for (widths, advance) in [
        ("65 [500]", 5.0),
        ("65 [500] 65601 [900]", 5.0),
        ("65 [500] 65601 65601 900", 5.0),
        ("65 [500] 65535 [1 900 900]", 5.0),
        ("65 [500] 9223372036854775807 [900 900]", 5.0),
        ("-3 70 500", 5.0),
        ("-9223372036854775808 9223372036854775807 500", 5.0),
        ("70 60 500", 10.0),
    ] {
        let document = PdfDocument::open(&composite(widths)).expect("opens");
        let glyphs = document.page_glyphs(0).expect(widths);
        let left = |index: usize| {
            glyphs[index]
                .quad
                .points
                .iter()
                .map(|point| point.x)
                .fold(f64::INFINITY, f64::min)
        };
        assert!((left(1) - left(0) - advance).abs() < 1e-9, "{widths}");
    }
    for widths in ["65 [500 7 0 R]", "7 0 R [500]", "65 70 7 0 R", "65 [(x)]"] {
        let document = PdfDocument::open(&composite(widths)).expect("opens");
        assert!(document.page_glyphs(0).is_err(), "{widths}");
    }
}

/// Each of these made the parser do far more than the file is worth: it
/// panicked, asked for exabytes, overflowed the stack, or read one part of
/// the file for each entry of a table.
#[test]
fn hostile_sizes_are_refused_in_bounded_memory() {
    let document = |extra: &[(u32, u16, String)]| {
        let mut objects = vec![
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, line("Secret Alpha")),
            (5, 0, font()),
        ];
        objects.extend_from_slice(extra);
        assemble(&objects)
    };
    let with_stream = |contents: String| {
        assemble(&[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, contents),
            (5, 0, font()),
        ])
    };
    let with_content = |entries: &str, data: &str| {
        with_stream(format!(
            "<< /Length {} {entries} >>\nstream\n{data}\nendstream",
            data.len()
        ))
    };

    // One object for 20,000 numbers, 100,000 bytes long.
    let mut one_offset = b"%PDF-1.4\n".to_vec();
    append_revision(
        &mut one_offset,
        &[catalog(), pages(), (3, 0, "null".to_string())],
        &[],
        "",
    );
    let offset = one_offset.len();
    one_offset
        .extend_from_slice(format!("4 0 obj\n({})\nendobj\n", "x".repeat(100_000)).as_bytes());
    let rows = format!("{offset:010} 00000 n \n").repeat(20_000);
    let start = one_offset.len();
    one_offset.extend_from_slice(
        format!("xref\n4 20000\n{rows}trailer\n<< /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
            .as_bytes(),
    );

    // 5,000 streams that begin inside each other and share one end.
    let mut inside = b"%PDF-1.4\n".to_vec();
    let mut rows = String::new();
    for number in 10..5_010 {
        rows.push_str(&format!("{:010} 00000 n \n", inside.len()));
        inside.extend_from_slice(format!("{number} 0 obj <<>> stream\n").as_bytes());
    }
    inside.extend_from_slice(b"\nendstream endobj\n");
    let start = inside.len();
    inside.extend_from_slice(
        format!("xref\n10 5000\n{rows}trailer\n<< /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
            .as_bytes(),
    );

    // 5,000 short sections, each with a /Prev to another byte of the space in
    // front of one table of 20,000 rows. No offset repeats, so no visited set
    // ends the walk.
    let (links, table_rows) = (5_000, 20_000);
    let mut chain = b"%PDF-1.4\n".to_vec();
    let space = chain.len();
    chain.resize(space + links, b' ');
    chain.extend_from_slice(
        format!(
            "xref\n0 {table_rows}\n{}trailer\n<< /Root 1 0 R >>\n",
            "0000000000 65535 f \n".repeat(table_rows)
        )
        .as_bytes(),
    );
    let mut previous = space;
    for link in 1..links {
        let start = chain.len();
        chain.extend_from_slice(
            format!(
                "xref\ntrailer\n<< /Root 1 0 R /XRefStm {previous} /Prev {} >>\n",
                space + link
            )
            .as_bytes(),
        );
        previous = start;
    }
    chain.extend_from_slice(format!("startxref\n{previous}\n%%EOF\n").as_bytes());

    // A million free numbers in a kilobyte. A tree node for each takes 100 MB.
    let packed = pdf_objects::stream::flate_encode(&vec![0; 1_000_000]).expect("compresses");
    let mut free_rows = format!(
        "%PDF-1.5\n8 0 obj\n<< /Type /XRef /Root 1 0 R /Size 1000000 /W [1 0 0] /Filter /FlateDecode /Length {} >>\nstream\n",
        packed.len()
    )
    .into_bytes();
    free_rows.extend_from_slice(&packed);
    free_rows.extend_from_slice(b"\nendstream\nendobj\nstartxref\n9\n%%EOF\n");

    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let object_stream = |entries: &str, data: &str| {
        let mut output = b"%PDF-1.5\n".to_vec();
        let container = output.len() as u32;
        output.extend_from_slice(
            format!(
                "6 0 obj\n<< /Type /ObjStm {entries} /Length {} >>\nstream\n{data}\nendstream\nendobj\n",
                data.len()
            )
            .as_bytes(),
        );
        let start = output.len();
        output.extend_from_slice(
            b"8 0 obj\n<< /Type /XRef /Size 9 /Index [6 2] /W [1 4 1] /Root 1 0 R /Length 12 >>\nstream\n",
        );
        for (kind, field) in [(1u8, container), (2, 6)] {
            output.push(kind);
            output.extend_from_slice(&field.to_be_bytes());
            output.push(0);
        }
        output.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n").as_bytes(),
        );
        output
    };
    let xref_stream = |entries: &str| {
        format!(
            "%PDF-1.5\n8 0 obj\n<< /Type /XRef /Root 1 0 R /Length 6 {entries} >>\nstream\nabcdef\nendstream\nendobj\nstartxref\n9\n%%EOF\n"
        )
        .into_bytes()
    };

    for (name, original, message) in [
        ("one offset", one_offset, "overlap"),
        ("streams in streams", inside, "overlap"),
        ("section chain", chain, "overlap"),
        ("free rows", free_rows, "missing object: 1 0"),
        (
            "nested object",
            document(&[(7, 0, nested(100_000))]),
            "nested more than 256 deep",
        ),
        (
            "nested dictionaries",
            document(&[(7, 0, "<</A".repeat(100_000))]),
            "nested more than 256 deep",
        ),
        (
            "nested operand",
            with_content("", &nested(100_000)),
            "nested more than 256 deep",
        ),
        (
            "nested member",
            object_stream("/N 1 /First 4", &format!("7 0 {}", nested(100_000))),
            "nested more than 256 deep",
        ),
        (
            "/N",
            object_stream("/N 4611686018427387904 /First 4", "7 0 null"),
            "expected token",
        ),
        (
            "/N",
            // 320 GB at 16 bytes each, which 0.11.0 asked for.
            object_stream("/N 20000000000 /First 4", "7 0 null"),
            "expected token",
        ),
        (
            "/N",
            object_stream("/N -1 /First 4", "7 0 null"),
            "ObjStm N -1",
        ),
        (
            "/First",
            object_stream("/N 1 /First -4", "7 0 null"),
            "ObjStm First -4",
        ),
        ("/W", xref_stream("/Size 2 /W [-1 1 1]"), "0 to 8 bytes"),
        (
            "/W",
            xref_stream("/Size 2 /W [1 9223372036854775807 9223372036854775807]"),
            "0 to 8 bytes",
        ),
        ("/Size", xref_stream("/Size -1 /W [1 1 1]"), "Size -1"),
        (
            "/Size",
            xref_stream("/Size 4294967295 /W [1 1 1]"),
            "shorter than declared",
        ),
        (
            "/Index",
            xref_stream("/Size 9 /W [1 1 1] /Index [0 2 5 4294967295]"),
            "shorter than declared",
        ),
        (
            "/Index",
            xref_stream("/Size 9 /W [1 1 1] /Index [4294967295 2]"),
            "",
        ),
        (
            "/Columns",
            with_content(
                "/DecodeParms << /Predictor 2 /Columns 4294967296 /Colors 4294967296 >>",
                "abcd",
            ),
            "row length mismatch",
        ),
        (
            "/Columns",
            with_content(
                "/DecodeParms << /Predictor 2 /Columns -1 /Colors -4 >>",
                "abcd",
            ),
            "must be positive",
        ),
        (
            "/Columns",
            with_content(
                "/DecodeParms << /Predictor 12 /Columns 9223372036854775807 /Colors 9223372036854775807 >>",
                "abcd",
            ),
            "row length mismatch",
        ),
        (
            "/Filter",
            with_content(&format!("/Filter [{}]", "/AHx ".repeat(17)), "41>"),
            "more than 16 filters",
        ),
        (
            "CID ranges",
            composite(&"0 65535 500 ".repeat(1_000)),
            "more than 1048576 widths",
        ),
    ] {
        let limit = 8_000_000 + 40 * original.len();
        let error = open_and_save(&original, limit)
            .err()
            .unwrap_or_else(|| panic!("{name}: accepted"));
        assert!(error.contains(message), "{name}: {error}");
    }

    // What says how long the data is, is not what reserves the memory.
    let too_long = with_stream(
        "<< /Length 9223372036854775807 >>\nstream\nBT /F1 24 Tf 72 600 Td (Secret Alpha) Tj ET\nendstream"
            .to_string(),
    );
    assert_redacted(&too_long, secret(), "Secret", &["Alpha"]);
    // The deepest nesting that is read is also written.
    let deepest = document(&[(7, 0, nested(256))]);
    let saved = open_and_save(&deepest, 8_000_000).expect("256 levels are read");
    assert!(contains(&saved, nested(256).as_bytes()));
}

/// A stream of `data`, compressed. The result is not text, so not a `String`.
fn packed(entries: &str, data: &[u8]) -> Vec<u8> {
    let data = pdf_objects::flate_encode(data).expect("compresses");
    let mut output = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
    output.extend_from_slice(&data);
    output.extend_from_slice(b"\nendstream");
    output
}

/// One page whose content is object 4 and whose resources are `resources`,
/// with bodies that need not be text. Object 8 is the member of the object
/// stream 7 when there is one.
fn assemble_packed(contents: &str, resources: &str, objects: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {contents} /Resources {resources} >>"
    );
    let mut bodies = vec![
        (1, catalog().2.into_bytes()),
        (2, pages().2.into_bytes()),
        (3, page.into_bytes()),
        (5, font().into_bytes()),
    ];
    bodies.extend_from_slice(objects);
    let mut output = b"%PDF-1.5\n".to_vec();
    let mut rows = Vec::new();
    let mut index = String::new();
    for (number, body) in bodies {
        index.push_str(&format!("{number} 1 "));
        rows.push(1);
        rows.extend_from_slice(&(output.len() as u32).to_be_bytes());
        rows.push(0);
        output.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        output.extend_from_slice(&body);
        output.extend_from_slice(b"\nendobj\n");
        if number == 7 {
            index.push_str("8 1 ");
            rows.extend_from_slice(&[2, 0, 0, 0, 7, 0]);
        }
    }
    let start = output.len();
    output.extend_from_slice(b"9 0 obj\n");
    output.extend_from_slice(&packed(
        &format!(
            "/Type /XRef /Size 10 /Index [{index}] /W [1 4 1] /Root 1 0 R /Filter /FlateDecode"
        ),
        &rows,
    ));
    output.extend_from_slice(format!("\nendobj\nstartxref\n{start}\n%%EOF\n").as_bytes());
    output
}

/// `<</A 0>>` is nine bytes, compresses to almost none and takes 700 in
/// memory, twenty times as much as the number in it. Five million of them,
/// in 65 kB, took more than the four gigabytes a browser tab has. Only the
/// hard stop of the allocator bounds these: up to the limit they do cost.
#[test]
fn small_dictionaries_are_paid_for_by_their_size() {
    let many = "<</A 0>>".repeat(5_500_000);
    let member = packed(
        "/Type /ObjStm /N 1 /First 4 /Filter /FlateDecode",
        format!("8 0 [{many}]").as_bytes(),
    );
    let text = (4, line("Secret Alpha").into_bytes());
    let resources = "<< /Font << /F1 5 0 R >> >>";
    for (name, original, message) in [
        (
            "object",
            assemble_packed("4 0 R", resources, &[text, (7, member)]),
            "holds too many values",
        ),
        (
            "content",
            assemble_packed(
                "4 0 R",
                resources,
                &[(
                    4,
                    packed("/Filter /FlateDecode", format!("[{many}]").as_bytes()),
                )],
            ),
            "holds too many operands",
        ),
    ] {
        let error = open_and_save(&original, usize::MAX)
            .err()
            .unwrap_or_else(|| panic!("{name}: accepted"));
        assert!(error.contains(message), "{name}: {error}");
    }
}

/// A `q` is two bytes and the state it saves 300, and a letter is one byte and
/// its glyph 300. Neither is in the operators and operands themselves.
#[test]
fn what_an_operator_makes_the_engine_keep_is_limited() {
    let page_of = |content: String| {
        assemble(&[
            catalog(),
            pages(),
            (3, 0, page("4 0 R", "5 0 R")),
            (4, 0, stream(&content)),
            (5, 0, font()),
        ])
    };
    let text = "BT /F1 24 Tf 72 600 Td (Secret Alpha) Tj ET";
    let saved = |depth: usize| page_of(format!("{}{text}", "q ".repeat(depth)));
    let error = open_and_save(&saved(65_537), usize::MAX).expect_err("one too deep");
    assert!(error.contains("more than 65536 deep"), "{error}");
    assert_redacted(&saved(65_536), secret(), "Secret", &["Alpha"]);
    // As many as one likes when each is restored.
    let balanced = page_of(format!("{}{text}", "q Q ".repeat(65_537)));
    assert_redacted(&balanced, secret(), "Secret", &["Alpha"]);

    let shown = page_of(format!(
        "BT /F1 24 Tf 72 600 Td ({}) Tj ET",
        "A".repeat(1_700_000)
    ));
    let error = open_and_save(&shown, usize::MAX).expect_err("too much text");
    assert!(error.contains("too many operands"), "{error}");
}

/// `/Contents` names a stream of four megabytes of spaces a thousand times,
/// and an `/ASCIIHexDecode` makes nothing of them. No limit on the length of
/// the content ends that, so it is decoded once.
#[test]
fn a_content_stream_named_again_is_decoded_once() {
    let mut spaces = vec![b' '; 4_000_000];
    spaces.push(b'>');
    let nothing = packed("/Filter [/FlateDecode /ASCIIHexDecode]", &spaces);
    let original = assemble_packed(
        &format!("[{} 4 0 R]", "6 0 R ".repeat(1_000)),
        "<< /Font << /F1 5 0 R >> >>",
        &[(4, line("Secret Alpha").into_bytes()), (6, nothing)],
    );
    open_and_save(&original, 60_000_000).expect("one page of text");
    assert_redacted(&original, secret(), "Secret", &["Alpha"]);

    // It still counts as often as it is named: the word is drawn, the origin
    // moves down by 100 pt, and the word is drawn again.
    let twice = assemble_packed(
        "[4 0 R 6 0 R 4 0 R]",
        "<< /Font << /F1 5 0 R >> >>",
        &[
            (4, line("Secret").into_bytes()),
            (6, stream("1 0 0 1 0 -100 cm").into_bytes()),
        ],
    );
    let page = PdfDocument::open(&twice).unwrap().extract_text(0).unwrap();
    let bottoms: Vec<f64> = page.items.iter().map(|item| item.bbox.y.round()).collect();
    assert_eq!(bottoms.len(), 2, "{bottoms:?}");
    assert_eq!(bottoms[0] - bottoms[1], 100.0, "{bottoms:?}");
}

/// Generators give all pages one dictionary with every image of the document.
/// A copy for each of 3,000 pages is nine million references.
#[test]
fn pages_that_share_resources_share_the_copy() {
    let count = 3_000;
    let names: String = (0..count)
        .map(|image| format!("/I{image} 6 0 R "))
        .collect();
    let kids: String = (0..count)
        .map(|page| format!("{} 0 R ", 10 + page))
        .collect();
    let mut objects = vec![
        catalog(),
        (
            2,
            0,
            format!("<< /Type /Pages /Count {count} /Kids [{kids}] /MediaBox [0 0 612 792] /Resources 7 0 R >>"),
        ),
        (4, 0, line("Secret Alpha")),
        (5, 0, font()),
        (
            6,
            0,
            "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /ColorSpace /DeviceGray /Length 1 >>\nstream\n0\nendstream"
                .to_string(),
        ),
        (7, 0, format!("<< /Font << /F1 5 0 R >> /XObject << {names} >> >>")),
    ];
    for page in 0..count {
        objects.push((
            10 + page,
            0,
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_string(),
        ));
    }
    let original = assemble(&objects);
    let saved = open_and_save(&original, 8_000_000 + 40 * original.len()).expect("opens");

    // A label adds a font to the resources of the first page and of no other.
    let mut document = PdfDocument::open(&saved).expect("opens");
    let plan = RedactionPlan {
        overlay_text: Some("label".to_string()),
        mode: Some(RedactionMode::Redact),
        ..secret()
    };
    document.apply_redactions(plan).expect("applies");
    let file = parse_pdf(&document.save().expect("saves")).expect("opens");
    let fonts = |page: usize| {
        let fonts = file.pages[page].resources.get("Font").expect("fonts");
        file.file.resolve_dict(fonts).expect("a dictionary").len()
    };
    assert_eq!((fonts(0), fonts(1), fonts(2_999)), (2, 1, 1));
}

/// Parse, write, parse: the objects of every committed fixture, and of the
/// file written from them, are the same.
#[test]
fn every_fixture_reads_back_as_the_same_objects() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut read = 0;
    for entry in std::fs::read_dir(folder).expect("the fixtures") {
        let path = entry.expect("an entry").path();
        if path.extension().is_none_or(|extension| extension != "pdf") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let before = parse_pdf(&std::fs::read(&path).unwrap())
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .file;
        let once = parse_pdf(&serialize_pdf(&before))
            .unwrap_or_else(|error| panic!("{name}, saved: {error}"))
            .file;
        assert_eq!(before.objects, once.objects, "{name}");
        assert_eq!(
            before.trailer.get("Root"),
            once.trailer.get("Root"),
            "{name}"
        );
        assert_eq!(
            before.trailer.get("Info"),
            once.trailer.get("Info"),
            "{name}"
        );
        let twice = parse_pdf(&serialize_pdf(&once)).expect("saves again").file;
        assert_eq!(before.objects, twice.objects, "{name}");
        read += 1;
    }
    assert!(read > 80, "only {read} fixtures were found");
}
