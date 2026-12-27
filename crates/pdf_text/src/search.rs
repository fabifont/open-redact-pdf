//! Literal and regex search over the visual display, and match geometry.

use std::collections::{BTreeMap, BTreeSet};

use crate::display::{glyph_along_extent, glyph_perp_extent};
use crate::text::{ExtractedPageText, Glyph, SearchOptions, TextMatch};
use pdf_graphics::{Point, Quad};
use pdf_objects::{PdfError, PdfResult};
use regex::RegexBuilder;

/// How the page's characters are written into an index.
///
/// One reading is not enough where the page itself is not certain, and a
/// match missed is text left on the page. So a search runs over every
/// [`Reading`] that gives another text, and reports the union.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reading {
    /// Lowercase, for a literal query.
    fold_case: bool,
    /// Ligatures spelled out, accents composed, quotes and hyphens folded;
    /// see [`PlainText`]. Otherwise the characters as the page has them.
    plain: bool,
    gaps: Gaps,
    /// Whether a dash at the end of a line belongs to the text (`Jean-` /
    /// `Pierre`) or to the line break (`Over-` / `flow`).
    keep_line_end_dash: bool,
}

/// How a gap that can be letter spacing or a word space is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gaps {
    /// Each as the page is shown, which can differ within one line.
    Shown,
    /// Each as the query wants it, for a literal search.
    Either,
    /// All as letter spacing, and a code without a character as nothing.
    Closed,
    /// All as a word space, and a code without a character too.
    Open,
}

#[derive(Debug, Clone)]
pub struct PageSearchIndex<'a> {
    reading: Reading,
    normalized_text: String,
    /// The display characters each byte of `normalized_text` came from, as a
    /// half-open range. Empty for a space that the display does not have.
    normalized_to_display: Vec<(usize, usize)>,
    /// With [`Gaps::Either`], where `normalized_text` may have one space more:
    /// the byte offset, and whether the page as shown has it.
    maybe_spaces: Vec<(usize, bool)>,
    display_chars: &'a [char],
    /// One flag per display character, `true` where the joining pass
    /// decided the character is a line-break artefact rather than text.
    /// Skipped characters are absent from `normalized_text` and from a
    /// match's own text, but they are still inside the display range a
    /// match spans, so their glyphs still carry the match's geometry.
    joined: Vec<bool>,
    /// What `joined` is without `keep_line_end_dash`.
    other_mask: Vec<bool>,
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
///
/// It also goes by what a reader sees and not by how the page spells it:
///
/// - a ligature (`ﬁ`) is its letters, and an accented letter is the same
///   whether it is one character or a letter and an accent;
/// - straight and typographic quotes are equal, and so are the hyphens,
///   dashes and the minus sign;
/// - letter-spaced words are words. Where a gap can be either letter spacing
///   or a word space, both match, each gap by itself;
/// - a code that says no character is skipped or read as a space;
/// - a hyphen at the end of a line is tried as part of the text and as a
///   mark of the line break.
///
/// Accents count: `Muller` does not find `Müller`.
pub fn search_page_text_with_options(
    page: &ExtractedPageText,
    query: &str,
    options: &SearchOptions,
) -> Vec<TextMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    for index in page_readings(page, true) {
        let normalized_query = normalize_search_text(query, index.reading.plain);
        if normalized_query.is_empty() {
            continue;
        }
        let mut found = Vec::new();
        let mut search_offset = 0usize;
        while let Some(range) = index.find(&normalized_query, search_offset) {
            let (start, end) = (range.start, range.end);
            let accepted = !options.word_boundary
                || index.sits_on_word_boundaries(&normalized_query, start, end);
            if accepted {
                found.extend(index.span(start, end));
                search_offset = end;
            } else {
                // Resume one character past a rejected occurrence's start, not
                // past its end. A query that overlaps itself can have an
                // accepted occurrence beginning inside a rejected one, and
                // skipping the whole rejected span would drop that match
                // silently. Accepted matches stay non-overlapping either way,
                // because a rejected occurrence emits nothing.
                search_offset = next_char_boundary(&index.normalized_text, start);
            }
            if search_offset >= index.normalized_text.len() {
                break;
            }
        }
        merge_spans(&mut spans, found);
    }
    matches_from_spans(page, spans)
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
/// The pattern runs over the page as it is and over the page in plain
/// spelling: ligatures as letters, accented letters as one character, every
/// quote as `'` or `"`, every dash as `-`, an ellipsis as three stops. A match
/// in either counts, so a pattern written in plain spelling finds all of
/// them. The pattern itself is not rewritten: one that spells `’` finds only
/// that. Uncertain letter spacing is read as spaces, as none and as the page is
/// shown, but not in every mixture of these, unlike in a literal search. Line-end
/// hyphens are tried both ways.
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
/// Nothing here bounds how long the search takes, and a page with several
/// readings is searched once for each, at most seven times. [`PATTERN_SIZE_LIMIT`]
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

    let mut spans = Vec::new();
    for index in page_readings(page, false) {
        // `find_iter` owns the advancement, which is what keeps a zero-width
        // pattern from spinning: a hand-rolled loop resuming at the match end
        // would never move past an empty match.
        let mut accepted = Vec::new();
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
            accepted.extend(index.span(found.start(), found.end()));
        }
        merge_spans(&mut spans, accepted);
    }
    Ok(matches_from_spans(page, spans))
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

/// A match before it has geometry: the display characters it covers and its
/// text.
///
/// The span is contiguous, so a display character the index skipped but that
/// sits strictly inside it still contributes its glyph. That is what keeps a
/// hyphenated match's dash inside the painted region.
#[derive(Debug)]
struct MatchSpan {
    start: usize,
    end: usize,
    text: String,
}

/// Adds the spans one reading found to those of the readings before it. Both
/// are in reading order, and no span of a list is inside another one of it.
///
/// Readings that agree find the same span, and one that reads less than
/// another finds a part of it, so a span inside another one is dropped. Spans
/// that only overlap both stay: each covers something the other does not.
fn merge_spans(spans: &mut Vec<MatchSpan>, more: Vec<MatchSpan>) {
    let mut at = 0;
    for span in more {
        while spans.get(at).is_some_and(|known| known.end < span.end) {
            at += 1;
        }
        if spans.get(at).is_some_and(|known| known.start <= span.start) {
            continue;
        }
        // What the new span covers lies right before `at`, or at it when the
        // two end together.
        if spans.get(at).is_some_and(|known| known.end == span.end) {
            spans.remove(at);
        }
        while at > 0 && spans[at - 1].start >= span.start {
            at -= 1;
            spans.remove(at);
        }
        spans.insert(at, span);
    }
}

/// Turns spans into matches. A span that carries no drawable glyph at all is
/// dropped rather than reported as a match with no geometry.
fn matches_from_spans(page: &ExtractedPageText, spans: Vec<MatchSpan>) -> Vec<TextMatch> {
    spans
        .into_iter()
        .filter_map(|span| {
            let glyph_indices = page
                .display_to_glyph
                .get(span.start..span.end)?
                .iter()
                .copied()
                .flatten()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let quads = coalesce_match_quads(page, &glyph_indices);
            (!quads.is_empty()).then_some(TextMatch {
                text: span.text,
                page_index: page.page_index,
                quads,
            })
        })
        .collect()
}

/// Fraction of the smaller of the run's and the incoming glyph's
/// perpendicular extent that an along-baseline gap must exceed to break a
/// match into two quads. Wide enough to absorb inter-word spacing, narrow
/// enough that a tab-sized column gap is not painted over.
const MATCH_GAP_HEIGHT_RATIO: f64 = 0.8;

/// A glyph's box in the frame of its line: its extent along the baseline,
/// its extent perpendicular to it, and how far it leans.
///
/// A slanted font matrix (`1 0 0.3 1`) leans the glyph over the foot of the
/// next one. `lean` is the way along the baseline per unit of height, and
/// `along` is measured at the height of the baseline frame's origin, so that
/// neighbours share an edge as they do upright. For an upright glyph `lean`
/// is zero and `along` is simply its extent.
#[derive(Debug, Clone, Copy)]
struct LineBox {
    along: (f64, f64),
    perp: (f64, f64),
    lean: f64,
}

impl LineBox {
    fn new(glyph: &Glyph, dir: (f64, f64)) -> Self {
        let [foot, _, _, head] = glyph.quad.points;
        let along_of = |point: Point| point.x * dir.0 + point.y * dir.1;
        let perp_of = |point: Point| -point.x * dir.1 + point.y * dir.0;
        let rise = perp_of(head) - perp_of(foot);
        let lean = (along_of(head) - along_of(foot)) / rise;
        // A box without a height has no slant, and rounding residue of a
        // rotated line is none.
        let lean = if lean.is_finite() && lean.abs() > 1e-6 {
            lean
        } else {
            0.0
        };
        let along = glyph_along_extent(glyph, dir);
        let shift = lean * perp_of(foot);
        Self {
            along: (along.0 - shift, along.1 - shift),
            perp: glyph_perp_extent(glyph, dir),
            lean,
        }
    }

    fn height(&self) -> f64 {
        self.perp.1 - self.perp.0
    }

    /// The four corners in page space, walked so the first edge runs along
    /// the writing direction. `(along, perp)` maps to
    /// `(along * dx - perp * dy, along * dy + perp * dx)`, the inverse of the
    /// projection that produced the extents. The result is always a
    /// positively-wound parallelogram, because the cross product of its first
    /// two edges is its length times its height, so a consumer that needs a
    /// parallelogram, such as label placement, can never be handed a
    /// degenerate one. For `dir = (1.0, 0.0)` and no lean it reduces to
    /// [`Rect::to_quad`] on the bounding rect.
    fn to_quad(self, dir: (f64, f64)) -> Quad {
        let corner = |along: f64, perp: f64| {
            let along = along + self.lean * perp;
            Point {
                x: along * dir.0 - perp * dir.1,
                y: along * dir.1 + perp * dir.0,
            }
        };
        Quad {
            points: [
                corner(self.along.0, self.perp.0),
                corner(self.along.1, self.perp.0),
                corner(self.along.1, self.perp.1),
                corner(self.along.0, self.perp.1),
            ],
        }
    }
}

/// The matched glyphs of one line, accumulated in that line's own frame.
struct MatchRun {
    area: LineBox,
    /// Furthest pen position the run reached: past the end of `area` by the
    /// last glyph's `trailing_gap`. Decides whether the next glyph continues
    /// the run, and is not part of the quad.
    pen_end: f64,
}

impl MatchRun {
    fn new(glyph: LineBox, trailing_gap: f64) -> Self {
        Self {
            area: glyph,
            pen_end: glyph.along.1 + trailing_gap,
        }
    }

    fn extend(&mut self, glyph: LineBox, trailing_gap: f64) {
        let LineBox { along, perp, .. } = &mut self.area;
        *along = (along.0.min(glyph.along.0), along.1.max(glyph.along.1));
        *perp = (perp.0.min(glyph.perp.0), perp.1.max(glyph.perp.1));
        self.pen_end = self.pen_end.max(glyph.along.1 + trailing_gap);
    }

    /// Whether a glyph continues this run or begins a new one: it has to
    /// follow closely, and to lean the same way, or one shape could not hold
    /// both. Both heights are the line-perpendicular extent, never the
    /// axis-aligned bbox height, so the threshold means the same thing on a
    /// rotated line as on an upright one; for an upright line the two are the
    /// same number.
    fn continues(&self, glyph: LineBox) -> bool {
        let height = self.area.height().min(glyph.height()).max(1.0);
        glyph.along.0 - self.pen_end <= height * MATCH_GAP_HEIGHT_RATIO
            && (glyph.lean - self.area.lean).abs() <= 0.01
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
            let area = LineBox::new(glyph, dir);
            match run.as_mut() {
                Some(current) if current.continues(area) => {
                    current.extend(area, glyph.trailing_gap)
                }
                Some(current) => {
                    quads.push(current.area.to_quad(dir));
                    run = Some(MatchRun::new(area, glyph.trailing_gap));
                }
                None => run = Some(MatchRun::new(area, glyph.trailing_gap)),
            }
        }
        if let Some(current) = run {
            quads.push(current.area.to_quad(dir));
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
/// Only U+002D HYPHEN-MINUS and U+2010 HYPHEN are break marks here. The wider
/// typographic dashes are punctuation, and reading one as a break mark would
/// join two words the page keeps apart.
///
/// The page does not say which hyphen a break added and which the word has
/// anyway (`Jean-` / `Pierre`, `079-` / `555`). With `keep_dash` the dash
/// stays, whichever it is, and a break right between it and a letter or digit
/// goes.
fn build_join_mask(display_chars: &[char], keep_dash: bool) -> Vec<bool> {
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
            dash if fold_character(dash) == '-' => {
                if at(index + 1) != Some('\n') {
                    continue;
                }
                let Some(previous) = index.checked_sub(1).and_then(at) else {
                    continue;
                };
                if keep_dash {
                    joined[index + 1] = previous.is_alphanumeric()
                        && at(index + 2).is_some_and(char::is_alphanumeric);
                } else if !matches!(dash, '-' | '\u{2010}') {
                    continue;
                } else if previous.is_alphabetic() && at(index + 2).is_some_and(char::is_alphabetic)
                {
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

/// The readings of a page a search has to try: the page's own characters,
/// and the plain spelling for each answer to what the page leaves open.
fn page_readings(page: &ExtractedPageText, fold_case: bool) -> Vec<PageSearchIndex<'_>> {
    let mut indexes: Vec<PageSearchIndex<'_>> = Vec::new();
    // The page as it is comes last: where it is in plain spelling already, the
    // index that stays is the one a query is put into plain spelling for.
    for (plain, gaps, keep_line_end_dash) in [
        (true, Gaps::Either, false),
        (true, Gaps::Shown, false),
        (true, Gaps::Closed, false),
        (true, Gaps::Open, false),
        (true, Gaps::Either, true),
        (true, Gaps::Shown, true),
        (true, Gaps::Closed, true),
        (true, Gaps::Open, true),
        (false, Gaps::Shown, false),
    ] {
        // A literal query can decide on each gap by itself, a pattern cannot.
        if plain && fold_case != (gaps == Gaps::Either) {
            continue;
        }
        let reading = Reading {
            fold_case,
            plain,
            gaps,
            keep_line_end_dash,
        };
        let index = build_search_index(page, reading);
        if !indexes
            .iter()
            .any(|known| known.normalized_text == index.normalized_text)
        {
            indexes.push(index);
        }
    }
    indexes
}

/// Folds the page's stored display characters into the normalized form
/// queries are matched against. The display artefacts themselves are not
/// rebuilt here: they were computed once when the page was assembled.
///
/// Literal search folds case, because it promises case-insensitive matching.
/// Regex search does not, because a pattern spells its own case: on a folded
/// haystack `[A-Z]` could never match anything, which is a silent wrong
/// answer rather than an error.
///
/// The readings do not share offsets: folding changes how many bytes a
/// character takes. Never carry an offset from one into another.
fn build_search_index(page: &ExtractedPageText, reading: Reading) -> PageSearchIndex<'_> {
    let joined = build_join_mask(&page.display_chars, reading.keep_line_end_dash);
    let mut text = PlainText::new(reading.fold_case, reading.plain);
    let mut maybe_spaces = Vec::new();
    for (index, character) in page.display_chars.iter().copied().enumerate() {
        // A skipped character leaves the whitespace state exactly as it found
        // it. That is what makes the elision rule work without a rule of its
        // own: the space before an elided dash is already emitted, so the
        // line break behind it collapses into that space rather than adding a
        // second one.
        if joined[index] {
            continue;
        }
        let maybe_space = page.maybe_space[index];
        let doubtful_space = maybe_space && character.is_whitespace();
        let left_open = doubtful_space || (reading.plain && says_no_character(page, index));
        if !left_open {
            text.push(character, (index, index + 1));
        }
        if left_open || maybe_space {
            match reading.gaps {
                Gaps::Either => maybe_spaces.push((text.text.len(), doubtful_space)),
                Gaps::Closed => {}
                Gaps::Shown if !doubtful_space => {}
                // A gap that is not on the page as shown covers nothing.
                _ => text.push(' ', (index + usize::from(!left_open), index + 1)),
            }
        }
    }
    // Every other reading skips what this mask skips.
    let other_mask = build_join_mask(&page.display_chars, false);
    PageSearchIndex {
        reading,
        other_mask,
        normalized_text: text.text,
        normalized_to_display: text.origins,
        maybe_spaces,
        display_chars: &page.display_chars,
        joined,
    }
}

/// Whether the display character is a code without a character, which a match
/// may step over or read as a space: one alone, or one that takes no room.
///
/// Of several in a row that do take room none is stepped over. That is text
/// the font does not let us read, and no match crosses it.
fn says_no_character(page: &ExtractedPageText, index: usize) -> bool {
    // A control character is a code as well: the font has no encoding that
    // would say what it draws.
    let unknown = |at: usize| {
        page.display_chars.get(at).is_some_and(|character| {
            *character == char::REPLACEMENT_CHARACTER
                || (character.is_control() && !character.is_whitespace())
        })
    };
    let takes_no_room =
        || page.display_to_glyph[index].is_some_and(|glyph| page.glyphs[glyph].width_units <= 1.0);
    unknown(index) && (takes_no_room() || !(unknown(index + 1) || unknown(index.wrapping_sub(1))))
}

/// Text under construction in the form that queries are matched against.
/// The page and the query go through the same steps, so what is equal to a
/// reader is equal here.
struct PlainText {
    fold_case: bool,
    plain: bool,
    text: String,
    /// The origin of each byte of `text`, not of each character: every offset
    /// a match reports is a byte offset into `text`, and one entry per
    /// character would shift every mapping after the first multi-byte one.
    origins: Vec<(usize, usize)>,
}

impl PlainText {
    fn new(fold_case: bool, plain: bool) -> Self {
        Self {
            fold_case,
            plain,
            text: String::new(),
            origins: Vec::new(),
        }
    }

    fn push(&mut self, character: char, origin: (usize, usize)) {
        if character.is_whitespace() {
            if !self.text.ends_with(' ') {
                self.emit(' ', origin);
            }
            return;
        }
        if !self.plain {
            self.fold_case_and_emit(character, origin);
            return;
        }
        match character {
            // Invisible: joiners, direction marks, soft hyphens.
            '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' | SOFT_HYPHEN => {}
            mark if is_mark(mark) => self.push_mark(mark, origin),
            _ => match spelled_out(character) {
                Some(letters) => letters
                    .chars()
                    .for_each(|letter| self.fold_case_and_emit(letter, origin)),
                None => self.fold_case_and_emit(fold_character(character), origin),
            },
        }
    }

    /// Puts a combining mark on the letter before it.
    fn push_mark(&mut self, mark: char, origin: (usize, usize)) {
        let composed = self
            .text
            .chars()
            .next_back()
            .and_then(|base| Some((base, compose(base, mark)?)));
        let Some((base, composed)) = composed else {
            self.emit(mark, origin);
            return;
        };
        self.text.pop();
        let first_byte = self.origins.len() - base.len_utf8();
        let start = self.origins[first_byte].0;
        self.origins.truncate(first_byte);
        self.emit(composed, (start, origin.1));
    }

    fn fold_case_and_emit(&mut self, character: char, origin: (usize, usize)) {
        if self.fold_case {
            for folded in character.to_lowercase() {
                self.emit(folded, origin);
            }
        } else {
            self.emit(character, origin);
        }
    }

    fn emit(&mut self, character: char, origin: (usize, usize)) {
        self.text.push(character);
        self.origins
            .extend(std::iter::repeat_n(origin, character.len_utf8()));
    }
}

/// The letters of a ligature, and the stops of an ellipsis.
fn spelled_out(character: char) -> Option<&'static str> {
    Some(match character {
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        'Ĳ' => "IJ",
        'ĳ' => "ij",
        '…' => "...",
        _ => return None,
    })
}

/// One character for all that look alike to a reader and have one key on a
/// keyboard.
fn fold_character(character: char) -> char {
    match character {
        '‘' | '’' | '‚' | '‛' | '′' | 'ʹ' | 'ʼ' | '´' | '`' => '\'',
        '“' | '”' | '„' | '‟' | '″' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{2043}' | '\u{FE63}' | '\u{FF0D}' => '-',
        // The micro sign and the Greek letter.
        'µ' => 'μ',
        '∆' => 'Δ',
        other => other,
    }
}

/// The lowercase letters with an accent: after each combining mark the
/// letters it goes on, each followed by the letter that makes. Latin letters
/// only: Latin-1, Latin Extended-A and Vietnamese.
const COMPOSED: &str = "\
    \u{300}aàeèiìoòuùnǹyỳâầăằêềôồơờưừ\
    \u{301}aáeéiíoóuúyýcćlĺnńrŕsśzźgǵâấăắêếôốơớưứüǘåǻæǽøǿ\
    \u{302}aâeêiîoôuûcĉgĝhĥjĵsŝwŵyŷạậẹệọộ\
    \u{303}aãnñoõiĩuũeẽyỹâẫăẵêễôỗơỡưữ\
    \u{304}aāeēiīoōuūyȳüǖ\
    \u{306}aăeĕgğiĭoŏuŭạặ\
    \u{307}cċeėgġzżaȧoȯ\
    \u{308}aäeëiïoöuüyÿ\
    \u{309}aảeẻiỉoỏuủyỷâẩăẳêểôổơởưử\
    \u{30A}aåuů\
    \u{30B}oőuű\
    \u{30C}cčdďeělľnňrřsštťzžaǎiǐoǒuǔgǧ\
    \u{31B}oơuư\
    \u{323}aạeẹiịoọuụyỵơợưựâậăặêệôộ\
    \u{326}sștț\
    \u{327}cçsşgģkķlļnņrŗtţ\
    \u{328}aąeęiįuųoǫ";

fn is_mark(character: char) -> bool {
    matches!(character, '\u{300}'..='\u{36F}')
}

fn compose(base: char, mark: char) -> Option<char> {
    // The letters without a dot are there to carry an accent.
    let base = match base {
        'ı' => 'i',
        'ȷ' => 'j',
        other => other,
    };
    let small = only_lowercase(base)?;
    let mut letters = COMPOSED.chars();
    letters.find(|known| *known == mark)?;
    let composed = loop {
        let plain = letters.next().filter(|letter| !is_mark(*letter))?;
        let composed = letters.next()?;
        if plain == small {
            break composed;
        }
    };
    if base == small {
        return Some(composed);
    }
    // Not `to_uppercase`: its table is 5 KB of the bundle. In these blocks a
    // capital is next to its small letter or 32 before it, but for one.
    let code = composed as u32;
    [code - 1, code - 32, 'Ÿ' as u32]
        .into_iter()
        .filter_map(char::from_u32)
        .find(|capital| only_lowercase(*capital) == Some(composed))
}

/// The lowercase of a character that has one of a single character.
fn only_lowercase(character: char) -> Option<char> {
    let mut lower = character.to_lowercase();
    lower.next().filter(|_| lower.next().is_none())
}

impl PageSearchIndex<'_> {
    /// The first occurrence of a normalized query at or after `from`.
    fn find(&self, query: &str, from: usize) -> Option<std::ops::Range<usize>> {
        let text = &self.normalized_text;
        if self.maybe_spaces.is_empty() {
            let start = from + text[from..].find(query)?;
            return Some(start..start + query.len());
        }
        let first = query.chars().next()?;
        text[from..]
            .match_indices(first)
            .find_map(|(offset, _)| self.match_at(query, from + offset))
    }

    /// Reads each place that may have a space the way the query has it.
    fn match_at(&self, query: &str, start: usize) -> Option<std::ops::Range<usize>> {
        let mut end = start;
        for byte in query.bytes() {
            if self.normalized_text.as_bytes().get(end) == Some(&byte) {
                end += 1;
            } else if byte != b' ' || self.maybe_space_at(end).is_none() {
                return None;
            }
        }
        Some(start..end)
    }

    /// Whether the text may have a space at a byte offset, and if so whether
    /// it is shown.
    fn maybe_space_at(&self, offset: usize) -> Option<bool> {
        let at = self
            .maybe_spaces
            .binary_search_by_key(&offset, |(at, _)| *at)
            .ok()?;
        Some(self.maybe_spaces[at].1)
    }

    /// [`sits_on_word_boundaries`], where a doubtful gap ends a word if it is
    /// shown as a space. One that is taken for letter spacing does so only for
    /// a match that reads every gap in it as a space: `2` is a word of `1 2 3`,
    /// and `VAL` is none of a letter-spaced `VALE`.
    fn sits_on_word_boundaries(&self, query: &str, start: usize, end: usize) -> bool {
        // The spaces of the query that the text does not have.
        let read_as_spaces = query.len() - (end - start);
        let is_edge = |offset: usize| {
            self.maybe_space_at(offset).is_some_and(|shown| {
                shown
                    || self
                        .maybe_spaces
                        .iter()
                        .filter(|(at, _)| (start + 1..end).contains(at))
                        .count()
                        <= read_as_spaces
            })
        };
        let from = if is_edge(start) { start } else { 0 };
        let to = if is_edge(end) {
            end
        } else {
            self.normalized_text.len()
        };
        sits_on_word_boundaries(
            &self.normalized_text[from..to],
            query,
            start - from,
            end - from,
        )
    }

    /// The match for a byte range of the normalized text. The one place that
    /// turns normalized offsets back into display positions, shared by every
    /// way of producing those offsets.
    fn span(&self, start: usize, end: usize) -> Option<MatchSpan> {
        let start = self.normalized_to_display.get(start)?.0;
        let end = self.normalized_to_display.get(end.checked_sub(1)?)?.1;
        if start >= end {
            return None;
        }
        // The reading that keeps a dash at a line end is there for the text
        // around such a dash. Half a hyphenated word is no word because of it.
        if self.reading.keep_line_end_dash && self.joined[start..end] == self.other_mask[start..end]
        {
            return None;
        }
        Some(MatchSpan {
            start,
            end,
            text: self.match_text(start, end),
        })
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

fn normalize_search_text(input: &str, plain: bool) -> String {
    let mut output = PlainText::new(true, plain);
    for character in input.chars() {
        // Text pasted from a viewer can carry the codes of a font without an
        // encoding along.
        let is_code = character.is_control() && !character.is_whitespace();
        if !(plain && is_code) {
            output.push(character, (0, 0));
        }
    }
    output.text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        Gaps, MatchSpan, Reading, build_search_index, compose, merge_spans, search_page_regex,
        search_page_text, search_page_text_with_options,
    };
    use crate::test_glyphs::{
        make_glyph, make_rotated_glyph, make_transformed_glyph, page_of, page_of_lines,
    };
    use crate::text::{ExtractedPageText, Glyph, SearchOptions, TextMatch};
    use pdf_graphics::Matrix;
    use pdf_objects::PdfError;

    /// The page as it is, which is what the joining rules are tested on.
    fn as_it_is(fold_case: bool) -> Reading {
        Reading {
            fold_case,
            plain: false,
            gaps: Gaps::Shown,
            keep_line_end_dash: false,
        }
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
            let index = build_search_index(&page, as_it_is(fold_case));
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
        let folded = build_search_index(&page, as_it_is(true));
        let cased = build_search_index(&page, as_it_is(false));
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
    fn spans_of_two_readings_merge_into_the_widest_ones() {
        let spans = |ranges: &[(usize, usize)]| {
            ranges
                .iter()
                .map(|(start, end)| MatchSpan {
                    start: *start,
                    end: *end,
                    text: String::new(),
                })
                .collect::<Vec<_>>()
        };
        for (known, more, expected) in [
            (&[][..], &[(1, 3)][..], &[(1, 3)][..]),
            // The same, inside, around, and around with the same end.
            (&[(1, 3)], &[(1, 3)], &[(1, 3)]),
            (&[(1, 5)], &[(2, 4), (4, 5)], &[(1, 5)]),
            (&[(1, 2), (3, 4), (8, 9)], &[(0, 6)], &[(0, 6), (8, 9)]),
            (&[(0, 1), (3, 5)], &[(2, 5)], &[(0, 1), (2, 5)]),
            (&[(2, 4)], &[(2, 6)], &[(2, 6)]),
            // Overlapping only.
            (&[(1, 4), (6, 9)], &[(3, 7)], &[(1, 4), (3, 7), (6, 9)]),
            // Before and after, and one glyph found twice.
            (&[(4, 5)], &[(0, 1), (9, 10)], &[(0, 1), (4, 5), (9, 10)]),
            (&[], &[(2, 3), (2, 3)], &[(2, 3)]),
        ] {
            let mut merged = spans(known);
            merge_spans(&mut merged, spans(more));
            let merged = merged
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>();
            assert_eq!(merged, expected, "{known:?} and {more:?}");
        }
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

    #[test]
    fn the_composition_table_holds_pairs() {
        let mut letters = super::COMPOSED.chars().peekable();
        let mut rows = 0;
        while let Some(mark) = letters.next() {
            assert!(super::is_mark(mark), "{mark:?}");
            rows += 1;
            while letters.peek().is_some_and(|next| !super::is_mark(*next)) {
                let (plain, composed) = (letters.next().unwrap(), letters.next().unwrap());
                assert!(!composed.is_ascii(), "{mark:?} makes {composed:?}");
                assert_eq!(compose(plain, mark), Some(composed));
            }
        }
        assert_eq!(rows, 17);
        for (base, mark, composed) in [
            ('E', '\u{301}', Some('É')),
            ('ı', '\u{301}', Some('í')),
            ('A', '\u{30A}', Some('Å')),
            ('S', '\u{30C}', Some('Š')),
            ('Y', '\u{308}', Some('Ÿ')),
            ('Ê', '\u{301}', Some('Ế')),
            ('x', '\u{301}', None),
            (' ', '\u{301}', None),
            // The next row has a letter for it, and this one has none.
            ('s', '\u{30B}', None),
        ] {
            assert_eq!(compose(base, mark), composed, "{base:?} {mark:?}");
        }
    }

    #[test]
    fn one_spelling_finds_the_other() {
        for (page, query) in [
            ("Café", "cafe\u{301}"),
            ("Cafe\u{301}", "CAFÉ"),
            // Two marks, in the order of canonical decomposition.
            ("Vie\u{323}\u{302}t", "việt"),
            ("Việt", "vie\u{323}\u{302}t"),
            // A mark the table does not have still matches itself.
            ("x\u{305}y", "x\u{305}y"),
            ("oﬃce", "office"),
            ("office", "oﬃce"),
            ("wait…", "wait..."),
            ("don't", "don’t"),
            ("“so”", "\"so\""),
            ("5−3", "5-3"),
            ("zero\u{200B}width", "zerowidth"),
            ("zerowidth", "zero\u{200B}width"),
            ("co\u{AD}op", "co\u{AD}op"),
            ("5 µm", "5 μm"),
        ] {
            let found = search_page_text(&page_of_lines(&[page]), query);
            assert_eq!(found.len(), 1, "{query:?} on {page:?}");
            assert_eq!(found[0].text, page.replace('\u{AD}', ""), "{query:?}");
        }
        assert!(search_page_text(&page_of_lines(&["Café"]), "cafe").is_empty());
        assert!(search_page_text(&page_of_lines(&["abc"]), "\u{200B}").is_empty());
    }

    #[test]
    fn a_match_covers_the_accent_of_its_last_letter() {
        let page = page_of_lines(&["Cafe\u{301} x"]);
        let spans = super::page_readings(&page, true)
            .iter()
            .filter_map(|index| {
                let start = index.normalized_text.find("café")?;
                index.span(start, start + "café".len())
            })
            .map(|span| (span.start, span.end))
            .collect::<Vec<_>>();
        assert_eq!(spans, [(0, 5)], "the mark is the fifth character");
    }

    #[test]
    fn a_page_in_plain_spelling_has_one_reading() {
        let readings = |lines: &[&str]| super::page_readings(&page_of_lines(lines), true).len();
        assert_eq!(readings(&["Pay Nora Quist", "today"]), 1);
        assert_eq!(readings(&["Pay Nora’s bill"]), 2);
        assert_eq!(readings(&["Over-", "flow"]), 2);
        assert_eq!(readings(&["Over-", "flow Nora’s"]), 3);
    }

    #[test]
    fn a_page_is_found_as_it_is_shown() {
        // Three doubtful gaps of 11.2, 12.4 and 11.2 pt: only the middle one
        // is wider than a glyph is high, so only that one shows as a space.
        let glyphs = [('A', 0.0), ('l', 20.7), ('B', 42.6), ('o', 63.3)]
            .map(|(character, x)| make_glyph(character, x, 100.0));
        let page = page_of("AlBo", glyphs.to_vec());
        assert_eq!(page.text, "Al Bo");
        for query in ["Al Bo", "AlBo", "A l B o"] {
            assert_eq!(search_page_text(&page, query).len(), 1, "{query:?}");
        }
        assert_eq!(regex_matches(&page, r"^[A-Z]\w [A-Z]\w$").len(), 1);
    }

    #[test]
    fn unreadable_codes_are_stepped_over_one_at_a_time() {
        let find = |page: &str, query: &str| search_page_text(&page_of_lines(&[page]), query).len();
        assert_eq!(find("Lin\u{FFFD}us", "linus"), 1);
        assert_eq!(find("Lin\u{10}us", "linus"), 1);
        assert_eq!(find("Linus", "lin\u{10}us"), 1);
        assert_eq!(find("Lin\u{3}\u{4}us", "linus"), 0);
        assert_eq!(find("Name\u{FFFD}Nora", "name nora"), 1);
        assert_eq!(find("Lin\u{FFFD}\u{FFFD}us", "linus"), 0);
        assert_eq!(find("Lin\u{FFFD}\u{FFFD}us", "lin\u{FFFD}\u{FFFD}us"), 1);
    }

    #[test]
    fn overlapping_readings_give_each_place_once() {
        // `\w+` finds "of" and "ce" on the page as it is, "office" in plain
        // spelling.
        let page = page_of_lines(&["of\u{FFFD}ce Over-", "flow"]);
        let texts = regex_matches(&page, r"\w+")
            .into_iter()
            .map(|found| found.text)
            .collect::<Vec<_>>();
        assert_eq!(texts, ["of\u{FFFD}ce", "Overflow"]);
        assert_eq!(regex_matches(&page, "Over-flow")[0].text, "Over-flow");
        assert!(regex_matches(&page, r"^flow|-flow$").len() == 1);
    }

    #[test]
    fn a_kept_dash_reading_answers_only_for_text_with_the_dash() {
        let chars = "Jean-\nPierre 079-\n555 so —\nand a -\nb"
            .chars()
            .collect::<Vec<_>>();
        let kept = super::build_join_mask(&chars, true)
            .into_iter()
            .map(|skipped| if skipped { '#' } else { '.' })
            .collect::<String>();
        assert_eq!(kept, ".....#...........#..................");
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
            let got = super::build_join_mask(&chars, false)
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
            let index = build_search_index(&page, as_it_is(true));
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
            build_search_index(&page, as_it_is(true)).normalized_text,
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
        let index = build_search_index(&page, as_it_is(true));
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
    fn a_slanted_run_ends_where_its_first_and_last_glyph_end() {
        // Slant to the right and to the left, upright and turned: the quad
        // has the outer corners of the outer glyphs, whatever the matrix.
        for (degrees, slant) in [(0.0, 0.4), (0.0, -0.3), (30.0, 0.25), (-90.0, -0.5)] {
            let radians: f64 = f64::to_radians(degrees);
            let (cos, sin) = (radians.cos(), radians.sin());
            let matrix = Matrix {
                a: cos,
                b: sin,
                c: slant * cos - sin,
                d: slant * sin + cos,
                e: 200.0,
                f: 300.0,
            };
            let glyphs = "xABCy"
                .chars()
                .enumerate()
                .map(|(index, character)| {
                    make_transformed_glyph(character, index as f64 * 9.5, matrix)
                })
                .collect::<Vec<_>>();
            let page = page_of("", glyphs);
            assert_eq!(page.text, "xABCy", "{degrees} {slant}");
            let found = search_page_text(&page, "abc");
            assert_eq!(found[0].quads.len(), 1, "{degrees} {slant}");
            let [first, last] = [1, 3].map(|index: usize| page.glyphs[index].quad.points);
            let expected = [first[0], last[1], last[2], first[3]];
            for (got, want) in found[0].quads[0].points.iter().zip(expected) {
                assert!(
                    (got.x - want.x).abs() < 1e-9 && (got.y - want.y).abs() < 1e-9,
                    "{degrees} {slant}: {got:?} is not {want:?}"
                );
            }
        }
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
}
