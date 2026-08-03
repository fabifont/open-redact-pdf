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
   - **Perpendicular anchor check.** `|glyph_perp − line.anchor_perp| + 1e-6 < height_ref × 0.10`, where `anchor_perp` is the perpendicular coordinate of the first glyph placed on the line (fixed; never updated) and `height_ref` is the maximum `bbox.height` seen on the line so far, or the candidate glyph's height, whichever is larger. The anchor is fixed so the membership window cannot drift as glyphs accumulate.
   - **Restart guard.** The glyph's along-baseline start is at most `1pt` behind the last-placed glyph's. This prevents a left-margin glyph from a lower row from joining a higher row once it passes the earlier row's watermark. It applies *only* to a glyph that is measurably off the line's anchor, more than `SAME_ROW_PERP_EPSILON = 1e-6` away. The guard reads the feeder order as if it were the along-baseline order, and that only holds between glyphs the feeder could actually order: on an off-axis line the projections mix x and y and every glyph agrees with the anchor to within floating-point residue, so the feeder order there is residue, not position. Applying the guard to those glyphs shredded angled lines into one cluster per glyph.
4. If no existing line accepts the glyph, a new line opens with that glyph as its anchor and its direction.

The 10% proportional tolerance accommodates intra-line jitter from mixed-size fonts on the same baseline (e.g. a 10pt + 8pt combination produces a centre delta of ≈ 0.56pt, well within the 0.80pt tolerance under a 10pt anchor) while keeping rows separated by more than one glyph-height-tenth distinct, including sub-1pt leading at small font sizes (a 6pt row 0.5pt below another splits cleanly because `0.5pt > 4.8pt × 0.10 = 0.48pt`).

### Building the display string

After grouping:

1. Sort each line's glyphs by along-baseline start ascending, measured in the line's own direction.
2. Pick one common frame for the whole page with `dominant_line_direction`: bucket the line directions with the same `0.999` tolerance and take the bucket carrying the most glyphs *in total*. Weighing by total glyphs rather than by the longest single line matters because a rotated watermark or a vertical margin stamp is routinely longer than any one body line while being a small fraction of the page; letting it pick the frame ranks every body line by its centre x instead of its y, so the page reads in order of line width. A page with no glyphs, and any page written entirely upright, yields the page's own axes.
3. Sort lines by their average perpendicular coordinate *in that frame*, descending. Measuring in one frame is what makes lines on different axes comparable at all: a line's own perpendicular coordinate is a y for upright text and a signed x for a quarter-turn run.
4. Walk consecutive glyphs within each line. If the gap between the previous glyph's along-baseline end and this glyph's along-baseline start exceeds `min(prev_height, curr_height).max(1.0) × WORD_GAP_HEIGHT_RATIO`, insert a synthetic space character. `WORD_GAP_HEIGHT_RATIO` is `0.12`, measured against poppler on a real-document corpus: the usable plateau runs from 0.08 to 0.18, with words joining above 0.20.
5. Insert a newline character between consecutive lines.

### Output

`build_visual_display` returns a pair:

- `display_chars: Vec<char>` — the visually ordered character sequence including synthetic spaces and newlines.
- `display_to_glyph: Vec<Option<usize>>` — parallel index array mapping each display position to the originating glyph index (or `None` for synthetic characters).

Both are stored on `ExtractedPageText`, along with `text` (the same characters as a `String`) and the item byte ranges resolved from them.

## 3. Search normalization (`build_search_index`)

The normalized index folds the page's stored `display_chars` into the form queries are matched against, for case-insensitive, whitespace-normalized matching. The display artefacts themselves are not rebuilt here:

1. Collapse all runs of whitespace (spaces and newlines) to a single space character.
2. Lowercase every character using `char::to_lowercase()`, which handles multi-character Unicode foldings (e.g., the German "ß" lowercases to "ss").
3. Build `normalized_to_display`: a mapping from byte positions in the normalized text to character positions in the display string.

## 4. The byte-vs-char offset bug (and fix)

Rust's `str::find()` returns **byte** offsets. `str::len()` returns **byte** length. But the original implementation built `normalized_to_display` indexed by **character** position — one entry per Unicode scalar value.

Any multi-byte UTF-8 character in the normalized text (e.g. an accented "é" from a European CV or a German umlauted name) caused `str::find()` to return a byte offset that landed in the middle of the character-indexed array. All match positions after the first multi-byte character were shifted, causing the engine to highlight wrong text.

**Fix:** `normalized_to_display` now has one entry per UTF-8 **byte** of the normalized text. When pushing a character `c` to the normalized string, we push `c.len_utf8()` copies of the corresponding display index into `normalized_to_display`. Byte offset `i` from `str::find()` maps directly to `normalized_to_display[i]`.

## 5. Match finding

Given a query string, the match pipeline is:

1. Normalize the query the same way (whitespace collapse, `to_lowercase`).
2. Call `str::find()` on the normalized text to get a byte-offset range `[start, end)`.
3. Map `start` and `end` through `normalized_to_display` to get display character positions.
4. Map display positions through `display_to_glyph` to get glyph indices (skipping `None` entries for synthetic characters).
5. Collect the matched glyph indices.
6. Pass the page and those indices to `coalesce_match_quads`.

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

Each run's extents are collected in the line's frame (`along = x·dx + y·dy`, `perp = -x·dy + y·dx`) and mapped back to page space with `(along·dx − perp·dy, along·dy + perp·dx)`, walked so the first edge runs along the writing direction. Two properties follow:

- **The result is always a positively-wound parallelogram**, because the cross product of its first two edges is `(along_end − along_start) · (perp_end − perp_start) > 0`. A consumer that needs a parallelogram, such as label placement in `pdf_redact`, can never be handed a degenerate one.
- **Horizontal, normally-spaced text is bit-identical.** For `dir = (1, 0)` the projection is the identity and the merge threshold reduces term for term to the axis-aligned one: the run's perpendicular span is the merged rect's height, and the along-baseline gap is `right.x - left.max_x()`. A full-corpus sweep, every fixture × every 1-, 2-, and 3-word substring of its extracted text, 309 queries, found 279 byte-identical. Of the 30 that changed, 9 are `rotated-text.pdf`, `diagonal-text.pdf`, and `angled-text.pdf`. The other 21 are on `dense-layout.pdf`, `sub-pt-dense-layout.pdf`, and `ultra-dense-layout.pdf`, which are upright: they changed not because of the frame but because run grouping moved from a 1.5 pt bucket on `rect.y` to visual-line membership, so a match spanning rows 1 or 2 pt apart now returns one quad per row instead of one box over all of them. No match count and no match text changed anywhere.

### The hard cases, measured

- **Quarter turns.** `search_text(0, "Secret")` on `rotated-text.pdf` returns **one** quad, `[(202.16, 286.4), (202.16, 351.2), (187.76, 351.2), (187.76, 286.4)]`, running up the page, instead of six stacked per-glyph boxes. `"Rotated Secret"` is likewise one quad, y 200.0 to y 351.2.
- **Diagonals.** The same query on `diagonal-text.pdf` returns one quad along the baseline, `[(170.2584, 267.2037), (216.0792, 313.0245), (205.8968, 323.2068), (160.0761, 277.3861)]`: 64.8 × 14.4 pt and 933.13 pt², against the 56.0 × 56.0 pt box (3136.35 pt²) the axis-aligned coalescer produced. That is the 3.36× over-coverage, gone from the highlight and from the painted fill.
- **Cross-row matches.** A query spanning three rows 1 pt apart on `ultra-dense-layout.pdf` returns one quad per row instead of one box over all three, and each row's quad starts where that row's *matched* text starts, x 91.2 for the first row rather than x 72.0 where an unmatched prefix sits.

### What this changes about removal

`Quad::intersects_quad` compares bounding rects (`08-redaction-targets.md §4`), so what a redaction driven from these quads removes turns on how many quads the match came back as:

- **A match on one line is unchanged.** Its single tight quad has the same bounding rect the axis-aligned coalescer produced, so the same glyphs intersect it. The tight diagonal quad's bounding rect *is* the old 56.0 × 56.0 box, and strip mode still takes the same eight glyphs on `diagonal-text.pdf`: the six matched, plus the `l` and the space that fall inside the diagonal's bounding box.
- **A match spanning rows removes strictly less.** One quad per row means smaller bounding rects than one box over every row. Feeding all 309 corpus matches back as strip-mode `quadGroup` plans, 14 change their glyph-removal count and every one goes **down**: `dense-layout.pdf` `"3333 Account"` 56 → 37, `sub-pt-dense-layout.pdf` `"111 Row B"` 27 → 24, `ultra-dense-layout.pdf` `"Alpha 1000 Row"` 41 → 38. Coverage was checked on every plan in the sweep: no matched text survives in any output. (21 of the 309 are the OCG fixtures, which reject a plan without `sanitizeHiddenOcgs` identically on both sides and are excluded from the comparison.)

Narrowing the single-line rotated case needs a separating-axis test, which is separate work. The rest of the win is presentational: the painted fill follows the line, and a labelled rotated match now gets the line's own 64.8 × 14.4 frame instead of a 14.4 × 10.8 per-glyph box, so it is no longer reported clipped.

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
- **Too-aggressive line merging (raising thresholds):** Lines that are visually separate get merged; a query that spans the boundary of two paragraphs matches text that does not appear adjacent to the reader.
- **No quad coalescing:** Each matched glyph produces an individual highlight rectangle, resulting in hundreds of overlapping boxes per word and incorrect visual output in PDF viewers.
- **Coalescing in page axes again:** A quarter-turn line returns one box per glyph and a diagonal line returns one box spanning its full diagonal, 3.36× the area it should cover on `diagonal-text.pdf`.
- **Dropping the along-baseline gap split:** A match spanning a tab-sized column gap returns one solid quad painted over the whitespace, and a redaction driven from it removes text the query never matched.
