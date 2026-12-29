//! Runs of removed text, and the strings that say them again.
//!
//! What is handled here is the sensitive text itself. It is only ever
//! compared, and nothing in this file hands it on.

use std::collections::BTreeSet;
use std::rc::Rc;

use crate::other_text::{fold, text_string};
use pdf_graphics::Point;
use pdf_objects::limits::{Limit, charge, for_step, spend};
use pdf_objects::{PdfDictionary, PdfFile, PdfObject, PdfString, PdfValue, decode_stream};
use pdf_text::Glyph;

/// Shorter pieces say too little to be looked for.
const LEAST_CHARACTERS: usize = 4;

/// A longer run is looked for in parts of about this many bytes. A page can
/// show a million characters on one line, and every word of a text begins a
/// piece of that length to compare.
const LONGEST_RUN: usize = 200;

/// What such a part can grow to with the end of its line.
const LONGEST_PIECE: usize = 2 * LONGEST_RUN;

/// ISO 32000-1 14.9.3 to 14.9.5, and `/Phoneme` of ISO 32000-2.
pub(crate) const REPLACEMENT_TEXT: &[&str] = &["ActualText", "Alt", "E", "Phoneme"];

/// Text put together from codes in the order they are shown, with a space where the pen left a gap.
#[derive(Default)]
pub(crate) struct Prose {
    text: String,
    pen: Option<Point>,
}

impl Prose {
    /// Adds what a code stands for. Its glyph begins at `start`, `end` is a
    /// full advance further, and an em is `em` high there.
    pub(crate) fn push(&mut self, text: &str, start: Point, end: Point, em: f64) {
        let gap = self
            .pen
            .map_or(0.0, |pen| (pen.x - start.x).hypot(pen.y - start.y));
        if gap > 3.0 * em {
            self.end_run();
        } else if gap > 0.2 * em {
            self.text.push(' ');
        }
        text.chars().for_each(|c| fold(c, &mut self.text));
        self.pen = Some(end);
    }

    /// The same for a glyph of extraction. One without a text adds nothing.
    pub(crate) fn push_glyph(&mut self, glyph: &Glyph) {
        let [start, end, _, top] = glyph.quad.points;
        // The quad is 0.8 em high.
        let em = (top.x - start.x).hypot(top.y - start.y) / 0.8;
        if glyph.has_text {
            self.push(glyph.text.encode_utf8(&mut [0; 4]), start, end, em);
        }
    }

    pub(crate) fn end_run(&mut self) {
        if self.pen.take().is_some() {
            self.text.push('\n');
        }
    }
}

/// The removed runs of text to look for, without spaces and punctuation.
#[derive(Clone, Default)]
pub(crate) struct Needles {
    runs: BTreeSet<String>,
    longest: usize,
    /// For each page that lost something, what it lost and what it still
    /// shows. Another place can say only a part of a run.
    pages: Vec<Rc<(WordIndex, WordIndex)>>,
}

impl Needles {
    /// The runs of `removed`, the text the targets of a page took out
    /// together, and of `by_target`, what each took by itself: a target for
    /// the whole page must not hide the one word another one asks for.
    ///
    /// A run that `left`, what the same page still shows, says as well is no
    /// needle. A string that says it repeats something that is to be seen.
    pub(crate) fn new<'p>(
        removed: &'p Prose,
        by_target: impl IntoIterator<Item = &'p Prose>,
        left: &Prose,
    ) -> Self {
        let mut needles = Self::default();
        let left = WordIndex::new(&left.text);
        for text in [removed].into_iter().chain(by_target) {
            for line in text.text.lines() {
                for run in pieces(line) {
                    needles.look_for(run, &left);
                }
            }
        }
        // A word divided at the end of a line is written whole elsewhere, and
        // search finds it whole.
        let lines: Vec<&str> = removed.text.lines().collect();
        for pair in lines.windows(2) {
            if let Some(word) = divided_word(pair[0], pair[1]) {
                needles.look_for(word, &left);
            }
        }
        let removed = WordIndex::new(&removed.text);
        if !removed.starts.is_empty() {
            needles.pages.push(Rc::new((removed, left)));
        }
        needles
    }

    /// Adds a run unless it is too short, or the page says it still.
    fn look_for(&mut self, run: String, left: &WordIndex) {
        let is_long = run.chars().count() >= LEAST_CHARACTERS;
        if is_long && run.len() <= LONGEST_PIECE && !left.says(&run) {
            self.longest = self.longest.max(run.len());
            self.runs.insert(run);
        }
    }

    pub(crate) fn add(&mut self, other: &Self) {
        self.longest = self.longest.max(other.longest);
        self.runs.extend(other.runs.iter().cloned());
        self.pages.extend(other.pages.iter().cloned());
    }

    /// The single words of what was removed, for whoever wants to know what
    /// has one in common with it.
    pub(crate) fn by_word(&self) -> Self {
        let mut needles = Self::default();
        for page in &self.pages {
            for word in words(&page.0.text) {
                if word.chars().count() >= LEAST_CHARACTERS && !page.1.says(word) {
                    needles.longest = needles.longest.max(word.len());
                    needles.runs.insert(word.to_string());
                }
            }
        }
        if !needles.runs.is_empty() {
            needles.pages.clone_from(&self.pages);
        }
        needles
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Whether `text`, in lower case, has one of the runs as whole words,
    /// however it spaces them, or is itself a part of what was removed.
    fn are_said_by(&self, text: &str) -> bool {
        let words: Vec<&str> = words(text).collect();
        for start in 0..words.len() {
            if !spend(1) {
                return false;
            }
            let mut joined = String::new();
            for word in &words[start..] {
                joined.push_str(word);
                if joined.len() > self.longest {
                    break;
                }
                if self.runs.contains(&joined) {
                    return true;
                }
            }
        }
        if !spend(self.pages.len()) {
            return false;
        }
        // Of a long string the beginning will do.
        let Some(piece) = pieces(text).next() else {
            return false;
        };
        piece.chars().count() >= LEAST_CHARACTERS
            && self
                .pages
                .iter()
                .any(|page| page.0.says(&piece) && !page.1.says(&piece))
    }

    pub(crate) fn are_in_string(&self, string: &PdfString) -> bool {
        paid(string.0.len(), || self.are_in_text(&text_string(string)))
    }

    /// Whether what `glyphs` show, in that order, says removed text.
    pub(crate) fn are_shown_by(&self, glyphs: &[Glyph]) -> bool {
        let mut shown = Prose::default();
        for glyph in glyphs {
            shown.push_glyph(glyph);
        }
        shown.text.lines().any(|line| self.are_said_by(line))
    }

    fn are_in_text(&self, text: &str) -> bool {
        let mut folded = String::new();
        text.chars().for_each(|c| fold(c, &mut folded));
        self.are_said_by(&folded)
    }

    /// Whether a string, or one of an array of strings, says removed text.
    pub(crate) fn are_in(&self, file: &PdfFile, value: Option<&PdfValue>) -> bool {
        if self.is_empty() {
            return false;
        }
        match value.map(|value| file.resolve(value)) {
            Some(Ok(PdfValue::String(string))) => self.are_in_string(string),
            Some(Ok(PdfValue::Array(items))) => {
                spend(items.len() / 16)
                    && items.iter().any(|item| {
                        matches!(file.resolve(item), Ok(PdfValue::String(string))
                            if self.are_in_string(string))
                    })
            }
            _ => false,
        }
    }

    pub(crate) fn are_in_list(&self, file: &PdfFile, list: &PdfDictionary) -> bool {
        REPLACEMENT_TEXT
            .iter()
            .any(|key| self.are_in(file, list.get(*key)))
    }

    /// Whether an entry of the property list of a mark says removed text, be
    /// it the replacement text or what a program wrote there under a key of its
    /// own, however deep in arrays and dictionaries.
    pub(crate) fn are_in_entry(&self, file: &PdfFile, value: &PdfValue) -> bool {
        let items = match value {
            PdfValue::Array(items) => items.len(),
            PdfValue::Dictionary(list) => 16 + list.len(),
            _ => 0,
        };
        if !spend(items / 16) {
            return false;
        }
        match value {
            PdfValue::Array(items) => items.iter().any(|item| self.are_in_entry(file, item)),
            PdfValue::Dictionary(list) => self.are_in_mark(file, list),
            _ => self.are_in(file, Some(value)),
        }
    }

    /// The same for a whole property list. Of a layer only the replacement text
    /// counts: its name is what the reader switches it by (ISO 32000-1 8.11.2).
    pub(crate) fn are_in_mark(&self, file: &PdfFile, list: &PdfDictionary) -> bool {
        if self.is_empty() || is_layer(file, list) {
            return self.are_in_list(file, list);
        }
        list.values().any(|value| self.are_in_entry(file, value))
    }

    /// The comment of an annotation, plain and as rich text.
    pub(crate) fn are_in_comment(&self, file: &PdfFile, annotation: &PdfDictionary) -> bool {
        self.are_in(file, annotation.get("Contents"))
            || self.are_in_long_text(file, annotation.get("RC"))
    }

    /// What a form field itself holds: its value, plain and as rich text,
    /// and the one it goes back to (ISO 32000-1 12.7.3).
    pub(crate) fn are_in_field(&self, file: &PdfFile, field: &PdfDictionary) -> bool {
        ["V", "DV", "RV"].iter().any(|key| {
            let value = field.get(*key);
            self.are_in(file, value) || self.are_in_long_text(file, value)
        })
    }

    /// The value of a field can be a stream, and rich text can be either.
    pub(crate) fn are_in_long_text(&self, file: &PdfFile, value: Option<&PdfValue>) -> bool {
        let Some(value) = value.filter(|_| !self.is_empty()) else {
            return false;
        };
        let is_said = |text: &PdfString| {
            paid(2 * text.0.len(), || {
                let text = text_string(text);
                self.are_in_text(&text) || self.are_in_text(&without_tags(&text))
            })
        };
        match value {
            PdfValue::Reference(object_ref) => match file.objects.get(object_ref) {
                Some(PdfObject::Stream(stream)) => {
                    let text = decode_stream(stream).ok().map(PdfString);
                    text.is_some_and(|text| is_said(&text))
                }
                Some(PdfObject::Value(PdfValue::String(text))) => is_said(text),
                _ => false,
            },
            PdfValue::String(text) => is_said(text),
            _ => false,
        }
    }

    /// Whether an annotation or the field it shows says removed text, and
    /// which of the two. What its appearance shows does not count.
    pub(crate) fn are_in_annotation(
        &self,
        file: &PdfFile,
        annotation: &PdfDictionary,
    ) -> Option<&'static str> {
        if self.are_in_comment(file, annotation) {
            return Some("removed text is still in the comment of an annotation");
        }
        // A widget has the value itself or from a field above it.
        let (mut value, mut options) = (None, None);
        let mut field = Some(annotation);
        for _ in 0..32 {
            let Some(entries) = field else { break };
            if self.are_in_field(file, entries) {
                return Some("removed text is still the value of a form field");
            }
            value = value.or(entries.get("V"));
            options = options.or(entries.get("Opt"));
            let parent = entries.get("Parent");
            field = parent.and_then(|parent| file.resolve_dict(parent).ok());
        }
        let is_chosen = self.are_in_choice(file, value?, options?);
        is_chosen.then_some("removed text is still the chosen value of a form field")
    }

    /// The value of a list can be a code, and what the reader sees is the text
    /// that `/Opt` has beside it (ISO 32000-1 12.7.4.4).
    fn are_in_choice(&self, file: &PdfFile, value: &PdfValue, options: &PdfValue) -> bool {
        fn items<'a>(file: &'a PdfFile, value: &'a PdfValue) -> &'a [PdfValue] {
            match file.resolve(value) {
                Ok(PdfValue::Array(items)) => items,
                Ok(other) => std::slice::from_ref(other),
                Err(_) => &[],
            }
        }
        // One string can stand in any number of places.
        let string = |value: &PdfValue| match file.resolve(value) {
            Ok(PdfValue::String(string)) if spend(1) => {
                charge(Limit::Memory, 3 * string.0.len()).ok()?;
                Some(text_string(string))
            }
            _ => None,
        };
        for_step(|| {
            let chosen: BTreeSet<_> = items(file, value).iter().filter_map(string).collect();
            let is_said = |option: &PdfValue| match items(file, option) {
                [code, shown] => {
                    string(code).is_some_and(|code| chosen.contains(&code))
                        && self.are_in(file, Some(shown))
                }
                _ => false,
            };
            !chosen.is_empty()
                && items(file, options)
                    .iter()
                    .any(|option| !spend(1) || is_said(option))
        })
    }
}

/// Whether the property list of a mark is a layer, or a group of layers.
pub(crate) fn is_layer(file: &PdfFile, list: &PdfDictionary) -> bool {
    let kind = list.get("Type").and_then(|kind| file.resolve(kind).ok());
    matches!(kind.and_then(PdfValue::as_name), Some("OCG" | "OCMD"))
}

/// Runs `work`, which looks at a string of `length` bytes, when the budget
/// allows it. The string is read as text and once more in lower case, and any
/// byte can take three. The call fails when that is too much, whatever this
/// says.
pub(crate) fn paid(length: usize, work: impl FnOnce() -> bool) -> bool {
    /// What an ordinary string takes is not worth the question. Its steps
    /// are: a file can name one any number of times.
    const LONG: usize = 1 << 12;
    if !spend(1 + length) {
        return false;
    }
    if length < LONG {
        return work();
    }
    for_step(|| charge(Limit::Memory, length.saturating_mul(6)).is_ok() && work())
}

/// XHTML without its tags. The end of a block separates words.
fn without_tags(text: &str) -> String {
    let mut plain = String::new();
    for (index, part) in text.split('<').enumerate() {
        let (tag, after) = match part.split_once('>') {
            Some(split) if index > 0 => split,
            _ => ("", part),
        };
        if ["/p", "/li", "/div", "br"]
            .iter()
            .any(|end| tag.starts_with(end))
        {
            plain.push(' ');
        }
        plain.push_str(after);
    }
    plain
}

/// The words of a text, to ask whether some of them in a row say something,
/// however either side spaces it.
struct WordIndex {
    /// The words, with a space after each and a line break after each line.
    text: String,
    /// Where the words begin, sorted by what follows there.
    starts: Vec<u32>,
}

impl WordIndex {
    fn new(text: &str) -> Self {
        let mut index = Self {
            text: String::new(),
            starts: Vec::new(),
        };
        for line in text.lines() {
            for word in words(line) {
                index.starts.extend(u32::try_from(index.text.len()));
                index.text.push_str(word);
                index.text.push(' ');
            }
            index.text.push('\n');
        }
        let mut starts = std::mem::take(&mut index.starts);
        // Words that are all alike are compared far into the text.
        if !spend(starts.len() * 8) {
            return index;
        }
        starts.sort_unstable_by(|a, b| {
            let (a, b) = (index.at(*a), index.at(*b));
            a.take(LONGEST_PIECE).cmp(b.take(LONGEST_PIECE))
        });
        index.starts = starts;
        index
    }

    /// The rest of the line from there, without the spaces.
    fn at(&self, start: u32) -> impl Iterator<Item = u8> + '_ {
        let rest = self.text.as_bytes()[start as usize..].iter().copied();
        rest.take_while(|byte| *byte != b'\n')
            .filter(|byte| *byte != b' ')
    }

    /// Whether some whole words in a row make up `piece`, which has no
    /// spaces. It never does when that has more than [`LONGEST_PIECE`] bytes.
    fn says(&self, piece: &str) -> bool {
        /// Only a file made for it has more words that begin alike.
        const MOST_ALIKE: usize = 4096;
        if piece.len() > LONGEST_PIECE {
            return false;
        }
        let first = self.starts.partition_point(|start| {
            self.at(*start).take(piece.len()).cmp(piece.bytes()) == std::cmp::Ordering::Less
        });
        let ends_with_a_word = |start: u32| {
            let mut wanted = piece.bytes().peekable();
            for byte in self.text.as_bytes()[start as usize..].iter() {
                match wanted.peek() {
                    None => return *byte == b' ',
                    Some(next) if next == byte => _ = wanted.next(),
                    Some(_) if *byte == b' ' => {}
                    Some(_) => return false,
                }
            }
            false
        };
        self.starts[first..]
            .iter()
            .take_while(|start| self.at(**start).take(piece.len()).eq(piece.bytes()))
            .take(MOST_ALIKE)
            .any(|start| ends_with_a_word(*start))
    }
}

/// The words of a line without what separates them, in one piece, or in
/// several when it is long. What is left at the end belongs to the last one:
/// one word alone would be found everywhere.
fn pieces(line: &str) -> impl Iterator<Item = String> + '_ {
    let mut left: usize = words(line).map(str::len).sum();
    let mut words = words(line).peekable();
    std::iter::from_fn(move || {
        let mut piece = String::new();
        while let Some(word) = words.peek() {
            let is_full = piece.len() >= LONGEST_RUN && left >= LONGEST_RUN / 2;
            if is_full || (!piece.is_empty() && piece.len() + word.len() > LONGEST_PIECE) {
                break;
            }
            piece.push_str(word);
            left = left.saturating_sub(word.len());
            words.next();
        }
        (!piece.is_empty()).then_some(piece)
    })
}

/// The word that begins at the end of `line`, before a hyphen, and goes on in
/// the `next`.
fn divided_word(line: &str, next: &str) -> Option<String> {
    let begun = line.trim_end().strip_suffix(['-', '\u{AD}', '\u{2010}'])?;
    let last = words(begun).last()?;
    let first = words(next).next()?;
    // Neither may have something in between.
    (begun.ends_with(last) && next.trim_start().starts_with(first)).then(|| [last, first].concat())
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words.filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{Needles, Prose};
    use crate::test_targets::cpu_time;
    use pdf_graphics::Point;

    /// `text` in 10 pt type of 5 pt a character, with a gap for each space
    /// and a new line for each line.
    fn prose(text: &str) -> Prose {
        let mut prose = Prose::default();
        for (row, line) in text.lines().enumerate() {
            for (column, character) in line.chars().enumerate() {
                let start = Point::new(5.0 * column as f64, -40.0 * row as f64);
                let end = Point::new(start.x + 5.0, start.y);
                if character != ' ' {
                    prose.push(&character.to_string(), start, end, 10.0);
                }
            }
        }
        prose
    }

    fn says(removed: &str, left: &str, text: &str) -> bool {
        let needles = Needles::new(&prose(removed), [], &prose(left));
        needles.are_in_text(text)
    }

    #[test]
    fn a_run_is_found_as_whole_words_in_any_spacing() {
        assert!(says("Nora Quill", "", "For NORA  QUILL, in May"));
        assert!(says("N o r a", "", "To Nora"));
        assert!(says("Nora", "", "N.o.r.a"));
        assert!(says("Vale\nNora", "", "To Nora"));
        assert!(!says("Nora Quill", "", "Mrs. Quill"));
        assert!(!says("rent", "", "current"));
        assert!(!says("Eva", "", "To Eva"));
    }

    #[test]
    fn what_the_page_still_shows_is_not_looked_for() {
        assert!(!says("Nora", "Dear Nora", "To Nora"));
        assert!(says("Nora", "Dear Norah", "To Nora"));
    }

    /// The other way round: the string says a part of what was removed.
    #[test]
    fn a_part_of_a_run_is_found_when_the_string_says_nothing_else() {
        assert!(says("Pay Nora Quill now", "", "Nora"));
        assert!(says("Pay Nora Quill now", "", "NORA-QUILL"));
        assert!(says("P a y N o r a", "", "Nora"));
        assert!(says("Pay Nora", "Dear Norah", "Nora"));
        assert!(!says("Pay Nora", "Dear Nora", "Nora"));
        assert!(!says("Pay Nora", "", "Call Nora"));
        assert!(!says("Pay Nora", "", "Pay"));
        assert!(!says("Pay Norah", "", "Nora"));
        assert!(!says("Eleanora Quill", "", "Nora"));
        assert!(!says("Pay\nNora", "", "ora"));
        // Words that begin alike, the whole one last.
        assert!(says("norab norac nora", "", "Nora"));
    }

    #[test]
    fn a_target_is_not_hidden_by_a_larger_one() {
        let (all, one) = (prose("Pay Nora now"), prose("Nora"));
        let needles = Needles::new(&all, [&all, &one], &prose(""));
        assert!(needles.are_in_text("Call Nora"));
        assert!(!needles.are_in_text("Call me now"));
    }

    #[test]
    fn a_word_in_common_is_found_by_the_words() {
        let needles = Needles::new(&prose("Pay Nora Quill now"), [], &prose("Mr Quill"));
        assert!(!needles.are_in_text("Call Nora"));
        assert!(needles.by_word().are_in_text("Call Nora"));
        assert!(!needles.by_word().are_in_text("Call Mr. Quill now"));
    }

    #[test]
    fn a_word_divided_at_the_end_of_a_line_is_found_whole() {
        let both = "Nora Quillen-\nfeather today";
        for hyphen in ["-", "\u{ad}", "\u{2010}"] {
            let removed = both.replace('-', hyphen);
            assert!(
                says(&removed, "", "Call Quillenfeather today"),
                "{hyphen:?}"
            );
        }
        assert!(says(both, "", "Quillen-feather"));
        assert!(!says(
            "Nora Quillen\nfeather today",
            "",
            "Mr. Quillenfeather"
        ));
        assert!(!says(both, "a Quillenfeather", "Mr. Quillenfeather"));
    }

    #[test]
    fn letters_are_compared_without_their_accents() {
        assert!(says("André", "", "Andre\u{301}"));
        assert!(says("Andre\u{301}", "", "ANDRÉ"));
        assert!(says("Łódź", "", "lodz"));
    }

    #[test]
    fn the_end_of_a_long_line_is_no_needle_of_its_own() {
        let line: String = "sentence ".repeat(25) + "page";
        assert!(!says(&line, "", "The next page"));
        assert!(says(&line, "", &line));
    }

    #[test]
    fn rich_text_is_read_without_its_tags() {
        assert_eq!(super::without_tags("<p>No<b>ra</b></p>1 > 0"), "Nora 1 > 0");
    }

    #[test]
    fn a_long_line_is_found_and_costs_little() {
        let line: String = (0..20_000).map(|word| format!("w{word} ")).collect();
        let started = cpu_time();
        assert!(says(&line, "", &line));
        assert!(!says(&line, &line, &line));
        let same = "a ".repeat(20_000);
        assert!(!says(&same, "", "aaab"));
        assert!((cpu_time() - started).as_secs() < 20);
    }
}
