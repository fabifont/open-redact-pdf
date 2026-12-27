//! Types shared by the interpreter, the visual display and search, and by
//! the crates that consume extraction.

use std::sync::Arc;

use pdf_graphics::{Quad, Rect};
use pdf_objects::ObjectRef;
use serde::{Deserialize, Serialize};

pub use crate::interpret::analyze_page_text;
pub use crate::search::{
    PageSearchIndex, search_page_regex, search_page_text, search_page_text_with_options,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextItem {
    pub text: String,
    pub bbox: Rect,
    pub quad: Option<Quad>,
    /// Byte offset of the item's first character in the visual-order
    /// [`ExtractedPageText::text`]. Always a char boundary of that string,
    /// never an offset into `content_order_text` and never a character
    /// count.
    pub byte_start: usize,
    /// Byte offset one past the item's last character in the visual-order
    /// [`ExtractedPageText::text`], so `text.get(byte_start..byte_end)` is
    /// always `Some`.
    ///
    /// For an item whose glyphs stayed adjacent in visual order, the
    /// common case, that slice is exactly [`TextItem::text`]. When visual
    /// ordering moved another item's glyphs, or a word break, in between,
    /// the slice widens to the smallest span holding all of this item's
    /// characters. It then holds every character of `text`, in order, but
    /// with the spliced characters between them, so it is not a substring
    /// equal to `text` and two items' spans can overlap.
    pub byte_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextMatch {
    pub text: String,
    pub page_index: usize,
    pub quads: Vec<Quad>,
}

#[derive(Debug, Clone)]
pub enum GlyphLocation {
    Direct {
        operand_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
        byte_start: usize,
        byte_end: usize,
    },
}

/// Where a glyph was drawn from: the operation index of each `Do` between
/// the page's content stream and the stream the glyph's own
/// `operation_index` counts in, outermost first. Empty for a glyph the
/// page draws itself. It tells two placements of one Form apart, which
/// `Glyph::source_form` cannot.
pub type InvocationPath = Arc<[usize]>;

#[derive(Debug, Clone)]
pub struct Glyph {
    pub text: char,
    pub bbox: Rect,
    /// The glyph's layout box, which is what callers see and what line
    /// clustering and search measure: the advance width of the font by a
    /// fixed band, without the character and word spacing that follow. The
    /// first edge runs in the writing direction, also for a negative font
    /// size or horizontal scaling. A glyph whose advance width is zero or
    /// negative gets a hairline that ends at its origin.
    pub quad: Quad,
    /// The region redaction tests against the targets. It covers `quad`,
    /// always has an area, is as high as the ink of its character can be,
    /// and is wider than `quad` where the advance width says nothing about
    /// the ink.
    pub selection: Quad,
    pub operation_index: usize,
    pub location: GlyphLocation,
    /// False when the glyph was rendered with Tr=3 (invisible mode).
    /// Invisible glyphs are still included for redaction but excluded from
    /// search results and extracted text items.
    pub visible: bool,
    /// Raw advance width in 1/1000 em font units. Used by kern-compensating
    /// redaction modes to preserve text positioning after byte removal.
    pub width_units: f64,
    /// The pen movement this glyph is worth in a `TJ` array, in 1/1000 em:
    /// the number a kern-compensating mode negates to hold the glyph's
    /// place. The advance width plus the character spacing and, where it
    /// applies, the word spacing that follow the glyph. Horizontal scaling
    /// is not in it, because it scales a `TJ` number just the same. Not
    /// finite when the font size is zero and the spacing is not: no `TJ`
    /// number moves the pen then.
    pub advance_units: f64,
    /// Page-space distance along the writing direction from the end of
    /// `quad` to the next pen position: the character and word spacing, and
    /// whatever the advance of a glyph without a usable width is worth.
    /// Zero when the pen ends up before the end of `quad`, because a word
    /// break is measured from the ink, not from where a negative `Tc` left
    /// the pen.
    pub trailing_gap: f64,
    /// False when the code decodes to no character at all, for example
    /// because its `/ToUnicode` entry is empty. Such a glyph still draws
    /// and still has to be removable, but `text` is then meaningless and
    /// display and search leave it out.
    pub has_text: bool,
    /// When `Some`, the glyph originated inside a Form XObject invoked by
    /// `Do` on the page's content stream. `operation_index` and `location`
    /// then refer to positions inside that Form's content stream, not the
    /// page's — callers that want to rewrite the bytes must look up the
    /// corresponding Form object, decode its stream, and mutate the
    /// operations of the *Form*, not the page.
    pub source_form: Option<ObjectRef>,
    /// Which placement of `source_form` drew the glyph. Glyphs of two
    /// placements share `source_form`, `operation_index` and `location`,
    /// and differ here.
    pub invocation: InvocationPath,
}

/// Which of the two orders an extraction call reports.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextOrder {
    /// Visual reading order: glyphs clustered into lines along their own
    /// baseline, lines ordered down the page, word breaks inferred from
    /// inter-glyph gaps. This is what a human reads and what search
    /// indexes, so it is the default.
    #[default]
    Visual,
    /// The order the content stream draws in, which for many producers is
    /// neither reading order nor spaced into words. Kept reachable for
    /// debugging producer quirks; never a substitute for `Visual`.
    ContentStream,
}

/// Caller-facing knobs for a single extraction call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtractOptions {
    pub order: TextOrder,
}

/// Caller-facing knobs for a single search call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchOptions {
    /// When set, a match is kept only where it is not glued to a
    /// surrounding word: the character immediately before the match, and
    /// the one immediately after it, must not be alphanumeric. Searching
    /// `eta` on a page reading `Beta Gamma` then finds nothing, while
    /// `beta` still finds the word.
    ///
    /// Each side is tested only when the query's own edge character on
    /// that side is alphanumeric. A query ending in `)` already carries
    /// its own separator, so it does not additionally demand a
    /// non-alphanumeric character after the paren, and `(secret)` matches
    /// inside `a(secret)b`. A query that is entirely punctuation is
    /// therefore unaffected by this option.
    ///
    /// The test runs on the same normalized text the match itself was
    /// found in, so a line break, a hyphenation join, and a run of spaces
    /// all read as the single space they normalize to, and the query is
    /// compared after its own normalization: leading and trailing
    /// whitespace is trimmed off a query before its edge characters are
    /// read.
    pub word_boundary: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractedPageText {
    pub page_index: usize,
    /// Visual reading order: lines clustered along the baseline, with
    /// inferred word breaks. This is what callers should search and index.
    pub text: String,
    /// Raw content-stream order, kept for debugging producer quirks.
    pub content_order_text: String,
    pub items: Vec<TextItem>,
    pub glyphs: Vec<Glyph>,
    /// `text` as characters, one entry per char, including the synthetic
    /// spaces and line breaks. Parallel to `display_to_glyph`.
    pub display_chars: Vec<char>,
    /// For each entry of `display_chars`, the index into `glyphs` the
    /// character came from, or `None` for a synthetic space or line break.
    /// The character is the glyph's own, except for an accent drawn as a
    /// glyph of its own, which is the combining mark after its letter.
    pub display_to_glyph: Vec<Option<usize>>,
    /// Parallel to `display_chars`: `true` on a synthetic space that may be
    /// letter spacing, and on a character after which a gap was taken for
    /// letter spacing and may be a space. Search tries both, and the page as shown.
    pub(crate) maybe_space: Vec<bool>,
    /// For each entry of `glyphs`, the visual line it joined, numbered in
    /// the order the lines are emitted into `display_chars`, or `None` for
    /// a glyph the visual pass left out (invisible glyphs). Indexes
    /// `line_dirs`. Kept crate-private: it is the shared line grouping the
    /// display and the search geometry are both derived from, not a
    /// published view of the page.
    ///
    /// The narrow index type keeps the entry at eight bytes; a page would
    /// need four billion lines to overflow it, which needs more glyphs than
    /// a 32-bit address space can hold.
    pub(crate) glyph_lines: Vec<Option<u32>>,
    /// Writing direction of each visual line, parallel to the line index
    /// stored in `glyph_lines`. A line's own baseline direction, not the
    /// page's dominant one, so a quarter-turn run reports the axis it
    /// actually advances along.
    pub(crate) line_dirs: Vec<(f64, f64)>,
}

#[cfg(test)]
mod tests {
    use super::{ExtractOptions, SearchOptions, TextOrder};

    #[test]
    fn extract_options_round_trip_through_their_wire_names() {
        // Nothing in the engine consumes these wire names yet: the wasm
        // boundary still calls the default-options wrapper. Pinning them
        // here is what stops the published spelling from drifting before
        // the first caller arrives.
        assert_eq!(
            serde_json::to_string(&ExtractOptions::default()).expect("serialize"),
            r#"{"order":"visual"}"#
        );
        assert_eq!(
            serde_json::to_string(&ExtractOptions {
                order: TextOrder::ContentStream,
            })
            .expect("serialize"),
            r#"{"order":"contentStream"}"#
        );
        // `default` on the container means an absent field is the visual
        // order rather than a deserialization error.
        let empty: ExtractOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(matches!(empty.order, TextOrder::Visual));
        let explicit: ExtractOptions =
            serde_json::from_str(r#"{"order":"contentStream"}"#).expect("deserialize");
        assert!(matches!(explicit.order, TextOrder::ContentStream));
    }

    #[test]
    fn search_options_round_trip_through_their_wire_names() {
        // Unlike `ExtractOptions`, these cross the wasm boundary, so the
        // spelling here is the spelling a browser caller types. Pinning it
        // is what stops `wordBoundary` from silently becoming
        // `word_boundary` and being read as a default.
        assert_eq!(
            serde_json::to_string(&SearchOptions::default()).expect("serialize"),
            r#"{"wordBoundary":false}"#
        );
        assert_eq!(
            serde_json::to_string(&SearchOptions {
                word_boundary: true,
            })
            .expect("serialize"),
            r#"{"wordBoundary":true}"#
        );
        // `default` on the container means an absent field is plain
        // substring search rather than a deserialization error, which is
        // what lets a caller pass `{}`.
        let empty: SearchOptions = serde_json::from_str("{}").expect("deserialize");
        assert!(!empty.word_boundary);
        let explicit: SearchOptions =
            serde_json::from_str(r#"{"wordBoundary":true}"#).expect("deserialize");
        assert!(explicit.word_boundary);
    }
}
