//! What a small file may make the engine do: for each field of
//! `ResourceLimits`, a file of a few kilobytes that passes it, and how much
//! memory that took.
//!
//! The memory is measured by the allocator of this test binary, and not by
//! what the engine says it charged.

mod common;

use std::time::Duration;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{
    PdfCredential, PdfDocument, PdfError, RedactionMode, RedactionPlan, ResourceLimits, limits,
};
use pdf_objects::{PdfStream, PdfValue, decode_samples, decode_stream, parse_pdf, serialize_pdf};
use pdf_targets::normalize_plan;

/// The bytes a thread holds, and the most it held.
mod held {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static NOW: Cell<isize> = const { Cell::new(0) };
        static MOST: Cell<isize> = const { Cell::new(0) };
    }

    struct Counting;

    fn count(change: isize) {
        let _ = NOW.try_with(|now| {
            now.set(now.get() + change);
            let _ = MOST.try_with(|most| most.set(most.get().max(now.get())));
        });
    }

    /// One thread may hold this much. A file that has lost its limit fails
    /// here and does not take the memory of the machine.
    const HARD_LIMIT: isize = 1 << 30;

    fn is_too_much(more: usize) -> bool {
        NOW.try_with(|now| now.get() + more as isize > HARD_LIMIT)
            .unwrap_or(false)
    }

    // SAFETY: every call goes to `System` unchanged, or fails as an
    // allocation may.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if is_too_much(layout.size()) {
                return std::ptr::null_mut();
            }
            count(layout.size() as isize);
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            count(-(layout.size() as isize));
            unsafe { System.dealloc(pointer, layout) }
        }
        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            if is_too_much(size.saturating_sub(layout.size())) {
                return std::ptr::null_mut();
            }
            count(size as isize - layout.size() as isize);
            unsafe { System.realloc(pointer, layout, size) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    /// The most `work` holds at any time on top of what is there already.
    pub fn during<T>(work: impl FnOnce() -> T) -> (T, usize) {
        let before = NOW.get();
        MOST.set(before);
        let result = work();
        (result, (MOST.get() - before) as usize)
    }
}

/// The classic file of these objects, numbered from 1. The bodies need not be
/// text.
fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut output = b"%PDF-1.7\n".to_vec();
    let mut rows = String::new();
    for (index, body) in objects.iter().enumerate() {
        rows.push_str(&format!("{:010} 00000 n \n", output.len()));
        output.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        output.extend_from_slice(body);
        output.extend_from_slice(b"\nendobj\n");
    }
    let start = output.len();
    let size = objects.len() + 1;
    output.extend_from_slice(
        format!(
            "xref\n0 {size}\n0000000000 65535 f \n{rows}trailer\n<< /Size {size} /Root 1 0 R >>\n\
             startxref\n{start}\n%%EOF\n"
        )
        .as_bytes(),
    );
    output
}

fn packed(entries: &str, data: &[u8]) -> Vec<u8> {
    let data = pdf_objects::flate_encode(data).expect("compresses");
    let mut output = format!(
        "<< {entries} /Filter /FlateDecode /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    output.extend_from_slice(&data);
    output.extend_from_slice(b"\nendstream");
    output
}

const HELVETICA: &str =
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// A page whose content is object 4 and whose font /F1 is object 5. `more`
/// are the objects from 6 on.
fn page_with(font: &str, resources: &str, content: &[u8], more: Vec<Vec<u8>>) -> Vec<u8> {
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> {resources} >> >>"
    );
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        page.into_bytes(),
        packed("", content),
        font.as_bytes().to_vec(),
    ];
    objects.extend(more);
    assemble(&objects)
}

const LINE: &str = "BT /F1 24 Tf 72 600 Td (Secret Alpha) Tj ET\n";

fn secret() -> RedactionPlan {
    // "Secret" in the AFM advances of Helvetica at 24 pt: 667 + 556 + 500 +
    // 333 + 556 + 278 = 2890, 69.36 pt.
    RedactionPlan {
        targets: vec![rect(0, 73.0, 601.0, 67.36, 12.0)],
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    }
}

/// Opens the document, reads its page and redacts it, on a thread of its own,
/// and says what refused it and how much memory was held.
fn refusal(original: Vec<u8>, limits: ResourceLimits) -> (Option<PdfError>, usize) {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let run = || {
            let credential = PdfCredential::Password(b"");
            let mut document = PdfDocument::open_with_limits(&original, credential, limits)?;
            document.extract_text(0)?;
            document.apply_redactions(secret())?;
            document.save()
        };
        let (result, most) = held::during(run);
        let _ = sender.send((result.err(), most));
    });
    receiver
        .recv_timeout(Duration::from_secs(300))
        .expect("the engine panicked or did not end")
}

fn limit_of(error: &PdfError) -> &'static str {
    match error {
        PdfError::LimitExceeded { limit, .. } => limit,
        other => panic!("refused for another reason: {other}"),
    }
}

const MB: usize = 1 << 20;

/// Each file is small and asks for more than one field allows by default.
#[test]
fn a_small_file_that_asks_for_too_much_is_refused_by_name() {
    let form = |entries: &str, content: &str| {
        packed(
            &format!("/Type /XObject /Subtype /Form /BBox [0 0 612 792] {entries}"),
            content.as_bytes(),
        )
    };
    let type0 = |cmap: Vec<u8>, content: &str| {
        page_with(
            "<< /Type /Font /Subtype /Type0 /BaseFont /Demo /Encoding /Identity-H \
             /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Demo /DW 500 >>] \
             /ToUnicode 6 0 R >>",
            "",
            content.as_bytes(),
            vec![cmap],
        )
    };
    let image = |entries: &str, data: Vec<u8>| {
        let entries = format!(
            "<< /Type /XObject /Subtype /Image /BitsPerComponent 8 /ColorSpace /DeviceRGB \
             {entries} /Length {} >>\nstream\n",
            data.len()
        );
        let stream = [entries.as_bytes(), &data, b"\nendstream"].concat();
        page_with(
            HELVETICA,
            "/XObject << /X 6 0 R >>",
            b"q 200 0 0 200 60 500 cm /X Do Q",
            vec![stream],
        )
    };
    // Twelve Forms that each draw the next eight times.
    let bomb = (0..12)
        .map(|level| {
            let next = format!("/Resources << /XObject << /X {} 0 R >> >>", level + 7);
            match level {
                11 => form(
                    "/Resources << /Font << /F1 5 0 R >> >>",
                    "BT /F1 9 Tf (a) Tj ET",
                ),
                _ => form(&next, &"/X Do\n".repeat(8)),
            }
        })
        .collect();
    // The header of a JPEG with nothing behind it.
    let jpeg = [
        &b"\xff\xd8\xff\xc0\x00\x11\x08\xff\xff\xff\xff\x03\x01\x11\x00\x02\x11\x00\x03\x11\x00"[..],
        b"\xff\xda\x00\x0c\x03\x01\x00\x02\x00\x03\x00\x00\x3f\x00\x00\xff\xd9",
    ]
    .concat();

    let cases: Vec<(&str, Vec<u8>, usize)> = vec![
        (
            "formDraws",
            page_with(HELVETICA, "/XObject << /X 6 0 R >>", b"/X Do", bomb),
            100,
        ),
        (
            "memory",
            page_with(
                HELVETICA,
                "",
                format!("[{}]", "<</A 0>>".repeat(2_000_000)).as_bytes(),
                vec![],
            ),
            950,
        ),
        (
            "decodedBytes",
            page_with(HELVETICA, "", &vec![b' '; 257 * MB], vec![]),
            // What the test itself makes is not in it.
            300,
        ),
        (
            "imageBytes",
            image("/Width 65535 /Height 65535 /Filter /DCTDecode", jpeg),
            1,
        ),
        (
            "operators",
            page_with(HELVETICA, "", &b"q Q ".repeat(500_001), vec![]),
            400,
        ),
        (
            "pathSegments",
            page_with(HELVETICA, "", &b"1 1 1 1 re ".repeat(500_001), vec![]),
            400,
        ),
        (
            "glyphs",
            page_with(
                HELVETICA,
                "",
                format!("BT /F1 1 Tf ({}) Tj ET", "A".repeat(500_001)).as_bytes(),
                vec![],
            ),
            100,
        ),
        (
            // One code that stands for 2,000 letters, shown a thousand times.
            "glyphs",
            type0(
                packed(
                    "",
                    format!("1 beginbfchar <0001> <{}> endbfchar", "0041".repeat(2_000)).as_bytes(),
                ),
                &format!("BT /F1 1 Tf <{}> Tj ET", "0001".repeat(1_000)),
            ),
            100,
        ),
        (
            "fontEntries",
            type0(
                packed(
                    "",
                    &b"1 beginbfchar "
                        .iter()
                        .copied()
                        .chain(b"a ".repeat(3_000_000))
                        .collect::<Vec<u8>>(),
                ),
                "BT /F1 1 Tf <0001> Tj ET",
            ),
            200,
        ),
    ];
    for (name, original, megabytes) in cases {
        let length = original.len();
        assert!(length < 1_200_000, "{name}: {length} bytes are not small");
        let (error, most) = refusal(original, ResourceLimits::default());
        let error = error.unwrap_or_else(|| panic!("{name}: accepted"));
        assert_eq!(limit_of(&error), name, "{error}");
        assert!(most <= megabytes * MB, "{name}: held {} MB", most / MB);
    }
}

/// Every field, set to one less than what the document uses, refuses it and
/// is named; set to exactly that, it does not.
#[test]
fn every_limit_is_kept_to_the_unit() {
    let original = fixture("form-xobject-nested.pdf");
    let plan = || RedactionPlan {
        targets: vec![rect(0, 0.0, 0.0, 612.0, 792.0)],
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    };
    let run = |limits: &ResourceLimits| {
        let mut most = ResourceLimits::default();
        for name in NAMES {
            assert!(most.set(name, 0), "{name}");
        }
        let (document, used) = limits::measured(limits, || {
            PdfDocument::open_with_limits(&original, PdfCredential::Password(b""), *limits)
        });
        most = most.max(used);
        let result = document.and_then(|mut document| {
            let (result, used) = limits::measured(limits, || document.apply_redactions(plan()));
            most = most.max(used);
            result.map(|_| ())
        });
        (result, most)
    };
    let (result, used) = run(&ResourceLimits::default());
    assert_eq!(result, Ok(()));
    let used = serde_json::to_value(used).expect("serializes");
    let mut checked = 0;
    for name in NAMES {
        let count = used[name].as_u64().expect("a number");
        if count == 0 {
            continue;
        }
        checked += 1;
        // What the pages bring on top is no limit of its own.
        let mut limits = ResourceLimits {
            page_steps: 0,
            ..ResourceLimits::default()
        };
        limits.set(name, count);
        assert_eq!(run(&limits).0, Ok(()), "{name} at {count}");
        limits.set(name, count - 1);
        let error = run(&limits).0.expect_err(name);
        assert_eq!(limit_of(&error), name);
    }
    // This document has no path and no image, and what the pages bring is
    // not counted by itself.
    assert_eq!(checked, NAMES.len() - 3, "{used}");
}

const NAMES: [&str; 13] = [
    "memory",
    "fileBytes",
    "objects",
    "xrefRows",
    "decodedBytes",
    "imageBytes",
    "operators",
    "pathSegments",
    "glyphs",
    "formDraws",
    "fontEntries",
    "steps",
    "pageSteps",
];

/// Work between two lists of the file. Each of these took minutes, or would
/// at the size the counts alone allow.
#[test]
fn lists_that_meet_are_paid_for_in_steps() {
    let few = ResourceLimits {
        steps: 3_000_000,
        page_steps: 0,
        ..ResourceLimits::default()
    };
    // Each glyph is written along another direction, so none can share a row.
    let turned: String = (0..4_000)
        .map(|index| {
            let (sine, cosine) = (f64::from(index) * 1e-3).sin_cos();
            let (x, y) = (index * 37 % 600, index * 53 % 780);
            format!(
                "{cosine:.6} {sine:.6} {:.6} {cosine:.6} {x} {y} Tm (a) Tj\n",
                -sine
            )
        })
        .collect();
    let turned = format!("BT /F1 5 Tf\n{turned}ET");
    // A CMap with 20,000 ranges and as many codes to look up in it.
    let ranges: String = (0..20_000)
        .map(|code| format!("<{code:04X}> <{code:04X}> {code}\n"))
        .collect();
    let cmap = format!(
        "1 begincodespacerange <0000> <FFFF> endcodespacerange 1 begincidrange {ranges} endcidrange"
    );
    let embedded = page_with(
        "<< /Type /Font /Subtype /Type0 /BaseFont /Demo /Encoding 6 0 R \
         /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Demo /DW 500 >>] >>",
        "",
        format!("BT /F1 1 Tf <{}> Tj ET", "0001".repeat(20_000)).as_bytes(),
        vec![packed("/Type /CMap", cmap.as_bytes())],
    );
    for (name, original) in [
        (
            "directions",
            page_with(HELVETICA, "", turned.as_bytes(), vec![]),
        ),
        ("ranges", embedded),
    ] {
        let (error, _) = refusal(original, few);
        let error = error.unwrap_or_else(|| panic!("{name}: accepted"));
        assert_eq!(limit_of(&error), "steps", "{name}");
    }
}

/// These had a cost that grew with the square of the file, and have none now:
/// an ordinary number of steps is enough.
#[test]
fn lists_that_need_not_meet_do_not() {
    let steps = ResourceLimits {
        steps: 6_000_000,
        page_steps: 0,
        ..ResourceLimits::default()
    };
    let nested = format!(
        "{}{LINE}{}",
        "/A BMC ".repeat(20_000),
        "EMC ".repeat(20_000)
    );
    let rows: String = (0..20_000)
        .map(|row| {
            format!(
                "1 0 0 1 72 {:.3} Tm (ab) Tj\n",
                500.0 - f64::from(row) * 0.02
            )
        })
        .collect();
    let rows = format!("{LINE}BT /F1 0.01 Tf\n{rows}ET");
    for (name, content) in [("nested marks", nested), ("rows", rows)] {
        let original = page_with(HELVETICA, "", content.as_bytes(), vec![]);
        let (error, _) = refusal(original, steps);
        assert_eq!(error, None, "{name}");
    }
}

/// The copy an apply works on shares what it does not change: a document with
/// 60 MB of images is not in memory twice.
#[test]
fn an_apply_does_not_copy_the_document() {
    // Noise does not compress, so the streams of the file are as large.
    let mut state = 1u32;
    let mut noise = || {
        (0..20 * MB)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (state >> 16) as u8
            })
            .collect::<Vec<u8>>()
    };
    let images = (0..3)
        .map(|_| {
            let head = format!(
                "<< /Type /XObject /Subtype /Image /Width 5120 /Height 4096 /BitsPerComponent 8 \
                 /ColorSpace /DeviceGray /Length {} >>\nstream\n",
                20 * MB
            );
            [head.as_bytes(), &noise(), b"\nendstream"].concat()
        })
        .collect();
    let original = page_with(
        HELVETICA,
        "/XObject << /A 6 0 R /B 7 0 R /C 8 0 R >>",
        format!("{LINE}q 9 0 0 9 0 0 cm /A Do /B Do /C Do Q").as_bytes(),
        images,
    );
    let mut document = PdfDocument::open(&original).expect("opens");
    let (report, most) = held::during(|| document.apply_redactions(secret()));
    report.expect("applies");
    assert!(most < 4 * MB, "the apply held {most} bytes");
    let redacted = assert_redacted(&original, secret(), "Secret", &["Alpha"]);
    assert!(redacted.saved.len() > 60 * MB);
}

/// Text on many pages is not kept for all of them at once.
#[test]
fn the_pages_that_were_read_are_not_all_kept() {
    let count = 40;
    let kids: String = (0..count)
        .map(|page| format!("{} 0 R ", 5 + page))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Count {count} /Kids [{kids}] /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 4 0 R >> >> >>"
        )
        .into_bytes(),
        packed(
            "",
            format!("BT /F1 1 Tf ({}) Tj ET", "A".repeat(50_000)).as_bytes(),
        ),
        HELVETICA.as_bytes().to_vec(),
    ];
    for _ in 0..count {
        objects.push(b"<< /Type /Page /Parent 2 0 R /Contents 3 0 R >>".to_vec());
    }
    let original = assemble(&objects);
    let limits = ResourceLimits {
        glyphs: 100_000,
        ..ResourceLimits::default()
    };
    let document =
        PdfDocument::open_with_limits(&original, PdfCredential::Password(b""), limits).unwrap();
    let ((), most) = held::during(|| {
        for page in 0..count {
            assert_eq!(document.extract_text(page).unwrap().text.len(), 50_000);
        }
    });
    // Three pages of 50,000 glyphs, and not 40.
    assert!(most < 80 * MB, "held {} MB", most / MB);
}

/// A caller can lower a limit, and raise one that refuses its document.
#[test]
fn the_limits_are_the_callers_to_set() {
    let original = page_with(HELVETICA, "", LINE.as_bytes(), vec![]);
    let open = |glyphs: u64| {
        let limits = ResourceLimits {
            glyphs,
            ..ResourceLimits::default()
        };
        PdfDocument::open_with_limits(&original, PdfCredential::Password(b""), limits).unwrap()
    };
    let mut strict = open(11);
    let error = strict.extract_text(0).expect_err("twelve glyphs");
    assert_eq!(limit_of(&error), "glyphs");
    // After a refusal the document is what it was.
    let before = strict.save().unwrap();
    assert_eq!(strict.apply_redactions(secret()).expect_err("apply"), error);
    assert_eq!(strict.save().unwrap(), before);
    assert_eq!(open(12).extract_text(0).unwrap().text, "Secret Alpha");
}

/// Wherever an apply runs out of steps, in the pass over the hidden layers, on
/// a page or in the check of the result, the document is what it was. Some
/// steps cannot return an error; the limit they passed is found at the end.
#[test]
fn an_apply_that_runs_out_anywhere_changes_nothing() {
    for (name, sanitizes) in [
        ("form-xobject-nested.pdf", false),
        ("layers-divided.pdf", true),
        ("layers-drawn.pdf", true),
        ("layers-listed.pdf", true),
    ] {
        let parsed = parse_pdf(&fixture(name)).expect("opens");
        let before = serialize_pdf(&parsed.file);
        let plan = RedactionPlan {
            targets: vec![rect(0, 0.0, 0.0, 612.0, 792.0)],
            sanitize_hidden_ocgs: Some(sanitizes),
            ..Default::default()
        };
        let sizes: Vec<_> = parsed
            .pages
            .iter()
            .map(|page| page.page_box.size())
            .collect();
        let plan = normalize_plan(plan, &sizes).expect("a plan");
        let run = |steps: u64| {
            let limits = ResourceLimits {
                steps,
                page_steps: 0,
                ..ResourceLimits::default()
            };
            let (mut file, mut pages) = (parsed.file.clone(), parsed.pages.clone());
            let (result, used) = limits::measured(&limits, || {
                pdf_redact::apply_redactions(&mut file, &mut pages, &plan)
            });
            (result, used.steps, file, pages)
        };
        let (result, used, ..) = run(u64::MAX);
        result.expect(name);
        assert!(run(used).0.is_ok(), "{name}");
        let last = used.saturating_sub(40)..used;
        for steps in (0..60).map(|part| used * part / 60).chain(last) {
            let (result, _, file, pages) = run(steps);
            assert_eq!(limit_of(&result.expect_err(name)), "steps");
            let what = format!("{name} with {steps} of {used}");
            assert!(serialize_pdf(&file) == before, "{what}: the file changed");
            for (page, old) in pages.iter().zip(&parsed.pages) {
                assert_eq!(page.content_refs, old.content_refs, "{what}");
                assert_eq!(page.annotation_refs, old.annotation_refs, "{what}");
            }
        }
    }
}

/// A document of these pages, forms and layers in which the group 6 is hidden.
/// Every page has the names of `resources`, and /H for the group.
fn layered(resources: &str, contents: &[String], more: Vec<Vec<u8>>) -> Vec<u8> {
    let first = 7 + more.len();
    let kids: String = (0..contents.len())
        .map(|page| format!("{} 0 R ", first + 2 * page))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R /OCProperties \
          << /OCGs [6 0 R] /D << /OFF [6 0 R] >> >> >>"
            .to_vec(),
        format!(
            "<< /Type /Pages /Count {} /Kids [{kids}] /MediaBox [0 0 612 792] /Resources 3 0 R >>",
            contents.len()
        )
        .into_bytes(),
        format!("<< /Font << /F1 4 0 R >> /Properties 5 0 R {resources} >>").into_bytes(),
        HELVETICA.as_bytes().to_vec(),
        b"<< /H 6 0 R /M 7 0 R >>".to_vec(),
        b"<< /Type /OCG /Name (Hidden) >>".to_vec(),
    ];
    objects.extend(more);
    for content in contents {
        let page = objects.len() + 1;
        objects.push(
            format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>", page + 1).into_bytes(),
        );
        let stream = format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        );
        objects.push(stream.into_bytes());
    }
    assemble(&objects)
}

const HIDDEN: &str = "/OC /H BDC BT /F1 9 Tf 72 700 Td (Hidden) Tj ET EMC\n";

/// Takes the hidden layers out, with no target anywhere.
fn sanitized(original: &[u8], limits: ResourceLimits) -> Result<(), PdfError> {
    let credential = PdfCredential::Password(b"");
    let mut document = PdfDocument::open_with_limits(original, credential, limits)?;
    let plan = RedactionPlan {
        sanitize_hidden_ocgs: Some(true),
        ..Default::default()
    };
    document.apply_redactions(plan).map(|_| ())
}

/// What is found out about the streams of a document while its hidden layers
/// are taken out is held, and paid for.
#[test]
fn the_search_for_hidden_layers_is_paid_for() {
    let form = |index: usize| {
        let content = format!("{}% {index}", "0 g 0 G ".repeat(50_000));
        packed(
            "/Type /XObject /Subtype /Form /BBox [0 0 9 9] /Resources << /Properties 5 0 R >>",
            content.as_bytes(),
        )
    };
    let membership = |count: usize| {
        format!(
            "<< /Type /OCMD /P /AllOn /OCGs [{}] >>",
            "8 0 R ".repeat(count)
        )
        .into_bytes()
    };
    let group = b"<< /Type /OCG /Name (Shown) >>".to_vec();
    let mut forms = vec![membership(1), group.clone()];
    forms.extend((0..12).map(form));
    let names: String = (0..12)
        .map(|at| format!("/X{at} {} 0 R ", 9 + at))
        .collect();
    let forms = layered(
        &format!("/XObject << {names} >>"),
        &[HIDDEN.to_string()],
        forms,
    );
    let small = ResourceLimits {
        memory: 40 << 20,
        ..ResourceLimits::default()
    };
    let error = sanitized(&forms, small).expect_err("memory");
    assert_eq!(limit_of(&error), "memory");
    assert_eq!(sanitized(&forms, ResourceLimits::default()), Ok(()));

    // Each mark asks each group of its membership dictionary.
    let marks = format!("{HIDDEN}{}", "/OC /M BDC EMC ".repeat(3_000));
    let marks = layered("", &[marks], vec![membership(3_000), group]);
    let few = ResourceLimits {
        steps: 3_000_000,
        page_steps: 0,
        ..ResourceLimits::default()
    };
    let error = sanitized(&marks, few).expect_err("steps");
    assert_eq!(limit_of(&error), "steps");
}

/// Hidden layers are taken out of all pages, whatever the plan has targets on.
/// A long document gets steps for them by the size of its content.
#[test]
fn hidden_layers_in_a_long_document_are_taken_out() {
    let words = "Some words of an ordinary line that fills the page from left to right";
    let page = |number: usize| {
        let rows: String = (0..60)
            .map(|row| {
                format!(
                    "BT /F1 9 Tf 40 {} Td ({words} {number} {row}) Tj ET\n",
                    780 - row * 12
                )
            })
            .collect();
        format!("{HIDDEN}{rows}")
    };
    let group = b"<< /Type /OCG /Name (Shown) >>".to_vec();
    let limits = ResourceLimits {
        steps: 200_000,
        ..ResourceLimits::default()
    };
    let document = |pages: usize| {
        let pages: Vec<String> = (0..pages).map(page).collect();
        layered("", &pages, vec![group.clone()])
    };
    // 1.3 MB, which counts as one page.
    let long = document(200);
    assert_eq!(sanitized(&long, limits), Ok(()));
    let without = ResourceLimits {
        page_steps: 0,
        ..limits
    };
    for (original, limits) in [(&long, without), (&document(40), limits)] {
        let error = sanitized(original, limits).expect_err("steps");
        assert_eq!(limit_of(&error), "steps");
    }
}

/// Each `/OBJR` stands for the next one, and the last for an annotation under
/// the target (ISO 32000-1 14.7.4.3). Taking the annotation out empties them
/// one after the other, and each time every object was looked at.
#[test]
fn a_chain_of_objects_that_empty_each_other_is_paid_for() {
    let chain = |length: usize| {
        let mut objects = vec![
            format!(
                "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot {} 0 R >>",
                6 + length
            )
            .into_bytes(),
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [6 0 R] \
              /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_vec(),
            packed("", LINE.as_bytes()),
            HELVETICA.as_bytes().to_vec(),
        ];
        objects.push(b"<< /Type /Annot /Subtype /Text /Rect [73 601 100 612] >>".to_vec());
        for index in 0..length {
            objects.push(format!("<< /Type /OBJR /Obj {} 0 R >>", 6 + index).into_bytes());
        }
        assemble(&objects)
    };
    let steps = ResourceLimits {
        steps: 1_000_000,
        page_steps: 0,
        ..ResourceLimits::default()
    };
    assert_eq!(refusal(chain(20), steps).0, None);
    let (error, _) = refusal(chain(2_000), steps);
    assert_eq!(limit_of(&error.expect("2,000 rounds")), "steps");
}

/// Each redacted placement of a Form is an object of its own, with the
/// resources of the original written out in it. They stay when the page is
/// done, so each page has less memory left than the one before.
#[test]
fn what_an_apply_adds_to_the_document_is_paid_for() {
    let names: String = (0..2_000).map(|name| format!("/N{name} 6 0 R ")).collect();
    let form = packed(
        &format!(
            "/Type /XObject /Subtype /Form /BBox [0 0 612 792] \
             /Resources << /XObject << {names} >> >>"
        ),
        b"100 602 9 9 re f",
    );
    let pages = 60;
    let kids: String = (0..pages)
        .map(|page| format!("{} 0 R ", 7 + page))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Count {pages} /Kids [{kids}] /MediaBox [0 0 612 792] \
             /Resources << /XObject << /X 6 0 R >> >> >>"
        )
        .into_bytes(),
        b"null".to_vec(),
        packed("", b"/X Do"),
        b"null".to_vec(),
        form,
    ];
    for _ in 0..pages {
        objects.push(b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec());
    }
    let original = assemble(&objects);
    let limits = ResourceLimits {
        memory: 10 * MB as u64,
        ..ResourceLimits::default()
    };
    let plan = |pages: usize| RedactionPlan {
        targets: (0..pages)
            .map(|page| rect(page, 98.0, 600.0, 20.0, 20.0))
            .collect(),
        mode: Some(RedactionMode::Erase),
        ..Default::default()
    };
    let apply = |pages: usize| {
        let credential = PdfCredential::Password(b"");
        let mut document = PdfDocument::open_with_limits(&original, credential, limits).unwrap();
        held::during(|| document.apply_redactions(plan(pages)).map(|_| ()))
    };
    assert_eq!(apply(5).0, Ok(()));
    let (result, most) = apply(pages);
    assert_eq!(limit_of(&result.expect_err("60 copies")), "memory");
    assert!(most < 16 * MB, "held {} MB", most / MB);
}

/// Codes of LZW (7.4.4.2), each the entry that the code before it has just
/// made, so every string is longer by one byte: 3,838 codes come to seven
/// megabytes.
fn lzw_bomb(rounds: usize) -> Vec<u8> {
    let mut codes = Vec::new();
    for round in 0..rounds {
        // The clearing code still has the width that was reached.
        codes.extend([(256, if round == 0 { 9 } else { 12 }), (0, 9)]);
        for code in 258..4_095u32 {
            // The width grows one code early (Table 8, /EarlyChange).
            let width = (code + 2).ilog2() + 1;
            codes.push((code, width.clamp(9, 12)));
        }
    }
    codes.push((257, 12));
    pack_codes(&codes)
}

fn pack_codes(codes: &[(u32, u32)]) -> Vec<u8> {
    let (mut held, mut count, mut bytes) = (0u64, 0, Vec::new());
    for (code, width) in codes {
        held = held << width | u64::from(*code);
        count += width;
        while count >= 8 {
            count -= 8;
            bytes.push((held >> count) as u8);
        }
        held &= (1 << count) - 1;
    }
    if count > 0 {
        bytes.push((held << (8 - count)) as u8);
    }
    bytes
}

/// Each filter stops at the limit by itself, before it holds what is beyond.
#[test]
fn every_filter_stops_at_its_limit() {
    let bombs = [
        (
            "FlateDecode",
            pdf_objects::flate_encode(&vec![0; 64 * MB]).unwrap(),
        ),
        ("LZWDecode", lzw_bomb(10)),
        ("RunLengthDecode", [129, 0].repeat(MB)),
        ("ASCII85Decode", vec![b'z'; 16 * MB]),
        ("ASCIIHexDecode", vec![b'0'; 32 * MB]),
        // Group 4: a white row is the bit 1.
        ("CCITTFaxDecode", vec![0xFF; 40 << 10]),
    ];
    let limits = ResourceLimits {
        decoded_bytes: 8 * MB as u64,
        image_bytes: 8 * MB as u64,
        ..ResourceLimits::default()
    };
    for (filter, data) in bombs {
        let parms = [
            ("K", PdfValue::Integer(-1)),
            ("EndOfBlock", PdfValue::Bool(false)),
            ("Rows", PdfValue::Integer(40 << 13)),
        ];
        let dict = [
            ("Filter", PdfValue::Name(filter.into())),
            (
                "DecodeParms",
                PdfValue::Dictionary(parms.map(|(key, value)| (key.to_string(), value)).into()),
            ),
        ];
        let stream = PdfStream {
            dict: dict.map(|(key, value)| (key.to_string(), value)).into(),
            data: data.into(),
        };
        for (name, decode) in [
            ("decodedBytes", decode_stream as fn(&PdfStream) -> _),
            ("imageBytes", decode_samples),
        ] {
            let (result, most) =
                held::during(|| limits::within(&limits, || decode(&stream).map(|_| ())));
            assert_eq!(limit_of(&result.expect_err(filter)), name, "{filter}");
            // LZW has a table of 4,096 strings of up to as many bytes.
            let table = if filter == "LZWDecode" { 16 } else { 0 };
            assert!(most <= (11 + table) * MB, "{filter} held {most} bytes");
        }
        // Lifted, it decodes all of it: the 64 MB are really there. The size
        // of the bomb for LZW is that of its strings, 1 + 2 + ... + 3,838.
        let decoded = decode_samples(&stream).expect(filter).len();
        match filter {
            "LZWDecode" => assert_eq!(decoded, 10 * (3_838 * 3_839 / 2)),
            "ASCIIHexDecode" => assert_eq!(decoded, 16 * MB),
            "CCITTFaxDecode" => assert_eq!(decoded, (40 << 13) * 216),
            _ => assert!(decoded >= 64 * MB, "{filter}: {decoded}"),
        }
    }
}

/// `z` is four bytes for one. The chain costs what both filters hold, which
/// the memory of a tab has to have room for.
#[test]
fn a_chain_of_filters_is_refused_before_it_takes_the_memory() {
    let data = pdf_objects::flate_encode(&vec![b'z'; 250 * MB]).unwrap();
    let content = [
        format!(
            "<< /Filter [/FlateDecode /ASCII85Decode] /Length {} >>\nstream\n",
            data.len()
        )
        .as_bytes(),
        &data,
        b"\nendstream",
    ]
    .concat();
    let page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
                  /Resources << >> >>";
    let original = assemble(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        page.to_vec(),
        content,
    ]);
    let (error, most) = refusal(original, ResourceLimits::default());
    assert_eq!(limit_of(&error.expect("a gigabyte")), "decodedBytes");
    assert!(most < 340 * MB, "held {} MB", most / MB);
}

/// A clearing code sets the table back (7.4.4.2). Making its 258 entries anew
/// each time took a thousand times as long as reading the code.
#[test]
fn clearing_codes_cost_no_more_than_others() {
    let stream = PdfStream {
        dict: [("Filter".to_string(), PdfValue::Name("LZWDecode".into()))].into(),
        data: pack_codes(&vec![(256, 9); 8_000_000]).into(),
    };
    let start = common::cpu_time();
    assert_eq!(decode_stream(&stream), Ok(Vec::new()));
    let taken = common::cpu_time() - start;
    assert!(taken.as_secs() < 10, "{taken:?}");
}

/// All of them lifted is how a caller says that there should be none.
#[test]
fn limits_at_their_highest_are_none() {
    let mut limits = ResourceLimits::default();
    for name in NAMES {
        limits.set(name, u64::MAX);
    }
    let original = page_with(HELVETICA, "", LINE.as_bytes(), vec![]);
    assert_eq!(refusal(original, limits).0, None);
}

/// Work that is honest grows with the pages a plan names, and so does what is
/// allowed: a scan of 150 pages was refused where one of 29 was accepted.
#[test]
fn a_plan_over_many_ordinary_pages_is_accepted() {
    let scan = |filter: &str, data: Vec<u8>| {
        let image = format!(
            "<< /Type /XObject /Subtype /Image /Width 1240 /Height 1754 /BitsPerComponent 8 \
             /ColorSpace /DeviceRGB /Filter /{filter} /Length {} >>\nstream\n",
            data.len()
        );
        (
            "q 595 0 0 842 0 0 cm /X Do Q".to_string(),
            [image.as_bytes(), &data, b"\nendstream"].concat(),
        )
    };
    let text: String = (0..60)
        .map(|row| {
            let words = "Some words of an ordinary line that fills the page from left to right";
            format!(
                "BT /F1 9 Tf 40 {} Td ({words} {row}) Tj ET\n",
                800 - row * 13
            )
        })
        .collect();
    // A4 at 150 dpi, in colour. A flat picture costs what any other does: the
    // samples are counted and not what is in them.
    let pixels = vec![200u8; 1240 * 1754 * 3];
    let mut jpeg = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, 75);
    encoder.set_progressive(true);
    encoder
        .encode(&pixels, 1240, 1754, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let kinds = [
        ("text", (text, b"null".to_vec())),
        ("jpeg", scan("DCTDecode", jpeg)),
        (
            "flate",
            scan("FlateDecode", pdf_objects::flate_encode(&pixels).unwrap()),
        ),
    ];
    for (name, (content, image)) in kinds {
        let run = |count: usize, limits: ResourceLimits| {
            let kids: String = (0..count)
                .map(|page| format!("{} 0 R ", 6 + page))
                .collect();
            let mut objects = vec![
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                format!(
                    "<< /Type /Pages /Count {count} /Kids [{kids}] /MediaBox [0 0 595 842] \
                     /Resources << /Font << /F1 4 0 R >> /XObject << /X 5 0 R >> >> >>"
                )
                .into_bytes(),
                packed("", content.as_bytes()),
                HELVETICA.as_bytes().to_vec(),
                image.clone(),
            ];
            for _ in 0..count {
                objects.push(b"<< /Type /Page /Parent 2 0 R /Contents 3 0 R >>".to_vec());
            }
            let mut document = PdfDocument::open(&assemble(&objects)).unwrap();
            let plan = RedactionPlan {
                targets: (0..count)
                    .map(|page| rect(page, 60.0, 690.0, 200.0, 14.0))
                    .collect(),
                ..Default::default()
            };
            limits::measured(&limits, || document.apply_redactions(plan))
        };
        let defaults = ResourceLimits::default();
        let (result, used) = run(4, defaults);
        result.expect(name);
        // Far below the allowance of a page, at 300 dpi too.
        assert!(
            used.steps / 4 <= defaults.page_steps / 32,
            "{name}: {} steps a page",
            used.steps / 4
        );
        // And it is the pages that bring it: with nothing else to draw on,
        // two pages are given twice as much as one.
        let little = ResourceLimits {
            steps: 0,
            page_steps: used.steps / 4 + used.steps / 40,
            ..defaults
        };
        for count in [2, 5] {
            run(count, little).0.unwrap_or_else(|error| {
                panic!("{name}, {count} pages: {error}");
            });
        }
        let error = run(
            2,
            ResourceLimits {
                page_steps: 0,
                ..little
            },
        )
        .0;
        assert_eq!(limit_of(&error.expect_err(name)), "steps");
    }
}

/// One value of the file, or one token of a page, as long as compression lets
/// it be. What the engine makes of a byte can take four, and is made more
/// than once.
#[test]
fn one_long_value_takes_no_more_than_the_limit() {
    // A part of the defaults, and files a part as long as would do.
    let defaults = ResourceLimits::default();
    let limits = ResourceLimits {
        memory: defaults.memory / 32,
        decoded_bytes: defaults.decoded_bytes / 32,
        steps: defaults.steps / 32,
        page_steps: defaults.page_steps / 32,
        ..defaults
    };
    /// What stands before the run, the byte, its length in MB, and what
    /// stands behind.
    type Run = (&'static str, u8, usize, &'static str);
    // Made in one piece, because the test has no more memory than the engine.
    let data = |before: &str, (open, byte, megabytes, close): Run, after: &str| {
        let mut data = Vec::with_capacity(megabytes * MB + 200);
        data.extend_from_slice(before.as_bytes());
        data.extend_from_slice(open.as_bytes());
        data.resize(data.len() + megabytes * MB, byte);
        data.extend_from_slice(close.as_bytes());
        data.extend_from_slice(after.as_bytes());
        data
    };
    // In an object stream the value itself is compressed as well.
    let in_file = |run: Run| {
        let data = data("6 0 << /Old ", run, " >>");
        let more = vec![
            b"null".to_vec(),
            packed("/Type /ObjStm /N 1 /First 4", &data),
        ];
        let resources = "/Other << /P 6 0 R >>";
        with_xref_stream(
            &page_with(HELVETICA, resources, LINE.as_bytes(), more),
            6,
            7,
        )
    };
    let on_page = |run: Run| {
        page_with(
            HELVETICA,
            "",
            &data("BX ", run, &format!(" EX {LINE}")),
            vec![],
        )
    };
    let string = |byte, megabytes| ("(", byte, megabytes, ")");
    type File<'f> = &'f dyn Fn(Run) -> Vec<u8>;
    let cases: [(&str, File, Run, bool); 10] = [
        ("a short string", &in_file, string(0, 1), true),
        ("a string", &in_file, string(0, 7), false),
        ("a string of text", &in_file, string(b'a', 2), true),
        ("a name", &in_file, ("/", 0xFF, 6, ""), false),
        ("a number", &in_file, ("", b'7', 6, ""), false),
        ("an operator", &on_page, ("", 0xFF, 8, ""), false),
        ("a name on the page", &on_page, ("/", 0xFF, 8, ""), false),
        ("a number on the page", &on_page, ("", b'0', 8, ""), false),
        ("a string on the page", &on_page, string(0, 1), true),
        ("a longer string on the page", &on_page, string(0, 8), false),
    ];
    for (what, file, run, is_accepted) in cases {
        let original = file(run);
        assert!(original.len() < 150_000, "{what}: {} bytes", original.len());
        let (error, most) = refusal(original, limits);
        assert_eq!(error.is_none(), is_accepted, "{what}: {error:?}");
        assert!(most <= 32 * MB, "{what}: held {} MB", most / MB);
    }
}

/// `original`, a classic file, with object `packed` in the object stream
/// `container`: the table becomes a cross-reference stream.
fn with_xref_stream(original: &[u8], packed: usize, container: usize) -> Vec<u8> {
    let table = original.windows(6).rposition(|part| part == b"\nxref\n");
    let body = table.expect("a table") + 1;
    let mut output = original[..body].to_vec();
    let own = container + 1;
    let mut rows = vec![[0u8; 5]];
    for number in 1..=container {
        let marker = format!("\n{number} 0 obj\n");
        let at = output
            .windows(marker.len())
            .position(|part| part == marker.as_bytes())
            .expect("the object")
            + 1;
        let mut row = [1, 0, 0, 0, 0];
        row[1..4].copy_from_slice(&(at as u32).to_be_bytes()[1..]);
        if number == packed {
            row = [2, 0, 0, container as u8, 0];
        }
        rows.push(row);
    }
    let mut row = [1, 0, 0, 0, 0];
    row[1..4].copy_from_slice(&(body as u32).to_be_bytes()[1..]);
    rows.push(row);
    let data = rows.concat();
    output.extend_from_slice(
        format!(
            "{own} 0 obj\n<< /Type /XRef /Size {} /W [1 3 1] /Root 1 0 R /Length {} >>\nstream\n",
            own + 1,
            data.len()
        )
        .as_bytes(),
    );
    output.extend_from_slice(&data);
    output.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{body}\n%%EOF\n").as_bytes());
    output
}

/// A document with `catalog` entries, `annotations` on its page and more
/// objects from 6 on.
fn document_with(catalog: &str, annotations: &str, more: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>").into_bytes(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> /Annots [{annotations}] >>"
        )
        .into_bytes(),
        packed("", LINE.as_bytes()),
        HELVETICA.as_bytes().to_vec(),
    ];
    objects.extend(more);
    assemble(&objects)
}

/// Every string object can be the name of a destination.
#[test]
fn a_long_string_is_no_name_of_a_destination() {
    let string = [vec![b'('], vec![0xFF; 40 * MB], vec![b')']].concat();
    let link = "<< /Subtype /Link /Rect [0 0 9 9] /Dest 6 0 R >>";
    let original = document_with("/Dests << /a [3 0 R /Fit] >>", link, vec![string]);
    let mut document = PdfDocument::open(&original).expect("opens");
    let plan = RedactionPlan {
        strip_navigation: Some(true),
        targets: vec![],
        ..secret()
    };
    let (report, most) = held::during(|| document.apply_redactions(plan));
    report.expect("applies");
    assert!(most < 100 * MB, "held {} MB", most / MB);
    assert!(document.save().expect("saves").len() < MB);
}

/// A name that stands for a destination is replaced by it. A destination that
/// has a name in it again was replaced without end.
#[test]
fn a_destination_is_copied_only_when_it_is_one() {
    let link = "<< /Subtype /Link /Rect [0 0 9 9] /Dest /a >>";
    let doubling: String = (0..40)
        .map(|step| {
            let next = format!("<< /S /GoTo /D /n{} >>", step + 1);
            format!("/n{step} [3 0 R {next} {next}] ")
        })
        .collect();
    let numbers = format!("/a [3 0 R /XYZ {}]", "0 ".repeat(100_000));
    let cases = [
        (
            "one that names itself",
            "/a [3 0 R << /S /GoTo /D /a >>]".to_string(),
            1,
        ),
        ("ones that name the next twice", doubling, 1),
        ("a long one", numbers, 20_000),
        (
            "an ordinary one",
            "/a [3 0 R /XYZ 0 700 null]".to_string(),
            1_000,
        ),
    ];
    for (what, destinations, links) in cases {
        let original = document_with(
            &format!("/Dests << {destinations} >>"),
            &link.repeat(links),
            vec![],
        );
        let mut document = PdfDocument::open(&original).expect("opens");
        let plan = RedactionPlan {
            strip_navigation: Some(true),
            ..secret()
        };
        let (report, most) = held::during(|| document.apply_redactions(plan));
        report.unwrap_or_else(|error| panic!("{what}: {error}"));
        assert!(most < 100 * MB, "{what}: held {} MB", most / MB);
        let saved = document.save().expect("saves");
        let is_kept = saved.windows(16).any(|part| part == b"[3 0 R /XYZ 0 70");
        assert_eq!(is_kept, what == "an ordinary one", "{what}");
    }
}

fn steps_of(original: &[u8], plan: RedactionPlan) -> u64 {
    let parsed = parse_pdf(original).expect("parses");
    let sizes: Vec<_> = parsed
        .pages
        .iter()
        .map(|page| page.page_box.size())
        .collect();
    let plan = normalize_plan(plan, &sizes).expect("a plan");
    let (mut file, mut pages) = (parsed.file, parsed.pages);
    let (result, most) = limits::measured(&ResourceLimits::default(), || {
        pdf_redact::apply_redactions(&mut file, &mut pages, &plan)
    });
    result.expect("applies");
    most.steps
}

const SIGNATURE: &str = "<< /Type /Sig /ByteRange [0 1 2 3] /Contents (x) /Reference 6 0 R >>";

/// A field has the names of all those above it.
#[test]
fn the_names_of_signature_fields_are_paid_for() {
    let kids: String = (8..5_008).map(|number| format!("{number} 0 R ")).collect();
    let parent = format!("<< /FT /Sig /T ({}) /Kids [{kids}] >>", "n".repeat(MB));
    let mut more = vec![b"null".to_vec(), parent.into_bytes()];
    more.resize(5_002, b"<< /T (a) /Parent 7 0 R >>".to_vec());
    let original = document_with("/AcroForm << /Fields [7 0 R] >>", "", more);
    let document = PdfDocument::open(&original).expect("opens");
    let (signatures, most) = held::during(|| document.signatures());
    assert_eq!(limit_of(&signatures.expect_err("too much")), "memory");
    assert!(most < 950 * MB, "held {} MB", most / MB);
}

/// Four times the signatures may not take sixteen times the work, neither to
/// find them on the page nor to take out what they share.
#[test]
fn many_signatures_cost_what_they_are() {
    let form = |count: usize| {
        let fields: String = (7..7 + count)
            .map(|number| format!("{number} 0 R "))
            .collect();
        let shared = format!("[{fields}]");
        let mut more = vec![shared.into_bytes()];
        let field = |number: usize| {
            format!("<< /FT /Sig /T (s{number}) /Subtype /Widget /Rect [0 0 1 1] /V {SIGNATURE} >>")
        };
        more.extend((0..count).map(|number| field(number).into_bytes()));
        document_with(
            &format!("/AcroForm << /Fields [{fields}] >>"),
            &fields,
            more,
        )
    };
    let steps = |count: usize| {
        let plan = RedactionPlan {
            allow_invalidating_signatures: Some(true),
            ..secret()
        };
        steps_of(&form(count), plan)
    };
    let (few, many) = (steps(250), steps(1_000));
    assert!(many < 8 * few, "{few} and {many} steps");
}

/// An apply has steps of its own, and a document that it returned could then
/// have been more than the steps of the call that saves it.
#[test]
fn what_an_apply_returns_can_be_saved() {
    let object = |megabytes: usize| {
        let mut object = b"<< /Old (".to_vec();
        object.resize(object.len() + megabytes * MB, 0);
        object.extend_from_slice(b") >>");
        object
    };
    let limits = ResourceLimits {
        steps: 1_000_000,
        page_steps: 1_000_000,
        ..ResourceLimits::default()
    };
    for (megabytes, is_accepted) in [(1, true), (5, false)] {
        let data = [b"6 0 ".to_vec(), object(megabytes)].concat();
        let more = vec![
            b"null".to_vec(),
            packed("/Type /ObjStm /N 1 /First 4", &data),
        ];
        let original = page_with(HELVETICA, "/Other << /P 6 0 R >>", LINE.as_bytes(), more);
        let original = with_xref_stream(&original, 6, 7);
        let credential = PdfCredential::Password(b"");
        let mut document =
            PdfDocument::open_with_limits(&original, credential, limits).expect("opens");
        let applied = document.apply_redactions(secret());
        assert_eq!(applied.is_ok(), is_accepted, "{megabytes} MB: {applied:?}");
        assert_eq!(document.save().is_ok(), is_accepted, "{megabytes} MB");
    }
}

/// The check asks of every page whether it is one of the page tree.
#[test]
fn a_document_of_many_pages_is_not_looked_through_for_each() {
    let count = 40_000;
    let kids: String = (6..6 + count)
        .map(|number| format!("{number} 0 R "))
        .collect();
    let tree = format!(
        "<< /Type /Pages /Count {} /Kids [3 0 R {kids}] /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 5 0 R >> >> >>",
        count + 1
    );
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        tree.into_bytes(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        packed("", LINE.as_bytes()),
        HELVETICA.as_bytes().to_vec(),
    ];
    objects.resize(5 + count, b"<< /Type /Page /Parent 2 0 R >>".to_vec());
    let mut document = PdfDocument::open(&assemble(&objects)).expect("opens");
    let started = common::cpu_time();
    document.apply_redactions(secret()).expect("applies");
    let taken = common::cpu_time() - started;
    assert!(taken.as_secs() < 10, "{taken:?}");
}

fn references(first: usize, count: usize) -> String {
    let numbers = first..first + count;
    numbers.map(|number| format!("{number} 0 R ")).collect()
}

/// Nodes of a tree that are written in an array can stand in it any number of
/// times, and an array can lead to itself. An apply reads the names of
/// destinations, the page labels and the owners of marks from such trees.
#[test]
fn a_tree_that_repeats_its_nodes_is_read_once() {
    let itself = vec![b"[<< /Kids 6 0 R >>]".to_vec()];
    let twice = |next: usize| format!("[<< /Kids {next} 0 R >> << /Kids {next} 0 R >>]");
    let doubling = (7..56).map(|next| twice(next).into_bytes());
    let doubling = doubling.chain([b"[]".to_vec()]).collect();
    let node = "<< /Names 7 0 R /Nums 7 0 R >>";
    let fanned = vec![
        format!("[{}]", node.repeat(3_000)).into_bytes(),
        format!("[{}]", "(a) null ".repeat(20_000)).into_bytes(),
    ];
    let shapes: [(&str, Vec<Vec<u8>>); 3] = [
        ("itself", itself),
        ("the next twice", doubling),
        ("one list of names", fanned),
    ];
    for (shape, objects) in shapes {
        for catalog in [
            "/Names << /Dests << /Kids 6 0 R >> >>",
            "/PageLabels << /Kids 6 0 R >>",
            "/StructTreeRoot << /ParentTree << /Kids 6 0 R >> /K [] >>",
        ] {
            let original = document_with(catalog, "", objects.clone());
            let (error, most) = refusal(original, ResourceLimits::default());
            assert_eq!(error, None, "{shape} in {catalog}");
            assert!(most < 50 * MB, "{shape} in {catalog}: {} MB", most / MB);
        }
    }
}

/// One object that many places name costs something at each of them, whether it
/// is copied there or only read. The files are a part as large as would do with
/// the limits that everybody has.
#[test]
fn what_many_places_share_is_paid_for_at_each() {
    let defaults = ResourceLimits::default();
    let limits = ResourceLimits {
        memory: defaults.memory / 8,
        steps: defaults.steps / 32,
        page_steps: defaults.page_steps / 32,
        ..defaults
    };
    let string = |length: usize, byte: u8| [vec![b'('], vec![byte; length], vec![b')']].concat();
    let array = |item: &str, count: usize| format!("[{}]", item.repeat(count)).into_bytes();
    let fields = "/AcroForm << /Fields 6 0 R >>";
    let signed = |value: &str, shared: Vec<u8>| {
        let mut more = vec![
            format!("[{}]", references(9, 4_000)).into_bytes(),
            format!("<< /Type /Sig {value} >>").into_bytes(),
            shared,
        ];
        more.resize(4_003, b"<< /FT /Sig /T (a) /V 7 0 R >>".to_vec());
        document_with(fields, "", more)
    };
    let choice = |options: Vec<u8>, values: Vec<u8>, shared: Vec<u8>| {
        let widget = "<< /Type /Annot /Subtype /Widget /Rect [0 0 9 9] /FT /Ch /T (x) /V 7 0 R \
                      /Opt 8 0 R >>";
        let more = vec![widget.as_bytes().to_vec(), values, options, shared];
        document_with("", "6 0 R", more)
    };
    let marks = {
        let mark = "/Span /L BDC 1 0 0 1 72 600 Tm (Secret) Tj EMC ";
        let content = format!("BT /F1 24 Tf {} ET", mark.repeat(300));
        let numbers = "0 ".repeat(100_000);
        page_with(
            HELVETICA,
            "/Properties << /L 6 0 R >>",
            content.as_bytes(),
            vec![format!("<< /ActualText (x) /X [{numbers}] >>").into_bytes()],
        )
    };
    let templates = {
        let entries: String = (0..3_000).map(|number| format!("/a{number} 0 ")).collect();
        let mut more = vec![
            format!("[{}]", references(8, 4_000)).into_bytes(),
            format!("<< {entries} >>").into_bytes(),
        ];
        let template = "<< /Type /Template /Contents 4 0 R /Resources 7 0 R >>";
        more.resize(4_002, template.as_bytes().to_vec());
        document_with("/X 6 0 R", "", more)
    };
    let cases = [
        (
            "the name of 3,000 destinations",
            document_with(
                "/Names << /Dests << /Names 6 0 R >> >>",
                "",
                vec![array("7 0 R null ", 3_000), string(1 << 16, 0xFF)],
            ),
            Some("memory"),
        ),
        (
            "a string below 4 KB in a long array",
            document_with(
                "/X 6 0 R",
                "",
                vec![array("7 0 R ", 20_000), string(4_000, b'a')],
            ),
            Some("steps"),
        ),
        (
            "the values of a list",
            choice(
                b"[[(q) (z)]]".to_vec(),
                array("9 0 R ", 20_000),
                string(4_000, b'a'),
            ),
            Some("steps"),
        ),
        (
            "long values of a list",
            choice(
                b"[[(q) (z)]]".to_vec(),
                array("9 0 R ", 3_000),
                string(MB, 0xFF),
            ),
            Some("steps"),
        ),
        ("the property list of 300 marks", marks, Some("memory")),
        ("the resources of 4,000 templates", templates, Some("steps")),
        (
            "the contents of 4,000 signatures",
            signed("/ByteRange [0 1 2 3] /Contents 8 0 R", string(MB, 0)),
            Some("steps"),
        ),
    ];
    for (what, original, expected) in cases {
        let (error, most) = refusal(original, limits);
        assert_eq!(error.as_ref().map(limit_of), expected, "{what}: {error:?}");
        assert!(most < 130 * MB, "{what}: held {} MB", most / MB);
    }
    // These are read once, or only as far as anybody needs them.
    for (what, value, shared) in [
        (
            "a format",
            "/SubFilter 8 0 R",
            format!("/{}", "a".repeat(60_000)).into_bytes(),
        ),
        ("references", "/Reference 8 0 R", array("0 ", 1_000_000)),
        ("a range", "/ByteRange 8 0 R", array("0 ", 4_000)),
    ] {
        let document = PdfDocument::open_with_limits(
            &signed(&format!("{value} /Contents (x)"), shared),
            PdfCredential::Password(b""),
            defaults,
        )
        .expect("opens");
        let (signatures, most) = held::during(|| document.signatures());
        let signatures = signatures.unwrap_or_else(|error| panic!("{what}: {error}"));
        assert_eq!(signatures.fields.len(), 4_000, "{what}");
        assert!(most < 60 * MB, "{what}: held {} MB", most / MB);
    }
}

/// Pages with resources of their own that all lead to one large object: what
/// leads to something is worked out once for the document.
#[test]
fn what_all_pages_lead_to_is_not_gone_through_for_each() {
    let build = |count: usize| {
        let kids = references(7, count);
        let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
                    /Resources << /Font << /F1 5 0 R >> /X [6 0 R] >> >>";
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Count {count} /Kids [{kids}] >>").into_bytes(),
            b"null".to_vec(),
            packed("", LINE.as_bytes()),
            HELVETICA.as_bytes().to_vec(),
            format!("[{}]", "[0] ".repeat(300_000)).into_bytes(),
        ];
        objects.resize(6 + count, page.as_bytes().to_vec());
        assemble(&objects)
    };
    let steps = |count: usize| steps_of(&build(count), secret());
    let (few, many) = (steps(100), steps(400));
    assert!(many < 2 * few, "{few} and {many} steps");
}

/// The same for pages that share one long dictionary, whether it leads to
/// something the apply displaces or not.
#[test]
fn resources_that_all_pages_share_are_gone_through_once() {
    let steps = |entries: usize, used: &str| {
        let states: String = (0..entries)
            .map(|state| format!("/s{state} 6 0 R "))
            .collect();
        let resources =
            format!("/Resources << /Font << /F1 5 0 R >> /Other << {states} >> {used} >>");
        let count = 2_000;
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!(
                "<< /Type /Pages /Count {count} /Kids [{}] /MediaBox [0 0 612 792] {resources} >>",
                references(8, count)
            )
            .into_bytes(),
            b"null".to_vec(),
            packed("", LINE.as_bytes()),
            HELVETICA.as_bytes().to_vec(),
            b"<< /CA 1 >>".to_vec(),
            packed("/Type /XObject /Subtype /Form /BBox [0 0 9 9]", b""),
        ];
        let page = b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec();
        objects.resize(7 + count, page);
        steps_of(&assemble(&objects), secret())
    };
    for used in ["", "/XObject << /X1 7 0 R >>"] {
        let (few, many) = (steps(100, used), steps(4_100, used));
        assert!(many < few + 200_000, "{used}: {few} and {many} steps");
    }
}

/// Reading them again after a step that strips something compares nothing.
#[test]
fn stripping_a_document_of_many_pages_costs_little() {
    let count = 10_000;
    let states = names(5_000, "[0 1 2 3]");
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Count {count} /Kids [{}] /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> /Other << {states} >> >> >>",
            references(6, count)
        )
        .into_bytes(),
        b"null".to_vec(),
        packed("", LINE.as_bytes()),
        HELVETICA.as_bytes().to_vec(),
    ];
    let page = b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec();
    objects.resize(5 + count, page);
    let mut document = PdfDocument::open(&assemble(&objects)).expect("opens");
    let plan = RedactionPlan {
        strip_metadata: Some(true),
        strip_attachments: Some(true),
        strip_navigation: Some(true),
        ..secret()
    };
    let started = common::cpu_time();
    document.apply_redactions(plan).expect("applies");
    let taken = common::cpu_time() - started;
    assert!(taken.as_secs() < 20, "{taken:?}");
}

/// Annotations that a plan keeps are looked at for text, each appearance once.
#[test]
fn shared_appearances_are_read_once() {
    let states = |next: usize| {
        let states = (0..1_000).map(|state| format!("/s{state} {next} 0 R "));
        format!("<< {} >>", states.collect::<String>()).into_bytes()
    };
    let stamp = "<< /Type /Annot /Subtype /Stamp /Rect [72 600 200 620] /AP 6 0 R >> ";
    let more = vec![states(7), states(8), states(9), b"<< >>".to_vec()];
    let original = document_with("", &stamp.repeat(20), more);
    let plan = RedactionPlan {
        remove_intersecting_annotations: Some(false),
        ..secret()
    };
    let steps = steps_of(&original, plan);
    assert!(steps < 1_000_000, "{steps} steps");
}

/// What an apply returns can be opened with the same limits. A byte of a
/// string can take four in the file, and a signature is not compressed.
#[test]
fn what_an_apply_returns_can_be_opened() {
    let limits = ResourceLimits {
        decoded_bytes: 6 << 20,
        file_bytes: 6 << 20,
        ..ResourceLimits::default()
    };
    let object = |entries: &str, length: usize| {
        let mut object = format!("6 0 << {entries} /Old (").into_bytes();
        object.resize(object.len() + length, 0xFF);
        object.extend_from_slice(b") >>");
        object
    };
    for (entries, length, expected) in [
        ("", MB, None),
        ("", 2 * MB, Some("decodedBytes")),
        ("/ByteRange [0 0]", MB, None),
        ("/ByteRange [0 0]", 2 * MB, Some("fileBytes")),
    ] {
        let more = vec![
            b"null".to_vec(),
            packed("/Type /ObjStm /N 1 /First 4", &object(entries, length)),
        ];
        let original = page_with(HELVETICA, "/Other << /P 6 0 R >>", LINE.as_bytes(), more);
        let original = with_xref_stream(&original, 6, 7);
        let open = |bytes: &[u8]| {
            PdfDocument::open_with_limits(bytes, PdfCredential::Password(b""), limits)
        };
        let mut document = open(&original).expect("opens");
        let applied = document.apply_redactions(secret());
        let error = applied.as_ref().err().map(limit_of);
        assert_eq!(error, expected, "{entries} {length}: {applied:?}");
        if applied.is_ok() {
            open(&document.save().expect("saves")).expect("opens again");
        }
    }
}

/// A name in the file can have 65,536 bytes, and messages go to logs.
#[test]
fn a_message_shows_the_beginning_of_a_name() {
    let name = "Zz".repeat(30_000);
    let font = format!("<< /Type /Font /Subtype /{name} /BaseFont /{name} >>");
    let original = page_with(&font, "", LINE.as_bytes(), vec![]);
    let (error, _) = refusal(original, ResourceLimits::default());
    let error = error.expect("an unknown kind of font");
    let details = open_redact_pdf::PdfErrorDetails::from(&error);
    let open_redact_pdf::PdfErrorDetails::Unsupported {
        message, feature, ..
    } = details
    else {
        panic!("{details:?}");
    };
    assert!(message.contains("Zz") && message.chars().count() < 1_300);
    assert!(feature.chars().count() < 1_300);
}

/// `count` names, each with the value `entry`.
fn names(count: usize, entry: &str) -> String {
    let names = (0..count).map(|name| format!("/n{name} {entry} "));
    names.collect()
}

const THROUGH_G: &str = "q /n0 gs 72 600 60 10 re f Q ";
const MASK: &str = "/Type /XObject /Subtype /Form /BBox [0 0 612 792]";

/// One long object behind many names is read where it is. The sizes are such
/// that a copy for each name would take gigabytes.
#[test]
fn one_object_with_many_names_is_not_copied_for_each() {
    let masked = |state: &str, more: Vec<Vec<u8>>| {
        let resources = format!("/ExtGState << {state} >> /XObject << /X1 8 0 R >>");
        page_with(
            HELVETICA,
            &resources,
            format!("{THROUGH_G}{LINE}").as_bytes(),
            more,
        )
    };
    let numbers = |count: usize| format!("[{}]", "0 ".repeat(count)).into_bytes();
    let photo = "/Type /XObject /Subtype /Image /BitsPerComponent 8 /ColorSpace /DeviceGray";
    let images = |entries: &str, more: Vec<u8>| {
        let resources = format!("/XObject << {} >>", names(3_000, "6 0 R"));
        let image = packed(&format!("{photo} {entries}"), b"0");
        page_with(HELVETICA, &resources, LINE.as_bytes(), vec![image, more])
    };
    let state = "<< /SMask << /S /Luminosity /G 7 0 R >> /X 9 0 R >>";
    let direct = format!(
        "<< /SMask << /S /Luminosity /G 7 0 R >> /X [{}] >>",
        "0 ".repeat(50_000)
    );
    let form = |entries: &str| packed(&format!("{MASK} {entries}"), b"0 0 9 9 re f");
    let nested = packed(
        &format!("{MASK} /Resources << /XObject << /X1 6 0 R >> >>"),
        b"q 60 0 0 10 72 600 cm /X1 Do Q",
    );
    let image = packed(&format!("{photo} /Width 1 /Height 1"), b"0");
    let long_box = format!("/BBox [{}]", "9 0 R ".repeat(100));
    for (what, original) in [
        (
            "a box of long arrays",
            masked(
                &format!("/n0 {state}"),
                vec![
                    image.clone(),
                    nested.clone(),
                    form(&long_box),
                    numbers(300_000),
                ],
            ),
        ),
        (
            "a graphics state",
            masked(
                &names(3_000, "10 0 R"),
                vec![
                    image,
                    nested,
                    form(""),
                    b"null".to_vec(),
                    direct.into_bytes(),
                ],
            ),
        ),
        (
            "an image",
            images(
                &format!("/Width 1 /Height 1 /X [{}]", "0 ".repeat(50_000)),
                b"null".to_vec(),
            ),
        ),
        (
            "the width of an image",
            images("/Width 7 0 R /Height 1", numbers(100_000)),
        ),
    ] {
        let (_, most) = refusal(original, ResourceLimits::default());
        assert!(most < 100 * MB, "{what}: held {} MB", most / MB);
    }
}

/// What a name or a mask means is asked once and not for each way to it.
#[test]
fn what_leads_to_a_name_is_followed_once() {
    // Masks that each set the next one many times.
    let masks = |count: usize| {
        let mut more = vec![packed(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
             /ColorSpace /DeviceGray",
            b"0",
        )];
        for next in 8..11 {
            let entries = format!(
                "{MASK} /Resources << /ExtGState << /n0 << /SMask << /S /Alpha /G {next} 0 R >> \
                 >> >> >>"
            );
            more.push(packed(&entries, "/n0 gs ".repeat(count).as_bytes()));
        }
        let entries = format!("{MASK} /Resources << /XObject << /X1 6 0 R >> >>");
        more.push(packed(&entries, b"q 9 0 0 9 9 9 cm /X1 Do Q"));
        let resources = "/ExtGState << /n0 << /SMask << /S /Alpha /G 7 0 R >> >> >>";
        page_with(
            HELVETICA,
            resources,
            format!("{THROUGH_G}{LINE}").as_bytes(),
            more,
        )
    };
    // An image that is masked in part, so that the names others use matter.
    let partly = format!("q 90 0 0 30 72 590 cm /Im1 Do Q {LINE}");
    let photo = packed(
        "/Type /XObject /Subtype /Image /Width 4 /Height 1 /BitsPerComponent 8 \
         /ColorSpace /DeviceGray",
        b"0123",
    );
    // Cells without resources, each with the name of the next, from a stamp.
    let cells = |count: usize| {
        let cell = |next: usize| {
            packed(
                "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1",
                format!("/Pattern cs /n{next} scn").as_bytes(),
            )
        };
        let entries: String = (0..count)
            .map(|name| format!("/n{name} {} 0 R ", name + 9))
            .collect();
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Annots [6 0 R] /Resources << /Font << /F1 5 0 R >> /Pattern << {entries} >> \
             /XObject << /Im1 8 0 R >> >> >>"
        );
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
            page.into_bytes(),
            packed("", partly.as_bytes()),
            HELVETICA.as_bytes().to_vec(),
            b"<< /Type /Annot /Subtype /Stamp /Rect [0 0 9 9] /AP << /N 7 0 R >> >>".to_vec(),
            packed(MASK, b"/Pattern cs /n0 scn"),
            photo.clone(),
        ];
        objects.extend((1..=count).map(cell));
        assemble(&objects)
    };
    // Fonts that share their glyph procedures.
    let fonts = |count: usize| {
        let entries: String = (0..count).map(|name| format!("/g{name} 7 0 R ")).collect();
        let font = "<< /Type /Font /Subtype /Type3 /CharProcs 6 0 R /Resources << >> >>";
        let resources = format!(
            "/Other << {} >> /XObject << /Im1 8 0 R >>",
            names(count, font)
        );
        let more = vec![
            format!("<< {entries} >>").into_bytes(),
            packed("", b"9 0 d0 /Im1 Do"),
            photo.clone(),
        ];
        page_with(HELVETICA, &resources, partly.as_bytes(), more)
    };
    type Build<'a> = &'a dyn Fn(usize) -> Vec<u8>;
    // Forms that share the dictionary which lists them all.
    let listed = |count: usize| {
        let form = format!("{MASK} /Resources 6 0 R");
        let entries: String = (0..count)
            .map(|name| format!("/n{name} {} 0 R ", name + 7))
            .collect();
        let mut more =
            vec![format!("<< /Font << /F1 5 0 R >> /XObject << {entries} >> >>").into_bytes()];
        more.resize(1 + count, packed(&form, b"BT /F1 9 Tf (Otto) Tj ET"));
        page_with(HELVETICA, "/XObject << /n0 7 0 R >>", LINE.as_bytes(), more)
    };
    let shapes: [(&str, Build<'_>); 4] = [
        ("masks", &masks),
        ("cells", &cells),
        ("fonts", &fonts),
        ("listed", &listed),
    ];
    for (what, build) in shapes {
        let (few, many) = (
            steps_of(&build(100), secret()),
            steps_of(&build(400), secret()),
        );
        assert!(many < 6 * few, "{what}: {few} and {many} steps");
        assert!(many < 1_000_000, "{what}: {many} steps");
    }
}

/// A long text that many fields and comments share is paid for before it is
/// read, and so are fonts that many masks would have to be read with.
#[test]
fn a_shared_text_ends_the_call_at_the_limit() {
    let defaults = ResourceLimits::default();
    let limits = ResourceLimits {
        steps: defaults.steps / 16,
        page_steps: defaults.page_steps / 16,
        ..defaults
    };
    let text = [b"(".to_vec(), vec![b'a'; MB], b")".to_vec()].concat();
    for entry in ["/RC 7 0 R /Subtype /Text", "/V 7 0 R /T (a)"] {
        let more = vec![
            format!("[{}]", format!("<< {entry} >> ").repeat(4_000)).into_bytes(),
            text.clone(),
        ];
        let original = document_with("/X 6 0 R", "", more);
        let (error, most) = refusal(original, limits);
        assert_eq!(error.as_ref().map(limit_of), Some("steps"), "{entry}");
        assert!(most < 80 * MB, "{entry}: held {} MB", most / MB);
    }
    let masks = 3_000;
    let states: String = (0..masks)
        .map(|mask| {
            let group = 7 + mask;
            format!("/n{mask} << /SMask << /S /Alpha /G {group} 0 R >> >> ")
        })
        .collect();
    let content: String = (0..masks).map(|mask| format!("/n{mask} gs ")).collect();
    let resources = format!(
        "/ExtGState << {states} >> /Properties << {} >>",
        names(100_000, "6 0 R")
    );
    let mut more = vec![b"<< >>".to_vec()];
    let group = packed(MASK, b"BT /F1 9 Tf 300 300 Td (Otto) Tj ET");
    more.resize(1 + masks, group);
    let original = page_with(
        HELVETICA,
        &resources,
        format!("{content}{LINE}").as_bytes(),
        more,
    );
    let (error, _) = refusal(original, limits);
    assert_eq!(error.as_ref().map(limit_of), Some("steps"));
}

/// Names of 60,000 bytes: `count` of them from the number `first` on.
fn long_names(first: usize, count: usize, after: &str) -> String {
    let names = (first..first + count).map(|name| format!("/{name:l>60000}{after}"));
    names.collect()
}

/// A long name is held once, however many streams and Forms have it in reach.
#[test]
fn long_names_are_not_copied_for_each_that_can_use_them() {
    // Glyph procedures that use the same names.
    let font = |glyphs: usize, each: usize| {
        let entries: String = (0..glyphs)
            .map(|glyph| format!("/g{glyph} {} 0 R ", 7 + glyph))
            .collect();
        let mut more =
            vec![format!("<< /CharProcs << {entries} >> /Resources << >> >>").into_bytes()];
        for glyph in 0..glyphs {
            let names = long_names(0, each, " Do ");
            more.push(packed("", format!("9 0 d0 {names} {glyph} w").as_bytes()));
        }
        let resources = "/Keep 6 0 R /Properties << /P0 << /ActualText (x) >> >>";
        page_with(HELVETICA, resources, LINE.as_bytes(), more)
    };
    let (error, most) = refusal(font(30, 100), ResourceLimits::default());
    assert_eq!(error.map(|error| error.to_string()), None);
    assert!(most < 80 * MB, "glyphs: held {} MB", most / MB);

    // Forms with one name of their own, on a page with many.
    let forms = 40;
    let entries: String = (0..forms)
        .map(|form| format!("/f{form} {} 0 R ", 8 + form))
        .collect();
    let mut more = vec![
        packed(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 \
             /ColorSpace /DeviceGray",
            b"0",
        ),
        format!("<< /I 6 0 R {entries} {} >>", long_names(0, 200, " 6 0 R ")).into_bytes(),
    ];
    more.extend((0..forms).map(|form| {
        let own = format!("{MASK} /Resources << /XObject << /q{form} 6 0 R >> >>");
        packed(&own, b"q Q")
    }));
    let draws: String = (0..forms).map(|form| format!("/f{form} Do ")).collect();
    let content = format!("{LINE}{draws} q 90 0 0 30 72 590 cm /I Do Q");
    let original = page_with(HELVETICA, "/XObject 7 0 R", content.as_bytes(), more);
    let limits = ResourceLimits {
        memory: 200 * MB as u64,
        ..ResourceLimits::default()
    };
    let (error, most) = refusal(original, limits);
    assert_eq!(error.as_ref().map(limit_of), Some("memory"));
    assert!(most < 300 * MB, "forms: held {} MB", most / MB);
}

/// Each Form in a Form holds a copy of its resources until it is written.
#[test]
fn the_resources_of_nested_forms_are_paid_for_while_they_are_held() {
    let depth = 8;
    let entries: String = (0..depth)
        .map(|form| format!("/X{form} {} 0 R ", 7 + form))
        .collect();
    let long = "y".repeat(20 * MB);
    let mut more = vec![
        format!("<< /Font << /F1 5 0 R >> /Z ({long}) /XObject << {entries} >> >>").into_bytes(),
    ];
    for form in 1..=depth {
        let content = match form {
            8 => LINE.to_string(),
            _ => format!("/X{form} Do"),
        };
        more.push(packed(
            &format!("{MASK} /Resources 6 0 R"),
            content.as_bytes(),
        ));
    }
    let original = page_with(HELVETICA, "/XObject << /X0 7 0 R >>", b"/X0 Do", more);
    let limits = ResourceLimits {
        memory: 120 * MB as u64,
        ..ResourceLimits::default()
    };
    let (error, most) = refusal(original, limits);
    assert_eq!(error.as_ref().map(limit_of), Some("memory"));
    assert!(most < 160 * MB, "held {} MB", most / MB);
}

/// 20,000 marks that name one property list with a million numbers. Reading it
/// for each takes many minutes, and then the call does not end in time.
#[test]
fn a_property_list_is_read_once_for_all_its_marks() {
    let content = format!("{LINE}{}", "/Span /P0 BDC EMC ".repeat(20_000));
    for key in ["A", "Alt"] {
        let list = format!("<< /{key} [{}] >>", "0 ".repeat(1_000_000)).into_bytes();
        let resources = "/Properties << /P0 6 0 R >>";
        let original = page_with(HELVETICA, resources, content.as_bytes(), vec![list]);
        let (error, _) = refusal(original, ResourceLimits::default());
        assert_eq!(error.map(|error| error.to_string()), None, "{key}");
    }
}

/// Who else uses a name of the page is asked of the Forms that the page leads
/// to, and not of those of a whole atlas.
#[test]
fn the_forms_of_other_pages_are_not_read() {
    let atlas = |pages: usize| {
        let kids: String = (0..pages)
            .map(|page| format!("{} 0 R ", 4 + 3 * page))
            .collect();
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>").into_bytes(),
            HELVETICA.as_bytes().to_vec(),
        ];
        let drawing = "0 0 m 9 9 l S ".repeat(2_000);
        for page in 0..pages {
            let at = 4 + 3 * page;
            let resources = format!(
                "/Font << /F1 3 0 R >> /XObject << /X1 {} 0 R >> \
                 /Properties << /MC0 << /ActualText (Secret Alpha) >> >>",
                at + 2
            );
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R \
                     /Resources << {resources} >> >>",
                    at + 1
                )
                .into_bytes(),
            );
            let content = format!("/Span /MC0 BDC {LINE} EMC /X1 Do");
            objects.push(packed("", content.as_bytes()));
            objects.push(packed(
                &format!("{MASK} /Resources << >>"),
                drawing.as_bytes(),
            ));
        }
        assemble(&objects)
    };
    let (few, many) = (
        steps_of(&atlas(2), secret()),
        steps_of(&atlas(20), secret()),
    );
    assert!(many < 2 * few, "{few} and {many} steps");
}

/// What the Forms say that the page lists and does not draw is worth a
/// million steps, and then a warning that they were not all read.
#[test]
fn the_search_beside_the_page_ends_early() {
    let forms = 100;
    let names: String = (0..forms)
        .map(|form| format!("/X{form} {} 0 R ", 6 + form))
        .collect();
    let drawing = "0 0 m 9 9 l S ".repeat(5_000);
    let form = packed(&format!("{MASK} /Resources << >>"), drawing.as_bytes());
    let resources = format!("/XObject << {names} >>");
    let original = page_with(HELVETICA, &resources, LINE.as_bytes(), vec![form; forms]);
    let steps = steps_of(&original, secret());
    assert!(steps < 1_200_000, "{steps} steps");
    let mut document = PdfDocument::open(&original).expect("opens");
    let report = document.apply_redactions(secret()).expect("applies");
    let says = |warning: &String| warning.contains("too many to be searched");
    assert!(report.warnings.iter().any(says), "{:?}", report.warnings);
}
