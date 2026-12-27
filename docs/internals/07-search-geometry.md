# Search Geometry and Match Modeling

## 1. The search problem

PDF stores text in content-stream order, which may not match visual (reading) order. In a two-column layout, the content stream may interleave characters from the left column with characters from the right column. A simple left-to-right scan of the raw character sequence would produce nonsense strings and miss every real match.

Search must operate on visual text — the text a reader sees — not on raw content-stream text.

## 2. Visual display construction (`build_visual_display`)

The pipeline begins by converting the flat glyph list produced by the text extractor into a visually ordered sequence of characters. This runs once, in `ExtractedPageText::assemble`, and its two output arrays are stored on the page. Search does not rebuild them, and neither does extraction: both read the same stored arrays, so what a caller reads back and what a query matches against agree by construction rather than by two code paths happening to stay in step. `06-text-system.md §5` describes the same pass from the extraction side.

### `build_visual_lines`

Groups visible glyphs into lines with a greedy pass expressed in each line's own axes, not in the page's:

1. Give every glyph its own writing direction, `glyph_baseline_dir`, taken from the first edge of its quad. That edge is the glyph's advance in page space, so it stays correct for rotated and skewed text where the axis-aligned bounding rect does not. A glyph with a zero advance has no edge to measure and falls back to the horizontal axis.
2. Pre-sort all glyphs by perpendicular coordinate descending, then by along-baseline start ascending, both measured in that glyph's own direction. Deriving both keys from a single glyph keeps the comparator a total order even on a page that mixes writing directions. For horizontal text the keys are exactly `center_y` and `bbox.x`, so nothing about upright documents changed.
3. Walk the sorted list. For each glyph, scan existing lines in order. A glyph joins a line if all three conditions hold:
   - **Same writing axis.** The dot product of the two unit direction vectors exceeds `0.999`, which admits directions within about 2.6 degrees of each other. A glyph rotated away from the line, or running backwards along the same axis, starts a line of its own.
   - **Perpendicular anchor check.** `|glyph_perp − line.anchor_perp| + 1e-6 < height_ref × 0.10`, where `anchor_perp` is the perpendicular coordinate of the first glyph placed on the line (fixed; never updated) and `height_ref` is the maximum glyph height across the line seen on the line so far, or the candidate glyph's height, whichever is larger. The anchor is fixed so the membership window cannot drift as glyphs accumulate.
   - **Restart guard.** The glyph's along-baseline start is at most `1pt` behind the last-placed glyph's. This prevents a left-margin glyph from a lower row from joining a higher row once it passes the earlier row's watermark. It applies *only* to a glyph that is measurably off the line's anchor, more than `SAME_ROW_PERP_EPSILON = 1e-6` away. The guard reads the feeder order as if it were the along-baseline order, and that only holds between glyphs the feeder could actually order: on an off-axis line the projections mix x and y and every glyph agrees with the anchor to within floating-point residue, so the feeder order there is residue, not position. Applying the guard to those glyphs shredded angled lines into one cluster per glyph.
4. If no existing line accepts the glyph, a new line opens with that glyph as its anchor and its direction.

The 10% proportional tolerance accommodates intra-line jitter from mixed-size fonts on the same baseline (e.g. a 10pt + 8pt combination produces a centre delta of ≈ 0.56pt, well within the 0.80pt tolerance under a 10pt anchor) while keeping rows separated by more than one glyph-height-tenth distinct, including sub-1pt leading at small font sizes (a 6pt row 0.5pt below another splits cleanly because `0.5pt > 4.8pt × 0.10 = 0.48pt`).

### Building the display string

After grouping:

1. Sort each line's glyphs by along-baseline start ascending, measured in the line's own direction.
2. Pick one common frame for the whole page with `dominant_line_direction`: bucket the line directions with the same `0.999` tolerance and take the bucket carrying the most glyphs *in total*. Weighing by total glyphs rather than by the longest single line matters because a rotated watermark or a vertical margin stamp is routinely longer than any one body line while being a small fraction of the page; letting it pick the frame ranks every body line by its centre x instead of its y, so the page reads in order of line width. A page with no glyphs, and any page written entirely upright, yields the page's own axes.
3. Sort lines by their average perpendicular coordinate *in that frame*, descending. Measuring in one frame is what makes lines on different axes comparable at all: a line's own perpendicular coordinate is a y for upright text and a signed x for a quarter-turn run.
4. Walk consecutive glyphs within each line. If the gap between the place where the pen was left (the glyph's end plus its `trailing_gap`, so `Tc` and `Tw` are not a gap) and the next glyph's start exceeds `min(prev_height, curr_height).max(1.0) × WORD_GAP_HEIGHT_RATIO`, insert a synthetic space character. `WORD_GAP_HEIGHT_RATIO` is `0.12`, measured against poppler on a real-document corpus: the usable plateau runs from 0.08 to 0.18, with words joining above 0.20. Letter spacing is the exception, see below.
5. Insert a newline character between consecutive lines.

### Letter spacing (`word_gaps`)

A producer can space letters by moving the pen itself, as Chromium does for CSS `letter-spacing`. Then nearly every gap is wider than the threshold and `Nora` would read `N o r a`. `spaced_runs` finds the runs of neighbouring gaps that can be such text, and `word_gaps` judges each run by its own measures. All are in glyph heights (0.8 em), and the height is taken across the line, so a quarter turn reads like upright text.

- **Kerned pairs stay in the run.** `VA` or `To` in text spaced by 0.1 em can be as close as in ordinary text. A gap under the threshold belongs to the run when kerning (at most 0.2) can have made it of the gap beside it.
- **The regular gap** is the one a third of the way up the sorted gaps of the run. A gap up to 0.2 wider is letter spacing. So is one whose distance of starts or of centres is regular, because a form with one box for each character has equal pitches and not equal gaps. A word starts where the pen moved further. If the run draws space glyphs between its words, it has to move 0.4 further.
- **Ordinary words with narrow spaces** are no letter-spaced text: when more gaps are far under the wide ones than there are wide ones, the run is not tracked.
- Gaps wider than one glyph height, and the signs of a formula, still show a space.

Character spacing (`Tc`) is not a gap, with one exception. Ghostscript writes a word space as the `Tc` of a string of two glyphs and takes it back before the next one. So character spacing wider than 0.2 is a space when at most one of the pairs next to it shows a similar gap. The space glyph in `AVA TAR`, whose room `Tc` and `Tw` take back, is kept in the text and marked as doubtful.

`1 2 3` set as three words has the same geometry as `123` letter-spaced, so the answer can be wrong either way. `maybe_space` marks every gap for which that is so, among them every gap of up to 0.2 em, and search tries both readings of each, see §3. Extraction has to choose, and shows letter spacing as nothing.

### Accents (`attach_accents`)

TeX draws `é` as an acute accent, a move back and an `e`; other producers draw a combining mark after the letter. A spacing or combining accent whose centre lies over a letter at most two glyphs away in drawing order is taken off the line, so that one raised over a capital does not make a line of its own, and comes out as the combining mark right after its letter: `e` + U+0301. A dotless `ı` under an accent reads as `i`. The accent keeps its own glyph, so a match over the letter covers both.

### Output

`build_visual_display` returns, besides the line arrays:

- `display_chars: Vec<char>` — the visually ordered character sequence including synthetic spaces and newlines.
- `display_to_glyph: Vec<Option<usize>>` — parallel index array mapping each display position to the originating glyph index (or `None` for synthetic characters).
- `maybe_space: Vec<bool>` — parallel flags for the gaps that can be letter spacing or a space: on a space, synthetic or drawn, that may be none, and on another character that may have a space after it.

All are stored on `ExtractedPageText`, along with `text` (the same characters as a `String`) and the item byte ranges resolved from them.

## 3. Search normalization (`build_search_index`)

The normalized index folds the page's stored `display_chars` into the form queries are matched against. The display artefacts themselves are not rebuilt here:

1. Build the join mask (below) and skip every character it marks.
2. Collapse all runs of whitespace (spaces and newlines) to a single space character. A skipped character leaves the whitespace state exactly as it found it, which is what makes the elision rule work without a rule of its own.
3. Write each character in plain spelling (`PlainText`, below).
4. Lowercase it using `char::to_lowercase()`, which handles multi-character foldings (`İ` lowercases to two characters), **but only when `fold_case` is set**.
5. Build `normalized_to_display`: for each byte of the normalized text, the half-open range of display characters it came from. It is a range because an accented letter comes from two of them.

### Plain spelling

A query is typed on a keyboard and a page is set by a typesetter. The page and a literal query go through the same steps, so what is equal to a reader is equal in the index:

- A ligature is its letters (`ﬁ`, `ﬂ`, `ﬀ`, `ﬃ`, `ﬄ`, `ﬅ`, `ﬆ`, `ĳ`), and `…` is three stops. All letters of a ligature map to its one glyph, so a match on `lower` in `ﬂower` takes the whole ligature: a glyph can only go whole.
- A letter and its combining mark are the composed letter, from a table of Latin-1, Latin Extended-A and Vietnamese (`COMPOSED`). A pair outside the table stays two characters, on both sides.
- Curly quotes, primes, the acute and the grave are `'` or `"`. Hyphens, dashes and the minus sign are `-`. The micro sign is the Greek mu, the increment sign the Greek delta.
- Soft hyphens, joiners and direction marks are nothing.

Accents are not folded: `Muller` does not find `Müller`. This is not NFKC, whose tables would not fit the bundle budget.

### Readings

Some things the page leaves open, and a match missed is text left on the page. So a search builds an index for each `Reading` that gives another text, at most three for a literal query and seven for a pattern, and reports the union of what it finds:

| Question | Readings |
|---|---|
| Is a gap marked `maybe_space` a space? | A literal query decides on each gap by itself (`Gaps::Either`). A pattern runs over three texts: every gap a space, none, and each as extraction shows it |
| What does a code without a character stand for? | nothing, or a space. Only one that stands alone or takes no room; several in a row are text the font does not let us read, and no match crosses them |
| Does a hyphen at a line end belong to the text (`Jean-` / `Pierre`) or to the break (`Over-` / `flow`)? | both |
| Is the page in plain spelling? | yes, and as it is, so that a regex that spells `’` or `ﬁ` finds it |

`merge_spans` drops a span that lies inside another one. The match keeps the page's own characters whichever reading found it.

A literal index is lowercased and a regex index is not. A pattern spells its own case: on a folded haystack `[A-Z]` could never match anything, which is a silent wrong answer rather than an error, and `(?i)` would be meaningless.

The indexes do not share offsets and never may. Folding changes a character's byte length, so an offset carried from one into another lands in the wrong place. Each search resolves its own offsets through its own `normalized_to_display` before anything leaves the function.

### The join mask (`build_join_mask`)

Before any character is emitted, one pass over `display_chars` marks the positions that are line-break artefacts rather than text, so the index can read a word a line break split. Three rules, all decided up front, which is what keeps the emit loop's byte-alignment logic untouched. Only U+002D HYPHEN-MINUS and U+2010 HYPHEN are break marks here, because reading a wider punctuation dash as one would join two words the page keeps apart.

- **Rule A, soft hyphen.** U+00AD is always skipped, wherever it sits, because a producer emits it where a word *may* break and it is never part of the word. A line break immediately after it is skipped with it: a soft hyphen at a line end is exactly the case where the break really did split a word.
- **Rule B, word-internal hyphen (a join).** A `-` between an alphabetic character and a line break whose next line starts alphabetic is a hyphenation mark. The dash *and* the break are both skipped and no space is emitted, so `Over-` / `flow` reads as `overflow`. Both neighbours are tested with `char::is_alphabetic`, which is Unicode-wide rather than ASCII: a producer that hyphenates at all hyphenates in whatever script it set.
- **Rule C, spaced line-end dash (an elision, not a join).** A `-` preceded by whitespace and followed by a line break has *only the dash* skipped. The break still collapses into the space already emitted, so `Cantabile -` / `Andante` reads as `cantabile andante` with the two words kept apart. This is the shape a heading or a clause uses at a line end, where joining the halves would invent a word.

The two dash rules guard their neighbours differently on purpose. Rule B demands letters on both sides, so `2024-` / `2025` keeps its dash: that is a range the break happened to fall inside, not a split word. Rule C asks only that a space sit in front of the dash, whatever follows the break, so `2024 -` / `2025` reads as `2024 2025`. Poppler reads both the same way. A dash that no line break follows is a real dash on the page and is left alone, mid-line spaced dashes included: `alpha - beta` keeps its dash, because nothing broke there.

Skipped characters are absent from the normalized text and from a match's own `text`, but they are still inside the display range a match spans, so their glyphs still carry the match's geometry. That is what keeps a hyphenated match's dash inside the painted region: the recovery walks the *contiguous* display span, not the surviving characters.

### When the dash belongs to the text

The page does not say which hyphen a break added and which the word has anyway. So another reading keeps every dash at a line end, and removes only the break when a letter or digit stands on both sides: `Jean-` / `Pierre` is found by `Jean-Pierre` and by `Jeanpierre`, `079-` / `555` by `079-555`, and `Cantabile -` / `Andante` by `Cantabile - Andante` too. A match of this reading counts only when it contains such a dash. Otherwise half of a hyphenated word would pass as a whole word under `word_boundary`.

Extraction is unaffected by all three rules. `PageText::text` is built from `display_chars` and keeps every mark the page prints; the join mask lives in the search index alone.

## 4. The byte-vs-char offset bug (and fix)

Rust's `str::find()` returns **byte** offsets. `str::len()` returns **byte** length. But the original implementation built `normalized_to_display` indexed by **character** position — one entry per Unicode scalar value.

Any multi-byte UTF-8 character in the normalized text (e.g. an accented "é" from a European CV or a German umlauted name) caused `str::find()` to return a byte offset that landed in the middle of the character-indexed array. All match positions after the first multi-byte character were shifted, causing the engine to highlight wrong text.

**Fix:** `normalized_to_display` now has one entry per UTF-8 **byte** of the normalized text. When pushing a character `c` to the normalized string, we push `c.len_utf8()` copies of the corresponding display index into `normalized_to_display`. Byte offset `i` from `str::find()` maps directly to `normalized_to_display[i]`.

## 5. Match finding

Both searches go through the readings of the page, produce byte ranges of each index's normalized text and hand them to the same recovery function, `PageSearchIndex::span`. That function is the only place offsets turn back into display positions, which is what keeps the two paths from drifting. The spans of all readings are merged and then become matches in `matches_from_spans`.

### Literal search (`search_page_text_with_options`)

1. Normalize the query the same way the index was normalized (whitespace collapse, plain spelling, `to_lowercase`), over the **lowercased** index.
2. Find it in the normalized text (`PageSearchIndex::find`) as a byte-offset range `[start, end)`. Where a gap is doubtful the index has no space and remembers the place, and a space of the query matches there. Without such a place this is `str::find()`.
3. If `word_boundary` is set, test the occurrence's edges and reject it if it is glued to a surrounding word. A doubtful gap that is shown as a space ends a word. One taken for letter spacing does so only for a match without letter spacing in it: `2` is a word of `1 2 3`, and `VAL` is none of a letter-spaced `VALE`.
4. Hand the accepted range to the shared recovery.

A rejected occurrence resumes the scan one character past its *start*, not past its end. A query that overlaps itself can have an accepted occurrence beginning inside a rejected one, and skipping the whole rejected span would drop that match silently. Accepted matches stay non-overlapping either way, because a rejected occurrence emits nothing.

### Regex search (`search_page_regex`)

1. Compile the pattern first, so a pattern that is both malformed and newline-only reports the syntax error, which is the more actionable of the two. Compilation is capped by `PATTERN_SIZE_LIMIT` (2 MiB of compiled program) and `PATTERN_DFA_SIZE_LIMIT` (1 MiB of lazy-DFA cache), because a thirteen-character pattern such as `(?:ab){65535}` can otherwise allocate without bound. Those caps bound allocation, not run time; see [13-limitations.md](13-limitations.md) for what they do not buy.
2. Ask whether the pattern has any newline-free match at all, by walking the HIR the pattern compiled to rather than the text it was written as. Deciding it textually cannot work: a scan for `\n` refuses `[^\n]+`, the rest-of-line idiom whose whole meaning is that it does not match a newline, and misses `\x0a` and `\u{000a}`. The walk gets every spelling right at once because the translator has already folded them into the same shape. A pattern with no newline-free match is refused with `UnsupportedOption`; everything else runs.
3. Run `find_iter` over the **case-preserving** index. The iterator owns the advancement, which is what keeps a zero-width pattern from spinning where a hand-rolled loop resuming at the match end would not move.
4. Drop zero-width matches, apply the same `word_boundary` filter over the matched substring's own edges, and hand each surviving range to the shared recovery. A rejected match is only dropped here: `find_iter` owns the advancement and has already moved past its end, so the literal path's resume-one-character-past-the-rejected-start step has no counterpart, and a match nested inside a boundary-rejected one is not recovered on this path. Giving the advancement back is what would let a zero-width pattern spin, so the asymmetry is deliberate.

The analysis over-approximates toward *accepting*: a pattern that fails to parse returns "acceptable" and leaves the already-run compile step to report the real error, and anything else that slips through can only find nothing. That is the safe direction, because refusing a pattern that works is worse than a documented no-match: a caller can recover from a wrong answer they were told about, not from a tool that will not run their query.

### Shared recovery (`PageSearchIndex::span`)

1. Map `start` and `end` through `normalized_to_display` to get display character positions.
2. Walk the **contiguous** display span between them, so a character the join mask skipped but that sits strictly inside the span still contributes its glyph. This is what keeps a hyphenated match's dash inside the painted region.
3. Map display positions through `display_to_glyph` to get glyph indices, skipping `None` entries for synthetic characters.
4. Pass the page and those indices to `coalesce_match_quads` (see section 6 for the direction-aware grouping this uses).
5. Drop the span when it carries no drawable glyph at all, so a run of glyph-less display characters is dropped rather than reported as a match with no geometry.

### The match's own `text`

`TextMatch::text` is rebuilt from the same display span under the same rules the index applies: skipped characters dropped, whitespace runs collapsed to one space, the result trimmed. It is deliberately *not* a raw slice of `PageText::text`, so a caller reads back `Overflow` and `Cantabile Andante` rather than `Over-\nflow` and `Cantabile -\nAndante`. It is always in the page's own case, for both searches, and it can never carry a line break into a field that is rendered inline.

## 6. Quad coalescing

Per-glyph quads are merged into a smaller set of visually coherent highlight quads. The merge happens in each line's own frame, so the result follows the text at every angle rather than only when the text is upright.

### Grouping and sort order

The coalescer takes the match's glyph *indices*, not their quads, so it can read the visual line each glyph joined during page assembly (`glyph_lines`) and that line's writing direction (`line_dirs`). This is the same grouping that produced the reading order the match was found in, so the highlight and the text agree by construction rather than by a second, independently-tuned rule.

- **Across lines:** groups are emitted in display-line order, which is the order the match's own text reads in.
- **Within a line:** members are re-sorted by the start of their extent along that line's writing direction. Glyph indices arrive in content-stream draw order, which is not reading order.

### Merge condition

Within a line, a glyph continues the current run unless the along-baseline gap between the run's end and the glyph's start exceeds `min(run_height, glyph_height) * 0.8`. Both heights are the extent *perpendicular to the line*, projected from the glyph quads, never the axis-aligned bbox height, so the threshold means the same thing on a rotated line as on an upright one; for an upright line the two are the same number.

The old rule also required `vertical_overlap ≥ min_height * 0.45` to decide two quads shared a line. Line membership now answers that question directly, so the overlap clause is gone. The gap clause is not: without it, a match spanning a tab-sized column gap comes back as one solid quad painted over the whitespace.

### Building the quad

Each run's extents are collected in the line's frame (`along = x·dx + y·dy`, `perp = -x·dy + y·dx`) and mapped back to page space with `(along·dx − perp·dy, along·dy + perp·dx)`, walked so the first edge runs along the writing direction.
A slanted font matrix (`1 0 0.4 1`) leans each glyph over the foot of the next one. `LineBox` therefore measures the extent along the baseline on the glyph's own foot, keeps its `lean` (the way along the baseline per unit of height), and puts the lean back into the corners. The quad of a slanted word is the parallelogram of its glyphs. A glyph that leans another way starts a new run. The upright box around a slanted word, which was returned before, also touched the letters on both sides of it.

Two properties follow:

- **The result is always a positively-wound parallelogram**, because the cross product of its first two edges is `(along_end − along_start) · (perp_end − perp_start) > 0`. A consumer that needs a parallelogram, such as label placement in `pdf_redact`, can never be handed a degenerate one.
- **Horizontal, normally-spaced text is bit-identical.** For `dir = (1, 0)` the projection is the identity and the merge threshold reduces term for term to the axis-aligned one: the run's perpendicular span is the merged rect's height, and the along-baseline gap is `right.x - left.max_x()`. A full-corpus sweep, every fixture × every 1-, 2-, and 3-word substring of its extracted text, 309 queries, found 279 byte-identical. Of the 30 that changed, 9 are `rotated-text.pdf`, `diagonal-text.pdf`, and `angled-text.pdf`. The other 21 are on `dense-layout.pdf`, `sub-pt-dense-layout.pdf`, and `ultra-dense-layout.pdf`, which are upright: they changed not because of the frame but because run grouping moved from a 1.5 pt bucket on `rect.y` to visual-line membership, so a match spanning rows 1 or 2 pt apart now returns one quad per row instead of one box over all of them. No match count and no match text changed anywhere.

### The hard cases, measured

- **Quarter turns.** `search_text(0, "Secret")` on `rotated-text.pdf` returns **one** quad, `[(202.16, 286.4), (202.16, 351.2), (187.76, 351.2), (187.76, 286.4)]`, running up the page, instead of six stacked per-glyph boxes. `"Rotated Secret"` is likewise one quad, y 200.0 to y 351.2.
- **Diagonals.** The same query on `diagonal-text.pdf` returns one quad along the baseline, `[(170.2584, 267.2037), (216.0792, 313.0245), (205.8968, 323.2068), (160.0761, 277.3861)]`: 64.8 × 14.4 pt and 933.13 pt², against the 56.0 × 56.0 pt box (3136.35 pt²) the axis-aligned coalescer produced. That is the 3.36× over-coverage, gone from the highlight and from the painted fill.
- **Cross-row matches.** A query spanning three rows 1 pt apart on `ultra-dense-layout.pdf` returns one quad per row instead of one box over all three, and each row's quad starts where that row's *matched* text starts, x 91.2 for the first row rather than x 72.0 where an unmatched prefix sits.

### What this changes about removal

`Quad::intersects_quad` tests the shapes themselves (`08-redaction-targets.md §4`), so a match quad selects the glyphs it was built from and nothing beside them:

- **A slanted match on one line** selects its own glyphs. Redacting `"Secret"` on `diagonal-text.pdf` removes six, where the upright box around the diagonal used to take the `l` and the space next to it too.
- **A match spanning rows** arrives as one quad per row, and unmatched text between or beside the rows is not under any of them.

The rest of the win is presentational: the painted fill follows the line, and a labelled rotated match gets the line's own 64.8 × 14.4 frame instead of a 14.4 × 10.8 per-glyph box, so it is not reported clipped.

### No padding

Quads are returned as they are. The coalescer deliberately applies no padding: an earlier version inflated each quad by a fraction of its height so highlights covered ascenders and descenders, but the same geometry is what feeds redaction targets, and in densely-packed CJK text the inflation over-selected neighbouring glyphs. Padding for visual highlighting belongs to the UI layer, which can inflate the returned quads without affecting what the engine removes.

## 7. Why it was coded this way

| Decision | Reason |
|---|---|
| Visual reordering before search | Content-stream order does not match reading order in multi-column or complex layouts. |
| One display pass shared with extraction | Two passes over the same glyphs can drift apart. Building the arrays once at page assembly makes the string a caller reads and the string a query matches the same object. |
| Clustering along each glyph's own baseline | The axis-aligned bounding rect of a rotated glyph carries no information about the line it belongs to. The quad's first edge is the advance direction, and it is correct at every angle. |
| One common frame for cross-line ordering | Perpendicular coordinates measured in different frames are not comparable numbers, so a vertical stamp would splice itself into the reading flow at a position decided by an unrelated axis. |
| Byte-indexed `normalized_to_display` | Rust's `str::find()` returns byte offsets, not char indices. Byte indexing makes the mapping direct and correct for all UTF-8 input. |
| A union of readings instead of one best guess | A wrong guess about a gap, a hyphen or a missing character is a silent miss, and a miss is text left on the page. An additional match is visible to the user and can be dropped. |
| One builder for the folded and the unfolded index | Literal search promises folding; a regex spells its own case. On a folded haystack `[A-Z]` matches nothing, silently, which on a redaction query means leaving the targeted text on the page. Sharing every other step is what keeps the two from disagreeing about what the page says. |
| Skip mask computed before emission, not during | The emit loop maintains the byte-alignment invariant `normalized_to_display` rests on. Deciding joins inline would entangle the two, and the elision rule needs to leave the whitespace state untouched, which is only expressible as a pre-pass. |
| Elision (rule C) rather than joining for a spaced line-end dash | A dash with a space in front of it separates two words; joining them invents one. Only the dash is dropped, and the break collapses into the space already emitted. Poppler reads it the same way. |
| Refusing only patterns with no newline-free match | Page text has no newlines, so a pattern that can only match through one silently finds nothing, which on a redaction query is a sentence left on the page. But refusing everything that *can* match a newline would refuse `\s`, `(?s).` and `\D`, which all work here. The narrow test is decided from the compiled HIR, so every spelling is caught and nothing else is. |
| `word_boundary` over `char::is_alphanumeric`, not over `\b` | The engine's own definition, applied identically to literal and regex matches, so the option means one thing across the API. It diverges from the regex crate's `\b` on `_`, which is documented on every surface exposing both. |
| A hand-made folding table, not NFKC | The tables of the standard are larger than the whole budget left for search. What is folded is what a keyboard cannot type or a typesetter chooses. |
| Synthetic spaces for gaps | PDF glyph sequences contain no explicit inter-word spaces; gaps must be inferred from geometry. |
| Quad coalescing | Per-character highlight boxes produce hundreds of tiny rectangles for a single match and look incorrect in viewers. Coalesced quads produce clean word or line highlights. |
| Coalescing in the line's own frame, from line membership | The axis-aligned bounding rect of a rotated glyph describes neither the line nor the run. Reusing the grouping that produced the reading order, rather than re-deriving one from the quads, is also what keeps the highlight and the matched text from drifting apart. |
| Empirical thresholds (0.12 word gap, 0.10 line tolerance, 0.999 axis agreement, 1pt restart slack, 0.8 merge gap) | Tuned against real-world PDFs with varying font sizes, leading, and column layouts, and in the word gap's case measured against an independent extractor. Hard boundaries do not exist in the PDF specification. |

## 8. What would break

- **Per-character indexing instead of per-byte:** Any UTF-8 multi-byte character in the matched text causes all subsequent match positions to shift, highlighting wrong glyphs.
- **No visual reordering:** Search finds text at the wrong positions in multi-column and mixed-direction layouts.
- **Clustering on the axis-aligned bbox again:** Rotated and angled lines shatter into one cluster per glyph and stop matching entirely, with no error to signal it. A quarter-turn line also reverses.
- **Applying the restart guard to same-row glyphs:** Every line at a non-axis angle is rejected glyph by glyph from its own cluster, for the same silent loss of searchability.
- **Rebuilding the display arrays inside the search index:** Extraction and search can then disagree about what the page says, which is exactly the class of bug the single assembly pass removes.
- **Folding case in the regex index:** `[A-Z]` and every uppercase literal stop matching, with no error, and `(?i)` becomes meaningless. A redaction query written against the page's real capitals then leaves the text on the page.
- **Reporting the first reading that matches instead of the union:** A name that the page breaks once as `Jean-` / `Pierre` and prints once in one piece is found only once.
- **Carrying an offset between indexes:** Case folding can change a character's byte length, so a folded offset used against the unfolded index lands mid-character and the recovered geometry belongs to different glyphs.
- **Recovering only the surviving characters instead of the contiguous display span:** A hyphenated match stops covering its own dash, so the painted fill leaves the break mark visible.
- **Making rule C a join instead of an elision:** `Cantabile -` / `Andante` becomes the single token `cantabileandante`, which no query finds, and the two real words disappear from the index.
- **Widening rule B to accept non-alphabetic neighbours:** `2024-` / `2025` joins into `20242025`, so a range on the page stops being findable as either of its endpoints.
- **Refusing every pattern that can match a newline:** `\s`, `\D`, `\W` and `(?s).` all stop being usable, and each of them works correctly against this haystack.
- **Too-aggressive line merging (raising thresholds):** Lines that are visually separate get merged; a query that spans the boundary of two paragraphs matches text that does not appear adjacent to the reader.
- **No quad coalescing:** Each matched glyph produces an individual highlight rectangle, resulting in hundreds of overlapping boxes per word and incorrect visual output in PDF viewers.
- **Coalescing in page axes again:** A quarter-turn line returns one box per glyph and a diagonal line returns one box spanning its full diagonal, 3.36× the area it should cover on `diagonal-text.pdf`.
- **Dropping the along-baseline gap split:** A match spanning a tab-sized column gap returns one solid quad painted over the whitespace, and a redaction driven from it removes text the query never matched.
