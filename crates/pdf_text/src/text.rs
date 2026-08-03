use std::collections::{BTreeMap, BTreeSet};

use crate::cff_encoding;
use pdf_content::{Operation, ParsedPageContent, parse_content_stream, parse_page_contents};
use pdf_graphics::{Matrix, Point, Quad, Rect};
use pdf_objects::{
    ObjectRef, PageInfo, PdfDictionary, PdfError, PdfFile, PdfResult, PdfValue, decode_stream,
    document::get_stream,
};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

/// Maximum Form XObject recursion depth. Prevents pathological or adversarial
/// PDFs from driving the interpreter into unbounded recursion.
const MAX_FORM_XOBJECT_DEPTH: usize = 16;

/// Fraction of the smaller glyph height that an inter-glyph gap must exceed
/// to count as a word break. Measured against poppler on a real-document
/// corpus: the usable plateau is 0.08 to 0.18, with word joining above 0.20.
const WORD_GAP_HEIGHT_RATIO: f64 = 0.12;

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

#[derive(Debug, Clone)]
pub struct Glyph {
    pub text: char,
    pub bbox: Rect,
    pub quad: Quad,
    pub operation_index: usize,
    pub location: GlyphLocation,
    /// False when the glyph was rendered with Tr=3 (invisible mode).
    /// Invisible glyphs are still included for redaction but excluded from
    /// search results and extracted text items.
    pub visible: bool,
    /// Raw advance width in 1/1000 em font units. Used by kern-compensating
    /// redaction modes to preserve text positioning after byte removal.
    pub width_units: f64,
    /// When `Some`, the glyph originated inside a Form XObject invoked by
    /// `Do` on the page's content stream. `operation_index` and `location`
    /// then refer to positions inside that Form's content stream, not the
    /// page's — callers that want to rewrite the bytes must look up the
    /// corresponding Form object, decode its stream, and mutate the
    /// operations of the *Form*, not the page.
    pub source_form: Option<ObjectRef>,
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
    pub display_to_glyph: Vec<Option<usize>>,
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

/// An item as the interpreter produces it: one show operator's text and
/// geometry, plus the half-open range of `glyphs` that operator drew.
/// Where those glyphs land in the visual text is not knowable until every
/// glyph on the page has been placed, so the byte range that turns this
/// into a [`TextItem`] is resolved during assembly.
struct PendingTextItem {
    text: String,
    bbox: Rect,
    quad: Option<Quad>,
    glyph_start: usize,
    glyph_end: usize,
}

impl ExtractedPageText {
    /// Assembles a page from the interpreter's output, computing the
    /// visual-order display artefacts exactly once. Extraction and search
    /// then read the same two arrays, so what a caller reads back and what
    /// a query matches against agree by construction rather than by two
    /// code paths happening to stay in step. Item byte ranges are resolved
    /// here for the same reason: they point into the string built two lines
    /// above them, not into a string a second pass rebuilt.
    fn assemble(
        page_index: usize,
        content_order_text: String,
        items: Vec<PendingTextItem>,
        glyphs: Vec<Glyph>,
    ) -> Self {
        let VisualDisplay {
            display_chars,
            display_to_glyph,
            glyph_lines,
            line_dirs,
        } = build_visual_display(&glyphs);
        let byte_prefix = display_byte_prefix(&display_chars);
        let glyph_to_display = invert_display_to_glyph(&display_to_glyph, glyphs.len());
        let items = items
            .into_iter()
            .map(|item| resolve_item_bytes(item, &glyph_to_display, &byte_prefix))
            .collect();
        Self {
            page_index,
            text: display_chars.iter().collect(),
            content_order_text,
            items,
            glyphs,
            display_chars,
            display_to_glyph,
            glyph_lines,
            line_dirs,
        }
    }
}

/// Byte offset of every display character, plus a final entry holding the
/// total byte length. Built once per page so resolving an item's range is
/// two lookups rather than a walk from the start of the string.
fn display_byte_prefix(display_chars: &[char]) -> Vec<usize> {
    let mut prefix = Vec::with_capacity(display_chars.len() + 1);
    let mut offset = 0usize;
    prefix.push(offset);
    for character in display_chars {
        offset += character.len_utf8();
        prefix.push(offset);
    }
    prefix
}

/// Inverse of `display_to_glyph`: for each glyph, the display position it
/// occupies, or `None` for a glyph the visual pass left out (invisible
/// glyphs, which are kept for redaction but never shown). Every glyph is
/// emitted at most once, so the inverse is a plain scatter.
fn invert_display_to_glyph(
    display_to_glyph: &[Option<usize>],
    glyph_count: usize,
) -> Vec<Option<usize>> {
    let mut glyph_to_display = vec![None; glyph_count];
    for (display_index, glyph_index) in display_to_glyph.iter().enumerate() {
        if let Some(glyph_index) = glyph_index {
            if let Some(slot) = glyph_to_display.get_mut(*glyph_index) {
                *slot = Some(display_index);
            }
        }
    }
    glyph_to_display
}

/// Turns one show operator's glyph range into a byte range of the visual
/// text: the span from the first to the last display position any of its
/// glyphs occupies. Visual ordering can move a run's glyphs apart, so the
/// span is the smallest one containing all of them rather than a run of
/// exactly the item's own characters.
fn resolve_item_bytes(
    item: PendingTextItem,
    glyph_to_display: &[Option<usize>],
    byte_prefix: &[usize],
) -> TextItem {
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for glyph_index in item.glyph_start..item.glyph_end {
        let Some(Some(display_index)) = glyph_to_display.get(glyph_index).copied() else {
            continue;
        };
        first = Some(first.map_or(display_index, |current: usize| current.min(display_index)));
        last = Some(last.map_or(display_index, |current: usize| current.max(display_index)));
    }
    // An item exists only because at least one visible glyph produced a
    // character, and every visible glyph is placed in the visual display,
    // so both ends are always found in practice. The empty range keeps a
    // hypothetical gap slicing cleanly instead of panicking.
    let (byte_start, byte_end) = match (first, last) {
        (Some(first), Some(last)) => (
            byte_prefix.get(first).copied().unwrap_or(0),
            byte_prefix.get(last + 1).copied().unwrap_or(0),
        ),
        _ => (0, 0),
    };
    TextItem {
        text: item.text,
        bbox: item.bbox,
        quad: item.quad,
        byte_start,
        byte_end,
    }
}

#[derive(Debug, Clone)]
pub struct PageSearchIndex<'a> {
    normalized_text: String,
    normalized_to_display: Vec<usize>,
    display_chars: &'a [char],
    display_to_glyph: &'a [Option<usize>],
    /// One flag per display character, `true` where the joining pass
    /// decided the character is a line-break artefact rather than text.
    /// Skipped characters are absent from `normalized_text` and from a
    /// match's own text, but they are still inside the display range a
    /// match spans, so their glyphs still carry the match's geometry.
    joined: Vec<bool>,
}

pub fn analyze_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
) -> PdfResult<ExtractedPageText> {
    let parsed = parse_page_contents(file, page)?;
    let (fonts, extgstate_fonts) = load_fonts(file, &page.resources)?;
    interpret_page_text(file, page_index, page, &parsed, &fonts, &extgstate_fonts)
}

/// Searches a page for a literal query, with default options.
pub fn search_page_text(page: &ExtractedPageText, query: &str) -> Vec<TextMatch> {
    search_page_text_with_options(page, query, &SearchOptions::default())
}

/// Searches a page for a literal query under caller-chosen options.
///
/// Matching is case-insensitive and whitespace-insensitive: both the page
/// and the query are folded to lowercase and their whitespace runs
/// collapsed to a single space before the search, so a query never has to
/// know where the page broke a line.
pub fn search_page_text_with_options(
    page: &ExtractedPageText,
    query: &str,
    options: &SearchOptions,
) -> Vec<TextMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let index = build_search_index(page, true);
    let normalized_query = normalize_search_text(query);
    if normalized_query.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    let mut search_offset = 0usize;
    while let Some(position) = index.normalized_text[search_offset..].find(&normalized_query) {
        let normalized_start = search_offset + position;
        let normalized_end = normalized_start + normalized_query.len();
        let accepted = !options.word_boundary
            || sits_on_word_boundaries(
                &index.normalized_text,
                &normalized_query,
                normalized_start,
                normalized_end,
            );
        if accepted {
            if let Some(found) =
                match_from_normalized_range(&index, page, normalized_start, normalized_end)
            {
                matches.push(found);
            }
            search_offset = normalized_end;
        } else {
            // Resume one character past a rejected occurrence's start, not
            // past its end. A query that overlaps itself can have an
            // accepted occurrence beginning inside a rejected one, and
            // skipping the whole rejected span would drop that match
            // silently. Accepted matches stay non-overlapping either way,
            // because a rejected occurrence emits nothing.
            search_offset = next_char_boundary(&index.normalized_text, normalized_start);
        }
        if search_offset >= index.normalized_text.len() {
            break;
        }
    }
    matches
}

/// Searches a page with a regular expression and returns page-space match
/// geometry, the same shape a literal search returns.
///
/// The pattern runs against a **case-preserving** index: the page's own
/// text with its line breaks and whitespace runs collapsed to single
/// spaces, its hyphenation joins applied, and nothing folded. So `[A-Z]`
/// matches the capitals the page actually draws, and `(?i)` means what it
/// says. This is the one place the two searches differ: a literal query
/// still matches case-insensitively.
///
/// What the haystack cannot contain:
///
/// - **No newlines.** Every line break collapses into a single `' '`
///   before the pattern ever sees it, so `\s` only ever matches one
///   space and `\s+` only ever a run of one. A pattern that can *only*
///   match text containing a newline is rejected with
///   [`PdfError::UnsupportedOption`] rather than silently never
///   matching, because a silent no-match on a redaction query is a
///   sentence left on the page.
///
///   Only patterns with no newline-free match at all are refused, and
///   the test is on what the pattern compiled to rather than on how it
///   was spelled, so every spelling of the codepoint is caught and
///   nothing else is. Rejected: `\n`, `\x0a`, `\u{000a}`, `[\n]`,
///   `foo\nbar`, `\n+`. Accepted, because each of them has matches that
///   are not newlines: `[^\n]+` (the rest-of-line idiom, which takes the
///   whole page), `.`, `(?s).`, `\s`, `\S`, `\d`, `\D`, `\w`, `\W`,
///   `[[:space:]]`, and `\n*` or `\n?`, which match the empty string.
///
///   Should some construct evade the analysis, the only consequence is
///   that it finds nothing.
/// - **No whitespace other than `' '`.** The collapsing pass rewrites
///   every whitespace character, not just the line break, so a tab, a
///   carriage return, a form feed, a vertical tab and a no-break space
///   are all a plain space by the time a pattern runs. A pattern
///   spelling one of them literally compiles and then finds nothing;
///   only `\n` is refused outright. Two spaces on the page are also one
///   space in the index, so ` {2,}` finds nothing.
///
/// Not every construct compiles. Backreferences and lookaround are
/// absent from the regex crate's syntax and always fail. The Unicode
/// property classes `\p{...}` and `\P{...}` fail too wherever this
/// crate's own feature selection holds, which includes the shipped
/// browser bundle: it asks for regex without `unicode-gencat`,
/// `unicode-script` and `unicode-bool` to keep the bundle down. Cargo
/// unifies features across a build, so a graph that pulls those tables
/// in for some other reason gets the classes back; do not depend on
/// either answer. Every one of these failures is loud.
///
/// `word_boundary` composes with the pattern: it filters the matches the
/// pattern found, testing the matched text's own edges exactly as it does
/// for a literal query. Note the deliberate divergence from the regex
/// crate's own `\b`, which is defined over `\w` and therefore treats `_`
/// as a word character: this option is defined over
/// [`char::is_alphanumeric`], so `_secret_` *is* bounded under
/// `word_boundary` and is *not* under `\b`. Pick one; combining them on
/// underscored text will disagree.
///
/// Zero-width matches are dropped. A pattern like `a*` or a lone `\b`
/// matches the empty string at every position, and an empty span has no
/// glyph, so there is nothing to redact and nothing to draw.
///
/// Nothing here bounds how long the search takes. [`PATTERN_SIZE_LIMIT`]
/// refuses a pattern that compiles too large, not one that runs too
/// slowly, and a twelve-character pattern can pass the cap and then take
/// seconds on a single large page. Call this off any thread that has to
/// stay responsive.
///
/// # Errors
///
/// [`PdfError::UnsupportedOption`] when the pattern does not compile (the
/// regex crate's own message is included, so an unsupported construct
/// says which one it was, and so does a pattern whose compiled form
/// exceeds [`PATTERN_SIZE_LIMIT`]) or when every match it could have
/// would contain a newline. Compilation is attempted first, so a pattern
/// that is both malformed and newline-only reports the syntax error.
pub fn search_page_regex(
    page: &ExtractedPageText,
    pattern: &str,
    options: &SearchOptions,
) -> PdfResult<Vec<TextMatch>> {
    // Compile first, so a pattern that is both malformed and
    // newline-matching reports the syntax error, which is the more
    // actionable of the two, and so the newline analysis never walks a
    // pattern the engine already refused.
    let compiled = RegexBuilder::new(pattern)
        .size_limit(PATTERN_SIZE_LIMIT)
        .dfa_size_limit(PATTERN_DFA_SIZE_LIMIT)
        .build()
        .map_err(|error| {
            PdfError::UnsupportedOption(format!("invalid search pattern {pattern:?}: {error}"))
        })?;
    if !pattern_can_match_without_newline(pattern) {
        return Err(PdfError::UnsupportedOption(format!(
            "search pattern {pattern:?} can only match text containing a newline, which page \
             text never contains: every line break is collapsed to a single space before the \
             pattern runs. Match that space instead, with a literal space or `[ ]`"
        )));
    }

    let index = build_search_index(page, false);
    let mut matches = Vec::new();
    // `find_iter` owns the advancement, which is what keeps a zero-width
    // pattern from spinning: a hand-rolled loop resuming at the match end
    // would never move past an empty match.
    for found in compiled.find_iter(&index.normalized_text) {
        if found.start() == found.end() {
            continue;
        }
        // A rejected match is simply dropped here. `find_iter` has
        // already advanced past its end, so this path does not do the
        // literal search's resume-one-character-past-the-rejected-start
        // dance, and a match nested inside a boundary-rejected one is not
        // recovered. That is a documented asymmetry between the two
        // search paths, not a bug: the literal path knows the query's
        // exact length and can step by one, while here the iterator owns
        // the advancement and giving it back is what would let a
        // zero-width pattern spin.
        if options.word_boundary
            && !sits_on_word_boundaries(
                &index.normalized_text,
                found.as_str(),
                found.start(),
                found.end(),
            )
        {
            continue;
        }
        if let Some(recovered) =
            match_from_normalized_range(&index, page, found.start(), found.end())
        {
            matches.push(recovered);
        }
    }
    Ok(matches)
}

/// Ceiling on the compiled size of one search pattern, in bytes.
///
/// A pattern is user input arriving in a browser tab, and a short one can
/// compile to an arbitrarily large program: `(?:ab){65535}` is thirteen
/// characters and needs more than this. Every real pattern measured
/// compiles in single-digit milliseconds and a small fraction of this, so
/// the cap costs nothing and turns an unbounded allocation into the
/// ordinary rejected-pattern path.
///
/// What it bounds is the compiled program and the peak allocation behind
/// it. It does **not** bound match time, and a pattern that is small
/// enough to accept can still be slow enough to hurt. `[\s\S]{5000}` is
/// twelve characters, compiles to 2,081,688 bytes, fits under this cap,
/// and then takes about 1.3 s to scan a 41 KB page natively, more in
/// wasm, where the call is on the main thread.
///
/// Lowering the cap is not the fix, because compiled size is not even a
/// monotonic proxy for run time: `(?:\w+[ ]){1,20}` needs 405 KiB and
/// runs in 1.3 ms, while `[\s\S]{500}` needs 203 KiB and runs in 119 ms.
/// Any threshold low enough to refuse the slow pattern refuses the fast,
/// larger, legitimate one first, so there is no clean cut to make.
/// (Measured with regex 1.12.3 under this crate's feature selection and
/// [`PATTERN_DFA_SIZE_LIMIT`], on a 41 KB haystack.)
///
/// A caller that must stay responsive runs the search off the thread it
/// cares about. This function makes no promise about how long it takes.
const PATTERN_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// Ceiling on the lazy DFA cache one search may build, in bytes.
///
/// Distinct from [`PATTERN_SIZE_LIMIT`]: that bounds the compiled
/// program, this bounds the state cache the search fills while running
/// it. Exceeding it makes the engine fall back to a slower engine rather
/// than fail, so this is a memory bound, not a correctness one.
const PATTERN_DFA_SIZE_LIMIT: usize = 1024 * 1024;

/// Whether a pattern has any match at all that contains no newline,
/// decided from what it compiled to rather than from how it was written.
///
/// This is the question worth asking, and it is narrower than "can it
/// match a newline". Page text contains no newline, so a pattern whose
/// every possible match runs through one can never match anything here,
/// and reporting zero matches for it would be a silent wrong answer on a
/// redaction query. But a pattern that can match a newline *among other
/// things* is fine: the newline branch simply never occurs, and the rest
/// of the pattern works. `\s` matches the space, `(?s).` matches every
/// character on the page, `\D` matches every non-digit there is. Refusing
/// those would refuse patterns that work, which is the worse error of the
/// two: a caller can recover from a wrong answer they were told about,
/// not from a tool that will not run their query.
///
/// Deciding it textually cannot work at all. A scan for `\n` refuses
/// `[^\n]+`, the ordinary rest-of-line idiom, whose whole meaning is that
/// it does *not* match a newline, and it misses `\x0a` and `\u{000a}`.
/// Walking the HIR gets every case right at once, because the translator
/// has already folded every spelling of the codepoint into the same
/// shape: a literal is a fixed byte string, and a class is a set of
/// ranges.
///
/// The analysis over-approximates toward *accepting*. A pattern that
/// fails to parse returns `true`, leaving the compile step, which has
/// already run, to report the real error. Anything else that slips
/// through can only find nothing, which the public documentation states.
fn pattern_can_match_without_newline(pattern: &str) -> bool {
    // Parser defaults match `Regex::new`'s: unicode on, utf8 on, and
    // every inline flag read from the pattern itself.
    let Ok(hir) = regex_syntax::Parser::new().parse(pattern) else {
        return true;
    };
    hir_can_match_without_newline(&hir)
}

/// Recursive half of [`pattern_can_match_without_newline`].
///
/// Recursion depth is bounded by the parser's own nest limit, so this
/// cannot be driven into a stack overflow by a crafted pattern.
fn hir_can_match_without_newline(hir: &regex_syntax::hir::Hir) -> bool {
    use regex_syntax::hir::{Class, HirKind};

    match hir.kind() {
        // Matches the empty string, which contains no newline. A
        // look-around consumes nothing at all, so the same holds.
        HirKind::Empty | HirKind::Look(_) => true,
        // A literal is one fixed string, so it avoids the newline
        // exactly when it does not contain one. Its bytes are UTF-8 and
        // 0x0A never appears as a continuation byte, so the byte scan is
        // exact.
        HirKind::Literal(literal) => !literal.0.contains(&b'\n'),
        // A class matches one character out of a set, so it avoids the
        // newline as soon as the set holds anything else. A range holds
        // something else unless it is the newline alone.
        HirKind::Class(Class::Unicode(class)) => class
            .ranges()
            .iter()
            .any(|range| range.start() != '\n' || range.end() != '\n'),
        HirKind::Class(Class::Bytes(class)) => class
            .ranges()
            .iter()
            .any(|range| range.start() != b'\n' || range.end() != b'\n'),
        // Repeating something zero times matches the empty string, so a
        // repetition that may be skipped avoids the newline whatever it
        // repeats.
        HirKind::Repetition(repetition) => {
            repetition.min == 0 || hir_can_match_without_newline(&repetition.sub)
        }
        HirKind::Capture(capture) => hir_can_match_without_newline(&capture.sub),
        // Every element of a concatenation has to be matched, so all of
        // them must be able to avoid the newline; one branch of an
        // alternation is enough.
        HirKind::Concat(parts) => parts.iter().all(hir_can_match_without_newline),
        HirKind::Alternation(parts) => parts.iter().any(hir_can_match_without_newline),
    }
}

/// Whether the occurrence of `query` at `start..end` of `haystack` stands
/// as a word rather than sitting inside one.
///
/// Both arguments are already normalized, so the peek reads the same
/// collapsed text the match was found in. `query` is the text the
/// occurrence spans: the normalized query for a literal search, the
/// matched substring for a regex, which is the same thing seen from the
/// two directions. A side is tested only when that text's own edge
/// character on that side is alphanumeric:
/// a query that already ends in punctuation carries its own separator and
/// must not additionally demand one after it. Running off either end of
/// the haystack accepts, because the start and the end of a page are word
/// boundaries.
///
/// Both indices are byte offsets returned by `str::find`, so both are char
/// boundaries and the slicing here cannot panic.
fn sits_on_word_boundaries(haystack: &str, query: &str, start: usize, end: usize) -> bool {
    let glued_before = query.chars().next().is_some_and(char::is_alphanumeric)
        && haystack[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
    let glued_after = query.chars().next_back().is_some_and(char::is_alphanumeric)
        && haystack[end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
    !glued_before && !glued_after
}

/// The offset one character past `from`, or the end of the string when
/// `from` is already at it. Never returns `from` for an in-bounds offset,
/// which is what keeps the search loop advancing.
fn next_char_boundary(text: &str, from: usize) -> usize {
    text[from..]
        .chars()
        .next()
        .map(|character| from + character.len_utf8())
        .unwrap_or(text.len())
}

/// Recovers the page-space match for a byte range of the index's
/// normalized text.
///
/// The one place that turns normalized offsets back into geometry, shared
/// by every way of producing those offsets. The recovery is span-based:
/// it walks the *contiguous* display range the offsets land in, so a
/// display character the index skipped but that sits strictly inside the
/// span still contributes its glyph. That is what keeps a hyphenated
/// match's dash inside the painted region.
///
/// Returns `None` when the span carries no drawable glyph at all, which is
/// how a run of glyph-less display characters is dropped rather than
/// reported as a match with no geometry.
fn match_from_normalized_range(
    index: &PageSearchIndex<'_>,
    page: &ExtractedPageText,
    start: usize,
    end: usize,
) -> Option<TextMatch> {
    let display_start = *index.normalized_to_display.get(start).unwrap_or(&0);
    let display_end = index
        .normalized_to_display
        .get(end.saturating_sub(1))
        .copied()
        .unwrap_or(display_start)
        + 1;
    let glyph_indices = (display_start..display_end)
        .filter_map(|display_index| index.normalized_to_glyph(display_index))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let quads = coalesce_match_quads(page, &glyph_indices);
    if quads.is_empty() {
        return None;
    }
    Some(TextMatch {
        text: index.match_text(display_start, display_end),
        page_index: page.page_index,
        quads,
    })
}

/// Fraction of the smaller of the run's and the incoming glyph's
/// perpendicular extent that an along-baseline gap must exceed to break a
/// match into two quads. Wide enough to absorb inter-word spacing, narrow
/// enough that a tab-sized column gap is not painted over.
const MATCH_GAP_HEIGHT_RATIO: f64 = 0.8;

/// The matched glyphs of one line, accumulated in that line's own frame:
/// the extent along the baseline and the extent perpendicular to it.
struct MatchRun {
    along_start: f64,
    along_end: f64,
    perp_start: f64,
    perp_end: f64,
}

impl MatchRun {
    fn new(along: (f64, f64), perp: (f64, f64)) -> Self {
        Self {
            along_start: along.0,
            along_end: along.1,
            perp_start: perp.0,
            perp_end: perp.1,
        }
    }

    fn extend(&mut self, along: (f64, f64), perp: (f64, f64)) {
        self.along_start = self.along_start.min(along.0);
        self.along_end = self.along_end.max(along.1);
        self.perp_start = self.perp_start.min(perp.0);
        self.perp_end = self.perp_end.max(perp.1);
    }

    /// Whether a glyph starting at `along.0` continues this run or begins
    /// a new one. Both heights are the line-perpendicular extent, never
    /// the axis-aligned bbox height, so the threshold means the same
    /// thing on a rotated line as on an upright one; for an upright line
    /// the two are the same number.
    fn continues(&self, along: (f64, f64), perp: (f64, f64)) -> bool {
        let height = (self.perp_end - self.perp_start)
            .min(perp.1 - perp.0)
            .max(1.0);
        along.0 - self.along_end <= height * MATCH_GAP_HEIGHT_RATIO
    }

    /// The run's four corners, back in page space, walked so the first
    /// edge runs along the writing direction. `(along, perp)` maps to
    /// `(along * dx - perp * dy, along * dy + perp * dx)`, the inverse of
    /// the projection that produced the extents. The result is always a
    /// positively-wound parallelogram, because the cross product of its
    /// first two edges is `(along_end - along_start) * (perp_end -
    /// perp_start)`, so a consumer that needs a parallelogram, such as
    /// label placement, can never be handed a degenerate one. For
    /// `dir = (1.0, 0.0)` it reduces to [`Rect::to_quad`] on the run's
    /// bounding rect.
    fn to_quad(&self, dir: (f64, f64)) -> Quad {
        let corner = |along: f64, perp: f64| Point {
            x: along * dir.0 - perp * dir.1,
            y: along * dir.1 + perp * dir.0,
        };
        Quad {
            points: [
                corner(self.along_start, self.perp_start),
                corner(self.along_end, self.perp_start),
                corner(self.along_end, self.perp_end),
                corner(self.along_start, self.perp_end),
            ],
        }
    }
}

/// Turns the glyphs a query matched into the quads that highlight it.
///
/// The glyphs are grouped by the visual line they joined during assembly,
/// which is the same grouping that decided the reading order the match was
/// found in, and each line's run is measured in that line's own writing
/// direction. A quarter-turn line therefore returns one rotated box rather
/// than one box per glyph, and a diagonal line returns a box along its
/// baseline rather than one spanning its diagonal.
///
/// Quads are returned as they are, with no padding. An earlier version
/// inflated each one by a fraction of its height so highlights covered
/// ascenders and descenders, but the same geometry feeds redaction
/// targets, and in densely-packed CJK text the inflation over-selected
/// neighbouring glyphs. Padding for visual highlighting belongs to the UI
/// layer, which can inflate the returned quads without changing what the
/// engine removes.
fn coalesce_match_quads(page: &ExtractedPageText, glyph_indices: &[usize]) -> Vec<Quad> {
    let mut by_line: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    // Every glyph a match can name joined a line: the display arrays only
    // ever hold glyphs the visual pass placed, and those are exactly the
    // glyphs the line grouper clustered. A glyph without one would still
    // be covered, by its own untouched quad, rather than dropped from the
    // match. Those quads are appended after every line-grouped one, so if
    // this branch ever became reachable they would sit out of reading
    // order at the end of the match.
    let mut unlined = Vec::new();
    for glyph_index in glyph_indices.iter().copied() {
        let Some(glyph) = page.glyphs.get(glyph_index) else {
            continue;
        };
        match page.glyph_lines.get(glyph_index).copied().flatten() {
            Some(line_index) => by_line.entry(line_index).or_default().push(glyph_index),
            None => unlined.push(glyph.quad),
        }
    }

    // Lines come out in display order, which is the order the match's own
    // text reads in, and each line's glyphs are re-sorted along their
    // baseline because `glyph_indices` arrives in content-stream draw
    // order.
    let mut quads = Vec::new();
    for (line_index, mut members) in by_line {
        let dir = page
            .line_dirs
            .get(line_index as usize)
            .copied()
            .unwrap_or((1.0, 0.0));
        members.sort_by(|left, right| {
            glyph_along_extent(&page.glyphs[*left], dir)
                .0
                .total_cmp(&glyph_along_extent(&page.glyphs[*right], dir).0)
        });

        let mut run: Option<MatchRun> = None;
        for glyph_index in members {
            let glyph = &page.glyphs[glyph_index];
            let along = glyph_along_extent(glyph, dir);
            let perp = glyph_perp_extent(glyph, dir);
            match run.as_mut() {
                Some(current) if current.continues(along, perp) => current.extend(along, perp),
                Some(current) => {
                    quads.push(current.to_quad(dir));
                    run = Some(MatchRun::new(along, perp));
                }
                None => run = Some(MatchRun::new(along, perp)),
            }
        }
        if let Some(current) = run {
            quads.push(current.to_quad(dir));
        }
    }

    quads.extend(unlined);
    quads
}

/// U+00AD SOFT HYPHEN. A producer emits it where a word *may* be broken;
/// a renderer draws a hyphen there only when it actually breaks the line.
/// It is never part of the word, so the index never reads it.
const SOFT_HYPHEN: char = '\u{00AD}';

/// Marks the display characters that are line-break artefacts rather than
/// text, so the index can read a word that a line break split.
///
/// Three rules, all keyed on the display arrays and all decided before a
/// single character is emitted, which is what keeps the emit loop's
/// byte-alignment logic untouched:
///
/// - **Soft hyphen.** Always skipped, wherever it sits. A following line
///   break is skipped with it, because a soft hyphen at a line end is
///   exactly the case where the break really did split a word.
/// - **Word-internal hyphen.** A `-` between an alphabetic character and
///   a line break whose next line starts alphabetic is a hyphenation
///   mark: the dash and the break are both skipped and no space is
///   emitted, so `Over-` / `flow` reads as `overflow`. Requiring the next
///   character to be alphabetic is what rejects a next line that starts
///   with a real space glyph, which is a page that did not hyphenate.
///   Both neighbours are tested with [`char::is_alphabetic`], which is
///   Unicode-wide rather than ASCII: an ideographic half joins to an
///   ideographic half, deliberately, because a producer that hyphenates
///   at all hyphenates in whatever script it set.
/// - **Spaced line-end dash.** A `-` preceded by whitespace and followed
///   by a line break is *elided*, not joined: only the dash is skipped,
///   the break still collapses into the space already emitted, and
///   `Cantabile -` / `Andante` reads as `cantabile andante`. This is the
///   shape a heading or a clause uses at a line end, where the two halves
///   are separate words and joining them would invent one.
///
/// The two rules guard their neighbours differently, and the difference
/// is deliberate. Hyphenation demands letters on both sides, so `2024-` /
/// `2025` keeps its dash: that is a range the break happens to fall
/// inside, not a split word. Elision asks only that a space sit in front
/// of the dash, whatever follows the break, so `2024 -` / `2025` reads as
/// `2024 2025`: a dash standing alone at the end of a line is punctuation
/// the line break already carries, whether letters or digits surround it.
/// Poppler reads both the same way.
///
/// A dash that no line break follows is a real dash on the page and is
/// left alone, mid-line spaced dashes included: `alpha - beta` keeps its
/// dash, because nothing broke there.
///
/// Only U+002D HYPHEN-MINUS counts as a dash here. U+2010 HYPHEN and the
/// wider typographic dashes wait for a fixture that shows a producer
/// breaking a line on one, because reading a dash that is really
/// punctuation as a break mark would join two words the page keeps apart.
fn build_join_mask(display_chars: &[char]) -> Vec<bool> {
    let mut joined = vec![false; display_chars.len()];
    let at = |index: usize| display_chars.get(index).copied();
    for index in 0..display_chars.len() {
        match display_chars[index] {
            SOFT_HYPHEN => {
                joined[index] = true;
                if at(index + 1) == Some('\n') {
                    joined[index + 1] = true;
                }
            }
            '-' => {
                if at(index + 1) != Some('\n') {
                    continue;
                }
                let Some(previous) = index.checked_sub(1).and_then(at) else {
                    continue;
                };
                if previous.is_alphabetic() && at(index + 2).is_some_and(char::is_alphabetic) {
                    joined[index] = true;
                    joined[index + 1] = true;
                } else if previous.is_whitespace() {
                    joined[index] = true;
                }
            }
            _ => {}
        }
    }
    joined
}

/// Folds the page's stored display characters into the normalized form
/// queries are matched against. The display artefacts themselves are not
/// rebuilt here: they were computed once when the page was assembled.
///
/// `fold_case` chooses between the two indexes the two searches need, and
/// it is the *only* difference between them: the join mask, the
/// whitespace collapsing, the one-entry-per-UTF-8-byte alignment of
/// `normalized_to_display`, and the display arrays behind it are built by
/// the same code either way. Literal search folds, because it promises
/// case-insensitive matching. Regex search does not, because a pattern
/// spells its own case: on a folded haystack `[A-Z]` could never match
/// anything, which is a silent wrong answer rather than an error.
///
/// Case folding can change a character's byte length (`İ` folds to two
/// chars), so the folded and unfolded indexes do not share offsets. Never
/// carry an offset from one into the other.
fn build_search_index(page: &ExtractedPageText, fold_case: bool) -> PageSearchIndex<'_> {
    let joined = build_join_mask(&page.display_chars);
    let mut normalized_text = String::new();
    let mut normalized_to_display = Vec::new();
    let mut previous_was_whitespace = false;
    for (display_index, character) in page.display_chars.iter().copied().enumerate() {
        // A skipped character leaves `previous_was_whitespace` exactly as
        // it found it. That is what makes the elision rule work without a
        // rule of its own: the space before an elided dash is already
        // emitted, so the line break behind it collapses into that space
        // rather than adding a second one.
        if joined[display_index] {
            continue;
        }
        if character.is_whitespace() {
            if !previous_was_whitespace {
                push_normalized(
                    ' ',
                    display_index,
                    &mut normalized_text,
                    &mut normalized_to_display,
                );
                previous_was_whitespace = true;
            }
        } else {
            if fold_case {
                for folded in character.to_lowercase() {
                    push_normalized(
                        folded,
                        display_index,
                        &mut normalized_text,
                        &mut normalized_to_display,
                    );
                }
            } else {
                push_normalized(
                    character,
                    display_index,
                    &mut normalized_text,
                    &mut normalized_to_display,
                );
            }
            previous_was_whitespace = false;
        }
    }
    PageSearchIndex {
        normalized_text,
        normalized_to_display,
        display_chars: &page.display_chars,
        display_to_glyph: &page.display_to_glyph,
        joined,
    }
}

/// Appends one character to the normalized text and one map entry per
/// UTF-8 byte of it.
///
/// The per-byte repetition is the invariant the whole recovery path rests
/// on: every offset a match reports is a byte offset into
/// `normalized_text`, so `normalized_to_display` has to be indexable by
/// one. Emitting one entry per character instead would shift every
/// mapping after the first multi-byte character on the page.
fn push_normalized(
    character: char,
    display_index: usize,
    normalized_text: &mut String,
    normalized_to_display: &mut Vec<usize>,
) {
    normalized_text.push(character);
    for _ in 0..character.len_utf8() {
        normalized_to_display.push(display_index);
    }
}

impl PageSearchIndex<'_> {
    fn normalized_to_glyph(&self, display_index: usize) -> Option<usize> {
        self.display_to_glyph.get(display_index).copied().flatten()
    }

    /// The text of a match spanning `display_start..display_end`.
    ///
    /// The page's own characters, in the page's own case, minus the marks
    /// the joining pass skipped and with whitespace collapsed the way the
    /// index collapses it. A caller therefore reads back `Overflow` and
    /// `Cantabile Andante` rather than the raw slice's `Over-\nflow` and
    /// `Cantabile -\nAndante`: what it searched for, spelled as the page
    /// spells it, and never carrying a line break into a field that is
    /// rendered inline.
    fn match_text(&self, display_start: usize, display_end: usize) -> String {
        let mut text = String::new();
        let mut previous_was_whitespace = false;
        for display_index in display_start..display_end.min(self.display_chars.len()) {
            if self.joined[display_index] {
                continue;
            }
            let character = self.display_chars[display_index];
            if character.is_whitespace() {
                if !previous_was_whitespace {
                    text.push(' ');
                    previous_was_whitespace = true;
                }
            } else {
                text.push(character);
                previous_was_whitespace = false;
            }
        }
        text.trim().to_string()
    }
}

/// One visual-order pass over a page. The line arrays are numbered against
/// the display arrays produced in the same pass, so a consumer reading a
/// glyph's line and a consumer reading the display string are talking about
/// the same line; recomputing either separately is what would let them
/// drift.
struct VisualDisplay {
    display_chars: Vec<char>,
    display_to_glyph: Vec<Option<usize>>,
    glyph_lines: Vec<Option<u32>>,
    line_dirs: Vec<(f64, f64)>,
}

fn build_visual_display(glyphs: &[Glyph]) -> VisualDisplay {
    let mut lines = build_visual_lines(glyphs);
    for line in &mut lines {
        let dir = line.dir;
        line.indices.sort_by(|left, right| {
            glyph_along_extent(&glyphs[*left], dir)
                .0
                .partial_cmp(&glyph_along_extent(&glyphs[*right], dir).0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    // Lines are ordered against each other in one common frame. A line's
    // own perpendicular coordinate is meaningless outside its own writing
    // direction (for upright text it is a y, for a quarter-turn run it is
    // a signed x), so comparing them directly would splice a vertical
    // margin label into the middle of the horizontal reading flow at a
    // position decided by an unrelated axis.
    let frame = dominant_line_direction(&lines);
    lines.sort_by(|left, right| {
        let left_perp = average_line_perp(glyphs, left, frame);
        let right_perp = average_line_perp(glyphs, right, frame);
        right_perp
            .partial_cmp(&left_perp)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Recorded after the cross-line sort, so a line index means the same
    // thing to a glyph consumer and to a reader of the display string.
    let line_dirs = lines.iter().map(|line| line.dir).collect::<Vec<_>>();
    let mut glyph_lines = vec![None; glyphs.len()];

    let mut display_chars = Vec::new();
    let mut display_to_glyph = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        if line_index > 0 {
            display_chars.push('\n');
            display_to_glyph.push(None);
        }
        // (end of the previous glyph along the baseline, its bbox height).
        let mut previous: Option<(f64, f64)> = None;
        for glyph_index in &line.indices {
            let glyph = &glyphs[*glyph_index];
            let (along_start, along_end) = glyph_along_extent(glyph, line.dir);
            if let Some((previous_end, previous_height)) = previous {
                let gap = along_start - previous_end;
                let threshold =
                    previous_height.min(glyph.bbox.height).max(1.0) * WORD_GAP_HEIGHT_RATIO;
                if gap > threshold {
                    display_chars.push(' ');
                    display_to_glyph.push(None);
                }
            }
            display_chars.push(glyph.text);
            display_to_glyph.push(Some(*glyph_index));
            glyph_lines[*glyph_index] = Some(line_index as u32);
            previous = Some((along_end, glyph.bbox.height));
        }
    }
    VisualDisplay {
        display_chars,
        display_to_glyph,
        glyph_lines,
        line_dirs,
    }
}

/// Per-line aggregates maintained during the greedy grouping pass.
/// `dir` is the writing direction of the glyph that seeded the line, so
/// glyphs on a different writing axis can never join it. `anchor_perp`
/// is the perpendicular coordinate of that same first glyph and never
/// changes, because using a fixed reference instead of a running mean prevents
/// accumulated drift letting near-boundary glyphs from adjacent rows
/// creep in. `height_ref` is the maximum glyph bbox height seen so far;
/// updates are O(1) on each join.
struct LineCluster {
    indices: Vec<usize>,
    dir: (f64, f64),
    anchor_perp: f64,
    height_ref: f64,
}

fn build_visual_lines(glyphs: &[Glyph]) -> Vec<LineCluster> {
    let mut indices = (0..glyphs.len())
        .filter(|i| glyphs[*i].visible)
        .collect::<Vec<_>>();
    // Deterministic sort: primary perpendicular coordinate descending,
    // secondary along-baseline start ascending, with no threshold-based
    // bucketing. A tolerant bucket (e.g. 1.5 pt) produced an intransitive
    // comparator: two close-but-distinct lines would interleave in the
    // sorted output, scrambling their characters once per-line sorting
    // ran. Both keys are derived from the glyph alone, so the comparator
    // stays a total order even when the page mixes writing directions.
    // For horizontal text they are exactly the bbox y-centre and bbox.x.
    // Line grouping itself is handled by the anchor-based check below,
    // which tolerates intra-line jitter from subscripts or baseline
    // adjustments via the proportional `height_ref * 0.10` window.
    indices.sort_by(|left, right| {
        let (left_perp, left_along) = glyph_sort_key(&glyphs[*left]);
        let (right_perp, right_along) = glyph_sort_key(&glyphs[*right]);
        right_perp
            .partial_cmp(&left_perp)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                left_along
                    .partial_cmp(&right_along)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut clusters: Vec<LineCluster> = Vec::new();
    for glyph_index in indices {
        let glyph = &glyphs[glyph_index];
        let glyph_dir = glyph_baseline_dir(glyph);
        let glyph_height = glyph.bbox.height;

        let target = clusters.iter_mut().find(|cluster| {
            let last_along = cluster
                .indices
                .last()
                .map(|i| glyph_along_extent(&glyphs[*i], cluster.dir).0);
            glyph_fits_line(cluster, glyph, glyph_dir, last_along)
        });

        match target {
            Some(cluster) => {
                cluster.indices.push(glyph_index);
                if glyph_height > cluster.height_ref {
                    cluster.height_ref = glyph_height;
                }
            }
            None => clusters.push(LineCluster {
                indices: vec![glyph_index],
                dir: glyph_dir,
                anchor_perp: glyph_axis_coords(glyph, glyph_dir).1,
                // Floor at 1pt to keep the tolerance non-degenerate when
                // the first glyph happens to be zero-height (defensive
                // only; real glyphs always have positive bbox height).
                height_ref: glyph_height.max(1.0),
            }),
        }
    }
    clusters
}

/// Perpendicular distance below which two glyphs are on the same row by
/// definition. No layout separates two rows by a millionth of a point,
/// and page-space coordinates cannot carry more residue than that: a
/// 14400 pt maximum page dimension against a 1e-16 relative epsilon,
/// a few matrix operations deep, is on the order of 1e-11 pt. Both
/// failure directions are therefore harmless, which is what makes a
/// fixed epsilon defensible here and not in the ordering key.
const SAME_ROW_PERP_EPSILON: f64 = 1e-6;

/// Anchor-based line membership check, expressed in the line's own axes.
/// A glyph fits the line iff it is written along the same axis, its
/// perpendicular coordinate is within `height_ref * 0.10` of the line's
/// fixed anchor, AND, when it sits on a *measurably* different
/// perpendicular coordinate, its along-baseline start does not fall
/// behind the most-recently placed glyph's. The `1e-6` epsilon on the
/// tolerance test keeps rows exactly at the boundary distance on the
/// split side.
fn glyph_fits_line(
    cluster: &LineCluster,
    glyph: &Glyph,
    glyph_dir: (f64, f64),
    last_along_start: Option<f64>,
) -> bool {
    // Same writing axis. The dot product of two unit vectors exceeds
    // 0.999 only for directions within ~2.6 degrees of each other, so a
    // glyph rotated away from the line, or running backwards along the
    // same axis, starts a line of its own.
    if cluster.dir.0 * glyph_dir.0 + cluster.dir.1 * glyph_dir.1 <= 0.999 {
        return false;
    }
    let glyph_height = glyph.bbox.height;
    let new_height_ref = cluster.height_ref.max(glyph_height);
    let perp_tolerance = new_height_ref * 0.10;
    let perp_distance = (glyph_axis_coords(glyph, cluster.dir).1 - cluster.anchor_perp).abs();
    if perp_distance + 1e-6 >= perp_tolerance {
        return false;
    }
    // Monotonicity guard. Two rows can sit closer than the tolerance
    // above, and then the only thing that separates them is that the
    // second row restarts: a glyph whose along-baseline start falls
    // behind the most-recently placed glyph's belongs to a different
    // row. Compare the *start* of each glyph's extent (not its end)
    // because aggressive TJ-array kerning in compressed text blocks
    // makes successive glyph boxes overlap heavily; the start of the
    // most-recently appended glyph is a reliable "line watermark".
    //
    // The guard only applies to a glyph that is measurably off the
    // line's anchor, because it reads the feeder order as if it were
    // the along-baseline order, and that only holds between glyphs the
    // feeder could actually order. Glyphs whose perpendicular
    // coordinates agree to within floating-point residue, which covers
    // every glyph of an off-axis line where the projections mix x and y, are fed
    // in an order decided by that residue, and rejecting them here is
    // what shredded an angled line into one cluster per glyph. Their
    // order is not this function's problem: it is settled by sorting
    // each finished line along its own baseline.
    if perp_distance > SAME_ROW_PERP_EPSILON {
        if let Some(last_along) = last_along_start {
            let kerning_slack = 1.0;
            if glyph_along_extent(glyph, cluster.dir).0 + kerning_slack < last_along {
                return false;
            }
        }
    }
    true
}

/// Mean perpendicular coordinate of the line's glyphs, measured in
/// `frame` rather than in the line's own direction, so that lines written
/// on different axes are comparable numbers.
fn average_line_perp(glyphs: &[Glyph], line: &LineCluster, frame: (f64, f64)) -> f64 {
    let total = line
        .indices
        .iter()
        .map(|glyph_index| glyph_axis_coords(&glyphs[*glyph_index], frame).1)
        .sum::<f64>();
    total / line.indices.len().max(1) as f64
}

/// The direction the page is mostly written in: the direction carrying
/// the most glyphs *in total*, not the direction of the single longest
/// line. A rotated watermark or a vertical margin stamp is routinely
/// longer than any one body line while being a small fraction of the
/// page, and letting it pick the frame ranks every body line by its
/// centre x instead of its y, so the page reads in order of line width.
/// Directions are bucketed with the same tolerance line membership uses,
/// so two lines of one paragraph cannot land in different buckets over a
/// last-bit difference. The first bucket to reach the maximum wins, which
/// makes the choice stable. A page with no glyphs yields the page's own
/// axes, and so does any page written entirely upright, which makes the
/// cross-line ordering reduce to "topmost first" exactly as it does for
/// horizontal-only documents.
fn dominant_line_direction(lines: &[LineCluster]) -> (f64, f64) {
    let mut weights: Vec<((f64, f64), usize)> = Vec::new();
    for line in lines {
        let bucket = weights
            .iter_mut()
            .find(|(dir, _)| dir.0 * line.dir.0 + dir.1 * line.dir.1 > 0.999);
        match bucket {
            Some((_, weight)) => *weight += line.indices.len(),
            None => weights.push((line.dir, line.indices.len())),
        }
    }
    weights
        .iter()
        .min_by_key(|(_, weight)| std::cmp::Reverse(*weight))
        .map(|(dir, _)| *dir)
        .unwrap_or((1.0, 0.0))
}

/// Feeder-sort key for the grouping pass: the glyph's perpendicular
/// coordinate and the start of its along-baseline extent, both measured
/// in the glyph's *own* writing direction. Deriving both from a single
/// glyph keeps the comparator transitive on pages that mix directions.
fn glyph_sort_key(glyph: &Glyph) -> (f64, f64) {
    let dir = glyph_baseline_dir(glyph);
    (
        glyph_axis_coords(glyph, dir).1,
        glyph_along_extent(glyph, dir).0,
    )
}

/// Unit vector along the glyph's advance direction in page space. Derived
/// from the glyph quad's first edge, so it stays correct for rotated and
/// skewed text where the axis-aligned bounding rect does not. A glyph
/// whose advance is zero has no edge to measure and falls back to the
/// horizontal axis; on a rotated line such a glyph lands on a line of its
/// own, which is the pre-existing behaviour for every rotated glyph.
fn glyph_baseline_dir(glyph: &Glyph) -> (f64, f64) {
    let [start, advance_corner, _, _] = glyph.quad.points;
    let (dx, dy) = (advance_corner.x - start.x, advance_corner.y - start.y);
    let length = dx.hypot(dy);
    if length <= 1e-9 {
        (1.0, 0.0)
    } else {
        (dx / length, dy / length)
    }
}

/// Glyph centre projected onto the line's own axes: distance along the
/// baseline, and distance perpendicular to it. The centre is taken from
/// the bounding rect, which is the same point as the quad's centre: a
/// glyph quad is a parallelogram, so its bounding rect is centred on it.
/// For `dir = (1.0, 0.0)` this returns exactly (centre x, centre y).
fn glyph_axis_coords(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let centre_x = glyph.bbox.x + glyph.bbox.width / 2.0;
    let centre_y = glyph.bbox.y + glyph.bbox.height / 2.0;
    (
        centre_x * dir.0 + centre_y * dir.1,
        -centre_x * dir.1 + centre_y * dir.0,
    )
}

/// The glyph's extent along `dir`, as (start, end). For `dir = (1.0, 0.0)`
/// this returns exactly (bbox.x, bbox.max_x()).
fn glyph_along_extent(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    for point in glyph.quad.points {
        let along = point.x * dir.0 + point.y * dir.1;
        start = start.min(along);
        end = end.max(along);
    }
    (start, end)
}

/// The glyph's extent perpendicular to `dir`, as (start, end), signed the
/// same way as [`glyph_axis_coords`]'s second component so the two can be
/// mixed in one frame. Taken from the quad rather than the bounding rect,
/// so a rotated glyph reports the height it actually has across its own
/// line instead of the inflated axis-aligned one. For `dir = (1.0, 0.0)`
/// this returns exactly (bbox.y, bbox.max_y()).
fn glyph_perp_extent(glyph: &Glyph, dir: (f64, f64)) -> (f64, f64) {
    let mut start = f64::INFINITY;
    let mut end = f64::NEG_INFINITY;
    for point in glyph.quad.points {
        let perp = -point.x * dir.1 + point.y * dir.0;
        start = start.min(perp);
        end = end.max(perp);
    }
    (start, end)
}

fn normalize_search_text(input: &str) -> String {
    let mut output = String::new();
    let mut previous_was_whitespace = false;
    for character in input.chars() {
        if character.is_whitespace() {
            if !previous_was_whitespace {
                output.push(' ');
                previous_was_whitespace = true;
            }
        } else {
            for folded in character.to_lowercase() {
                output.push(folded);
            }
            previous_was_whitespace = false;
        }
    }
    output.trim().to_string()
}

fn interpret_page_text(
    file: &PdfFile,
    page_index: usize,
    page: &PageInfo,
    parsed: &ParsedPageContent,
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
) -> PdfResult<ExtractedPageText> {
    let page_transform = page.page_box.normalized_transform();
    let mut context = TextContext::new(page_index);
    let mut ctm = Matrix::identity();
    let mut ctm_stack: Vec<(Matrix, RuntimeTextState)> = Vec::new();
    let mut text_state = RuntimeTextState::default();
    let mut xobject_stack: BTreeSet<ObjectRef> = BTreeSet::new();

    run_operations(
        file,
        &parsed.operations,
        fonts,
        extgstate_fonts,
        &page.resources,
        page_transform,
        &mut ctm,
        &mut ctm_stack,
        &mut text_state,
        &mut context,
        &mut xobject_stack,
        0,
    )?;

    Ok(ExtractedPageText::assemble(
        page_index,
        context.text,
        context.items,
        context.glyphs,
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_operations(
    file: &PdfFile,
    operations: &[Operation],
    fonts: &BTreeMap<String, LoadedFont>,
    extgstate_fonts: &ExtGStateFontMap,
    resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    for (operation_index, operation) in operations.iter().enumerate() {
        match operation.operator.as_str() {
            "q" => ctm_stack.push((*ctm, text_state.clone())),
            "Q" => {
                let (saved_ctm, saved_text_state) = ctm_stack
                    .pop()
                    .unwrap_or((Matrix::identity(), RuntimeTextState::default()));
                *ctm = saved_ctm;
                *text_state = saved_text_state;
            }
            "gs" => {
                let gs_name = operand_name(operation, 0)?;
                if let Some((font_key, font_size)) = extgstate_fonts.get(gs_name) {
                    text_state.font = Some(font_key.clone());
                    text_state.font_size = *font_size;
                }
            }
            "cm" => {
                let matrix = matrix_from_operands(&operation.operands)?;
                *ctm = matrix.multiply(*ctm);
            }
            "BT" => {
                text_state.text_matrix = Matrix::identity();
                text_state.line_matrix = Matrix::identity();
            }
            "ET" => {}
            "Tf" => {
                let resource_name = operand_name(operation, 0)?;
                text_state.font = Some(resource_name.to_string());
                text_state.font_size = operand_number(operation, 1)?;
            }
            "Tm" => {
                text_state.text_matrix = matrix_from_operands(&operation.operands)?;
                text_state.line_matrix = text_state.text_matrix;
            }
            "Td" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                // Text/line matrix updates compose a text-space translation
                // BEFORE the current matrix (row-vector: `translate * Tm`),
                // not after. With scaled text matrices (Tm like 9.5 0 0 9.5 x y)
                // the previous `Tm * translate` form added tx/ty directly to
                // page coordinates instead of applying them in text space.
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                if ty.abs() > f64::EPSILON {
                    context.pending_line_break = true;
                }
            }
            "TD" => {
                let tx = operand_number(operation, 0)?;
                let ty = operand_number(operation, 1)?;
                text_state.leading = -ty;
                text_state.line_matrix = Matrix::translate(tx, ty).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "T*" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
            }
            "Tc" => text_state.character_spacing = operand_number(operation, 0)?,
            "Tw" => text_state.word_spacing = operand_number(operation, 0)?,
            "TL" => text_state.leading = operand_number(operation, 0)?,
            "Tr" => {
                text_state.text_render_mode = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_integer)
                    .unwrap_or(0);
            }
            "Ts" => text_state.text_rise = operand_number(operation, 0)?,
            "Tz" => text_state.horizontal_scaling = operand_number(operation, 0)?,
            "Tj" => {
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "'" => {
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 0)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 0 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "\"" => {
                text_state.word_spacing = operand_number(operation, 0)?;
                text_state.character_spacing = operand_number(operation, 1)?;
                text_state.line_matrix =
                    Matrix::translate(0.0, -text_state.leading).multiply(text_state.line_matrix);
                text_state.text_matrix = text_state.line_matrix;
                context.pending_line_break = true;
                let string = operand_string(operation, 2)?;
                show_text(
                    context,
                    operation_index,
                    ShowOperand::Direct { operand_index: 2 },
                    string,
                    text_state,
                    fonts,
                    *ctm,
                    page_transform,
                )?;
            }
            "TJ" => {
                let segments = operation
                    .operands
                    .first()
                    .and_then(PdfValue::as_array)
                    .ok_or_else(|| PdfError::Corrupt("TJ expects an array operand".to_string()))?;
                for (element_index, segment) in segments.iter().enumerate() {
                    match segment {
                        PdfValue::String(string) => show_text(
                            context,
                            operation_index,
                            ShowOperand::Array {
                                operand_index: 0,
                                element_index,
                            },
                            string,
                            text_state,
                            fonts,
                            *ctm,
                            page_transform,
                        )?,
                        value => {
                            let adjustment = value.as_number().ok_or_else(|| {
                                PdfError::Corrupt("TJ array contains unsupported value".to_string())
                            })?;
                            let scaled = -(adjustment / 1000.0)
                                * text_state.font_size
                                * (text_state.horizontal_scaling / 100.0);
                            text_state.text_matrix =
                                Matrix::translate(scaled, 0.0).multiply(text_state.text_matrix);
                        }
                    }
                }
            }
            "Do" => {
                let name = operand_name(operation, 0)?;
                enter_form_xobject(
                    file,
                    name,
                    fonts,
                    extgstate_fonts,
                    resources,
                    page_transform,
                    ctm,
                    ctm_stack,
                    text_state,
                    context,
                    xobject_stack,
                    depth,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn enter_form_xobject(
    file: &PdfFile,
    name: &str,
    outer_fonts: &BTreeMap<String, LoadedFont>,
    outer_extgstate: &ExtGStateFontMap,
    outer_resources: &PdfDictionary,
    page_transform: Matrix,
    ctm: &mut Matrix,
    ctm_stack: &mut Vec<(Matrix, RuntimeTextState)>,
    text_state: &mut RuntimeTextState,
    context: &mut TextContext,
    xobject_stack: &mut BTreeSet<ObjectRef>,
    depth: usize,
) -> PdfResult<()> {
    if depth + 1 > MAX_FORM_XOBJECT_DEPTH {
        return Ok(());
    }
    let Some(xobject_ref) = lookup_xobject_ref(file, outer_resources, name)? else {
        return Ok(());
    };
    if !xobject_stack.insert(xobject_ref) {
        // Cycle detected — bail out of this branch without an error.
        return Ok(());
    }

    let result = (|| -> PdfResult<()> {
        let stream = get_stream(file, xobject_ref)?;
        if resolved_entry(file, &stream.dict, "Subtype").and_then(PdfValue::as_name) != Some("Form")
        {
            // Image XObjects (or unknown subtypes) carry no text — skip silently.
            return Ok(());
        }

        let form_matrix = resolved_entry(file, &stream.dict, "Matrix")
            .and_then(PdfValue::as_array)
            .map(matrix_from_pdf_values)
            .transpose()?
            .unwrap_or_else(Matrix::identity);

        let form_resources_owned: PdfDictionary = stream
            .dict
            .get("Resources")
            .map(|value| file.resolve_dict(value).cloned())
            .transpose()?
            .unwrap_or_else(|| outer_resources.clone());

        let (form_fonts, form_extgstate) = load_fonts(file, &form_resources_owned)?;
        // Inherit from the caller's maps when the Form's own Resources did not
        // declare a given resource name. This matches PDF 32000-1 § 7.8.3: the
        // Form's Resources are preferred, but the parent scope is a fall-back
        // when the Form omits an entry.
        let mut effective_fonts: BTreeMap<String, LoadedFont> = outer_fonts.clone();
        for (key, value) in form_fonts {
            effective_fonts.insert(key, value);
        }
        let mut effective_extgstate: ExtGStateFontMap = outer_extgstate.clone();
        for (key, value) in form_extgstate {
            effective_extgstate.insert(key, value);
        }

        let decoded = decode_stream(stream)?;
        let form_operations = parse_content_stream(&decoded)?.operations;

        // Form invocation is bracketed by an implicit q/Q. Save CTM and
        // text_state, pre-multiply the Form's /Matrix into the CTM, and
        // restore both on exit. The current_form marker on the context lets
        // callers (redact) tell the difference between glyphs produced by
        // the page's own content stream and glyphs produced inside this
        // Form — their operation_index and location refer to different
        // byte streams.
        let saved_ctm = *ctm;
        let saved_text_state = text_state.clone();
        let saved_form = context.current_form;
        *ctm = form_matrix.multiply(saved_ctm);
        context.current_form = Some(xobject_ref);

        run_operations(
            file,
            &form_operations,
            &effective_fonts,
            &effective_extgstate,
            &form_resources_owned,
            page_transform,
            ctm,
            ctm_stack,
            text_state,
            context,
            xobject_stack,
            depth + 1,
        )?;

        *ctm = saved_ctm;
        *text_state = saved_text_state;
        context.current_form = saved_form;
        Ok(())
    })();

    xobject_stack.remove(&xobject_ref);
    result
}

/// The object a `Do` operand names, or `None` when this scope's
/// resources do not name it.
///
/// A `/XObject` map that is present but unreadable is an error rather
/// than an empty map: answering "this scope has no XObjects" would drop
/// every Form behind it out of extraction and search silently. This
/// mirrors the redact-side twin, `pdf_redact`'s `lookup_form_ref`.
fn lookup_xobject_ref(
    file: &PdfFile,
    resources: &PdfDictionary,
    name: &str,
) -> PdfResult<Option<ObjectRef>> {
    let Some(xobjects_value) = resources.get("XObject") else {
        return Ok(None);
    };
    let xobjects = file.resolve_dict(xobjects_value)?;
    // The entry itself is always a reference: an XObject is a stream, and
    // a stream is only ever an indirect object (PDF 32000-1 § 7.3.8).
    match xobjects.get(name) {
        Some(PdfValue::Reference(object_ref)) => Ok(Some(*object_ref)),
        _ => Ok(None),
    }
}

/// A dictionary entry, resolved through the file when it is an indirect
/// reference.
///
/// Every entry read this way is legal as a direct object or as a
/// reference, and the reader only ever wants the object behind it. A
/// reference that cannot be resolved to a value (missing object, or a
/// stream where a value was due) reads as absent, which is exactly the
/// answer these call sites already gave an indirect entry.
fn resolved_entry<'a>(
    file: &'a PdfFile,
    dict: &'a PdfDictionary,
    key: &str,
) -> Option<&'a PdfValue> {
    file.resolve(dict.get(key)?).ok()
}

fn matrix_from_pdf_values(values: &[PdfValue]) -> PdfResult<Matrix> {
    if values.len() != 6 {
        return Err(PdfError::Corrupt(
            "Matrix array must have six numeric entries".to_string(),
        ));
    }
    let mut numbers = [0.0; 6];
    for (slot, value) in numbers.iter_mut().zip(values.iter()) {
        *slot = value
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("Matrix entry is not a number".to_string()))?;
    }
    Ok(Matrix {
        a: numbers[0],
        b: numbers[1],
        c: numbers[2],
        d: numbers[3],
        e: numbers[4],
        f: numbers[5],
    })
}

#[derive(Debug, Clone, Copy)]
enum ShowOperand {
    Direct {
        operand_index: usize,
    },
    Array {
        operand_index: usize,
        element_index: usize,
    },
}

#[derive(Debug, Clone)]
struct SimpleFont {
    widths: Vec<f64>,
    first_char: u16,
    unicode_map: BTreeMap<u16, String>,
    encoding: SimpleEncoding,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct SimpleEncoding {
    /// Base named encoding. When unset the fallback is the identity path
    /// (ASCII only).
    base: SimpleEncodingBase,
    /// Byte-level overrides from an `/Encoding` dictionary's `/Differences`
    /// array. Keys are byte codes; values are PDF glyph names (e.g. `"Adieresis"`).
    differences: BTreeMap<u8, String>,
    /// Code → glyph name read out of the embedded font program's own
    /// encoding table. Populated only when the font dictionary names no base
    /// encoding and the program is a readable bare CFF; empty otherwise.
    builtin: BTreeMap<u8, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SimpleEncodingBase {
    /// Fallback: treat bytes as identity if they map to ASCII, otherwise
    /// emit the Unicode replacement character.
    #[default]
    Identity,
    /// PDF `WinAnsiEncoding` — a superset of ISO-8859-1 with Windows-1252
    /// punctuation and symbols in the `0x80..=0x9F` range.
    WinAnsi,
    /// PDF `MacRomanEncoding` — Apple's 8-bit Roman encoding used by
    /// PostScript Type1 fonts that were generated on classic Mac systems.
    /// Codes `0x20..=0x7E` are ASCII; `0x80..=0xFF` carry the Mac Roman
    /// punctuation and accented-letter repertoire (e.g. `0xD2` = U+201C).
    MacRoman,
    /// PDF `StandardEncoding` — Adobe's original 8-bit PostScript encoding.
    /// Matches ASCII through `0x7E` except for a couple of historical
    /// punctuation choices (`0x27` = `quoteright` = U+2019, `0x60` =
    /// `quoteleft` = U+2018) and continues with a sparse high-bit table of
    /// Latin-1 supplement and ligature glyphs.
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompositeEncoding {
    /// `Identity-H`: the two raw bytes ARE the CID; Unicode comes from
    /// the `ToUnicode` CMap (or a CID ≤ 0x7F ASCII fallback).
    IdentityH,
    /// Adobe predefined `*-UCS2-H` CMaps (`UniGB-UCS2-H`, `UniKS-UCS2-H`):
    /// every two bytes encode a BMP Unicode scalar directly. Surrogate
    /// halves are invalid in UCS-2 and decode to `U+FFFD`.
    Ucs2H,
    /// Adobe predefined `*-UTF16-H` CMaps (`UniJIS-UTF16-H`,
    /// `UniCNS-UTF16-H`): the byte stream is UTF-16BE — two bytes per BMP
    /// glyph, four bytes per surrogate pair. The `ToUnicode` map is keyed
    /// by 16-bit codes, so it is consulted for BMP code units only.
    Utf16H,
}

#[derive(Debug, Clone)]
struct CompositeFont {
    encoding: CompositeEncoding,
    default_width: f64,
    widths: BTreeMap<u16, f64>,
    unicode_map: BTreeMap<u16, String>,
}

#[derive(Debug, Clone)]
enum LoadedFont {
    Simple(SimpleFont),
    Composite(CompositeFont),
}

#[derive(Debug, Clone)]
struct DecodedGlyph {
    text: String,
    width_units: f64,
    byte_start: usize,
    byte_end: usize,
    /// True only when this glyph came from the single-byte character code
    /// 32. PDF 32000-1 9.3.3 applies the `Tw` word-spacing parameter to
    /// that code alone: never to a multi-byte code, and never because the
    /// decoded text happens to be U+0020.
    applies_word_spacing: bool,
}

#[derive(Debug, Clone)]
struct RuntimeTextState {
    text_matrix: Matrix,
    line_matrix: Matrix,
    font_size: f64,
    character_spacing: f64,
    word_spacing: f64,
    text_rise: f64,
    horizontal_scaling: f64,
    leading: f64,
    font: Option<String>,
    /// PDF text rendering mode. Mode 3 = invisible (used in OCR/PDF-A).
    text_render_mode: i64,
}

impl Default for RuntimeTextState {
    fn default() -> Self {
        Self {
            text_matrix: Matrix::identity(),
            line_matrix: Matrix::identity(),
            font_size: 12.0,
            character_spacing: 0.0,
            word_spacing: 0.0,
            text_rise: 0.0,
            horizontal_scaling: 100.0,
            leading: 0.0,
            font: None,
            text_render_mode: 0,
        }
    }
}

struct TextContext {
    text: String,
    items: Vec<PendingTextItem>,
    glyphs: Vec<Glyph>,
    pending_line_break: bool,
    /// The Form XObject reference whose content is currently being
    /// interpreted. `None` while the page's own content stream is active.
    /// Glyphs pushed while this is `Some(_)` carry the same reference in
    /// their `source_form` field so downstream consumers (redact, in
    /// particular) can identify which stream holds the glyph's bytes.
    current_form: Option<ObjectRef>,
}

impl TextContext {
    fn new(page_index: usize) -> Self {
        let _ = page_index;
        Self {
            text: String::new(),
            items: Vec::new(),
            glyphs: Vec::new(),
            pending_line_break: false,
            current_form: None,
        }
    }
}

/// Maps ExtGState resource name → (synthetic font key in the fonts map, font size).
type ExtGStateFontMap = BTreeMap<String, (String, f64)>;

fn load_single_font(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
) -> PdfResult<LoadedFont> {
    let subtype = resolved_entry(file, font_dict, "Subtype")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    match subtype {
        "Type1" | "TrueType" => {
            let first_char = resolved_entry(file, font_dict, "FirstChar")
                .and_then(PdfValue::as_integer)
                .unwrap_or(0) as u16;
            // Each element resolves too: a width read as absent silently
            // becomes 600 units, which moves every glyph after it and
            // moves the match geometry a redaction rect is derived from
            // along with them.
            let widths = resolved_entry(file, font_dict, "Widths")
                .and_then(PdfValue::as_array)
                .map(|widths| {
                    widths
                        .iter()
                        .map(|value| {
                            file.resolve(value)
                                .ok()
                                .and_then(PdfValue::as_number)
                                .unwrap_or(600.0)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let unicode_map = load_to_unicode_map(file, font_dict)?;
            let encoding = parse_simple_encoding(file, font_dict);
            Ok(LoadedFont::Simple(SimpleFont {
                widths,
                first_char,
                unicode_map,
                encoding,
            }))
        }
        "Type0" => Ok(LoadedFont::Composite(load_composite_font(file, font_dict)?)),
        other => Err(PdfError::Unsupported(format!(
            "font subtype {other} is not supported"
        ))),
    }
}

fn load_fonts(
    file: &PdfFile,
    resources: &pdf_objects::PdfDictionary,
) -> PdfResult<(BTreeMap<String, LoadedFont>, ExtGStateFontMap)> {
    let mut fonts = BTreeMap::new();
    let mut extgstate_fonts = BTreeMap::new();

    // Load fonts from the Font resource dictionary
    if let Some(fonts_value) = resources.get("Font") {
        let fonts_dict = file.resolve_dict(fonts_value)?;
        for (name, font_value) in fonts_dict {
            let font_dict = file.resolve_dict(font_value)?;
            let font = load_single_font(file, font_dict)?;
            fonts.insert(name.clone(), font);
        }
    }

    // Scan ExtGState entries for Font arrays
    if let Some(extgstate_value) = resources.get("ExtGState") {
        if let Ok(extgstate_dict) = file.resolve_dict(extgstate_value) {
            for (gs_name, gs_value) in extgstate_dict {
                let Ok(gs_dict) = file.resolve_dict(gs_value) else {
                    continue;
                };
                let Some(font_array) =
                    resolved_entry(file, gs_dict, "Font").and_then(PdfValue::as_array)
                else {
                    continue;
                };
                if font_array.len() < 2 {
                    continue;
                }
                let font_size = file
                    .resolve(&font_array[1])
                    .ok()
                    .and_then(PdfValue::as_number)
                    .unwrap_or(12.0);
                let Ok(font_dict) = file.resolve_dict(&font_array[0]) else {
                    continue;
                };
                let Ok(font) = load_single_font(file, font_dict) else {
                    continue;
                };
                let synthetic_key = format!("__gs:{gs_name}");
                fonts.insert(synthetic_key.clone(), font);
                extgstate_fonts.insert(gs_name.clone(), (synthetic_key, font_size));
            }
        }
    }

    Ok((fonts, extgstate_fonts))
}

#[allow(clippy::too_many_arguments)]
fn show_text(
    context: &mut TextContext,
    operation_index: usize,
    show_operand: ShowOperand,
    string: &pdf_objects::PdfString,
    text_state: &mut RuntimeTextState,
    fonts: &BTreeMap<String, LoadedFont>,
    ctm: Matrix,
    page_transform: Matrix,
) -> PdfResult<()> {
    if context.pending_line_break && !context.text.is_empty() {
        context.text.push('\n');
        context.pending_line_break = false;
    }

    let font_name = text_state.font.clone().ok_or_else(|| {
        PdfError::Unsupported("text-showing operator used without selected font".to_string())
    })?;
    let font = fonts.get(&font_name).ok_or_else(|| {
        PdfError::Unsupported(format!("font resource /{font_name} could not be resolved"))
    })?;
    let scaling = text_state.horizontal_scaling / 100.0;
    let item_glyph_start = context.glyphs.len();
    let mut item_quad: Option<Rect> = None;
    let mut item_text = String::new();
    let decoded_glyphs = decode_font_glyphs(font, &string.0)?;

    for decoded in decoded_glyphs {
        let advance = ((decoded.width_units / 1000.0) * text_state.font_size
            + text_state.character_spacing
            + if decoded.applies_word_spacing {
                text_state.word_spacing
            } else {
                0.0
            })
            * scaling;
        let text_to_page = text_state
            .text_matrix
            .multiply(ctm)
            .multiply(page_transform);
        // Use heuristic ascent/descent (80%/12% of em-square) instead of the
        // full font_size to avoid bboxes that span into adjacent text lines.
        let font_size = text_state.font_size.max(0.0);
        let local_rect = Rect {
            x: 0.0,
            y: text_state.text_rise - font_size * 0.12,
            width: advance.max(0.0),
            height: font_size * 0.8,
        };
        let quad = local_rect.to_quad().transform(text_to_page);
        let bbox = quad.bounding_rect();
        item_quad = Some(match item_quad {
            Some(existing) => existing.union(&bbox),
            None => bbox,
        });
        for character in decoded.text.chars() {
            let visible = text_state.text_render_mode != 3;
            context.glyphs.push(Glyph {
                text: character,
                bbox,
                quad,
                operation_index,
                source_form: context.current_form,
                location: match show_operand {
                    ShowOperand::Direct { operand_index } => GlyphLocation::Direct {
                        operand_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                    ShowOperand::Array {
                        operand_index,
                        element_index,
                    } => GlyphLocation::Array {
                        operand_index,
                        element_index,
                        byte_start: decoded.byte_start,
                        byte_end: decoded.byte_end,
                    },
                },
                visible,
                width_units: decoded.width_units,
            });
            if visible {
                context.text.push(character);
                item_text.push(character);
            }
        }
        text_state.text_matrix = Matrix::translate(advance, 0.0).multiply(text_state.text_matrix);
    }

    if !item_text.is_empty() {
        context.items.push(PendingTextItem {
            text: item_text,
            bbox: item_quad.unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            }),
            quad: item_quad.map(Rect::to_quad),
            glyph_start: item_glyph_start,
            glyph_end: context.glyphs.len(),
        });
    }
    Ok(())
}

fn decode_simple_byte(font: &SimpleFont, byte: u8) -> String {
    if let Some(mapped) = font.unicode_map.get(&u16::from(byte)) {
        if !mapped.is_empty() {
            return mapped.clone();
        }
    }
    if let Some(glyph_name) = font.encoding.differences.get(&byte) {
        if let Some(character) = glyph_name_to_char(glyph_name) {
            return character.to_string();
        }
        return '\u{FFFD}'.to_string();
    }
    // The font program's own encoding, consulted only when the dictionary
    // named no base encoding. Unlike `/Differences` above, a name this engine
    // cannot resolve falls *through* to the base table rather than
    // short-circuiting to U+FFFD: the builtin map is best-effort recovery,
    // not an author-declared override.
    if let Some(glyph_name) = font.encoding.builtin.get(&byte) {
        if let Some(character) = glyph_name_to_char(glyph_name) {
            return character.to_string();
        }
    }
    let character = match font.encoding.base {
        SimpleEncodingBase::WinAnsi => winansi_byte_to_char(byte),
        SimpleEncodingBase::MacRoman => mac_roman_byte_to_char(byte),
        SimpleEncodingBase::Standard => standard_byte_to_char(byte),
        SimpleEncodingBase::Identity => identity_byte_to_char(byte),
    };
    character
        .map(|character| character.to_string())
        .unwrap_or_else(|| '\u{FFFD}'.to_string())
}

fn identity_byte_to_char(byte: u8) -> Option<char> {
    if byte.is_ascii() {
        Some(byte as char)
    } else {
        None
    }
}

/// Minimal Adobe Glyph List subset: maps PDF glyph names commonly appearing
/// in `/Encoding` `Differences` arrays to their Unicode equivalents. Covers
/// the WinAnsi repertoire plus common additions (Latin supplement, Latin
/// Extended-A, a few math and punctuation glyphs). Names not present here
/// fall through to `U+FFFD` — the caller handles that.
fn glyph_name_to_char(name: &str) -> Option<char> {
    let mapped = match name {
        "space" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" => '-',
        "period" => '.',
        "slash" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        // Common uppercase Latin
        name if name.len() == 1 && name.chars().next().unwrap().is_ascii_alphabetic() => {
            name.chars().next().unwrap()
        }
        // Windows-1252 / WinAnsi punctuation
        "bullet" => '\u{2022}',
        "Euro" => '\u{20AC}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "quoteleft" => '\u{2018}',
        "quoteright" => '\u{2019}',
        "quotesinglbase" => '\u{201A}',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        "quotedblbase" => '\u{201E}',
        "ellipsis" => '\u{2026}',
        "dagger" => '\u{2020}',
        "daggerdbl" => '\u{2021}',
        "perthousand" => '\u{2030}',
        "guilsinglleft" => '\u{2039}',
        "guilsinglright" => '\u{203A}',
        "florin" => '\u{0192}',
        "trademark" => '\u{2122}',
        "circumflex" => '\u{02C6}',
        "tilde" => '\u{02DC}',
        "macron" => '\u{00AF}',
        "breve" => '\u{02D8}',
        "dotaccent" => '\u{02D9}',
        "ring" => '\u{02DA}',
        "ogonek" => '\u{02DB}',
        "caron" => '\u{02C7}',
        "cedilla" => '\u{00B8}',
        "dieresis" => '\u{00A8}',
        "acute" => '\u{00B4}',
        // Latin-1 supplement
        "exclamdown" => '\u{00A1}',
        "cent" => '\u{00A2}',
        "sterling" => '\u{00A3}',
        "currency" => '\u{00A4}',
        "yen" => '\u{00A5}',
        "brokenbar" => '\u{00A6}',
        "section" => '\u{00A7}',
        "copyright" => '\u{00A9}',
        "ordfeminine" => '\u{00AA}',
        "guillemotleft" => '\u{00AB}',
        "logicalnot" => '\u{00AC}',
        "registered" => '\u{00AE}',
        "degree" => '\u{00B0}',
        "plusminus" => '\u{00B1}',
        "twosuperior" => '\u{00B2}',
        "threesuperior" => '\u{00B3}',
        "mu" => '\u{00B5}',
        "paragraph" => '\u{00B6}',
        "periodcentered" => '\u{00B7}',
        "onesuperior" => '\u{00B9}',
        "ordmasculine" => '\u{00BA}',
        "guillemotright" => '\u{00BB}',
        "onequarter" => '\u{00BC}',
        "onehalf" => '\u{00BD}',
        "threequarters" => '\u{00BE}',
        "questiondown" => '\u{00BF}',
        // Latin-1 letters
        "Agrave" => '\u{00C0}',
        "Aacute" => '\u{00C1}',
        "Acircumflex" => '\u{00C2}',
        "Atilde" => '\u{00C3}',
        "Adieresis" => '\u{00C4}',
        "Aring" => '\u{00C5}',
        "AE" => '\u{00C6}',
        "Ccedilla" => '\u{00C7}',
        "Egrave" => '\u{00C8}',
        "Eacute" => '\u{00C9}',
        "Ecircumflex" => '\u{00CA}',
        "Edieresis" => '\u{00CB}',
        "Igrave" => '\u{00CC}',
        "Iacute" => '\u{00CD}',
        "Icircumflex" => '\u{00CE}',
        "Idieresis" => '\u{00CF}',
        "Eth" => '\u{00D0}',
        "Ntilde" => '\u{00D1}',
        "Ograve" => '\u{00D2}',
        "Oacute" => '\u{00D3}',
        "Ocircumflex" => '\u{00D4}',
        "Otilde" => '\u{00D5}',
        "Odieresis" => '\u{00D6}',
        "multiply" => '\u{00D7}',
        "Oslash" => '\u{00D8}',
        "Ugrave" => '\u{00D9}',
        "Uacute" => '\u{00DA}',
        "Ucircumflex" => '\u{00DB}',
        "Udieresis" => '\u{00DC}',
        "Yacute" => '\u{00DD}',
        "Thorn" => '\u{00DE}',
        "germandbls" => '\u{00DF}',
        "agrave" => '\u{00E0}',
        "aacute" => '\u{00E1}',
        "acircumflex" => '\u{00E2}',
        "atilde" => '\u{00E3}',
        "adieresis" => '\u{00E4}',
        "aring" => '\u{00E5}',
        "ae" => '\u{00E6}',
        "ccedilla" => '\u{00E7}',
        "egrave" => '\u{00E8}',
        "eacute" => '\u{00E9}',
        "ecircumflex" => '\u{00EA}',
        "edieresis" => '\u{00EB}',
        "igrave" => '\u{00EC}',
        "iacute" => '\u{00ED}',
        "icircumflex" => '\u{00EE}',
        "idieresis" => '\u{00EF}',
        "eth" => '\u{00F0}',
        "ntilde" => '\u{00F1}',
        "ograve" => '\u{00F2}',
        "oacute" => '\u{00F3}',
        "ocircumflex" => '\u{00F4}',
        "otilde" => '\u{00F5}',
        "odieresis" => '\u{00F6}',
        "divide" => '\u{00F7}',
        "oslash" => '\u{00F8}',
        "ugrave" => '\u{00F9}',
        "uacute" => '\u{00FA}',
        "ucircumflex" => '\u{00FB}',
        "udieresis" => '\u{00FC}',
        "yacute" => '\u{00FD}',
        "thorn" => '\u{00FE}',
        "ydieresis" => '\u{00FF}',
        // Latin Extended-A common entries
        "OE" => '\u{0152}',
        "oe" => '\u{0153}',
        "Scaron" => '\u{0160}',
        "scaron" => '\u{0161}',
        "Ydieresis" => '\u{0178}',
        "Zcaron" => '\u{017D}',
        "zcaron" => '\u{017E}',
        "Lslash" => '\u{0141}',
        "lslash" => '\u{0142}',
        "Idot" | "Idotaccent" => '\u{0130}',
        "dotlessi" => '\u{0131}',
        "fi" => '\u{FB01}',
        "fl" => '\u{FB02}',
        "ff" => '\u{FB00}',
        "ffi" => '\u{FB03}',
        "ffl" => '\u{FB04}',
        _ => return None,
    };
    Some(mapped)
}

/// Decode a single byte under the PDF `WinAnsiEncoding` table.
///
/// Codes `0x20..=0x7E` are plain ASCII. Codes `0x80..=0x9F` carry the
/// Windows-1252 punctuation repertoire (smart quotes, the Euro sign, the
/// em/en dashes, and so on). Codes `0xA0..=0xFF` are ISO-8859-1.
/// Undefined codes return `None`, which callers render as `U+FFFD`.
fn winansi_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x20..=0x7E => Some(byte as char),
        0x80 => Some('\u{20AC}'),
        0x82 => Some('\u{201A}'),
        0x83 => Some('\u{0192}'),
        0x84 => Some('\u{201E}'),
        0x85 => Some('\u{2026}'),
        0x86 => Some('\u{2020}'),
        0x87 => Some('\u{2021}'),
        0x88 => Some('\u{02C6}'),
        0x89 => Some('\u{2030}'),
        0x8A => Some('\u{0160}'),
        0x8B => Some('\u{2039}'),
        0x8C => Some('\u{0152}'),
        0x8E => Some('\u{017D}'),
        0x91 => Some('\u{2018}'),
        0x92 => Some('\u{2019}'),
        0x93 => Some('\u{201C}'),
        0x94 => Some('\u{201D}'),
        0x95 => Some('\u{2022}'),
        0x96 => Some('\u{2013}'),
        0x97 => Some('\u{2014}'),
        0x98 => Some('\u{02DC}'),
        0x99 => Some('\u{2122}'),
        0x9A => Some('\u{0161}'),
        0x9B => Some('\u{203A}'),
        0x9C => Some('\u{0153}'),
        0x9E => Some('\u{017E}'),
        0x9F => Some('\u{0178}'),
        0xA0..=0xFF => Some(byte as char),
        _ => None,
    }
}

/// Decode a single byte under the PDF `StandardEncoding` table (PDF Annex D,
/// table E.5 — "Adobe Standard Encoding"). ASCII codes pass through
/// except for `0x27` (`quoteright` = U+2019) and `0x60` (`quoteleft` =
/// U+2018), which are Adobe's historical typographic-quote choice. The
/// high-bit range is sparse and carries Latin-1 supplement glyphs,
/// currency, ligatures, and accented-letter bases. Codes not defined in
/// the encoding return `None`.
fn standard_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x27 => Some('\u{2019}'),
        0x60 => Some('\u{2018}'),
        0x20..=0x7E => Some(byte as char),
        0xA1 => Some('\u{00A1}'),
        0xA2 => Some('\u{00A2}'),
        0xA3 => Some('\u{00A3}'),
        0xA4 => Some('\u{2044}'),
        0xA5 => Some('\u{00A5}'),
        0xA6 => Some('\u{0192}'),
        0xA7 => Some('\u{00A7}'),
        0xA8 => Some('\u{00A4}'),
        0xA9 => Some('\u{0027}'),
        0xAA => Some('\u{201C}'),
        0xAB => Some('\u{00AB}'),
        0xAC => Some('\u{2039}'),
        0xAD => Some('\u{203A}'),
        0xAE => Some('\u{FB01}'),
        0xAF => Some('\u{FB02}'),
        0xB1 => Some('\u{2013}'),
        0xB2 => Some('\u{2020}'),
        0xB3 => Some('\u{2021}'),
        0xB4 => Some('\u{00B7}'),
        0xB6 => Some('\u{00B6}'),
        0xB7 => Some('\u{2022}'),
        0xB8 => Some('\u{201A}'),
        0xB9 => Some('\u{201E}'),
        0xBA => Some('\u{201D}'),
        0xBB => Some('\u{00BB}'),
        0xBC => Some('\u{2026}'),
        0xBD => Some('\u{2030}'),
        0xBF => Some('\u{00BF}'),
        0xC1 => Some('\u{0060}'),
        0xC2 => Some('\u{00B4}'),
        0xC3 => Some('\u{02C6}'),
        0xC4 => Some('\u{02DC}'),
        0xC5 => Some('\u{00AF}'),
        0xC6 => Some('\u{02D8}'),
        0xC7 => Some('\u{02D9}'),
        0xC8 => Some('\u{00A8}'),
        0xCA => Some('\u{02DA}'),
        0xCB => Some('\u{00B8}'),
        0xCD => Some('\u{02DD}'),
        0xCE => Some('\u{02DB}'),
        0xCF => Some('\u{02C7}'),
        0xE1 => Some('\u{00C6}'),
        0xE3 => Some('\u{00AA}'),
        0xE8 => Some('\u{0141}'),
        0xE9 => Some('\u{00D8}'),
        0xEA => Some('\u{0152}'),
        0xEB => Some('\u{00BA}'),
        0xF1 => Some('\u{00E6}'),
        0xF5 => Some('\u{0131}'),
        0xF8 => Some('\u{0142}'),
        0xF9 => Some('\u{00F8}'),
        0xFA => Some('\u{0153}'),
        0xFB => Some('\u{00DF}'),
        _ => None,
    }
}

/// Decode a single byte under the PDF `MacRomanEncoding` table (PDF Annex D).
///
/// Codes `0x20..=0x7E` are plain ASCII. Codes `0x80..=0xFF` carry the Mac
/// Roman repertoire: accented Latin letters, math symbols, punctuation,
/// ligatures, and (at `0xF0`) the Apple logo mapped to the Corporate Use
/// Area `U+F8FF`. Undefined codes return `None`, which callers render as
/// `U+FFFD`.
fn mac_roman_byte_to_char(byte: u8) -> Option<char> {
    match byte {
        0x20..=0x7E => Some(byte as char),
        0x80 => Some('\u{00C4}'), // Ä
        0x81 => Some('\u{00C5}'), // Å
        0x82 => Some('\u{00C7}'), // Ç
        0x83 => Some('\u{00C9}'), // É
        0x84 => Some('\u{00D1}'), // Ñ
        0x85 => Some('\u{00D6}'), // Ö
        0x86 => Some('\u{00DC}'), // Ü
        0x87 => Some('\u{00E1}'), // á
        0x88 => Some('\u{00E0}'), // à
        0x89 => Some('\u{00E2}'), // â
        0x8A => Some('\u{00E4}'), // ä
        0x8B => Some('\u{00E3}'), // ã
        0x8C => Some('\u{00E5}'), // å
        0x8D => Some('\u{00E7}'), // ç
        0x8E => Some('\u{00E9}'), // é
        0x8F => Some('\u{00E8}'), // è
        0x90 => Some('\u{00EA}'), // ê
        0x91 => Some('\u{00EB}'), // ë
        0x92 => Some('\u{00ED}'), // í
        0x93 => Some('\u{00EC}'), // ì
        0x94 => Some('\u{00EE}'), // î
        0x95 => Some('\u{00EF}'), // ï
        0x96 => Some('\u{00F1}'), // ñ
        0x97 => Some('\u{00F3}'), // ó
        0x98 => Some('\u{00F2}'), // ò
        0x99 => Some('\u{00F4}'), // ô
        0x9A => Some('\u{00F6}'), // ö
        0x9B => Some('\u{00F5}'), // õ
        0x9C => Some('\u{00FA}'), // ú
        0x9D => Some('\u{00F9}'), // ù
        0x9E => Some('\u{00FB}'), // û
        0x9F => Some('\u{00FC}'), // ü
        0xA0 => Some('\u{2020}'), // †
        0xA1 => Some('\u{00B0}'), // °
        0xA2 => Some('\u{00A2}'), // ¢
        0xA3 => Some('\u{00A3}'), // £
        0xA4 => Some('\u{00A7}'), // §
        0xA5 => Some('\u{2022}'), // •
        0xA6 => Some('\u{00B6}'), // ¶
        0xA7 => Some('\u{00DF}'), // ß
        0xA8 => Some('\u{00AE}'), // ®
        0xA9 => Some('\u{00A9}'), // ©
        0xAA => Some('\u{2122}'), // ™
        0xAB => Some('\u{00B4}'), // ´
        0xAC => Some('\u{00A8}'), // ¨
        0xAD => Some('\u{2260}'), // ≠
        0xAE => Some('\u{00C6}'), // Æ
        0xAF => Some('\u{00D8}'), // Ø
        0xB0 => Some('\u{221E}'), // ∞
        0xB1 => Some('\u{00B1}'), // ±
        0xB2 => Some('\u{2264}'), // ≤
        0xB3 => Some('\u{2265}'), // ≥
        0xB4 => Some('\u{00A5}'), // ¥
        0xB5 => Some('\u{00B5}'), // µ
        0xB6 => Some('\u{2202}'), // ∂
        0xB7 => Some('\u{2211}'), // ∑
        0xB8 => Some('\u{220F}'), // ∏
        0xB9 => Some('\u{03C0}'), // π
        0xBA => Some('\u{222B}'), // ∫
        0xBB => Some('\u{00AA}'), // ª
        0xBC => Some('\u{00BA}'), // º
        0xBD => Some('\u{03A9}'), // Ω
        0xBE => Some('\u{00E6}'), // æ
        0xBF => Some('\u{00F8}'), // ø
        0xC0 => Some('\u{00BF}'), // ¿
        0xC1 => Some('\u{00A1}'), // ¡
        0xC2 => Some('\u{00AC}'), // ¬
        0xC3 => Some('\u{221A}'), // √
        0xC4 => Some('\u{0192}'), // ƒ
        0xC5 => Some('\u{2248}'), // ≈
        0xC6 => Some('\u{2206}'), // ∆
        0xC7 => Some('\u{00AB}'), // «
        0xC8 => Some('\u{00BB}'), // »
        0xC9 => Some('\u{2026}'), // …
        0xCA => Some('\u{00A0}'), // non-breaking space
        0xCB => Some('\u{00C0}'), // À
        0xCC => Some('\u{00C3}'), // Ã
        0xCD => Some('\u{00D5}'), // Õ
        0xCE => Some('\u{0152}'), // Œ
        0xCF => Some('\u{0153}'), // œ
        0xD0 => Some('\u{2013}'), // –
        0xD1 => Some('\u{2014}'), // —
        0xD2 => Some('\u{201C}'), // "
        0xD3 => Some('\u{201D}'), // "
        0xD4 => Some('\u{2018}'), // '
        0xD5 => Some('\u{2019}'), // '
        0xD6 => Some('\u{00F7}'), // ÷
        0xD7 => Some('\u{25CA}'), // ◊
        0xD8 => Some('\u{00FF}'), // ÿ
        0xD9 => Some('\u{0178}'), // Ÿ
        0xDA => Some('\u{2044}'), // ⁄
        0xDB => Some('\u{20AC}'), // €
        0xDC => Some('\u{2039}'), // ‹
        0xDD => Some('\u{203A}'), // ›
        0xDE => Some('\u{FB01}'), // ﬁ
        0xDF => Some('\u{FB02}'), // ﬂ
        0xE0 => Some('\u{2021}'), // ‡
        0xE1 => Some('\u{00B7}'), // ·
        0xE2 => Some('\u{201A}'), // ‚
        0xE3 => Some('\u{201E}'), // „
        0xE4 => Some('\u{2030}'), // ‰
        0xE5 => Some('\u{00C2}'), // Â
        0xE6 => Some('\u{00CA}'), // Ê
        0xE7 => Some('\u{00C1}'), // Á
        0xE8 => Some('\u{00CB}'), // Ë
        0xE9 => Some('\u{00C8}'), // È
        0xEA => Some('\u{00CD}'), // Í
        0xEB => Some('\u{00CE}'), // Î
        0xEC => Some('\u{00CF}'), // Ï
        0xED => Some('\u{00CC}'), // Ì
        0xEE => Some('\u{00D3}'), // Ó
        0xEF => Some('\u{00D4}'), // Ô
        0xF0 => Some('\u{F8FF}'), // Apple logo (Corporate Use Area)
        0xF1 => Some('\u{00D2}'), // Ò
        0xF2 => Some('\u{00DA}'), // Ú
        0xF3 => Some('\u{00DB}'), // Û
        0xF4 => Some('\u{00D9}'), // Ù
        0xF5 => Some('\u{0131}'), // ı
        0xF6 => Some('\u{02C6}'), // ˆ
        0xF7 => Some('\u{02DC}'), // ˜
        0xF8 => Some('\u{00AF}'), // ¯
        0xF9 => Some('\u{02D8}'), // ˘
        0xFA => Some('\u{02D9}'), // ˙
        0xFB => Some('\u{02DA}'), // ˚
        0xFC => Some('\u{00B8}'), // ¸
        0xFD => Some('\u{02DD}'), // ˝
        0xFE => Some('\u{02DB}'), // ˛
        0xFF => Some('\u{02C7}'), // ˇ
        _ => None,
    }
}

fn parse_simple_encoding(file: &PdfFile, font_dict: &pdf_objects::PdfDictionary) -> SimpleEncoding {
    // `/Encoding` is a name or a dictionary (9.6.6.1), and either spelling
    // may sit behind a reference, so resolve before deciding which one it
    // is. A reference that lands anywhere else is an encoding the reader
    // cannot read: what it would have said is unknown, so keep the default
    // rather than substituting the font program's opinion.
    //
    // That last part is a known asymmetry, not a principle: the same
    // nonsense value spelled DIRECTLY falls through to the arm below and
    // does consult the font program's built-in encoding. Preserved as-is
    // because it is the pre-existing answer and it fails toward U+FFFD
    // rather than toward a plausible wrong character.
    let encoding_value = match font_dict.get("Encoding") {
        Some(value @ PdfValue::Reference(_)) => match file.resolve(value) {
            Ok(resolved @ (PdfValue::Name(_) | PdfValue::Dictionary(_))) => Some(resolved),
            _ => return SimpleEncoding::default(),
        },
        other => other,
    };
    match encoding_value {
        Some(PdfValue::Name(name)) => SimpleEncoding {
            base: simple_encoding_base_from_name(name),
            differences: BTreeMap::new(),
            builtin: BTreeMap::new(),
        },
        Some(PdfValue::Dictionary(dict)) => {
            let named_base = resolved_entry(file, dict, "BaseEncoding")
                .and_then(PdfValue::as_name)
                .map(simple_encoding_base_from_name);
            let differences = resolved_entry(file, dict, "Differences")
                .and_then(PdfValue::as_array)
                .map(|entries| parse_differences_array(file, entries))
                .unwrap_or_default();
            let mut encoding = SimpleEncoding {
                base: named_base.unwrap_or_default(),
                differences,
                builtin: BTreeMap::new(),
            };
            if named_base.is_none() {
                apply_builtin_encoding(file, font_dict, &mut encoding);
            }
            encoding
        }
        _ => {
            let mut encoding = SimpleEncoding::default();
            apply_builtin_encoding(file, font_dict, &mut encoding);
            encoding
        }
    }
}

/// Fills in the base encoding from the embedded font program, per PDF 32000-1
/// § 9.6.6.2: a simple font whose dictionary names no base encoding uses the
/// font program's built-in one.
///
/// Only bare CFF programs (`/FontFile3` with `/Subtype /Type1C`) are read.
/// Type1 `/FontFile` and TrueType `/FontFile2` programs are not parsed, and a
/// program that is malformed or uses a construct the reader declines leaves
/// `encoding` untouched — the identity fallback and its `U+FFFD` marker stand
/// rather than the page failing to extract.
fn apply_builtin_encoding(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
    encoding: &mut SimpleEncoding,
) {
    let Some(program) = type1c_font_program(file, font_dict) else {
        return;
    };
    match cff_encoding::parse_builtin_encoding(&program) {
        Some(cff_encoding::BuiltinEncoding::Standard) => {
            encoding.base = SimpleEncodingBase::Standard;
        }
        Some(cff_encoding::BuiltinEncoding::Custom(map)) => encoding.builtin = map,
        None => {}
    }
}

/// Decoded bytes of the font descriptor's `/FontFile3` stream, but only when
/// it declares `/Subtype /Type1C`. Every other font program subtype
/// (`/CIDFontType0C`, `/OpenType`) and every failure along the way is `None`.
fn type1c_font_program(file: &PdfFile, font_dict: &pdf_objects::PdfDictionary) -> Option<Vec<u8>> {
    let descriptor = file.resolve_dict(font_dict.get("FontDescriptor")?).ok()?;
    let PdfValue::Reference(reference) = descriptor.get("FontFile3")? else {
        return None;
    };
    let stream = get_stream(file, *reference).ok()?;
    if resolved_entry(file, &stream.dict, "Subtype").and_then(PdfValue::as_name) != Some("Type1C") {
        return None;
    }
    decode_stream(stream).ok()
}

fn simple_encoding_base_from_name(name: &str) -> SimpleEncodingBase {
    match name {
        "WinAnsiEncoding" => SimpleEncodingBase::WinAnsi,
        "MacRomanEncoding" => SimpleEncodingBase::MacRoman,
        "StandardEncoding" => SimpleEncodingBase::Standard,
        _ => SimpleEncodingBase::Identity,
    }
}

/// Reads an `/Encoding` dictionary's `/Differences` array into a
/// code-to-glyph-name map (PDF 32000-1 § 9.6.6.1).
///
/// The array is positional: a number sets the running code and each name
/// after it takes that code and bumps it. So an element the reader
/// cannot use is not a local loss. Skipping it while leaving the counter
/// alone hands every later name to the wrong code, and a byte the page
/// draws as one character then extracts as a different, perfectly
/// plausible one. Elements are therefore resolved through the file like
/// any other entry, and anything still unreadable ends the run rather
/// than shifting it: the names after it are dropped until the next code
/// number restarts the count.
fn parse_differences_array(file: &PdfFile, entries: &[PdfValue]) -> BTreeMap<u8, String> {
    let mut output = BTreeMap::new();
    let mut code: u16 = 0;
    let mut have_code = false;
    for entry in entries {
        let entry = file.resolve(entry).unwrap_or(&PdfValue::Null);
        match entry {
            PdfValue::Integer(value) => {
                if *value >= 0 && *value <= 255 {
                    code = *value as u16;
                    have_code = true;
                } else {
                    have_code = false;
                }
            }
            PdfValue::Number(value) => {
                let rounded = value.round() as i64;
                if (0..=255).contains(&rounded) {
                    code = rounded as u16;
                    have_code = true;
                } else {
                    have_code = false;
                }
            }
            PdfValue::Name(name) => {
                if have_code && code <= 255 {
                    output.insert(code as u8, name.clone());
                    code += 1;
                    if code > 255 {
                        have_code = false;
                    }
                }
            }
            // Neither a code nor a name, so the position of everything
            // after it is unknown. Stop assigning until the next number.
            _ => have_code = false,
        }
    }
    output
}

fn decode_font_glyphs(font: &LoadedFont, bytes: &[u8]) -> PdfResult<Vec<DecodedGlyph>> {
    match font {
        LoadedFont::Simple(font) => Ok(bytes
            .iter()
            .copied()
            .enumerate()
            .map(|(byte_index, byte)| {
                let width_units = font
                    .widths
                    .get(u16::from(byte).saturating_sub(font.first_char) as usize)
                    .copied()
                    .unwrap_or(600.0);
                DecodedGlyph {
                    text: decode_simple_byte(font, byte),
                    width_units,
                    byte_start: byte_index,
                    byte_end: byte_index + 1,
                    // Simple-font codes are always single-byte, so the raw
                    // code alone decides whether `Tw` applies (9.3.3).
                    applies_word_spacing: byte == 0x20,
                }
            })
            .collect()),
        LoadedFont::Composite(font) => decode_composite_glyphs(font, bytes),
    }
}

/// Reject Type 0 fonts whose descendant `/W` array would silently change
/// glyph geometry that we cannot resolve. For `Identity-H` the width
/// table is keyed by the same two-byte code that decode_composite_glyphs
/// already uses, so any `/W` is supported. For the predefined Unicode-
/// keyed CMaps (`Ucs2H` / `Utf16H`) the engine decodes bytes directly to
/// Unicode without computing real CIDs, so `/W` cannot be looked up during
/// glyph decoding. Rejecting any non-empty `/W` is honest about this
/// limitation and avoids silent geometry drift (AGENTS.md fail-explicit rule).
fn reject_unsupported_widths(
    encoding: CompositeEncoding,
    widths: &BTreeMap<u16, f64>,
) -> PdfResult<()> {
    if matches!(encoding, CompositeEncoding::IdentityH) {
        return Ok(());
    }
    if !widths.is_empty() {
        return Err(PdfError::Unsupported(
            "Type0 font with a predefined Unicode CMap and a /W width array is not supported \
             (per-CID widths cannot be resolved without real CID computation)"
                .to_string(),
        ));
    }
    Ok(())
}

/// Resolve the `/Encoding` name on a Type 0 font dictionary into a
/// `CompositeEncoding`. Vertical CMaps (`-V`), CMaps for registries we
/// don't decode (e.g. `90ms-RKSJ-H`), and unknown names return
/// `PdfError::Unsupported`.
fn composite_encoding_from_name(name: &str) -> PdfResult<CompositeEncoding> {
    match name {
        "Identity-H" => Ok(CompositeEncoding::IdentityH),
        "UniGB-UCS2-H" | "UniKS-UCS2-H" => Ok(CompositeEncoding::Ucs2H),
        "UniJIS-UTF16-H" | "UniCNS-UTF16-H" => Ok(CompositeEncoding::Utf16H),
        other => Err(PdfError::Unsupported(format!(
            "Type0 font encoding {other} is not supported"
        ))),
    }
}

fn load_composite_font(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
) -> PdfResult<CompositeFont> {
    let encoding_name = resolved_entry(file, font_dict, "Encoding")
        .and_then(PdfValue::as_name)
        .unwrap_or("Identity-H");
    let encoding = composite_encoding_from_name(encoding_name)?;

    let descendant = resolved_entry(file, font_dict, "DescendantFonts")
        .and_then(PdfValue::as_array)
        .and_then(|fonts| fonts.first())
        .ok_or_else(|| PdfError::Corrupt("Type0 font is missing DescendantFonts".to_string()))?;
    let descendant_dict = file.resolve_dict(descendant)?;
    let descendant_subtype = resolved_entry(file, descendant_dict, "Subtype")
        .and_then(PdfValue::as_name)
        .unwrap_or("");
    if !matches!(descendant_subtype, "CIDFontType0" | "CIDFontType2") {
        return Err(PdfError::Unsupported(format!(
            "descendant font subtype {descendant_subtype} is not supported"
        )));
    }

    let default_width = resolved_entry(file, descendant_dict, "DW")
        .and_then(PdfValue::as_number)
        .unwrap_or(1000.0);
    // `/W` keeps the explicit-failure path it already had: a present entry
    // the reader cannot turn into a width array is an error, not silently
    // uniform default widths, and a reference that does not resolve is
    // exactly such an entry.
    //
    // Its ELEMENTS are deliberately left unresolved, unlike `/Widths` and
    // `/Differences`. Every element position in `parse_cid_widths` rejects
    // anything it cannot read with an explicit `Corrupt`, so an indirect
    // element there fails the page loudly. There is no path by which it
    // yields a plausible-but-wrong width, which is the only reason those
    // two needed element resolution.
    let widths = descendant_dict
        .get("W")
        .map(|value| parse_cid_widths(file.resolve(value)?))
        .transpose()?
        .unwrap_or_default();
    reject_unsupported_widths(encoding, &widths)?;
    let unicode_map = load_to_unicode_map(file, font_dict)?;

    Ok(CompositeFont {
        encoding,
        default_width,
        widths,
        unicode_map,
    })
}

fn parse_cid_widths(value: &PdfValue) -> PdfResult<BTreeMap<u16, f64>> {
    let array = value
        .as_array()
        .ok_or_else(|| PdfError::Corrupt("CID font W entry must be an array".to_string()))?;
    let mut widths = BTreeMap::new();
    let mut index = 0usize;
    while index < array.len() {
        let start_cid = array[index]
            .as_integer()
            .ok_or_else(|| PdfError::Corrupt("CID width entry is invalid".to_string()))?
            as u16;
        let next = array
            .get(index + 1)
            .ok_or_else(|| PdfError::Corrupt("CID width entry is truncated".to_string()))?;
        if let Some(width_array) = next.as_array() {
            for (offset, width) in width_array.iter().enumerate() {
                let cid = start_cid
                    .checked_add(offset as u16)
                    .ok_or_else(|| PdfError::Corrupt("CID width index overflow".to_string()))?;
                widths.insert(
                    cid,
                    width.as_number().ok_or_else(|| {
                        PdfError::Corrupt("CID width array contains a non-number".to_string())
                    })?,
                );
            }
            index += 2;
        } else {
            let end_cid = next
                .as_integer()
                .ok_or_else(|| PdfError::Corrupt("CID width range is invalid".to_string()))?
                as u16;
            let width = array
                .get(index + 2)
                .and_then(PdfValue::as_number)
                .ok_or_else(|| PdfError::Corrupt("CID width range is truncated".to_string()))?;
            for cid in start_cid..=end_cid {
                widths.insert(cid, width);
            }
            index += 3;
        }
    }
    Ok(widths)
}

fn load_to_unicode_map(
    file: &PdfFile,
    font_dict: &pdf_objects::PdfDictionary,
) -> PdfResult<BTreeMap<u16, String>> {
    let Some(to_unicode_value) = font_dict.get("ToUnicode") else {
        return Ok(BTreeMap::new());
    };
    let to_unicode_ref = match to_unicode_value {
        PdfValue::Reference(reference) => *reference,
        _ => {
            return Err(PdfError::Unsupported(
                "direct ToUnicode streams are not supported".to_string(),
            ));
        }
    };
    let stream = get_stream(file, to_unicode_ref)?;
    let decoded = decode_stream(stream)?;
    parse_to_unicode_cmap(&decoded)
}

fn parse_to_unicode_cmap(data: &[u8]) -> PdfResult<BTreeMap<u16, String>> {
    let text = String::from_utf8_lossy(data);
    let mut mapping = BTreeMap::new();
    enum Mode {
        BfChar,
        BfRange,
    }
    let mut mode = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.ends_with("beginbfchar") {
            mode = Some(Mode::BfChar);
            continue;
        }
        if line.ends_with("endbfchar") {
            mode = None;
            continue;
        }
        if line.ends_with("beginbfrange") {
            mode = Some(Mode::BfRange);
            continue;
        }
        if line.ends_with("endbfrange") {
            mode = None;
            continue;
        }
        match mode {
            Some(Mode::BfChar) => parse_bfchar_line(line, &mut mapping)?,
            Some(Mode::BfRange) => parse_bfrange_line(line, &mut mapping)?,
            None => {}
        }
    }
    Ok(mapping)
}

fn parse_bfchar_line(line: &str, mapping: &mut BTreeMap<u16, String>) -> PdfResult<()> {
    let tokens = extract_hex_tokens(line);
    if tokens.len() < 2 {
        return Ok(());
    }
    // Source codes longer than two bytes (e.g. UTF-16 surrogate pairs in
    // `*-UTF16-H` ToUnicode maps) cannot be represented in our u16-keyed
    // map. Skip the entry rather than failing the entire ToUnicode parse;
    // the composite-font decoder falls back to direct UTF-16 decoding for
    // those code points anyway.
    let Ok(cid) = parse_cid_token(&tokens[0]) else {
        return Ok(());
    };
    mapping.insert(cid, decode_utf16be_lossy(&tokens[1]));
    Ok(())
}

fn parse_bfrange_line(line: &str, mapping: &mut BTreeMap<u16, String>) -> PdfResult<()> {
    let tokens = extract_hex_tokens(line);
    if tokens.len() < 3 {
        return Ok(());
    }
    // Mirror parse_bfchar_line's tolerance for source codes that exceed
    // our u16 key space (4-byte UTF-16 surrogate pairs).
    let (Ok(start), Ok(end)) = (parse_cid_token(&tokens[0]), parse_cid_token(&tokens[1])) else {
        return Ok(());
    };
    if line.contains('[') {
        for (offset, destination) in tokens.iter().skip(2).enumerate() {
            let cid = start.saturating_add(offset as u16);
            if cid > end {
                break;
            }
            mapping.insert(cid, decode_utf16be_lossy(destination));
        }
        return Ok(());
    }

    let base = parse_unicode_scalar(&tokens[2])?;
    for cid in start..=end {
        let scalar = base + u32::from(cid - start);
        mapping.insert(
            cid,
            char::from_u32(scalar).unwrap_or('\u{FFFD}').to_string(),
        );
    }
    Ok(())
}

fn extract_hex_tokens(line: &str) -> Vec<Vec<u8>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_hex = false;
    for character in line.chars() {
        match character {
            '<' => {
                current.clear();
                in_hex = true;
            }
            '>' if in_hex => {
                if let Ok(bytes) = parse_hex_string_token(&current) {
                    tokens.push(bytes);
                }
                in_hex = false;
            }
            _ if in_hex => current.push(character),
            _ => {}
        }
    }
    tokens
}

fn parse_hex_string_token(token: &str) -> PdfResult<Vec<u8>> {
    let filtered = token
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let mut chars = filtered.chars().collect::<Vec<_>>();
    if chars.len() % 2 != 0 {
        chars.push('0');
    }
    let mut bytes = Vec::with_capacity(chars.len() / 2);
    for pair in chars.chunks(2) {
        let byte = u8::from_str_radix(&pair.iter().collect::<String>(), 16)
            .map_err(|_| PdfError::Corrupt("invalid ToUnicode hex token".to_string()))?;
        bytes.push(byte);
    }
    Ok(bytes)
}

fn parse_cid_token(bytes: &[u8]) -> PdfResult<u16> {
    match bytes {
        [single] => Ok(u16::from(*single)),
        [high, low] => Ok(u16::from_be_bytes([*high, *low])),
        _ => Err(PdfError::Unsupported(
            "only one-byte and two-byte CIDs are supported".to_string(),
        )),
    }
}

fn parse_unicode_scalar(bytes: &[u8]) -> PdfResult<u32> {
    match bytes {
        [high, low] => Ok(u32::from(u16::from_be_bytes([*high, *low]))),
        [0, 0, high, low] => Ok(u32::from(u16::from_be_bytes([*high, *low]))),
        _ => Err(PdfError::Unsupported(
            "sequential ToUnicode ranges must use a single UTF-16 code unit".to_string(),
        )),
    }
}

fn decode_utf16be_lossy(bytes: &[u8]) -> String {
    let mut units = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let high = bytes[index];
        let low = *bytes.get(index + 1).unwrap_or(&0);
        units.push(u16::from_be_bytes([high, low]));
        index += 2;
    }
    String::from_utf16_lossy(&units)
}

/// Every encoding supported here (`Identity-H`, `*-UCS2-H`, `*-UTF16-H`)
/// is a two-byte CMap, so no glyph produced by this function comes from a
/// single-byte code and none of them may receive word spacing
/// (PDF 32000-1 9.3.3). `applies_word_spacing` is therefore `false`
/// throughout; a future single-byte composite CMap would have to set it
/// from its own code length.
fn decode_composite_glyphs(font: &CompositeFont, bytes: &[u8]) -> PdfResult<Vec<DecodedGlyph>> {
    if bytes.len() % 2 != 0 {
        return Err(PdfError::Corrupt(
            "composite font string must contain an even number of bytes".to_string(),
        ));
    }
    let mut glyphs = Vec::new();
    let mut byte_index = 0usize;
    while byte_index < bytes.len() {
        match font.encoding {
            CompositeEncoding::IdentityH => {
                let cid = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                let text = font
                    .unicode_map
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| decode_fallback_cid(cid));
                let width_units = font.widths.get(&cid).copied().unwrap_or(font.default_width);
                glyphs.push(DecodedGlyph {
                    text,
                    width_units,
                    byte_start: byte_index,
                    byte_end: byte_index + 2,
                    applies_word_spacing: false,
                });
                byte_index += 2;
            }
            CompositeEncoding::Ucs2H => {
                let code = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                // ToUnicode override (PDF 9.10.2) takes precedence when present.
                let text = font.unicode_map.get(&code).cloned().unwrap_or_else(|| {
                    if (0xD800..=0xDFFF).contains(&code) {
                        // Surrogate halves are not valid UCS-2 scalars.
                        '\u{FFFD}'.to_string()
                    } else {
                        char::from_u32(u32::from(code))
                            .unwrap_or('\u{FFFD}')
                            .to_string()
                    }
                });
                glyphs.push(DecodedGlyph {
                    text,
                    width_units: font.default_width,
                    byte_start: byte_index,
                    byte_end: byte_index + 2,
                    applies_word_spacing: false,
                });
                byte_index += 2;
            }
            CompositeEncoding::Utf16H => {
                let code = u16::from_be_bytes([bytes[byte_index], bytes[byte_index + 1]]);
                if (0xD800..=0xDBFF).contains(&code) {
                    // High surrogate: must be followed by a low surrogate.
                    if byte_index + 4 > bytes.len() {
                        return Err(PdfError::Corrupt(
                            "truncated UTF-16 surrogate pair in composite font string".to_string(),
                        ));
                    }
                    let low = u16::from_be_bytes([bytes[byte_index + 2], bytes[byte_index + 3]]);
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(PdfError::Corrupt(
                            "invalid UTF-16 surrogate pair in composite font string".to_string(),
                        ));
                    }
                    let scalar =
                        0x10000u32 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    let text = char::from_u32(scalar).unwrap_or('\u{FFFD}').to_string();
                    glyphs.push(DecodedGlyph {
                        text,
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 4,
                        applies_word_spacing: false,
                    });
                    byte_index += 4;
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    // Orphan low surrogate.
                    glyphs.push(DecodedGlyph {
                        text: '\u{FFFD}'.to_string(),
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 2,
                        applies_word_spacing: false,
                    });
                    byte_index += 2;
                } else {
                    let text = font.unicode_map.get(&code).cloned().unwrap_or_else(|| {
                        char::from_u32(u32::from(code))
                            .unwrap_or('\u{FFFD}')
                            .to_string()
                    });
                    glyphs.push(DecodedGlyph {
                        text,
                        width_units: font.default_width,
                        byte_start: byte_index,
                        byte_end: byte_index + 2,
                        applies_word_spacing: false,
                    });
                    byte_index += 2;
                }
            }
        }
    }
    Ok(glyphs)
}

fn decode_fallback_cid(cid: u16) -> String {
    if cid <= 0x7f {
        char::from_u32(u32::from(cid))
            .unwrap_or('\u{FFFD}')
            .to_string()
    } else {
        '\u{FFFD}'.to_string()
    }
}

fn matrix_from_operands(operands: &[PdfValue]) -> PdfResult<Matrix> {
    if operands.len() != 6 {
        return Err(PdfError::Corrupt(
            "matrix operator expects six operands".to_string(),
        ));
    }
    Ok(Matrix {
        a: operands[0]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        b: operands[1]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        c: operands[2]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        d: operands[3]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        e: operands[4]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
        f: operands[5]
            .as_number()
            .ok_or_else(|| PdfError::Corrupt("matrix operand is not numeric".to_string()))?,
    })
}

fn operand_name(operation: &Operation, index: usize) -> PdfResult<&str> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_name)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not a name")))
}

fn operand_number(operation: &Operation, index: usize) -> PdfResult<f64> {
    operation
        .operands
        .get(index)
        .and_then(PdfValue::as_number)
        .ok_or_else(|| PdfError::Corrupt(format!("operand {index} is not numeric")))
}

fn operand_string(operation: &Operation, index: usize) -> PdfResult<&pdf_objects::PdfString> {
    match operation.operands.get(index) {
        Some(PdfValue::String(string)) => Ok(string),
        _ => Err(PdfError::Corrupt(format!(
            "operand {index} is not a string"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CompositeEncoding, CompositeFont, DecodedGlyph, ExtractOptions, ExtractedPageText, Glyph,
        LoadedFont, PdfError, SearchOptions, SimpleEncoding, SimpleEncodingBase, SimpleFont,
        TextMatch, TextOrder, WORD_GAP_HEIGHT_RATIO, build_search_index, build_visual_lines,
        decode_composite_glyphs, decode_font_glyphs, glyph_along_extent, glyph_axis_coords,
        glyph_baseline_dir, search_page_regex, search_page_text, search_page_text_with_options,
        type1c_font_program,
    };
    use pdf_graphics::{Matrix, Point, Quad, Rect};
    use pdf_objects::{ObjectRef, PdfFile, PdfObject, PdfStream, PdfValue, XrefForm};
    use std::collections::BTreeMap;

    #[test]
    fn an_indirect_font_program_subtype_still_identifies_a_type1c_program() {
        // A `/FontFile3` program is only read when it declares `/Subtype
        // /Type1C`, and that entry may be a reference like any other entry
        // in a stream dictionary. Reading a reference as no name at all
        // leaves the program's built-in encoding unread, and every code
        // only that table assigns then extracts as U+FFFD: text that is on
        // the page under a character no query can match.
        //
        // The program bytes are not parsed here. What is under test is
        // whether the reader gets as far as handing them over.
        let mut objects = BTreeMap::new();
        objects.insert(
            ObjectRef::new(1, 0),
            PdfObject::Stream(PdfStream {
                dict: BTreeMap::from([(
                    "Subtype".to_string(),
                    PdfValue::Reference(ObjectRef::new(2, 0)),
                )]),
                data: b"cff-program".to_vec(),
            }),
        );
        objects.insert(
            ObjectRef::new(2, 0),
            PdfObject::Value(PdfValue::Name("Type1C".to_string())),
        );
        let file = PdfFile {
            version: "1.7".to_string(),
            objects,
            trailer: BTreeMap::new(),
            max_object_number: 2,
            xref_form: XrefForm::Classic,
        };
        let font_dict = BTreeMap::from([(
            "FontDescriptor".to_string(),
            PdfValue::Dictionary(BTreeMap::from([(
                "FontFile3".to_string(),
                PdfValue::Reference(ObjectRef::new(1, 0)),
            )])),
        )]);

        assert_eq!(
            type1c_font_program(&file, &font_dict).as_deref(),
            Some(&b"cff-program"[..]),
            "an indirect /Subtype must still identify a Type1C program"
        );
    }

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

    fn empty_composite(encoding: CompositeEncoding) -> CompositeFont {
        CompositeFont {
            encoding,
            default_width: 1000.0,
            widths: BTreeMap::new(),
            unicode_map: BTreeMap::new(),
        }
    }

    fn simple_font(differences: BTreeMap<u8, String>) -> SimpleFont {
        SimpleFont {
            widths: vec![278.0; 256],
            first_char: 0,
            unicode_map: BTreeMap::new(),
            encoding: SimpleEncoding {
                base: SimpleEncodingBase::WinAnsi,
                differences,
                builtin: BTreeMap::new(),
            },
        }
    }

    fn glyph_text(g: &DecodedGlyph) -> &str {
        g.text.as_str()
    }

    #[test]
    fn word_spacing_applies_only_to_single_byte_code_32() {
        // PDF 32000-1 9.3.3: Tw applies to every occurrence of the
        // single-byte character code 32, and to nothing else. Neither the
        // decoded text nor the glyph the code maps to is part of the test.
        let glyphs = decode_font_glyphs(&LoadedFont::Simple(simple_font(BTreeMap::new())), b"A B")
            .expect("simple decode");
        assert_eq!(glyphs.len(), 3);
        assert!(!glyphs[0].applies_word_spacing, "'A' is not code 32");
        assert!(glyphs[1].applies_word_spacing, "single-byte code 32");
        assert!(!glyphs[2].applies_word_spacing, "'B' is not code 32");

        // A /Differences entry that maps some other code to the space glyph
        // must not pull word spacing along with it.
        let mut differences = BTreeMap::new();
        differences.insert(0x41u8, "space".to_string());
        let mapped = decode_font_glyphs(&LoadedFont::Simple(simple_font(differences)), b"A")
            .expect("simple decode");
        assert_eq!(glyph_text(&mapped[0]), " ", "code 0x41 renders as a space");
        assert!(
            !mapped[0].applies_word_spacing,
            "a space glyph at a code other than 32 must not receive Tw"
        );

        // Identity-H code 0x0020 decodes to U+0020 through the ASCII CID
        // fallback, but it is a two-byte code, so Tw must not apply.
        let composite = empty_composite(CompositeEncoding::IdentityH);
        let wide = decode_composite_glyphs(&composite, &[0x00, 0x20]).expect("composite decode");
        assert_eq!(wide.len(), 1);
        assert_eq!(glyph_text(&wide[0]), " ");
        assert_eq!(wide[0].byte_end - wide[0].byte_start, 2);
        assert!(
            !wide[0].applies_word_spacing,
            "a two-byte composite space must not receive Tw"
        );
    }

    #[test]
    fn word_spacing_survives_a_differences_remap_of_code_32() {
        // The converse of the /Differences case above: 9.3.3 keys word
        // spacing on the code, not on the glyph, so code 32 keeps its Tw
        // even when an /Encoding remaps it to something that is not a space.
        let mut differences = BTreeMap::new();
        differences.insert(0x20u8, "bullet".to_string());
        let glyphs = decode_font_glyphs(&LoadedFont::Simple(simple_font(differences)), b" ")
            .expect("simple decode");
        assert_eq!(
            glyph_text(&glyphs[0]),
            "\u{2022}",
            "code 32 renders a bullet"
        );
        assert!(
            glyphs[0].applies_word_spacing,
            "code 32 must receive Tw whatever glyph it maps to"
        );
    }

    #[test]
    fn ucs2_h_decodes_bmp_codes_directly_to_unicode() {
        // "中文" as UCS-2 BE = [0x4E,0x2D, 0x65,0x87]. No ToUnicode map.
        let font = empty_composite(CompositeEncoding::Ucs2H);
        let bytes = [0x4E, 0x2D, 0x65, 0x87];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 2, "two glyphs");
        assert_eq!(glyph_text(&glyphs[0]), "中");
        assert_eq!(glyph_text(&glyphs[1]), "文");
        assert_eq!(glyphs[0].byte_start, 0);
        assert_eq!(glyphs[0].byte_end, 2);
        assert_eq!(glyphs[1].byte_start, 2);
        assert_eq!(glyphs[1].byte_end, 4);
        assert_eq!(glyphs[0].width_units, 1000.0);
        assert_eq!(glyphs[1].width_units, 1000.0);
    }

    #[test]
    fn ucs2_h_emits_replacement_for_surrogate_halves() {
        // 0xD800 is a high-surrogate code unit; invalid in UCS-2.
        let font = empty_composite(CompositeEncoding::Ucs2H);
        let bytes = [0xD8, 0x00];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyph_text(&glyphs[0]), "\u{FFFD}");
    }

    #[test]
    fn ucs2_h_to_unicode_overrides_direct_decode() {
        let mut font = empty_composite(CompositeEncoding::Ucs2H);
        // Override the BMP code for U+4E2D ("中") with a Latin string from
        // a ToUnicode CMap; this is rare but legal per PDF 9.10.2.
        font.unicode_map.insert(0x4E2D, "Z".to_string());
        let bytes = [0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyph_text(&glyphs[0]), "Z");
    }

    #[test]
    fn utf16_h_decodes_surrogate_pair_then_bmp() {
        // [0xD840 0xDC00] = U+20000 ("𠀀"); [0x4E 0x2D] = "中".
        let font = empty_composite(CompositeEncoding::Utf16H);
        let bytes = [0xD8, 0x40, 0xDC, 0x00, 0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 2, "two glyphs");
        assert_eq!(glyph_text(&glyphs[0]), "\u{20000}");
        assert_eq!(glyphs[0].byte_start, 0);
        assert_eq!(glyphs[0].byte_end, 4);
        assert_eq!(glyph_text(&glyphs[1]), "中");
        assert_eq!(glyphs[1].byte_start, 4);
        assert_eq!(glyphs[1].byte_end, 6);
        assert_eq!(glyphs[0].width_units, 1000.0);
        assert_eq!(glyphs[1].width_units, 1000.0);
    }

    #[test]
    fn utf16_h_orphan_low_surrogate_emits_replacement() {
        let font = empty_composite(CompositeEncoding::Utf16H);
        let bytes = [0xDC, 0x00];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyph_text(&glyphs[0]), "\u{FFFD}");
        assert_eq!(glyphs[0].byte_end - glyphs[0].byte_start, 2);
    }

    #[test]
    fn utf16_h_truncated_surrogate_pair_is_corrupt() {
        let font = empty_composite(CompositeEncoding::Utf16H);
        // High surrogate at the very end with no low half to follow.
        let bytes = [0xD8, 0x40];
        let err = decode_composite_glyphs(&font, &bytes).expect_err("must fail");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("truncated UTF-16 surrogate pair"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn composite_encoding_from_name_accepts_known_cmaps() {
        use super::composite_encoding_from_name;
        assert_eq!(
            composite_encoding_from_name("Identity-H").expect("identity-h"),
            CompositeEncoding::IdentityH
        );
        assert_eq!(
            composite_encoding_from_name("UniGB-UCS2-H").expect("gb"),
            CompositeEncoding::Ucs2H
        );
        assert_eq!(
            composite_encoding_from_name("UniKS-UCS2-H").expect("ks"),
            CompositeEncoding::Ucs2H
        );
        assert_eq!(
            composite_encoding_from_name("UniJIS-UTF16-H").expect("jis"),
            CompositeEncoding::Utf16H
        );
        assert_eq!(
            composite_encoding_from_name("UniCNS-UTF16-H").expect("cns"),
            CompositeEncoding::Utf16H
        );
    }

    #[test]
    fn tounicode_skips_oversize_bfchar_keys_but_keeps_bmp_entries() {
        use super::parse_to_unicode_cmap;
        // The 4-byte source code <D840DC00> is the UTF-16 surrogate pair
        // for U+20000. Our u16-keyed map cannot represent it, but a
        // surrounding BMP entry MUST still survive the parse.
        let cmap = b"/CIDInit /ProcSet findresource begin\n\
            12 dict begin\n\
            begincmap\n\
            2 beginbfchar\n\
            <D840DC00> <D840DC00>\n\
            <4E2D> <4E2D>\n\
            endbfchar\n\
            endcmap\n";
        let map = parse_to_unicode_cmap(cmap).expect("parse must succeed");
        assert_eq!(map.get(&0x4E2D).map(String::as_str), Some("中"));
        assert!(
            !map.contains_key(&0xD840),
            "surrogate-pair source must not leak into the BMP map"
        );
    }

    #[test]
    fn tounicode_skips_oversize_bfrange_keys_but_keeps_bmp_entries() {
        use super::parse_to_unicode_cmap;
        let cmap = b"begincmap\n\
            2 beginbfrange\n\
            <D840DC00> <D840DC02> <D840DC00>\n\
            <4E2D> <4E2E> <4E2D>\n\
            endbfrange\n\
            endcmap\n";
        let map = parse_to_unicode_cmap(cmap).expect("parse must succeed");
        assert_eq!(map.get(&0x4E2D).map(String::as_str), Some("中"));
        assert_eq!(map.get(&0x4E2E).map(String::as_str), Some("丮"));
        assert!(!map.contains_key(&0xD840));
    }

    #[test]
    fn predefined_cmap_without_widths_is_accepted() {
        use super::reject_unsupported_widths;
        // Identity-H always allowed: per-CID widths are looked up directly.
        reject_unsupported_widths(CompositeEncoding::IdentityH, &{
            let mut w = BTreeMap::new();
            w.insert(1, 1000.0);
            w.insert(2, 500.0);
            w
        })
        .expect("identity-h with /W is supported");
        // Ucs2-H and Utf16H allowed only with empty /W: no way to look up
        // widths for non-CID-keyed encodings.
        reject_unsupported_widths(CompositeEncoding::Ucs2H, &BTreeMap::new())
            .expect("ucs2-h without /W is supported");
        reject_unsupported_widths(CompositeEncoding::Utf16H, &BTreeMap::new())
            .expect("utf16-h without /W is supported");
    }

    #[test]
    fn predefined_cmap_with_any_widths_is_rejected() {
        use super::reject_unsupported_widths;
        let mut widths = BTreeMap::new();
        widths.insert(1, 1000.0);
        for encoding in [CompositeEncoding::Ucs2H, CompositeEncoding::Utf16H] {
            let err = reject_unsupported_widths(encoding, &widths)
                .expect_err("any /W must be rejected for predefined CMaps");
            let msg = format!("{err:?}");
            assert!(
                msg.contains("not supported"),
                "expected unsupported error for {encoding:?}, got: {msg}"
            );
        }
        // Identity-H still OK — it uses /W per CID.
        reject_unsupported_widths(CompositeEncoding::IdentityH, &widths)
            .expect("identity-h still uses /W per CID");
    }

    #[test]
    fn composite_encoding_from_name_rejects_vertical_and_unknown() {
        use super::composite_encoding_from_name;
        for name in [
            "Identity-V",
            "UniJIS-UTF16-V",
            "UniGB-UCS2-V",
            "90ms-RKSJ-H",
            "GBK-EUC-H",
            "",
        ] {
            let err = composite_encoding_from_name(name)
                .err()
                .unwrap_or_else(|| panic!("expected error for {name}"));
            let msg = format!("{err:?}");
            assert!(
                msg.contains("not supported"),
                "expected unsupported error for {name}, got: {msg}"
            );
        }
    }

    #[test]
    fn utf16_h_to_unicode_consulted_for_bmp_only() {
        let mut font = empty_composite(CompositeEncoding::Utf16H);
        // ToUnicode entry for the BMP code "中" overrides direct decode.
        font.unicode_map.insert(0x4E2D, "Z".to_string());
        // ToUnicode entry for a high surrogate must NOT be consulted —
        // the SMP scalar is composed from the four raw bytes instead.
        font.unicode_map.insert(0xD840, "WRONG".to_string());
        let bytes = [0xD8, 0x40, 0xDC, 0x00, 0x4E, 0x2D];
        let glyphs = decode_composite_glyphs(&font, &bytes).expect("decode");
        assert_eq!(
            glyph_text(&glyphs[0]),
            "\u{20000}",
            "SMP must skip ToUnicode"
        );
        assert_eq!(glyph_text(&glyphs[1]), "Z", "BMP must use ToUnicode");
    }

    fn make_glyph(text: char, x: f64, y: f64) -> Glyph {
        make_glyph_with_height(text, x, y, 12.0)
    }

    fn make_glyph_with_height(text: char, x: f64, y: f64, height: f64) -> Glyph {
        let rect = Rect {
            x,
            y,
            width: 9.5,
            height,
        };
        Glyph {
            text,
            bbox: rect,
            quad: rect.to_quad(),
            operation_index: 0,
            location: super::GlyphLocation::Direct {
                operand_index: 0,
                byte_start: 0,
                byte_end: 1,
            },
            visible: true,
            width_units: 600.0,
            source_form: None,
        }
    }

    /// Same 9.5 x 12.0 box as `make_glyph`, rotated a quarter turn
    /// counter-clockwise: the advance runs up the page at a fixed column,
    /// exactly like `Tm 0 1 -1 0`. Point order matches `Rect::to_quad`
    /// after that transform, so `points[1] - points[0]` is the advance.
    fn make_rotated_glyph(text: char, column: f64, along: f64) -> Glyph {
        let quad = Quad {
            points: [
                Point {
                    x: column + 12.0,
                    y: along,
                },
                Point {
                    x: column + 12.0,
                    y: along + 9.5,
                },
                Point {
                    x: column,
                    y: along + 9.5,
                },
                Point {
                    x: column,
                    y: along,
                },
            ],
        };
        let mut glyph = make_glyph(text, 0.0, 0.0);
        glyph.bbox = quad.bounding_rect();
        glyph.quad = quad;
        glyph
    }

    /// A glyph laid out the way the engine lays one out: the same
    /// 9.5 x 12.0 text-space box as `make_glyph`, advanced along the text
    /// baseline and pushed through `text_to_page`. Building the quad from
    /// a matrix rather than by hand reproduces the floating-point residue
    /// real page coordinates carry.
    fn make_transformed_glyph(text: char, along: f64, text_to_page: Matrix) -> Glyph {
        let local = Rect {
            x: 0.0,
            y: 0.0,
            width: 9.5,
            height: 12.0,
        };
        let quad = local
            .to_quad()
            .transform(Matrix::translate(along, 0.0).multiply(text_to_page));
        let mut glyph = make_glyph(text, 0.0, 0.0);
        glyph.bbox = quad.bounding_rect();
        glyph.quad = quad;
        glyph
    }

    /// A page assembled the way the interpreter assembles one, so `text`
    /// and the display artefacts are computed from the glyphs rather than
    /// seeded. `content_text` is the content-stream order string, which is
    /// what the interpreter would have accumulated while drawing: it is
    /// deliberately allowed to differ from the visual display, because
    /// telling those two apart is the whole point of this module.
    fn page_of(content_text: &str, glyphs: Vec<Glyph>) -> ExtractedPageText {
        ExtractedPageText::assemble(0, content_text.to_string(), Vec::new(), glyphs)
    }

    #[test]
    fn angled_lines_group_and_read_correctly_at_every_angle() {
        // The clustering keys are constant along a line only in exact
        // arithmetic. At any angle that is not a multiple of 90 degrees
        // the projections mix x and y, so they carry residue, the feeder
        // sort orders glyphs of one line by that residue, and a
        // restart-guard that trusts the feeder order rejects every glyph
        // from its own line. Each of these angles produced one cluster
        // per glyph, and no search hit at all, before the guard was
        // restricted to glyphs that are measurably off the line.
        for degrees in [
            -45.0, -1.0, -0.35, -0.1, 0.0, 0.35, 1.0, 5.0, 15.0, 45.0, 60.0, 89.0, 90.0, 180.0,
            270.0,
        ] {
            let radians: f64 = degrees * std::f64::consts::PI / 180.0;
            // Five decimals is what a producer writes into a Tm operand.
            let round = |value: f64| (value * 1e5).round() / 1e5;
            let (cos, sin) = (round(radians.cos()), round(radians.sin()));
            let text_to_page = Matrix {
                a: cos,
                b: sin,
                c: -sin,
                d: cos,
                e: 200.0,
                f: 300.0,
            };
            let glyphs = "Angled"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(character, index as f64 * 9.5, text_to_page)
                })
                .collect::<Vec<_>>();
            let page = page_of("Angled", glyphs);
            assert_eq!(
                build_visual_lines(&page.glyphs).len(),
                1,
                "{degrees} degrees: the line must stay in one cluster"
            );
            assert_eq!(
                page.text, "Angled",
                "{degrees} degrees: wrong reading order"
            );
        }
    }

    #[test]
    fn nearly_coincident_rows_are_split_by_the_restart_guard() {
        // Two rows 0.5pt apart with 12pt boxes: the anchor tolerance is
        // 1.2pt, so the perpendicular test alone merges them and only the
        // restart guard separates them. This is the case the guard exists
        // for, and it stays armed because the rows are measurably apart.
        // The lower row is the shorter one so that every one of its
        // glyphs starts behind the upper row's last glyph; a glyph at or
        // past that watermark is allowed to join, which is long-standing
        // behaviour of this guard and not what the test is about.
        let mut glyphs = Vec::new();
        for (index, character) in "ABCD".chars().enumerate() {
            glyphs.push(make_glyph_with_height(
                character,
                10.0 + index as f64 * 10.0,
                694.0,
                12.0,
            ));
        }
        for (index, character) in "EF".chars().enumerate() {
            glyphs.push(make_glyph_with_height(
                character,
                10.0 + index as f64 * 10.0,
                693.5,
                12.0,
            ));
        }
        let page = page_of("ABCDEF", glyphs);
        assert_eq!(
            build_visual_lines(&page.glyphs).len(),
            2,
            "a row that restarts must not join the row above it"
        );
        assert_eq!(page.text, "ABCD\nEF");
    }

    #[test]
    fn a_vertical_run_does_not_split_the_horizontal_reading_flow() {
        // Two upright lines and a quarter-turn label that sits above both
        // of them at x = 500. Measured in its own frame the label's
        // perpendicular coordinate is +500, which falls between the two
        // upright lines' y coordinates and splices the label between
        // them. Measured in the page's dominant frame it is the label's
        // y, which puts it where it actually is: above both. Which
        // direction wins the frame is pinned separately, by
        // `a_long_rotated_stamp_does_not_reframe_the_whole_page`.
        let upright = |text: &str, x: f64, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(character, index as f64 * 9.5, Matrix::translate(x, y))
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha", 60.0, 700.0);
        glyphs.extend(upright("Bravo", 60.0, 300.0));
        glyphs.extend(
            "Vert"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(270).multiply(Matrix::translate(500.0, 760.0)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let label_dir = glyph_baseline_dir(&glyphs[glyphs.len() - 1]);
        assert_eq!(label_dir, (0.0, -1.0), "the label must read downwards");
        assert_eq!(
            glyph_axis_coords(&glyphs[glyphs.len() - 1], label_dir).1,
            506.0,
            "and its own-frame perpendicular coordinate must sit between the two upright lines"
        );

        let page = page_of("AlphaBravoVert", glyphs);
        assert_eq!(page.text, "Vert\nAlpha\nBravo");
    }

    #[test]
    fn a_long_rotated_stamp_does_not_reframe_the_whole_page() {
        // Three upright body lines and a quarter-turn margin stamp that is
        // longer than any single one of them but shorter than all of them
        // together. Choosing the page frame from the largest single line
        // hands it to the stamp, and then every body line is ranked by its
        // centre x, so the page reads in order of increasing line width
        // instead of top to bottom. Weighing the directions by total
        // glyphs keeps the page upright, 31 glyphs to 17.
        let upright = |text: &str, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::translate(60.0, y),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha one", 760.0);
        glyphs.extend(upright("Bravo two", 740.0));
        glyphs.extend(upright("Charlie three", 720.0));
        glyphs.extend(
            "CONFIDENTIAL COPY"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(270).multiply(Matrix::translate(520.0, 290.0)),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let lines = build_visual_lines(&glyphs);
        assert_eq!(lines.len(), 4, "three body lines and one stamp");
        assert_eq!(
            lines.iter().map(|line| line.indices.len()).max(),
            Some(17),
            "the stamp must be the single longest line for this test to bite"
        );

        let page = page_of("", glyphs);
        assert_eq!(
            page.text, "Alpha one\nBravo two\nCharlie three\nCONFIDENTIAL COPY",
            "the body must read top to bottom regardless of the stamp"
        );
    }

    #[test]
    fn horizontal_glyph_axes_reduce_to_the_page_axes() {
        // The direction-aware helpers must be exact no-ops on upright
        // text: the projections are what the clustering pass used to read
        // straight off the bounding rect, so any drift here would move
        // every horizontal line in the corpus.
        let glyph = make_glyph('a', 12.0, 100.0);
        let dir = glyph_baseline_dir(&glyph);
        assert_eq!(dir, (1.0, 0.0), "an upright glyph advances along +x");
        let (along, perp) = glyph_axis_coords(&glyph, dir);
        assert_eq!(along, glyph.bbox.x + glyph.bbox.width / 2.0);
        assert_eq!(
            perp,
            glyph.bbox.y + glyph.bbox.height / 2.0,
            "perpendicular coordinate must equal the old y-centre"
        );
        let (start, end) = glyph_along_extent(&glyph, dir);
        assert_eq!(start, glyph.bbox.x, "extent start must equal bbox.x");
        assert_eq!(end, glyph.bbox.max_x(), "extent end must equal bbox.max_x");
    }

    #[test]
    fn quarter_turn_glyph_reports_its_own_baseline_direction() {
        let glyph = make_rotated_glyph('a', 40.0, 100.0);
        let dir = glyph_baseline_dir(&glyph);
        assert_eq!(dir, (0.0, 1.0), "a quarter-turn glyph advances along +y");
        let (start, end) = glyph_along_extent(&glyph, dir);
        assert_eq!((start, end), (100.0, 109.5), "extent runs up the page");
        let (_, perp) = glyph_axis_coords(&glyph, dir);
        assert_eq!(
            perp, -46.0,
            "perpendicular coordinate is the negated column"
        );
    }

    #[test]
    fn rotated_glyphs_share_one_visual_line_in_reading_order() {
        // Three glyphs advancing up the page at a fixed column. Clustering
        // on bounding rects put each one on its own line, in reverse, so
        // "Rot" could not match and "toR" could.
        let glyphs = "Rot"
            .chars()
            .enumerate()
            .map(|(index, character)| {
                make_rotated_glyph(character, 40.0, 100.0 + index as f64 * 9.5)
            })
            .collect::<Vec<_>>();
        let page = page_of("Rot", glyphs);
        assert_eq!(
            search_page_text(&page, "Rot").len(),
            1,
            "the rotated glyphs must form one line in reading order"
        );
        assert!(
            search_page_text(&page, "toR").is_empty(),
            "reversed reading order must not match"
        );
    }

    #[test]
    fn glyphs_on_different_writing_axes_never_share_a_line() {
        // A horizontal glyph and a quarter-turn glyph whose centres land
        // on the same perpendicular coordinate. Without the writing-axis
        // check they would merge into one nonsense line.
        let rotated = make_rotated_glyph('B', 40.0, 100.0);
        let (_, rotated_perp) = glyph_axis_coords(&rotated, glyph_baseline_dir(&rotated));
        let horizontal = make_glyph('A', 10.0, rotated_perp - 6.0);
        let (_, horizontal_perp) = glyph_axis_coords(&horizontal, (1.0, 0.0));
        assert_eq!(
            horizontal_perp, rotated_perp,
            "the two glyphs must be perpendicular-coincident for this test to bite"
        );
        let page = page_of("AB", vec![horizontal, rotated]);
        let lines = build_visual_lines(&page.glyphs);
        assert_eq!(lines.len(), 2, "different writing axes must not merge");
    }

    /// Three upright body lines and one quarter-turn margin stamp: the
    /// smallest page on which the three orderings that matter here all
    /// disagree. The stamp's own perpendicular coordinate is a negated x,
    /// so the clustering feeder sorts it below every body line and creates
    /// its cluster last, while the cross-line sort ranks it by its y in
    /// the page frame and emits it first. 31 upright glyphs against 17
    /// stamp glyphs keeps the page frame horizontal.
    fn mixed_direction_glyphs() -> Vec<Glyph> {
        let upright = |text: &str, y: f64| {
            text.chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::translate(60.0, y),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut glyphs = upright("Alpha one", 760.0);
        glyphs.extend(upright("Bravo two", 740.0));
        glyphs.extend(upright("Charlie three", 720.0));
        glyphs.extend(
            "CONFIDENTIAL COPY"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(
                        character,
                        index as f64 * 9.5,
                        Matrix::rotate_degrees(90).multiply(Matrix::translate(50.0, 700.0)),
                    )
                }),
        );
        glyphs
    }

    #[test]
    fn rotated_page_records_one_visual_line_with_its_own_direction() {
        // Three glyphs advancing up the page at a fixed column.
        let glyphs = "Rot"
            .chars()
            .enumerate()
            .map(|(index, character)| {
                make_rotated_glyph(character, 40.0, 100.0 + index as f64 * 9.5)
            })
            .collect::<Vec<_>>();
        let page = page_of("Rot", glyphs);
        assert_eq!(
            page.glyph_lines,
            vec![Some(0), Some(0), Some(0)],
            "a quarter-turn run is one visual line"
        );
        assert_eq!(
            page.line_dirs,
            vec![(0.0, 1.0)],
            "the line direction runs up the page"
        );

        // The page above cannot tell own-direction from page-frame: with a
        // single line the dominant direction *is* that line's direction, so
        // reporting the frame for every line would pass. A mixed page can:
        // its frame is horizontal, and exactly one of its lines is not.
        let page = page_of("", mixed_direction_glyphs());
        let vertical = page
            .line_dirs
            .iter()
            .filter(|(dx, _dy)| dx.abs() < 0.5)
            .count();
        assert_eq!(
            vertical, 1,
            "the stamp must report its own axis, got {:?}",
            page.line_dirs
        );
    }

    #[test]
    fn line_indices_follow_display_order_not_cluster_order() {
        let glyphs = mixed_direction_glyphs();
        let clusters = build_visual_lines(&glyphs);
        assert_eq!(clusters.len(), 4, "three body lines and one stamp");
        assert_eq!(
            clusters[3].dir,
            (0.0, 1.0),
            "the stamp must cluster last for this test to bite: recording the \
             index before the cross-line sort would number it 3"
        );

        let page = page_of("", glyphs);
        assert_eq!(
            page.glyph_lines[page.glyphs.len() - 1],
            Some(0),
            "but the stamp is the first line the display string emits"
        );

        // Oracle rather than a hand-written vector: a glyph's recorded line
        // is the number of line breaks that precede it in the display
        // string. That is the whole contract, and it assumes nothing about
        // angles, line counts, or which internal pass produced the order.
        let mut line_breaks = 0u32;
        for (position, character) in page.display_chars.iter().enumerate() {
            if *character == '\n' {
                line_breaks += 1;
                continue;
            }
            let Some(glyph_index) = page.display_to_glyph[position] else {
                continue;
            };
            assert_eq!(
                page.glyph_lines[glyph_index],
                Some(line_breaks),
                "display position {position} ({character:?}) reports the wrong line"
            );
        }
        assert_eq!(line_breaks, 3, "four lines means three breaks");
    }

    #[test]
    fn horizontal_rows_report_their_display_line() {
        // A smoke test for the common case, and nothing more: on a page
        // whose lines share one writing direction the clustering feeder
        // already visits them top down, so cluster order and display order
        // agree by accident and this would still pass if the line index
        // were recorded before the cross-line sort. The invariant itself
        // is pinned by `line_indices_follow_display_order_not_cluster_order`.
        let mut glyphs = "cd"
            .chars()
            .enumerate()
            .map(|(index, character)| make_glyph(character, index as f64 * 10.0, 0.0))
            .collect::<Vec<_>>();
        glyphs.extend(
            "ab".chars()
                .enumerate()
                .map(|(index, character)| make_glyph(character, index as f64 * 10.0, 40.0)),
        );
        let page = page_of("cdab", glyphs);
        assert_eq!(page.text, "ab\ncd", "the upper row reads first");
        assert_eq!(
            page.glyph_lines,
            vec![Some(1), Some(1), Some(0), Some(0)],
            "each glyph reports the display line it was emitted on"
        );
        assert_eq!(
            page.line_dirs,
            vec![(1.0, 0.0), (1.0, 0.0)],
            "both rows are horizontal"
        );
    }

    #[test]
    fn invisible_glyphs_join_no_visual_line() {
        // Invisible glyphs are kept for redaction but excluded from the
        // visual pass, so they have no line to report.
        let mut hidden = make_glyph('x', 30.0, 0.0);
        hidden.visible = false;
        let page = page_of(
            "abx",
            vec![
                make_glyph('a', 0.0, 0.0),
                make_glyph('b', 10.0, 0.0),
                hidden,
            ],
        );
        assert_eq!(page.text, "ab", "an invisible glyph is not displayed");
        assert_eq!(
            page.glyph_lines,
            vec![Some(0), Some(0), None],
            "the excluded glyph has no visual line"
        );
    }

    #[test]
    fn glyph_helper_uses_a_realistic_intra_word_advance() {
        // Guards the whole search-index test suite: the helper lays glyphs
        // at pitch 10.0, so its advance must leave a gap far below any
        // word-break threshold. A gap of 2.0 injects a space between every
        // letter once the threshold drops below 0.167 of the glyph height.
        let first = make_glyph_with_height('a', 0.0, 0.0, 12.0);
        let second = make_glyph_with_height('b', 10.0, 0.0, 12.0);
        let gap = second.bbox.x - first.bbox.max_x();
        assert!(
            gap < 12.0 * WORD_GAP_HEIGHT_RATIO,
            "intra-word gap {gap} must stay under the word-break threshold"
        );
    }

    #[test]
    fn word_gap_threshold_splits_wide_gaps_and_keeps_tight_ones() {
        // Glyph height is 12.0, so the threshold is 12.0 * 0.12 = 1.44.
        // A 0.6pt gap is intra-word; a 3.0pt gap is a word break.
        let tight = page_of(
            "ab",
            vec![
                make_glyph_with_height('a', 0.0, 0.0, 12.0),
                make_glyph_with_height('b', 10.1, 0.0, 12.0),
            ],
        );
        assert_eq!(tight.text, "ab", "tight gap must not split");

        // The content stream drew two glyphs and no space, so the two
        // fields must disagree here: the inferred break belongs to the
        // visual string only, and the content-order string is what a
        // caller asking for `TextOrder::ContentStream` gets back.
        let wide = page_of(
            "ab",
            vec![
                make_glyph_with_height('a', 0.0, 0.0, 12.0),
                make_glyph_with_height('b', 12.5, 0.0, 12.0),
            ],
        );
        assert_eq!(wide.text, "a b", "wide gap must split");
        assert_eq!(
            wide.content_order_text, "ab",
            "an inferred word break must not leak into the content-stream string"
        );
    }

    #[test]
    fn word_gap_ratio_stays_inside_the_measured_plateau() {
        // The pair above pins behaviour at one gap each side of the current
        // ratio, which any value in a wide range would satisfy. The ratio
        // itself was not chosen from those two glyphs: it comes from
        // sweeping the real-document differential corpus against poppler,
        // where every gate stays green from 0.08 to 0.18 and words start
        // joining above 0.20. Assert the plateau directly so a tuning pass
        // that walks the ratio out of the measured band fails here rather
        // than only on a corpus this repository cannot commit.
        assert!(
            (0.08..=0.18).contains(&WORD_GAP_HEIGHT_RATIO),
            "word gap ratio {WORD_GAP_HEIGHT_RATIO} left the measured 0.08 to 0.18 plateau"
        );
    }

    #[test]
    fn search_handles_multibyte_utf8_characters() {
        // Text: "café and tea" — 'é' is 2 bytes in UTF-8, which used to cause
        // byte-vs-char offset mismatch in normalized_to_display.
        let glyphs: Vec<Glyph> = "café and tea"
            .chars()
            .enumerate()
            .map(|(i, c)| make_glyph(c, i as f64 * 10.0, 100.0))
            .collect();
        let page = page_of("café and tea", glyphs);
        let matches = search_page_text(&page, "and");
        assert_eq!(matches.len(), 1, "should find exactly one 'and'");
        assert_eq!(
            matches[0].text, "and",
            "match text should be 'and', not a shifted substring"
        );
    }

    /// Convenience wrapper: search `lines` with `word_boundary` on.
    fn boundary_matches(page: &ExtractedPageText, query: &str) -> Vec<TextMatch> {
        search_page_text_with_options(
            page,
            query,
            &SearchOptions {
                word_boundary: true,
            },
        )
    }

    #[test]
    fn word_boundary_rejects_a_match_glued_to_a_word() {
        let page = page_of_lines(&["Secret Alpha", "Beta Gamma"]);
        assert_eq!(
            search_page_text(&page, "eta").len(),
            1,
            "without the option `eta` is still a substring of `Beta`"
        );
        assert!(
            boundary_matches(&page, "eta").is_empty(),
            "`eta` sits inside `Beta`, so a bounded search must reject it"
        );
        assert_eq!(
            boundary_matches(&page, "beta")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["Beta"],
            "the whole word is still found, in the page's own case"
        );
        // A word at the very start and at the very end of the page text
        // has no neighbouring character at all, which accepts.
        assert_eq!(boundary_matches(&page, "secret").len(), 1, "page start");
        assert_eq!(boundary_matches(&page, "gamma").len(), 1, "page end");
    }

    #[test]
    fn word_boundary_checks_only_the_sides_whose_query_edge_is_alphanumeric() {
        let page = page_of_lines(&["a(secret)b"]);
        // Both edges of the query are punctuation, so neither side is
        // tested and the surrounding letters do not reject the match.
        assert_eq!(
            boundary_matches(&page, "(secret)").len(),
            1,
            "a query that carries its own separators demands no others"
        );
        // Only the leading edge is punctuation. The trailing `t` is still
        // tested, and the `)` after it is not alphanumeric, so it passes.
        assert_eq!(
            boundary_matches(&page, "(secret").len(),
            1,
            "the tested side is the one whose query edge is a letter"
        );
        // The trailing `1` is alphanumeric and so is the `2` after it.
        let digits = page_of_lines(&["ref-12"]);
        assert!(
            boundary_matches(&digits, "-1").is_empty(),
            "digits are alphanumeric, so a truncated number is glued"
        );
        assert_eq!(
            boundary_matches(&digits, "-12").len(),
            1,
            "the whole number reaches the end of the text"
        );
    }

    #[test]
    fn word_boundary_reads_the_joined_normalized_text() {
        // The line break between the two lines normalizes to one space,
        // so it separates words even though no space glyph exists.
        let split = page_of_lines(&["alpha", "beta"]);
        assert_eq!(
            boundary_matches(&split, "alpha").len(),
            1,
            "a line break is a word separator"
        );
        // A hyphenation join makes one word out of two lines, so the
        // halves are no longer words of their own.
        let joined = page_of_lines(&["Over-", "flow"]);
        assert_eq!(
            boundary_matches(&joined, "overflow").len(),
            1,
            "the joined word is what the bounded search sees"
        );
        assert!(
            boundary_matches(&joined, "over").is_empty(),
            "half of a joined word is not a word"
        );
        // The query is normalized and trimmed before its edges are read,
        // so padding does not turn the edges into whitespace and disable
        // the test.
        assert!(
            boundary_matches(&split, " eta ").is_empty(),
            "a padded query is trimmed before its edge characters are read"
        );
    }

    #[test]
    fn word_boundary_keeps_an_accepted_match_that_starts_inside_a_rejected_one() {
        // `a-a` overlaps itself, so on `xa-a-a` the first occurrence
        // (rejected, glued to `x`) covers the start of the second
        // (accepted, preceded by a dash). Resuming past the rejected span
        // rather than past its first character would drop the good one.
        let page = page_of_lines(&["xa-a-a"]);
        let found = boundary_matches(&page, "a-a");
        assert_eq!(
            found.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["a-a"],
            "the accepted occurrence overlapping a rejected one survives"
        );
    }

    #[test]
    fn search_index_byte_alignment() {
        // Verify that normalized_to_display has exactly one entry per byte
        let glyphs: Vec<Glyph> = "aé b"
            .chars()
            .enumerate()
            .map(|(i, c)| make_glyph(c, i as f64 * 10.0, 100.0))
            .collect();
        let page = page_of("aé b", glyphs);
        for fold_case in [true, false] {
            let index = build_search_index(&page, fold_case);
            assert_eq!(
                index.normalized_to_display.len(),
                index.normalized_text.len(),
                "normalized_to_display should have one entry per byte of normalized_text \
                 (fold_case = {fold_case})"
            );
        }
    }

    /// Convenience wrapper: regex-search `page` with default options.
    fn regex_matches(page: &ExtractedPageText, pattern: &str) -> Vec<TextMatch> {
        search_page_regex(page, pattern, &SearchOptions::default()).expect("pattern should compile")
    }

    #[test]
    fn the_two_indexes_differ_only_in_case() {
        // Same join mask, same whitespace collapsing, same display map:
        // the folded index is the unfolded one lowercased, and nothing
        // else. `Over-` / `flow` exercises the hyphenation join, and the
        // `É` is multi-byte on both sides so the map lengths would drift
        // if either build lost the per-byte invariant.
        let page = page_of_lines(&["Over-", "flow ÉTA"]);
        let folded = build_search_index(&page, true);
        let cased = build_search_index(&page, false);
        assert_eq!(cased.normalized_text, "Overflow ÉTA");
        assert_eq!(folded.normalized_text, "overflow éta");
        assert_eq!(folded.joined, cased.joined);
        assert_eq!(
            folded.normalized_to_display, cased.normalized_to_display,
            "É and é are both two bytes, so the two maps stay in step here"
        );
    }

    #[test]
    fn regex_matches_uppercase_the_folded_index_would_hide() {
        let page = page_of_lines(&["Secret Alpha", "Beta Gamma"]);
        // The whole point of the case-preserving index: on the folded one
        // this class could never match anything, silently.
        assert_eq!(
            regex_matches(&page, "[A-Z][a-z]+")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["Secret", "Alpha", "Beta", "Gamma"],
        );
        // A literal search still folds, which is its documented contract.
        assert_eq!(search_page_text(&page, "SECRET").len(), 1);
        // And case-insensitive regex matching is available by asking for
        // it, which is only meaningful because the haystack kept its case.
        assert_eq!(regex_matches(&page, "(?i)secret").len(), 1);
        assert_eq!(regex_matches(&page, "secret").len(), 0);
    }

    #[test]
    fn regex_finds_a_structured_identifier_across_a_line_break() {
        // An IBAN-shaped pattern, with the identifier split over two rows
        // so the match has to run through the collapsed line break. The
        // pattern spells that break as the single space the index
        // guarantees, which is the whole reason `\s` needs no quantifier
        // here: a run of whitespace is never more than one character.
        let page = page_of_lines(&["Iban IT60X05428", "11101000000123456 fine"]);
        let found = regex_matches(&page, r"IT\d{2}[A-Z]\d{5} ?\d{10,}");
        assert_eq!(
            found.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["IT60X05428 11101000000123456"],
            "the match spans the row break and reports the page's own text"
        );
        assert!(
            found[0].quads.len() >= 2,
            "a match spanning two rows paints at least one quad per row"
        );
    }

    #[test]
    fn regex_rejects_a_pattern_it_cannot_answer() {
        let page = page_of_lines(&["alpha"]);
        let options = SearchOptions::default();

        // Unsupported construct: a lookaround. The regex crate's own
        // message has to reach the caller so the reason is actionable.
        let error = search_page_regex(&page, "(?=alpha)", &options).expect_err("should reject");
        assert!(
            matches!(&error, PdfError::UnsupportedOption(message) if message.contains("look-around")),
            "unexpected error: {error}"
        );
        assert!(search_page_regex(&page, "[unclosed", &options).is_err());

        // Not asserted here: whether `\p{Lu}` compiles. This crate asks
        // for regex without `unicode-gencat`, so it does not in the
        // shipped browser bundle, but cargo unifies features across a
        // build and proptest pulls the full Unicode tables into the
        // workspace test graph, where the same call succeeds. Pinning
        // either answer would pin the dependency graph rather than this
        // engine. Whichever way a build lands, the failure is an
        // UnsupportedOption carrying the regex crate's own message, and
        // that is what the two assertions above cover.
    }

    #[test]
    fn regex_rejects_only_the_patterns_with_no_newline_free_match() {
        let page = page_of_lines(&["alpha", "beta"]);
        let options = SearchOptions::default();

        // A newline can never appear in the index, so a pattern whose
        // every match would run through one can never match anything: an
        // unanswerable question rather than an empty result. Every
        // spelling of the codepoint has to be caught, which is why the
        // test reads the compiled pattern rather than its text.
        for pattern in [
            r"alpha\nbeta",
            "alpha\nbeta",
            r"[\n]",
            r"\n",
            r"\n+",
            r"a{1,2}\n",
            r"\x0a",
            r"\u{000a}",
            r"[\n][\n]",
            r"(\n)",
        ] {
            let error = search_page_regex(&page, pattern, &options)
                .expect_err("a newline-only pattern must be rejected");
            assert!(
                matches!(&error, PdfError::UnsupportedOption(message) if message.contains("newline")),
                "unexpected error for {pattern:?}: {error}"
            );
        }

        // The other half of the contract, and the reason neither a
        // textual scan nor a "can it match a newline" test will do. Some
        // of these mention the newline and some hold it inside a wider
        // set, and every one of them has matches that are not newlines,
        // so every one of them is a query this page can answer.
        for pattern in [
            r"[^\n]+",
            r"\\n",
            r"[^\n]",
            r"(?-s).",
            r".",
            r"(?s).",
            r"[\x00-\x20]",
            r"\s",
            r"\s+",
            r"alpha\sbeta",
            r"\S+",
            r"\d",
            r"\D",
            r"\w+",
            r"\W",
            r"[[:space:]]",
            r"[^a]",
            r"alpha beta",
            r"alpha ?beta",
            r"alpha[ ]beta",
            // A repetition that may be skipped matches the empty string,
            // which contains no newline.
            r"\n*",
            r"\n?",
            // One branch with a newline-free match is enough.
            r"\n|alpha",
        ] {
            assert!(
                search_page_regex(&page, pattern, &options).is_ok(),
                "{pattern:?} has a newline-free match and must be accepted"
            );
        }

        // The whole point of the narrower rule: `\s` is a class that
        // holds the newline, but what it matches on this page is the
        // collapsed row break, and refusing it would refuse a query that
        // works.
        assert_eq!(
            regex_matches(&page, r"alpha\sbeta")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["alpha beta"],
            "`\\s` matches the single space a line break collapses to"
        );
        assert_eq!(regex_matches(&page, "alpha beta").len(), 1);
        // `(?s)` widens the dot to take in a newline the page does not
        // have, which makes it a no-op here rather than a problem.
        assert_eq!(
            regex_matches(&page, r"(?s).+")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["alpha beta"],
        );

        // `[^\n]+` is the rest-of-line idiom, and on a haystack that is
        // one line it takes the whole page.
        assert_eq!(
            regex_matches(&page, r"[^\n]+")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["alpha beta"],
        );
    }

    #[test]
    fn regex_reports_a_syntax_error_ahead_of_the_newline_refusal() {
        // `[\n` is both malformed and, read as far as it goes,
        // newline-only. Compilation runs first so the caller is told the
        // thing they can act on: the class is unclosed.
        let page = page_of_lines(&["alpha"]);
        let error = search_page_regex(&page, r"[\n", &SearchOptions::default())
            .expect_err("an unclosed class must be rejected");
        let PdfError::UnsupportedOption(message) = &error else {
            panic!("unexpected error: {error}");
        };
        assert!(
            message.contains("invalid search pattern"),
            "the syntax error is the actionable one: {message}"
        );
        assert!(
            !message.contains("collapsed to a single space"),
            "the newline refusal must not shadow a syntax error: {message}"
        );
    }

    #[test]
    fn regex_refuses_a_pattern_that_compiles_to_an_oversized_program() {
        let page = page_of_lines(&["alpha"]);
        let options = SearchOptions::default();
        // Thirteen characters of input, and without the cap a program
        // far past it. A browser tab is the wrong place to find that out.
        let error = search_page_regex(&page, "(?:ab){65535}", &options)
            .expect_err("an oversized program must be rejected");
        assert!(
            matches!(&error, PdfError::UnsupportedOption(message) if message.contains("limit")),
            "unexpected error: {error}"
        );
        // The cap is generous enough that an ordinary pattern with a
        // bounded repetition is unaffected.
        assert!(search_page_regex(&page, "(?:ab){64}", &options).is_ok());
    }

    #[test]
    fn regex_drops_zero_width_matches_without_spinning() {
        let page = page_of_lines(&["ab cd"]);
        // `a*` matches the empty string at every position. Every one of
        // those spans no glyph, so there is nothing to redact; the only
        // real match is the `a` itself.
        assert_eq!(
            regex_matches(&page, "a*")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["a"],
        );
        // A lone `\b` is zero-width everywhere and nowhere else, so it
        // must return nothing rather than a match per word edge.
        assert!(regex_matches(&page, r"\b").is_empty());
        assert!(regex_matches(&page, "").is_empty());

        // The empty matches a zero-width pattern reports land between
        // UTF-8 code units as readily as between characters, and the
        // recovery path indexes `normalized_to_display` by byte. A page
        // of multi-byte characters is where a dropped match would turn
        // into a panic instead of an empty result.
        let multibyte = page_of_lines(&["Æther Ærø", "Ärger"]);
        assert!(regex_matches(&multibyte, "x*").is_empty());
        assert!(regex_matches(&multibyte, r"\b").is_empty());
        assert_eq!(
            regex_matches(&multibyte, "Æ+")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["Æ", "Æ"],
            "a real match on the same page still recovers its geometry"
        );
    }

    #[test]
    fn regex_composes_with_the_word_boundary_option() {
        let page = page_of_lines(&["Beta Gamma"]);
        let bounded = SearchOptions {
            word_boundary: true,
        };
        assert_eq!(
            regex_matches(&page, "eta").len(),
            1,
            "without the option the pattern is a substring search"
        );
        assert!(
            search_page_regex(&page, "eta", &bounded)
                .expect("pattern should compile")
                .is_empty(),
            "the boundary filter reads the matched text's own edges"
        );
        assert_eq!(
            search_page_regex(&page, "[A-Z]\\w+", &bounded)
                .expect("pattern should compile")
                .iter()
                .map(|found| found.text.as_str())
                .collect::<Vec<_>>(),
            ["Beta", "Gamma"],
        );
    }

    #[test]
    fn regex_word_boundary_option_diverges_from_the_crates_own_boundary() {
        // Pinned because a caller combining the two will hit it: `\b` is
        // defined over `\w`, which includes `_`; this option is defined
        // over char::is_alphanumeric, which does not.
        let page = page_of_lines(&["x_secret_y"]);
        let bounded = SearchOptions {
            word_boundary: true,
        };
        assert_eq!(
            search_page_regex(&page, "secret", &bounded)
                .expect("pattern should compile")
                .len(),
            1,
            "an underscore is a boundary for the option"
        );
        assert!(
            regex_matches(&page, r"\bsecret\b").is_empty(),
            "an underscore is a word character for the regex crate"
        );
    }

    /// A page of stacked lines, 20pt apart so the line grouper never
    /// merges two of them, with each line's glyphs on a 10pt pitch so no
    /// gap reaches the synthetic-space threshold. The display string is
    /// therefore the lines joined by exactly one `'\n'`, which is the
    /// input the joining rules are written against.
    fn page_of_lines(lines: &[&str]) -> ExtractedPageText {
        let mut glyphs = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            for (column, character) in line.chars().enumerate() {
                glyphs.push(make_glyph(
                    character,
                    column as f64 * 10.0,
                    100.0 - row as f64 * 20.0,
                ));
            }
        }
        page_of(&lines.join("\n"), glyphs)
    }

    #[test]
    fn join_mask_marks_only_line_break_artefacts() {
        for (display, expected, what) in [
            (
                "Over-\nflow",
                "....##....",
                "a word-internal hyphen takes the line break with it",
            ),
            (
                "Cantabile -\nAndante",
                "..........#........",
                "a spaced line-end dash is elided, the break is not",
            ),
            (
                "alpha - beta",
                "............",
                "a mid-line spaced dash is a real dash",
            ),
            (
                "over-\n flow",
                "...........",
                "a next line starting with a space did not hyphenate",
            ),
            (
                "2024-\n2025",
                "..........",
                "a dash between digits is a range, not a hyphenation",
            ),
            (
                "2024 -\n2025",
                ".....#.....",
                "a space in front makes the same dash a line-end mark, \
                 whatever follows the break",
            ),
            (
                "trailing-",
                ".........",
                "a dash with no line break after it stays",
            ),
            (
                "so\u{00AD}ft",
                "..#..",
                "a soft hyphen is invisible wherever it sits",
            ),
            (
                "Redac\u{00AD}\ntion",
                ".....##....",
                "a soft hyphen at a line end takes the break with it",
            ),
            (
                "a \u{00AD} b",
                "..#..",
                "a lone soft hyphen leaves both spaces to the collapse rule",
            ),
        ] {
            let chars = display.chars().collect::<Vec<_>>();
            let got = super::build_join_mask(&chars)
                .into_iter()
                .map(|skipped| if skipped { '#' } else { '.' })
                .collect::<String>();
            assert_eq!(got, expected, "{what} ({display:?})");
        }
    }

    #[test]
    fn hyphenated_and_dash_split_words_join_in_the_index() {
        for (lines, normalized, query, text, quads, what) in [
            (
                vec!["Over-", "flow"],
                "overflow",
                "overflow",
                "Overflow",
                2,
                "a hyphenated word reads as one word",
            ),
            (
                vec!["Cantabile -", "Andante"],
                "cantabile andante",
                "cantabile andante",
                "Cantabile Andante",
                2,
                "an elided dash leaves exactly one space behind",
            ),
            (
                vec!["so\u{00AD}ft"],
                "soft",
                "soft",
                "soft",
                1,
                "a soft hyphen never reaches the index",
            ),
            (
                vec!["Redac\u{00AD}", "tion"],
                "redaction",
                "redaction",
                "Redaction",
                2,
                "a soft hyphen at a line end joins both halves",
            ),
            (
                vec!["a \u{00AD} b"],
                "a b",
                "a b",
                "a b",
                1,
                "skipping a soft hyphen must not double the space around it",
            ),
        ] {
            let page = page_of_lines(&lines);
            let index = build_search_index(&page, true);
            assert_eq!(index.normalized_text, normalized, "{what}");
            let matches = search_page_text(&page, query);
            assert_eq!(matches.len(), 1, "{what}: {matches:?}");
            assert_eq!(matches[0].text, text, "{what}");
            assert_eq!(matches[0].quads.len(), quads, "{what}");
        }
    }

    #[test]
    fn a_mid_line_spaced_dash_is_never_elided() {
        // The elision rule exists for a dash a line break follows. The
        // same dash inside a line separates two words on purpose, and
        // eliding it would invent an adjacency the page does not have.
        let page = page_of_lines(&["alpha - beta"]);
        assert_eq!(
            build_search_index(&page, true).normalized_text,
            "alpha - beta"
        );
        assert!(
            search_page_text(&page, "alpha beta").is_empty(),
            "a mid-line dash must keep the two words apart"
        );
    }

    #[test]
    fn search_index_byte_alignment_survives_joining() {
        // The joining pass is the one thing that can break the invariant
        // the whole recovery path rests on, and a multi-byte character
        // next to a join is where an off-by-one would land.
        let page = page_of_lines(&["Caf\u{00E9} over-", "flo\u{00AD}w \u{00E8}"]);
        let index = build_search_index(&page, true);
        assert_eq!(
            index.normalized_text, "café overflow è",
            "the page should join into one word and keep its accents"
        );
        assert_eq!(
            index.normalized_to_display.len(),
            index.normalized_text.len(),
            "one entry per byte of normalized_text, joins included"
        );
        assert!(
            index
                .normalized_to_display
                .windows(2)
                .all(|pair| pair[0] <= pair[1]),
            "skipping display characters must leave the mapping monotonic: {:?}",
            index.normalized_to_display
        );
    }

    #[test]
    fn coalesces_adjacent_glyph_quads_into_match_regions() {
        // Three 9.5 x 12.0 glyphs on one baseline: A and B touch, C sits
        // 30.7pt past B. The word-gap rule (0.12 of the height, 1.44pt)
        // puts a space before C, and the merge rule (0.8 of it, 9.6pt)
        // splits the run there, so the match covers "AB" and "C" with the
        // gap between them left alone.
        let glyphs = vec![
            make_glyph('A', 10.0, 20.0),
            make_glyph('B', 19.8, 20.0),
            make_glyph('C', 60.0, 20.0),
        ];
        let page = page_of("ABC", glyphs);
        assert_eq!(page.text, "AB C");

        let matches = search_page_text(&page, "AB C");
        assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
        let quads = &matches[0].quads;
        assert_eq!(quads.len(), 2, "the wide gap must split the run");
        let first = quads[0].bounding_rect();
        assert_eq!(
            first.x, 10.0,
            "without padding, the quad should start at the exact glyph boundary"
        );
        assert_eq!(first.max_x(), 29.3, "the touching glyphs should be merged");
        assert_eq!(quads[1].bounding_rect().x, 60.0);
    }

    #[test]
    fn a_rotated_line_coalesces_into_one_quad_in_its_own_frame() {
        // Three quarter-turn glyphs stacked up a fixed column. Their
        // axis-aligned boxes only touch edge to edge, so a coalescer
        // working in page axes leaves one quad per glyph; measuring the
        // extents along the line's own direction gives a single box, with
        // the first corner pair running along the advance.
        let glyphs = vec![
            make_rotated_glyph('A', 100.0, 200.0),
            make_rotated_glyph('B', 100.0, 209.5),
            make_rotated_glyph('C', 100.0, 219.0),
        ];
        let page = page_of("ABC", glyphs);
        assert_eq!(page.text, "ABC");

        let matches = search_page_text(&page, "ABC");
        assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
        assert_eq!(
            matches[0].quads.len(),
            1,
            "a rotated line is one run, got {:?}",
            matches[0].quads
        );
        let points = matches[0].quads[0].points;
        let expected = [
            (112.0, 200.0),
            (112.0, 228.5),
            (100.0, 228.5),
            (100.0, 200.0),
        ];
        for (index, (x, y)) in expected.into_iter().enumerate() {
            assert!(
                (points[index].x - x).abs() < 1e-9 && (points[index].y - y).abs() < 1e-9,
                "corner {index} should be ({x}, {y}), got {:?}",
                points[index]
            );
        }
        // The quad is tight: 12.0 across the column by 28.5 up it, not the
        // square its own bounding box would suggest for a longer run.
        let bounds = matches[0].quads[0].bounding_rect();
        assert_eq!((bounds.width, bounds.height), (12.0, 28.5));
    }

    #[test]
    fn a_rotated_line_still_splits_on_a_wide_along_baseline_gap() {
        // Same column, but the third glyph is pushed 20pt further up:
        // past the 0.8 * 12.0 merge tolerance measured along the line,
        // not across the page. Splitting has to follow the same axis the
        // coalescing does.
        let glyphs = vec![
            make_rotated_glyph('A', 100.0, 200.0),
            make_rotated_glyph('B', 100.0, 209.5),
            make_rotated_glyph('C', 100.0, 239.0),
        ];
        let page = page_of("ABC", glyphs);
        assert_eq!(page.text, "AB C");

        let matches = search_page_text(&page, "AB C");
        assert_eq!(matches.len(), 1, "expected one match, got {matches:?}");
        assert_eq!(
            matches[0].quads.len(),
            2,
            "the along-baseline gap must split the run, got {:?}",
            matches[0].quads
        );
        assert_eq!(matches[0].quads[0].bounding_rect().max_y(), 219.0);
        assert_eq!(matches[0].quads[1].bounding_rect().y, 239.0);
    }

    #[test]
    fn sub_pt_rows_are_not_merged_by_line_grouper() {
        // Three rows of 6pt Helvetica (bbox.height ≈ 4.8) sitting only
        // 0.5pt apart in y. The previous heuristic capped y-tolerance at
        // 1.0pt and merged all three into a single visual line. The
        // anchor-based check (height_ref * 0.10 = 0.48pt for 6pt glyphs)
        // keeps each row on its own line, so search for "AB" finds zero
        // matches (no adjacency) but each single-letter search hits once.
        let h = 4.8_f64;
        // bbox.y = baseline - 6 * 0.12 = baseline - 0.72
        let row_a_y = 700.0 - 0.72;
        let row_b_y = 699.5 - 0.72;
        let row_c_y = 699.0 - 0.72;
        let glyphs = vec![
            make_glyph_with_height('A', 72.0, row_a_y, h),
            make_glyph_with_height('B', 72.0, row_b_y, h),
            make_glyph_with_height('C', 72.0, row_c_y, h),
        ];
        let page = page_of("ABC", glyphs);
        let matches_ab = search_page_text(&page, "AB");
        assert!(
            matches_ab.is_empty(),
            "rows A and B must be on separate lines (no 'AB' adjacency); got {:?}",
            matches_ab
        );
        for needle in ["A", "B", "C"] {
            let hits = search_page_text(&page, needle);
            assert_eq!(
                hits.len(),
                1,
                "row {needle} must yield exactly one match; got {hits:?}"
            );
        }
    }

    #[test]
    fn mixed_font_same_baseline_glyphs_merge_into_one_line() {
        // 10pt 'H' and 8pt 'W' on the same baseline. Their y-centres
        // differ by 0.56pt (10pt centre = baseline + 2.8, 8pt centre =
        // baseline + 2.24). With height_ref = 8.0 (10pt bbox.height)
        // the tolerance is 0.80pt, so the 8pt glyph merges into the
        // 10pt-anchored line. The two letters appear consecutively in
        // the visual display string so "HW" matches once.
        let glyphs = vec![
            // 10pt: bbox.y = baseline - 1.2 = -1.2, height = 8.0,
            // centre = -1.2 + 4.0 = 2.8 (baseline = 0).
            make_glyph_with_height('H', 10.0, -1.2, 8.0),
            // 8pt: bbox.y = baseline - 0.96 = -0.96, height = 6.4,
            // centre = -0.96 + 3.2 = 2.24. Place W flush against H's
            // right edge (gap 0) so no synthetic space is injected
            // between them in the display string.
            make_glyph_with_height('W', 18.0, -0.96, 6.4),
        ];
        let page = page_of("HW", glyphs);
        let matches = search_page_text(&page, "HW");
        assert_eq!(
            matches.len(),
            1,
            "10pt + 8pt same-baseline glyphs must share a visual line; got {matches:?}"
        );
    }
}
