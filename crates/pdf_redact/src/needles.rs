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
        for run in removed.text.lines() {
            let run: String = run.chars().filter(|c| c.is_alphanumeric()).collect();
            if run.chars().count() >= LEAST_CHARACTERS {
                needles.longest = needles.longest.max(run.len());
                needles.runs.insert(run);
            }
        }
        let shown = needles.said_by(&left.text);
        let runs = needles.runs.iter().filter(|run| !shown.contains(run));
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
    fn said_by(&self, text: &str) -> Vec<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
        let mut said = Vec::new();
        for start in 0..words.len() {
            let mut joined = String::new();
            for word in &words[start..] {
                joined.push_str(word);
                if joined.len() > self.longest {
                    break;
                }
                if self.runs.contains(&joined) {
                    said.push(joined.clone());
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
