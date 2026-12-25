//! Redaction coverage: fonts, their widths and their encodings.
//! Fixtures come from `tests/fixtures/specs/fonts.mjs`.
//!
//! Positions are sums of advances written out per letter, read from Adobe's
//! AFM files or from the fixture's own `/Widths`, never from the engine.

mod common;

use common::{assert_redacted, fixture, rect};
use open_redact_pdf::{PdfDocument, PdfError, RedactionPlan};

/// A line of a fixture: 24pt from x 72, the first line at y 700.
struct Line {
    page: usize,
    row: usize,
    word: &'static str,
    /// Advances of everything in front of the word, in 1/1000 em.
    before: &'static [f64],
    /// Advances of the word.
    of_word: &'static [f64],
    /// Points of word spacing in front of the word.
    spacing: f64,
}

impl Line {
    fn new(
        row: usize,
        word: &'static str,
        before: &'static [f64],
        of_word: &'static [f64],
    ) -> Self {
        Self {
            page: 0,
            row,
            word,
            before,
            of_word,
            spacing: 0.0,
        }
    }

    fn extent(&self) -> (f64, f64) {
        let points = |units: &[f64]| units.iter().sum::<f64>() * 24.0 / 1000.0;
        let start = 72.0 + points(self.before) + self.spacing;
        (start, start + points(self.of_word))
    }

    /// The engine finds the word where its advances put it, and a box drawn
    /// there removes that word and nothing else.
    fn check(&self, original: &[u8], neighbours: &[&str]) {
        let (start, end) = self.extent();
        let found = PdfDocument::open(original)
            .expect("the fixture opens")
            .search_text(self.page, self.word)
            .expect("the page extracts");
        assert_eq!(found.len(), 1, "{:?}", self.word);
        let bounds = found[0].quads[0].bounding_rect();
        assert!(
            (bounds.x - start).abs() < 0.01 && (bounds.max_x() - end).abs() < 0.01,
            "{:?} is at {start}..{end}, not at {}..{}",
            self.word,
            bounds.x,
            bounds.max_x()
        );

        let baseline = 700.0 - 40.0 * self.row as f64;
        let inset = 0.3;
        let plan = RedactionPlan {
            targets: vec![rect(
                self.page,
                start + inset,
                baseline,
                end - start - 2.0 * inset,
                16.0,
            )],
            ..Default::default()
        };
        assert_redacted(original, plan, self.word, neighbours);
    }
}

// "Will pay " and the names in Helvetica.
const WILL_PAY: &[f64] = &[
    944.0, 222.0, 222.0, 222.0, 278.0, 556.0, 556.0, 500.0, 278.0,
];
const NORA: &[f64] = &[722.0, 556.0, 333.0, 556.0];

/// One page whose content runs `lines` (font resource and shown string, in
/// PDF syntax) as the fixtures do. The objects given are 5, 6, 7 and so on.
fn page_with(resources: &str, lines: &[&str], objects: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT\n");
    for (row, line) in lines.iter().enumerate() {
        let (font, shown) = line.split_once(' ').expect("font and string");
        let y = 700 - 40 * row;
        content.push_str(&format!("{font} 24 Tf 1 0 0 1 72 {y} Tm {shown} Tj\n"));
    }
    content.push_str("ET");
    let mut bodies = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << {resources} >> >>"
        ),
        stream("", &content),
    ];
    bodies.extend(objects.iter().map(|object| object.to_string()));

    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
    }
    let start = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        offsets.len() + 1
    ));
    for offset in &offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        offsets.len() + 1
    ));
    pdf.into_bytes()
}

fn stream(entries: &str, data: &str) -> String {
    format!(
        "<< {entries} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// The message with which a page is refused by extraction, search and apply
/// alike.
fn refusal(original: &[u8]) -> String {
    let mut document = PdfDocument::open(original).expect("the document opens");
    let extract = document.extract_text(0).expect_err("extraction");
    let search = document.search_text(0, "Nora").expect_err("search");
    let apply = document
        .apply_redactions(RedactionPlan {
            targets: vec![rect(0, 300.0, 100.0, 50.0, 20.0)],
            ..Default::default()
        })
        .expect_err("apply");
    assert_eq!(extract, search);
    assert_eq!(extract, apply);
    match extract {
        PdfError::Unsupported(message) => message,
        other => panic!("expected an Unsupported error, got {other:?}"),
    }
}

const TYPE3: &str = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 750 750] \
     /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /square 6 0 R >> \
     /Encoding << /Differences [97 /square] >> /FirstChar 97 /LastChar 97 /Widths [1000] >>";

#[test]
fn type3_text_is_refused_however_the_font_is_selected() {
    let square = stream("", "1000 0 0 0 750 750 d1 0 0 750 750 re f");
    let helvetica = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let by_name = page_with("/Font << /F1 5 0 R >>", &["/F1 (aa)"], &[TYPE3, &square]);
    // The ExtGState replaces a font that could be laid out.
    let by_state = page_with(
        "/Font << /F1 7 0 R >> /ExtGState << /G1 << /Font [5 0 R 24] >> >>",
        &["/F1 (Nora) Tj /G1 gs (aa)"],
        &[TYPE3, &square, helvetica],
    );
    for original in [by_name, by_state] {
        let message = refusal(&original);
        assert!(message.contains("Type3"), "{message}");
    }
}

#[test]
fn a_font_nobody_shows_refuses_nothing() {
    Line::new(0, "Nora", WILL_PAY, NORA)
        .check(&fixture("fonts-unused.pdf"), &["Will pay", "in May"]);
}
