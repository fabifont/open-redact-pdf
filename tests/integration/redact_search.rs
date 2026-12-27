//! Redaction coverage: finding the text a reader sees.
//! Fixtures come from `tests/fixtures/specs/search.mjs`.
//!
//! Every test asks two things of a query: is it found as often as a reader
//! sees it, and does a redaction driven by the match take the glyphs of that
//! text and nothing else. The glyphs are named by the page's own characters,
//! so an accent drawn on its own is one of them.

mod common;

use common::fixture;
use open_redact_pdf::{
    GlyphInfo, PdfDocument, RedactionMode, RedactionPlan, RedactionTarget, TextMatch,
};

fn open(name: &str) -> PdfDocument {
    PdfDocument::open(&fixture(name)).expect("the fixture opens")
}

fn search(name: &str, query: &str) -> Vec<TextMatch> {
    open(name).search_text(0, query).expect("the page extracts")
}

fn same_place(old: &GlyphInfo, new: &GlyphInfo) -> bool {
    old.text == new.text
        && old
            .quad
            .points
            .iter()
            .zip(&new.quad.points)
            .all(|(a, b)| (a.x - b.x).abs() <= 0.05 && (a.y - b.y).abs() <= 0.05)
}

/// Redacts one match and returns the characters of the glyphs that went, in
/// drawing order. Every other glyph has to be where it was.
fn removed_by(name: &str, found: &TextMatch) -> String {
    let mut document = open(name);
    let before = document.page_glyphs(0).expect("glyphs");
    document
        .apply_redactions(RedactionPlan {
            targets: vec![RedactionTarget::QuadGroup {
                page_index: 0,
                quads: found.quads.iter().map(|quad| quad.points).collect(),
                label: None,
            }],
            mode: Some(RedactionMode::Erase),
            ..Default::default()
        })
        .expect("the plan applies");
    let saved = document.save().expect("saves");
    let after = PdfDocument::open(&saved)
        .expect("opens again")
        .page_glyphs(0)
        .expect("glyphs");
    let mut survivors = after.iter().peekable();
    let removed = before
        .iter()
        .filter(|glyph| {
            survivors
                .next_if(|survivor| same_place(glyph, survivor))
                .is_none()
        })
        .map(|glyph| glyph.text.as_str())
        .collect();
    assert!(survivors.peek().is_none(), "{name}: a glyph moved");
    removed
}

/// `query` is found once, and its redaction takes exactly `glyphs`.
fn assert_found(name: &str, query: &str, glyphs: &str) {
    let found = search(name, query);
    assert_eq!(found.len(), 1, "{name}: {query:?} gives {found:?}");
    assert_eq!(removed_by(name, &found[0]), glyphs, "{name}: {query:?}");
}

#[test]
fn a_match_on_slanted_text_has_the_shape_of_its_glyphs() {
    let name = "slanted-font-matrix.pdf";
    for (query, glyphs) in [
        ("Nora", "Nora"),
        ("Quist", "Quist"),
        ("Vale", "Vale"),
        ("Linus Vale", "LinusVale"),
    ] {
        assert_found(name, query, glyphs);
    }

    // "Pay " is 667 + 556 + 500 + 278 = 2001 units and "Nora" 722 + 556 +
    // 333 + 556 = 2167, so at 14 pt from x 40 the word advances from 68.014
    // to 98.352. The band is -0.12 to 0.68 em, 1.68 pt below the baseline to
    // 9.52 above it, and the matrix moves each point right by 0.4 of that.
    let found = search(name, "Nora");
    assert_eq!(found[0].quads.len(), 1);
    let expected = [
        (67.342, 238.32),
        (97.68, 238.32),
        (102.16, 249.52),
        (71.822, 249.52),
    ];
    for (point, (x, y)) in found[0].quads[0].points.iter().zip(expected) {
        assert!(
            (point.x - x).abs() < 1e-6 && (point.y - y).abs() < 1e-6,
            "({}, {}) is not ({x}, {y})",
            point.x,
            point.y
        );
    }
}
