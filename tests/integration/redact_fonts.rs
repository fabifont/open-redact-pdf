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
const IVAN: &[f64] = &[278.0, 500.0, 556.0, 556.0];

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

#[test]
fn standard_fonts_without_widths_are_laid_out_by_the_afm() {
    let original = fixture("std14-no-widths.pdf");
    // "Will pay " in the other faces.
    const HELVETICA_BOLD: &[f64] = &[
        944.0, 278.0, 278.0, 278.0, 278.0, 611.0, 556.0, 556.0, 278.0,
    ];
    const TIMES_ROMAN: &[f64] = &[
        944.0, 278.0, 278.0, 278.0, 250.0, 500.0, 444.0, 500.0, 250.0,
    ];
    const TIMES_BOLD: &[f64] = &[
        1000.0, 278.0, 278.0, 278.0, 250.0, 556.0, 500.0, 500.0, 250.0,
    ];
    const TIMES_ITALIC: &[f64] = &[
        833.0, 278.0, 278.0, 278.0, 250.0, 500.0, 500.0, 444.0, 250.0,
    ];
    const TIMES_BOLD_ITALIC: &[f64] = &[
        889.0, 278.0, 278.0, 278.0, 250.0, 500.0, 500.0, 444.0, 250.0,
    ];
    const COURIER: &[f64] = &[600.0; 9];
    let lines = [
        Line::new(0, "Nora", WILL_PAY, NORA),
        Line::new(1, "Otto", HELVETICA_BOLD, &[778.0, 333.0, 333.0, 611.0]),
        Line::new(2, "Ivan", TIMES_ROMAN, &[333.0, 500.0, 444.0, 500.0]),
        Line::new(3, "Lena", TIMES_BOLD, &[667.0, 444.0, 556.0, 500.0]),
        Line::new(4, "Milo", TIMES_ITALIC, &[833.0, 278.0, 278.0, 500.0]),
        Line::new(5, "Vera", TIMES_BOLD_ITALIC, &[667.0, 444.0, 389.0, 500.0]),
        Line::new(6, "Hugo", COURIER, &[600.0; 4]),
        // The aliases Arial,Bold, TimesNewRomanPSMT and CourierNew.
        Line::new(7, "Rita", HELVETICA_BOLD, &[722.0, 278.0, 333.0, 556.0]),
        Line::new(8, "Emil", TIMES_ROMAN, &[611.0, 778.0, 278.0, 278.0]),
        Line::new(9, "Jana", COURIER, &[600.0; 4]),
    ];
    for line in &lines {
        let mut neighbours = vec!["Will pay", "in May"];
        neighbours.extend(lines.iter().map(|other| other.word));
        neighbours.retain(|neighbour| *neighbour != line.word);
        line.check(&original, &neighbours);
    }
}

#[test]
fn symbolic_standard_fonts_have_their_own_widths() {
    let original = page_with(
        "/Font << /F1 5 0 R /F2 6 0 R >>",
        &["/F1 (abgd lmnop xyz)", "/F2 (1234 5678 ABC)"],
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Symbol >>",
            "<< /Type /Font /Subtype /Type1 /BaseFont /ZapfDingbats >>",
        ],
    );
    // Symbol: alpha beta gamma delta space, lambda mu nu omicron pi.
    Line::new(
        0,
        "λμνοπ",
        &[631.0, 549.0, 411.0, 494.0, 250.0],
        &[549.0, 576.0, 521.0, 549.0, 549.0],
    )
    .check(&original, &["αβγδ", "ξψζ", "✑✒✓✔ ✕✖✗✘ ✡✢✣"]);
    // ZapfDingbats: a17 a18 a19 a20 space, a21 a22 a23 a24.
    Line::new(
        1,
        "✕✖✗✘",
        &[945.0, 974.0, 755.0, 846.0, 278.0],
        &[762.0, 761.0, 571.0, 677.0],
    )
    .check(&original, &["✑✒✓✔", "✡✢✣", "αβγδ λμνοπ ξψζ"]);
}

#[test]
fn the_afm_is_read_through_the_fonts_encoding() {
    let original = fixture("std14-encodings.pdf");
    // /Differences put `i` at 0x40 and `a` at 0x23.
    Line::new(0, "Nora", WILL_PAY, NORA).check(&original, &["Will pay", "Ivan"]);
    // MacRomanEncoding 0x8E is eacute.
    Line::new(1, "Ivan", &[556.0, 556.0, 278.0], IVAN).check(&original, &["Nora"]);

    // Without /Encoding, 0x27 is quoteright (222), not quotesingle (191).
    let original = page_with(
        "/Font << /F1 5 0 R >>",
        &["/F1 ('''' Otto in May)"],
        &["<< /Type /Font /Subtype /TrueType /BaseFont /Arial >>"],
    );
    Line::new(
        0,
        "Otto",
        &[222.0, 222.0, 222.0, 222.0, 278.0],
        &[778.0, 278.0, 278.0, 556.0],
    )
    .check(&original, &["in May"]);
}

#[test]
fn a_code_without_a_glyph_does_not_refuse_the_page() {
    let win = |name: &str| {
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /{name} /Encoding /WinAnsiEncoding >>")
    };
    // PyMuPDF's insert_text and fpdf2's cell write a tab or a line end into
    // the string as it is, and /WinAnsiEncoding on every standard font.
    let original = page_with(
        "/Font << /F1 5 0 R /F2 6 0 R /F3 7 0 R /F4 8 0 R >>",
        &[
            "/F1 (Name\\tNora Verdi)",
            "/F1 (Line\\rIvan Bruni)",
            "/F2 (Name\\tOtto Neri)",
            "/F3 (abc\\267 xyz)",
            "/F4 (1234 5678)",
        ],
        &[
            &win("Helvetica"),
            &win("Courier"),
            &win("Symbol"),
            &win("ZapfDingbats"),
        ],
    );
    // The tab is 0 wide in pdf.js and poppler. The box is on the word after
    // next: one beside the tab may take that invisible glyph along.
    Line::new(
        0,
        "Verdi",
        &[
            722.0, 556.0, 833.0, 556.0, 0.0, 722.0, 556.0, 333.0, 556.0, 278.0,
        ],
        &[667.0, 556.0, 333.0, 556.0, 222.0],
    )
    .check(&original, &["Name", "Nora", "Ivan"]);
    Line::new(
        1,
        "Bruni",
        &[
            556.0, 222.0, 556.0, 556.0, 0.0, 278.0, 500.0, 556.0, 556.0, 278.0,
        ],
        &[667.0, 333.0, 556.0, 556.0, 222.0],
    )
    .check(&original, &["Line", "Ivan", "Nora"]);
    // In Courier it is 600 in pdf.js and Ghostscript.
    Line::new(2, "Otto", &[600.0; 5], &[600.0; 4]).check(&original, &["Name", "Neri", "Nora"]);
    // alpha beta chi bullet space, xi psi zeta.
    Line::new(
        3,
        "ξψζ",
        &[631.0, 549.0, 549.0, 460.0, 250.0],
        &[493.0, 686.0, 494.0],
    )
    .check(&original, &["αβχ", "✑✒✓✔", "Nora"]);
    Line::new(
        4,
        "✕✖✗✘",
        &[945.0, 974.0, 755.0, 846.0, 278.0],
        &[762.0, 761.0, 571.0, 677.0],
    )
    .check(&original, &["✑✒✓✔", "αβχ", "Nora"]);

    // Without /Encoding: StandardEncoding has an em dash at 0xD0 and nothing
    // at 0xFC, which a simple writer means as u with dieresis.
    let original = page_with(
        "/Font << /F1 5 0 R >>",
        &["/F1 (May \\320 Ivan)", "/F1 (f\\374r Nora)"],
        &["<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"],
    );
    Line::new(
        0,
        "Ivan",
        &[833.0, 556.0, 500.0, 278.0, 1000.0, 278.0],
        IVAN,
    )
    .check(&original, &["May", "Nora"]);
    Line::new(1, "Nora", &[278.0, 0.0, 333.0, 278.0], NORA).check(&original, &["May", "Ivan"]);
}

#[test]
fn a_code_outside_the_widths_array_has_the_missing_width() {
    let original = fixture("widths-missing-width.pdf");
    // /FirstChar 65: the space is /MissingWidth 278.
    Line::new(0, "Nora", WILL_PAY, NORA).check(&original, &["Will pay", "Otto"]);
    // /LastChar 109 (`m`): `p`, `y`, `t` and `o` are /MissingWidth 500.
    Line::new(
        1,
        "Otto",
        &[
            944.0, 222.0, 222.0, 222.0, 278.0, 500.0, 556.0, 500.0, 278.0,
        ],
        &[778.0, 500.0, 500.0, 500.0],
    )
    .check(&original, &["Will pay", "Nora"]);

    // No descriptor: `space` to `@` are 0 wide, also in a standard font.
    // Every other code of this font is 500.
    let widths = ["500"; 58].join(" ");
    let original = page_with(
        "/Font << /F1 5 0 R >>",
        &["/F1 (Will pay Ivan in May)"],
        &[&format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding \
             /FirstChar 65 /LastChar 122 /Widths [{widths}] >>"
        )],
    );
    Line::new(0, "Ivan", &[500.0; 7], &[500.0; 4]).check(&original, &["Will pay", "in May"]);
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
        limit @ PdfError::LimitExceeded { .. } => limit.to_string(),
        other => panic!("expected an Unsupported error, got {other:?}"),
    }
}

#[test]
fn a_width_that_cannot_be_known_is_refused_where_it_is_shown() {
    let refused = |font: &str, shown: &str| {
        refusal(&page_with(
            "/Font << /F1 5 0 R >>",
            &[&format!("/F1 {shown}")],
            &[
                font,
                "<< /Type /FontDescriptor /FontName /ABCDEF+DemoSans /FontFile3 7 0 R >>",
                &stream("/Subtype /Type1C", "not a font program"),
            ],
        ))
    };
    for (font, shown, says) in [
        // A null and a name in /Widths.
        (
            "/BaseFont /Helvetica /FirstChar 78 /Widths [722 null]",
            "(NO)",
            ["font Helvetica", "/Widths"],
        ),
        (
            "/BaseFont /Helvetica /FirstChar 78 /Widths [722 /x]",
            "(NO)",
            ["font Helvetica", "/Widths"],
        ),
        (
            "/BaseFont /ABCDEF+DemoSans /FontDescriptor 6 0 R",
            "(Nora)",
            ["font ABCDEF+DemoSans", "embeds"],
        ),
        // A program embedded under a standard name rules the AFM out too.
        (
            "/BaseFont /Helvetica /FontDescriptor 6 0 R",
            "(Nora)",
            ["font Helvetica", "embeds"],
        ),
        (
            "/BaseFont /DemoSans",
            "(Nora)",
            ["font DemoSans", "standard 14"],
        ),
        // A name no glyph has, on a code that had one: 278 wide in
        // Ghostscript, 0 in poppler and 556 in pdf.js.
        (
            "/BaseFont /Helvetica /Encoding << /Differences [97 /nosuchglyph] >>",
            "(Nora)",
            ["font Helvetica", "no known glyph"],
        ),
        // Ghostscript and poppler draw nothing here, pdf.js alpha and beta.
        (
            "/BaseFont /Symbol /Encoding << /BaseEncoding /WinAnsiEncoding >>",
            "(ab)",
            ["font Symbol", "no known glyph"],
        ),
        // Laid out by Symbol's widths only as long as it has no /Encoding.
        (
            "/BaseFont /Symbol,Bold /Encoding /WinAnsiEncoding",
            "(ab)",
            ["font Symbol,Bold", "standard 14"],
        ),
    ] {
        let message = refused(&format!("<< /Type /Font /Subtype /Type1 {font} >>"), shown);
        for part in says {
            assert!(message.contains(part), "{font}: {message}");
        }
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

#[test]
fn an_embedded_encoding_cmap_selects_the_cids() {
    // Codes are ASCII and CIDs 32 lower, so reading a code as a CID takes the
    // width of another letter.
    let original = fixture("type0-embedded-cmap.pdf");
    Line::new(0, "Nora", WILL_PAY, NORA).check(&original, &["Will pay", "Ivan"]);
    // One-byte codes, and `6 Tw` on the two spaces in front of the name:
    // 9.3.3 applies it to a single-byte code 32 of a composite font too.
    Line {
        page: 1,
        spacing: 12.0,
        ..Line::new(0, "Ivan", WILL_PAY, IVAN)
    }
    .check(&original, &["Will pay", "Nora"]);
}

#[test]
fn a_composite_font_whose_codes_cannot_be_read_is_refused() {
    let refused = |encoding: &str, cmap: &str| {
        refusal(&page_with(
            "/Font << /F1 5 0 R >>",
            &["/F1 <004E>"],
            &[
                &format!(
                    "<< /Type /Font /Subtype /Type0 /BaseFont /DemoCID {encoding} \
                     /DescendantFonts [6 0 R] >>"
                ),
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /DemoCID /DW 500 >>",
                &stream("/Type /CMap", cmap),
                &stream("/Type /CMap /UseCMap /Identity-H", cmap),
            ],
        ))
    };
    let spaces = "1 begincodespacerange <0000> <FFFF> endcodespacerange";
    for (encoding, cmap, says) in [
        ("", String::new(), "/Encoding"),
        ("/Encoding /Identity-V", String::new(), "Identity-V"),
        (
            "/Encoding 7 0 R",
            format!("/WMode 1 def {spaces} 1 begincidrange <0000> <FFFF> 0 endcidrange"),
            "WMode 1",
        ),
        (
            "/Encoding 7 0 R",
            "/GBK-EUC-H usecmap".to_string(),
            "unless it says `/Identity-H usecmap` itself",
        ),
        (
            "/Encoding 8 0 R",
            String::new(),
            "unless it says `/Identity-H usecmap` itself",
        ),
        (
            "/Encoding 7 0 R",
            format!("{spaces} 1 begincidchar <004F> 1 endcidchar"),
            "does not map",
        ),
    ] {
        let message = refused(encoding, &cmap);
        assert!(
            message.contains("font DemoCID") && message.contains(says),
            "{encoding} {cmap}: {message}"
        );
    }
}

#[test]
fn tounicode_is_read_whatever_its_layout() {
    // Every page is drawn in codes that only its own CMap explains.
    let original = fixture("tounicode-layouts.pdf");
    for (page, (word, of_word)) in [
        ("Nora", NORA),
        ("Ivan", IVAN),
        ("Lena", &[556.0, 556.0, 556.0, 556.0]),
        ("Milo", &[833.0, 222.0, 222.0, 556.0]),
        ("Vera", &[667.0, 556.0, 333.0, 556.0]),
    ]
    .into_iter()
    .enumerate()
    {
        Line {
            page,
            ..Line::new(0, word, WILL_PAY, of_word)
        }
        .check(&original, &["Will pay", "in May"]);
    }
}

#[test]
fn a_tounicode_cmap_that_expands_without_bound_is_refused() {
    let page = |cmap: &str| {
        page_with(
            "/Font << /F1 5 0 R >>",
            &["/F1 (Nora)"],
            &[
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>",
                &stream("", cmap),
            ],
        )
    };
    // 65,536 copies of a text of 2,000 letters, and of a range repeated.
    let long = "0041".repeat(2_000);
    let sections = "1 beginbfrange <0000> <FFFF> <0041> endbfrange ".repeat(100);
    for cmap in [
        format!("1 beginbfrange <0000> <FFFF> <{long}> endbfrange"),
        sections,
    ] {
        let message = refusal(&page(&cmap));
        assert!(message.contains("(fontEntries)"), "{message}");
    }
    // Every code twice, and a long text for one code, are read.
    let whole = "1 beginbfrange <0000> <FFFF> <0000> endbfrange ".repeat(2);
    let long = format!("1 beginbfchar <0001> <{long}> endbfchar");
    Line::new(0, "Nora", &[], NORA).check(&page(&format!("{whole}{long}")), &[]);
}
