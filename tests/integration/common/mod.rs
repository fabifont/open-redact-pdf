//! Shared by the `redact_<area>` test binaries.
#![allow(dead_code)] // Each binary uses its own part of this module.

use open_redact_pdf::{
    ApplyReport, GlyphInfo, PdfDocument, RedactionPlan, RedactionTarget, TextMatch,
};
use pdf_objects::{PdfObject, PdfValue, decode_stream, parse_pdf};

/// How far a surviving glyph's corner may move, in points.
const NEIGHBOUR_TOLERANCE: f64 = 0.05;

/// What this thread has run so far. A machine that is busy with something else
/// must not fail a test, as it does when a clock on the wall is asked. Other
/// systems than Linux say nothing, and bound nothing.
pub fn cpu_time() -> std::time::Duration {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    let nanoseconds = text.split(' ').next().and_then(|first| first.parse().ok());
    std::time::Duration::from_nanos(nanoseconds.unwrap_or(0))
}

pub fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// A file with these objects, by number and body. The first is the catalog.
pub fn numbered_pdf(objects: &[(u32, String)]) -> Vec<u8> {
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

/// The body of a stream object.
pub fn stream_body(dict: &str, data: &str) -> String {
    let length = data.len();
    format!("<< {dict} /Length {length} >>\nstream\n{data}\nendstream")
}

/// A rectangle in page space. Prefer coordinates worked out from the
/// fixture or the AFM over ones read back from the engine.
pub fn rect(page_index: usize, x: f64, y: f64, width: f64, height: f64) -> RedactionTarget {
    RedactionTarget::Rect {
        page_index,
        x,
        y,
        width,
        height,
        label: None,
    }
}

/// One target per place the engine finds `text`. Only for tests whose
/// subject is not the engine's own geometry: a wrong position gives a wrong
/// target and hides itself.
pub fn search_targets(original: &[u8], text: &str) -> Vec<RedactionTarget> {
    let document = PdfDocument::open(original).expect("the original should open");
    find(&document, text)
        .into_iter()
        .map(|found| RedactionTarget::QuadGroup {
            page_index: found.page_index,
            quads: found.quads.iter().map(|quad| quad.points).collect(),
            label: None,
        })
        .collect()
}

/// What an apply that passed [`assert_redacted`] produced.
pub struct Redacted {
    pub report: ApplyReport,
    pub saved: Vec<u8>,
}

/// Applies `plan` to `original` and checks the saved bytes:
///
/// - `word` is in no decoded stream, string or shown text of the file, and
///   the engine extracts it from no page;
/// - each of `neighbours` is found as often as before, with every corner
///   within 0.05 pt of where it was;
/// - the glyphs that went spell `word` and nothing else, once per place it
///   was found or more often (an invisible or doubled copy may go too), and
///   every other glyph is still there and in its place;
/// - the file opens again and every page extracts.
///
/// `word` has to be extractable before the apply and must not be part of a
/// neighbour or appear anywhere else in the document. The plan has to target
/// `word` alone; spaces beside it may go with it. Use a mode that holds
/// positions: strip mode moves neighbours by design.
pub fn assert_redacted(
    original: &[u8],
    plan: RedactionPlan,
    word: &str,
    neighbours: &[&str],
) -> Redacted {
    let mut document = PdfDocument::open(original).expect("the original should open");
    let occurrences = find(&document, word).len();
    let glyphs_before = glyphs(&document);
    assert!(
        occurrences > 0,
        "{word:?} is not in the original, so its absence would prove nothing"
    );
    let before: Vec<_> = neighbours
        .iter()
        .map(|neighbour| {
            let matches = find(&document, neighbour);
            assert!(!matches.is_empty(), "neighbour {neighbour:?} is missing");
            matches
        })
        .collect();

    let report = document.apply_redactions(plan).expect("the plan applies");
    let saved = document.save().expect("the document saves");
    let reopened = PdfDocument::open(&saved).expect("the saved file should open");

    for page_index in 0..reopened.page_count() {
        reopened
            .extract_text(page_index)
            .unwrap_or_else(|error| panic!("page {page_index} no longer extracts: {error}"));
    }
    assert!(
        find(&reopened, word).is_empty(),
        "{word:?} still extracts from the saved file"
    );
    assert_absent_from_bytes(&saved, word);

    for (neighbour, before) in neighbours.iter().zip(before) {
        let after = find(&reopened, neighbour);
        assert_eq!(
            before.len(),
            after.len(),
            "neighbour {neighbour:?} is not found as often as before"
        );
        for (old, new) in before.iter().zip(&after) {
            assert_same_place(neighbour, old, new);
        }
    }
    assert_only_word_removed(
        &glyphs_before,
        &glyphs(&reopened),
        word,
        occurrences,
        report.overlay_labels_applied > 0,
    );
    Redacted { report, saved }
}

/// Every glyph of each page, in the order the content streams draw them.
fn glyphs(document: &PdfDocument) -> Vec<Vec<GlyphInfo>> {
    (0..document.page_count())
        .map(|page_index| {
            document
                .page_glyphs(page_index)
                .unwrap_or_else(|error| panic!("page {page_index} does not extract: {error}"))
        })
        .collect()
}

/// Fails unless `after` is `before` with whole copies of `word` taken out.
/// That a search no longer finds `word` does not say so: it finds nothing
/// either when a shifted box took three of its six letters.
fn assert_only_word_removed(
    before: &[Vec<GlyphInfo>],
    after: &[Vec<GlyphInfo>],
    word: &str,
    occurrences: usize,
    labelled: bool,
) {
    let mut removed = String::new();
    for (page_index, (before, after)) in before.iter().zip(after).enumerate() {
        let mut survivors = after.iter().peekable();
        for glyph in before {
            if survivors
                .next_if(|survivor| is_same_glyph(glyph, survivor))
                .is_none()
            {
                removed.push_str(&glyph.text);
            }
        }
        // An overlay label is drawn after everything the page had.
        assert!(
            labelled || survivors.peek().is_none(),
            "page {page_index} shows a glyph that is new, or not where it was"
        );
    }
    let (letters, gone) = (sorted_letters(word), sorted_letters(&removed));
    let copies = gone.len() / letters.len();
    let mut expected = letters.repeat(copies);
    expected.sort_unstable();
    assert!(
        copies >= occurrences && gone == expected,
        "the removed glyphs are {removed:?}, not {occurrences} time(s) {word:?}"
    );
}

fn is_same_glyph(old: &GlyphInfo, new: &GlyphInfo) -> bool {
    old.text == new.text
        && old.quad.points.iter().zip(&new.quad.points).all(|(a, b)| {
            (a.x - b.x).abs() <= NEIGHBOUR_TOLERANCE && (a.y - b.y).abs() <= NEIGHBOUR_TOLERANCE
        })
}

/// The characters of `text` without spaces, case or Latin ligatures, which
/// search does not tell apart either or will not.
fn sorted_letters(text: &str) -> Vec<char> {
    let mut letters = Vec::new();
    for character in text.chars().filter(|character| !character.is_whitespace()) {
        match character {
            '\u{FB00}' => letters.extend("ff".chars()),
            '\u{FB01}' => letters.extend("fi".chars()),
            '\u{FB02}' => letters.extend("fl".chars()),
            '\u{FB03}' => letters.extend("ffi".chars()),
            '\u{FB04}' => letters.extend("ffl".chars()),
            '\u{FB05}' | '\u{FB06}' => letters.extend("st".chars()),
            _ => letters.extend(character.to_lowercase()),
        }
    }
    letters.sort_unstable();
    letters
}

/// Fails when `word` is in any string, any decoded stream, or the text any
/// stream shows once its operands are joined, as ASCII or as UTF-16BE.
///
/// Glyph codes of a font with a re-encoded or two-byte encoding spell
/// neither, so for such text only the extraction check speaks.
pub fn assert_absent_from_bytes(saved: &[u8], word: &str) {
    let ascii = word.as_bytes().to_vec();
    let utf16: Vec<u8> = word.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let holds = |bytes: &[u8]| {
        [&ascii, &utf16]
            .iter()
            .any(|needle| bytes.windows(needle.len()).any(|window| window == **needle))
    };

    let parsed = parse_pdf(saved).expect("the saved file should parse");
    let mut strings = Vec::new();
    for value in parsed.file.trailer.values() {
        collect_strings(value, &mut strings);
    }
    for (object_ref, object) in &parsed.file.objects {
        let number = object_ref.object_number;
        match object {
            PdfObject::Value(value) => collect_strings(value, &mut strings),
            PdfObject::Stream(stream) => {
                for value in stream.dict.values() {
                    collect_strings(value, &mut strings);
                }
                // An image codec the engine does not decode is searched as
                // it is stored.
                let data = decode_stream(stream).unwrap_or_else(|_| stream.data.to_vec());
                assert!(
                    !holds(&data),
                    "{word:?} is in the stream of object {number}"
                );
                if let Ok(content) = pdf_content::parse_content_stream(&data) {
                    let mut shown = Vec::new();
                    for operation in &content.operations {
                        for operand in &operation.operands {
                            collect_strings(operand, &mut shown);
                        }
                    }
                    assert!(
                        !holds(&shown.concat()),
                        "{word:?} is in the shown text of object {number}"
                    );
                }
            }
        }
    }
    for string in &strings {
        assert!(!holds(string), "{word:?} is in a string of the saved file");
    }
}

fn collect_strings(value: &PdfValue, out: &mut Vec<Vec<u8>>) {
    match value {
        PdfValue::String(string) => out.push(string.0.clone()),
        PdfValue::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        PdfValue::Dictionary(dictionary) => dictionary
            .values()
            .for_each(|entry| collect_strings(entry, out)),
        _ => {}
    }
}

fn find(document: &PdfDocument, text: &str) -> Vec<TextMatch> {
    (0..document.page_count())
        .flat_map(|page_index| {
            document
                .search_text(page_index, text)
                .unwrap_or_else(|error| panic!("page {page_index} does not extract: {error}"))
        })
        .collect()
}

fn assert_same_place(text: &str, old: &TextMatch, new: &TextMatch) {
    assert_eq!(old.page_index, new.page_index, "{text:?} changed page");
    assert_eq!(old.quads.len(), new.quads.len(), "{text:?} changed shape");
    for (old, new) in old.quads.iter().zip(&new.quads) {
        for (old, new) in old.points.iter().zip(&new.points) {
            assert!(
                (old.x - new.x).abs() <= NEIGHBOUR_TOLERANCE
                    && (old.y - new.y).abs() <= NEIGHBOUR_TOLERANCE,
                "{text:?} moved from ({}, {}) to ({}, {})",
                old.x,
                old.y,
                new.x,
                new.y
            );
        }
    }
}
