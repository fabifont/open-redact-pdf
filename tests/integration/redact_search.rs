//! Redaction coverage: finding the text a reader sees.
//! Fixtures come from `tests/fixtures/specs/search.mjs`.
//!
//! Every test asks two things of a query: is it found as often as a reader
//! sees it, and does a redaction driven by the match take the glyphs of that
//! text and nothing else. The glyphs are named by the page's own characters,
//! so an accent drawn on its own is one of them.

mod common;

use common::{assert_redacted, fixture, search_targets};
use open_redact_pdf::{
    GlyphInfo, PdfDocument, RedactionMode, RedactionPlan, RedactionTarget, SearchOptions, TextMatch,
};

fn open(name: &str) -> PdfDocument {
    PdfDocument::open(&fixture(name)).expect("the fixture opens")
}

fn search(name: &str, query: &str) -> Vec<TextMatch> {
    open(name).search_text(0, query).expect("the page extracts")
}

fn regex(name: &str, pattern: &str) -> Vec<String> {
    open(name)
        .search_regex(0, pattern, &SearchOptions::default())
        .expect("the pattern compiles")
        .into_iter()
        .map(|found| found.text)
        .collect()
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
fn letter_spaced_words_are_words() {
    let name = "letter-spacing.pdf";
    let text = open(name).extract_text(0).expect("extracts").text;
    assert_eq!(
        text,
        "Nora Quist\nVALE DUNE\n47110815\nLINUS\n123\nMeadow Lane\nHarbor Nine\na = b + c"
    );
    for (query, glyphs) in [
        ("Nora", "Nora"),
        ("nora quist", "Nora Quist"),
        // The space between the two words is only a gap.
        ("Vale Dune", "VALEDUNE"),
        ("Dune", "DUNE"),
        // One box for each character, the narrow I in the middle of its own.
        ("4711", "4711"),
        ("47110815", "47110815"),
        ("Linus", "LINUS"),
        ("Meadow Lane", "Meadow Lane"),
        ("Harbor Nine", "HarborNine"),
    ] {
        assert_found(name, query, glyphs);
    }
}

#[test]
fn a_gap_that_can_be_letter_spacing_or_a_space_is_searched_as_both() {
    let name = "letter-spacing.pdf";
    for (query, glyphs) in [
        ("123", "123"),
        ("1 2 3", "123"),
        ("2 3", "23"),
        ("a = b + c", "a=b+c"),
        ("a=b+c", "a=b+c"),
        ("4 7 1 1", "4711"),
        ("V A L E", "VALE"),
    ] {
        assert_found(name, query, glyphs);
    }
    // A gap in ordinary text is a space and nothing else.
    assert!(search(name, "HarborNine").is_empty());
    assert!(search(name, "ValeDune").is_empty());
    assert_eq!(regex(name, r"\b\d{3}\b"), ["123"]);
    assert_eq!(regex(name, r"\b1 \d 3\b"), ["123"]);
}

#[test]
fn a_ligature_is_its_letters() {
    let name = "ligatures-and-quotes.pdf";
    assert_found(name, "Griffin", "Grif\u{FB01}n");
    assert_found(name, "FLOWER", "\u{FB02}ower");
    assert_found(name, "\u{FB02}ower", "\u{FB02}ower");
    // A glyph can only go whole.
    assert_found(name, "lower", "\u{FB02}ower");
    assert_eq!(regex(name, "Gr[a-z]+"), ["Grif\u{FB01}n"]);
    assert_eq!(regex(name, "\u{FB02}ower"), ["\u{FB02}ower"]);
}

#[test]
fn quotes_and_hyphens_match_as_they_are_typed() {
    let name = "ligatures-and-quotes.pdf";
    for query in ["O'Dell", "O\u{2019}Dell", "o\u{2018}dell"] {
        assert_found(name, query, "O\u{2019}Dell");
    }
    for query in ["Lena-Mae", "Lena\u{2013}Mae", "lena\u{2010}mae"] {
        assert_found(name, query, "Lena\u{2013}Mae");
    }
    assert_eq!(regex(name, "[A-Z]'[A-Z][a-z]+"), ["O\u{2019}Dell"]);
    assert_eq!(regex(name, "O\u{2019}Dell"), ["O\u{2019}Dell"]);
}

#[test]
fn an_accented_letter_is_one_letter_however_the_page_draws_it() {
    // By a glyph name, as one character.
    let name = "ligatures-and-quotes.pdf";
    assert_found(name, "Ren\u{E9}e", "Ren\u{E9}e");
    assert_found(name, "Rene\u{301}e", "Ren\u{E9}e");

    // As an accent and a letter, raised over a capital, over a letter wider
    // than the accent, and on a dotless i.
    let name = "accents-over-letters.pdf";
    let text = open(name).extract_text(0).expect("extracts").text;
    assert_eq!(
        text,
        "Rene\u{301}e Dune\nE\u{301}mile Vale\nO\u{308}don Quist\nMari\u{301}a Lane"
    );
    for (query, glyphs) in [
        ("Ren\u{E9}e", "Ren\u{B4}ee"),
        ("Rene\u{301}e", "Ren\u{B4}ee"),
        ("\u{E9}mile", "\u{B4}Emile"),
        ("\u{C9}MILE VALE", "\u{B4}Emile Vale"),
        ("\u{D6}don", "\u{A8}Odon"),
        ("Mar\u{ED}a", "Mar\u{B4}\u{131}a"),
    ] {
        assert_found(name, query, glyphs);
    }
    assert_eq!(regex(name, "^Ren\u{E9}e").len(), 1);
    // An accent counts.
    assert!(search("ligatures-and-quotes.pdf", "Renee").is_empty());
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

#[test]
fn a_symbol_is_found_by_the_character_it_shows() {
    let name = "symbol-text.pdf";
    assert_found(name, "\u{3B2}\u{3B3}", "\u{3B2}\u{3B3}");
    assert_found(name, "\u{3A9}", "\u{3A9}");
    assert_found(name, "\u{2714}", "\u{2714}");
    assert_found(name, "\u{2460}", "\u{2460}");
    // The code of alpha is that of a, which only Nora has.
    assert_eq!(search(name, "a").len(), 1);
}

#[test]
fn a_code_without_a_character_does_not_break_a_match() {
    let name = "tab-in-text.pdf";
    assert_found(name, "Name Nora", "Name Nora");
    assert_found(name, "Linus", "Lin\u{FFFD}us");
}

#[test]
fn a_hyphen_at_a_line_end_is_part_of_the_name_or_of_the_break() {
    let name = "line-end-hyphens.pdf";
    for (query, glyphs) in [
        ("Jean-Pierre", "Jean-Pierre"),
        ("jeanpierre", "Jean-Pierre"),
        ("079-555", "079-555"),
        ("overflow", "Over-flow"),
        ("over-flow", "Over-flow"),
    ] {
        assert_found(name, query, glyphs);
    }
    // Half of a word that the break split is still no word.
    let whole_words = SearchOptions {
        word_boundary: true,
    };
    let halves = open(name)
        .search_text_with_options(0, "flow", &whole_words)
        .expect("searches");
    assert!(halves.is_empty(), "{halves:?}");
}

#[test]
fn every_occurrence_goes_through_the_shared_check() {
    let original = fixture("letter-spacing.pdf");
    let plan = RedactionPlan {
        targets: search_targets(&original, "Nora"),
        ..Default::default()
    };
    assert_redacted(&original, plan, "Nora", &["Quist", "VALE DUNE", "47110815"]);
}

fn whole_words(name: &str, query: &str) -> usize {
    let options = SearchOptions {
        word_boundary: true,
    };
    let literal = open(name)
        .search_text_with_options(0, query, &options)
        .expect("searches");
    let regex = open(name)
        .search_regex(0, &format!(r"(?i)\b{query}\b"), &SearchOptions::default())
        .expect("searches");
    assert_eq!(literal.len(), regex.len(), "{name}: {query:?}");
    literal.len()
}

#[test]
fn a_kerned_pair_does_not_split_a_letter_spaced_word() {
    let name = "kerned-letter-spacing.pdf";
    let text = open(name).extract_text(0).expect("extracts").text;
    assert_eq!(
        text,
        "VALERIA\nTOTAL DATE\nTavola Vela\nAVATAR To\nNora Quist VALE\nMeadow Lane Dune"
    );
    for query in [
        "VALERIA", "TOTAL", "DATE", "Tavola", "Vela", "AVATAR", "To", "VALE", "Lane",
    ] {
        assert_eq!(whole_words(name, query), 1, "{query:?}");
    }
    // The column beside a spaced cell is not part of its last word.
    assert_eq!(whole_words(name, "Quist"), 1);
    assert_eq!(whole_words(name, "Nora Quist"), 1);
    // Part of a spaced word is no word.
    assert_eq!(whole_words(name, "AVA"), 0);
    for (query, glyphs) in [
        ("valeria", "VALERIA"),
        ("total date", "TOTAL DATE"),
        ("Tavola", "Tavola"),
        ("Vela", "Vela"),
        ("avatar to", "AVATAR To"),
        ("Quist", "Quist"),
        ("V A L E R I A", "VALERIA"),
    ] {
        assert_found(name, query, glyphs);
    }
}

#[test]
fn letter_spacing_and_accents_read_the_same_on_a_line_that_is_turned() {
    for name in [
        "letter-spacing-rotate-90.pdf",
        "letter-spacing-rotate-270.pdf",
    ] {
        for (query, glyphs) in [
            ("Linus", "Linus"),
            ("Linus Vale", "LinusVALE"),
            ("\u{C9}mile Dune", "\u{B4}Emile Dune"),
            ("Quist", "Quist"),
        ] {
            assert_found(name, query, glyphs);
        }
        assert_eq!(whole_words(name, "vale"), 1, "{name}");
    }
}

#[test]
fn a_word_space_written_as_character_spacing_is_a_space() {
    let name = "word-space-in-tc.pdf";
    for (query, glyphs) in [
        ("We offer", "Weoffer"),
        ("Vale 4711", "VALE4711"),
        ("4711", "4711"),
        // The space glyph in it goes along.
        ("AVATAR", "AVA TAR"),
        ("Avatar Dune", "AVA TAR Dune"),
    ] {
        assert_found(name, query, glyphs);
    }
    for query in ["vale", "paid", "a", "bill", "paid a bill"] {
        assert_eq!(whole_words(name, query), 1, "{query:?}");
    }
    assert_eq!(regex(name, r"\bAVATAR\b").len(), 1);
}
