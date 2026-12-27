//! Runs of removed text, and the strings that say them again.
//!
//! What is handled here is the sensitive text itself. It is only ever
//! compared, and nothing in this file hands it on.

use std::collections::BTreeSet;

use crate::other_text::{fold, text_string};
use pdf_graphics::Point;
use pdf_objects::{PdfDictionary, PdfFile, PdfValue};

/// Shorter pieces say too little to be looked for.
const LEAST_CHARACTERS: usize = 4;

/// A longer run is looked for in parts of about this many bytes. A page can
/// show a million characters on one line, and every word of a text begins a
/// piece of that length to compare.
const LONGEST_RUN: usize = 200;

/// ISO 32000-1 14.9.3 to 14.9.5.
pub(crate) const REPLACEMENT_TEXT: [&str; 3] = ["ActualText", "Alt", "E"];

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
}

impl Needles {
    /// The runs of `removed` that `left`, what the same page still shows,
    /// does not say. A string that says one of the others repeats something
    /// that is to be seen.
    pub(crate) fn new(removed: &Prose, left: &Prose) -> Self {
        let mut needles = Self::default();
        let mut add = |run: &mut String| {
            if run.chars().count() >= LEAST_CHARACTERS && run.len() <= 2 * LONGEST_RUN {
                needles.longest = needles.longest.max(run.len());
                needles.runs.insert(std::mem::take(run));
            }
            run.clear();
        };
        for line in removed.text.lines() {
            let mut run = String::new();
            for word in words(line) {
                run.push_str(word);
                if run.len() >= LONGEST_RUN {
                    add(&mut run);
                }
            }
            add(&mut run);
        }
        let shown = needles.said_by(&left.text);
        let runs = needles.runs.iter().filter(|run| !shown.contains(*run));
        needles.runs = runs.cloned().collect();
        needles
    }

    pub(crate) fn add(&mut self, other: &Self) {
        self.longest = self.longest.max(other.longest);
        self.runs.extend(other.runs.iter().cloned());
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The runs that `text`, in lower case, has as whole words, however it
    /// spaces them.
    fn said_by(&self, text: &str) -> BTreeSet<String> {
        let words: Vec<&str> = words(text).collect();
        let mut said = BTreeSet::new();
        for start in 0..words.len() {
            let mut joined = String::new();
            for word in &words[start..] {
                joined.push_str(word);
                if joined.len() > self.longest {
                    break;
                }
                if self.runs.contains(&joined) {
                    said.insert(joined.clone());
                }
            }
        }
        said
    }

    pub(crate) fn are_in(&self, file: &PdfFile, value: Option<&PdfValue>) -> bool {
        if self.is_empty() {
            return false;
        }
        let Some(Ok(PdfValue::String(string))) = value.map(|value| file.resolve(value)) else {
            return false;
        };
        let mut folded = String::new();
        text_string(string)
            .chars()
            .for_each(|c| fold(c, &mut folded));
        !self.said_by(&folded).is_empty()
    }

    pub(crate) fn are_in_list(&self, file: &PdfFile, list: &PdfDictionary) -> bool {
        REPLACEMENT_TEXT
            .iter()
            .any(|key| self.are_in(file, list.get(*key)))
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words.filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{Needles, Prose};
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
        let needles = Needles::new(&prose(removed), &prose(left));
        !needles.said_by(&text.to_lowercase()).is_empty()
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

    #[test]
    fn a_long_line_is_found_and_costs_little() {
        let line: String = (0..20_000).map(|word| format!("w{word} ")).collect();
        let started = std::time::Instant::now();
        assert!(says(&line, "", &line));
        assert!(!says(&line, &line, &line));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}
