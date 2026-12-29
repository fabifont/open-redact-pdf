//! The removed text as something a title can be compared with.

use std::collections::BTreeSet;

use crate::needles::paid;
use crate::removed::PageRemovals;
use pdf_graphics::Point;
use pdf_objects::limits::spend;
use pdf_objects::{ObjectRef, PdfFile, PdfObject, PdfString, PdfValue};
use pdf_text::Glyph;

/// The words and lines an apply removed, in lower case. This is the
/// sensitive text itself: ask it questions, never print it.
#[derive(Default)]
pub(super) struct RemovedText {
    words: BTreeSet<String>,
    /// Without spaces and punctuation, so that letter-spaced text, which
    /// falls apart into one-letter words, is found as well.
    lines: BTreeSet<String>,
}

/// Shorter pieces only count as a whole word: "Eva" is quoted by "To Eva"
/// and not by "Evaluation".
const FREE_MATCH_BYTES: usize = 4;
const LEAST_WORD_BYTES: usize = 3;

impl RemovedText {
    pub(super) fn of<'a>(pages: impl IntoIterator<Item = &'a PageRemovals>) -> Self {
        let mut text = Self::default();
        for page in pages {
            text.add(&page.page.glyphs);
            for form in page.forms.iter() {
                text.add(&form.stream.glyphs);
            }
        }
        text
    }

    pub(super) fn all<'a>(texts: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut all = Self::default();
        for text in texts {
            all.words.extend(text.words.iter().cloned());
            all.lines.extend(text.lines.iter().cloned());
        }
        all
    }

    pub(super) fn add<'a>(&mut self, glyphs: impl IntoIterator<Item = &'a Glyph>) {
        let (mut word, mut line) = (String::new(), String::new());
        let mut pen: Option<Point> = None;
        for glyph in glyphs.into_iter().filter(|glyph| glyph.has_text) {
            let [start, end, _, top] = glyph.quad.points;
            let height = distance(start, top);
            let gap = pen.map_or(0.0, |pen| distance(pen, start));
            if gap > 0.25 * height || glyph.text.is_whitespace() {
                self.end_word(&mut word);
            }
            if gap > 3.0 * height {
                self.end_line(&mut line);
            }
            fold(glyph.text, &mut word);
            fold(glyph.text, &mut line);
            pen = Some(end);
        }
        self.end_word(&mut word);
        self.end_line(&mut line);
    }

    fn end_word(&mut self, word: &mut String) {
        let bare = word.trim_matches(|c: char| !c.is_alphanumeric());
        if bare.len() >= LEAST_WORD_BYTES {
            self.words.insert(bare.to_string());
        }
        word.clear();
    }

    fn end_line(&mut self, line: &mut String) {
        line.retain(char::is_alphanumeric);
        if line.len() >= LEAST_WORD_BYTES {
            self.lines.insert(std::mem::take(line));
        }
        line.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether `text` repeats a removed word or line.
    pub(super) fn is_quoted_by(&self, text: &str) -> bool {
        // Each piece is looked for in the whole text.
        let pieces = self.words.len() + self.lines.len();
        if !spend(pieces.saturating_mul(1 + text.len() / 64) / 2 + text.len()) {
            return false;
        }
        let mut folded = String::new();
        text.chars().for_each(|c| fold(c, &mut folded));
        let compact: String = folded.chars().filter(|c| c.is_alphanumeric()).collect();
        let quotes = |piece: &String, text: &str| {
            piece.len() >= FREE_MATCH_BYTES && text.contains(piece.as_str())
        };
        self.words.iter().any(|word| quotes(word, &folded))
            || self.lines.iter().any(|line| quotes(line, &compact))
            || folded
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| self.words.contains(word))
    }

    pub(super) fn is_quoted_by_string(&self, string: &PdfString) -> bool {
        paid(string.0.len(), || self.is_quoted_by(&text_string(string)))
    }

    /// The same for a value that can be a reference to a string.
    pub(super) fn is_quoted_by_value(&self, file: &PdfFile, value: &PdfValue) -> bool {
        match file.resolve(value) {
            Ok(PdfValue::String(string)) => self.is_quoted_by_string(string),
            _ => false,
        }
    }
}

/// The string objects that repeat a removed word or line.
pub(super) fn quoting_strings(file: &PdfFile, removed: &RemovedText) -> BTreeSet<ObjectRef> {
    let objects = file.objects.iter();
    let quoting = objects.filter(|(_, object)| {
        matches!(object, PdfObject::Value(PdfValue::String(string))
            if removed.is_quoted_by_string(string))
    });
    quoting.map(|(object_ref, _)| *object_ref).collect()
}

fn distance(a: Point, b: Point) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// Lower case, with the Latin ligatures spelled out and without the accents
/// of the Latin alphabets of Europe: a letter with an accent can also be
/// written as the letter and a combining mark.
pub(crate) fn fold(character: char, out: &mut String) {
    /// What the letters from U+00E0 to U+017F are without their accents.
    /// A point stands for one that is a letter of its own.
    const PLAIN: &[u8; 160] = b"aaaaaa.ceeeeiiii.nooooo.ouuuuy.y\
        aaaaaaccccccccddddeeeeeeeeeegggggggghhhhiiiiiiiiii..jjkk.\
        llllllllllnnnnnn...oooooo..rrrrrrssssssssttttttuuuuuuuuuuuu\
        wwyyyzzzzzzs";
    match character {
        '\u{300}'..='\u{36F}' => {}
        '\u{FB00}' => out.push_str("ff"),
        '\u{FB01}' => out.push_str("fi"),
        '\u{FB02}' => out.push_str("fl"),
        '\u{FB03}' => out.push_str("ffi"),
        '\u{FB04}' => out.push_str("ffl"),
        _ => {
            for lower in character.to_lowercase() {
                let at = u32::from(lower).wrapping_sub(0xE0) as usize;
                match PLAIN.get(at) {
                    Some(plain) if *plain != b'.' => out.push(char::from(*plain)),
                    _ if ('\u{300}'..='\u{36F}').contains(&lower) => {}
                    _ => out.push(lower),
                }
            }
        }
    }
}

/// What PDFDocEncoding has from 0x80 on (ISO 32000-1 annex D.3) where Latin-1
/// has control characters. Among them are letters of half of Europe.
const PDF_DOC_LETTERS: [char; 33] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{192}', '\u{2044}',
    '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}',
    '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{141}', '\u{152}', '\u{160}',
    '\u{178}', '\u{17D}', '\u{131}', '\u{142}', '\u{153}', '\u{161}', '\u{17E}', '\u{FFFD}',
    '\u{20AC}',
];

/// The accents of the same table from 0x18 on.
const PDF_DOC_ACCENTS: [char; 8] = [
    '\u{2D8}', '\u{2C7}', '\u{2C6}', '\u{2D9}', '\u{2DD}', '\u{2DB}', '\u{2DA}', '\u{2DC}',
];

fn from_pdf_doc(byte: u8) -> char {
    match byte {
        0x18..=0x1F => PDF_DOC_ACCENTS[usize::from(byte - 0x18)],
        0x80..=0xA0 => PDF_DOC_LETTERS[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

/// A text string (ISO 32000-1 7.9.2.2): UTF-16 when it begins with a byte
/// order mark, and PDFDocEncoding otherwise. A string that is UTF-8 without
/// saying so is read as what it is.
pub(crate) fn text_string(PdfString(bytes): &PdfString) -> String {
    type Unit = fn([u8; 2]) -> u16;
    let read: Option<(&[u8], Unit)> = match bytes.as_slice() {
        [0xFE, 0xFF, units @ ..] => Some((units, u16::from_be_bytes)),
        // Not in the standard, and read by every viewer.
        [0xFF, 0xFE, units @ ..] => Some((units, u16::from_le_bytes)),
        _ => None,
    };
    if let Some((units, unit)) = read {
        let units = units.chunks_exact(2).map(|pair| unit([pair[0], pair[1]]));
        return String::from_utf16_lossy(&units.collect::<Vec<u16>>());
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| from_pdf_doc(*byte)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::{RemovedText, text_string};
    use pdf_objects::PdfString;

    fn removed(words: &[&str]) -> RemovedText {
        RemovedText {
            words: words.iter().map(|word| word.to_string()).collect(),
            lines: [words.concat()].into(),
        }
    }

    #[test]
    fn a_title_quotes_a_word_in_any_case_and_spelling_of_a_ligature() {
        let text = removed(&["keller", "office"]);
        assert!(text.is_quoted_by("Letter to KELLER"));
        assert!(text.is_quoted_by("sec:keller-1"));
        assert!(text.is_quoted_by("O\u{FB03}ce hours"));
        assert!(!text.is_quoted_by("Letter to the bank"));
    }

    #[test]
    fn a_short_word_is_quoted_only_whole() {
        let text = removed(&["eva"]);
        assert!(text.is_quoted_by("To Eva, in May"));
        assert!(!text.is_quoted_by("Evaluation"));
    }

    #[test]
    fn a_letter_spaced_line_is_found_without_its_spaces() {
        let mut text = RemovedText::default();
        text.end_line(&mut "k e l l e r".to_string());
        assert!(text.is_quoted_by("Keller"));
    }

    #[test]
    fn text_strings_are_read_in_each_encoding() {
        for bytes in [
            &b"\xfe\xff\0Z\0\xfc"[..],
            b"\xff\xfeZ\0\xfc\0",
            b"Z\xfc",
            b"Z\xc3\xbc",
        ] {
            assert_eq!(text_string(&PdfString(bytes.to_vec())), "Z\u{fc}");
        }
        // Annex D.3, each letter that Latin-1 has not.
        let letters = b"\x93\x94\x95\x96\x97\x98\x99\x9a\x9b\x9c\x9d\x9e\xa0".to_vec();
        let read = "\u{fb01}\u{fb02}ŁŒŠŸŽıłœšž€";
        assert_eq!(text_string(&PdfString(letters)), read);
    }
}
