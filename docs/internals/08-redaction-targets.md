# Redaction Target Model

## 1. Why rectangles alone are not enough

PDF text is not restricted to horizontal baselines. The text matrix can rotate, skew, or scale individual characters or entire text blocks. A word placed at 45 degrees occupies a diamond-shaped area in page space, not an axis-aligned rectangle.

An axis-aligned bounding box around a rotated word is significantly larger than the word itself. Using that enlarged box as a redaction target would either catch adjacent content that should not be redacted or require per-case manual correction. A quadrilateral that follows the actual glyph corners avoids both problems.

## 2. The three target types

All coordinates are in normalized page space: crop-box-relative, with page rotation applied. This means callers do not need to know the internal PDF coordinate system; they work in the coordinate space the viewer presents.

### `Rect`

```
Rect { page_index, x, y, width, height, label }
```

An axis-aligned rectangle. The simplest and most common case. Used when the caller knows the approximate region to redact without needing glyph-level precision.

### `Quad`

```
Quad { page_index, points: [Point; 4], label }
```

An arbitrary quadrilateral defined by four corner points in page space. Handles rotated or skewed text exactly. Points are conventionally ordered bottom-left, bottom-right, top-right, top-left, matching the PDF specification's quad point convention.

### `QuadGroup`

```
QuadGroup { page_index, quads, label }
```

A collection of quads that together form a single logical match — for example, the quads for each word in a multi-word phrase, or the quads spanning multiple lines. Grouped as a unit so the engine treats them as a single redaction target. Every quad receives the fill; an optional label is confined to one concrete quad and never spans the union-box gaps.

### The shared `label` field

Every variant carries `label: Option<String>`, serialized as `label` and omitted entirely when `None`. It is the **overlay label** stamped over that target's fill in `Redact` mode, and it takes precedence over the plan-level `overlay_text` for that target. The field is `#[serde(default)]`, so target JSON written before the field existed still deserializes.

The label uses a local text frame derived from a concrete target quad. A `Rect` always provides one. A labelled `Quad` must be a non-degenerate parallelogram; a labelled `QuadGroup` uses its largest non-degenerate parallelogram member. A group label therefore cannot paint through a gap between disjoint quads. If no usable quad exists, apply returns `UnsupportedOption` before mutating the document. The same requirement applies to every target when the plan-level `overlay_text` fallback is set.

Anonymising several distinct values in one pass is the reason the field is per target rather than per plan: `[FULLNAME_1]` and `[IBAN_1]` can sit on two boxes of the same document without two apply passes.

## 3. Normalization (`normalize_plan`)

User-facing `RedactionPlan` values are converted to `NormalizedRedactionPlan` before any engine work begins. Normalization:

- Validates page indices against the document page count.
- Validates that every target is finite and has a positive extent. It need not lie on the page.
- Validates that `min_glyph_overlap` is between 0 and 0.2.
- Validates that `QuadGroup` lists are non-empty.
- Converts each `Rect` to a single-quad `NormalizedPageTarget` (four corners derived from x, y, width, height).
- Converts each `QuadGroup` to a single `NormalizedPageTarget` carrying the full quad list and a pre-computed axis-aligned union bounding box.
- Records each target's `plan_index`, its position in the caller's `targets` vector, so the apply pipeline can report per-target outcomes such as a clipped label against the input the caller wrote.
- Passes `overlay_text` and each target's `label` through untouched when `mode` is `redact` or unset; rejects either with `UnsupportedOption` when `mode` is `strip` or `erase` (neither paints an overlay, so a label would have nothing to sit on top of and would be dropped without a trace) and when the string is empty.
- Before applying, validates that every target receiving a label has a usable concrete parallelogram quad and that every label is encodable in WinAnsi.
- Applies option defaults:
  - `mode` → `Redact`
  - `fill_color` → black
  - `remove_annotations` → `true`
  - `strip_metadata` → `false`
  - `strip_attachments` → `false`
  - `strip_navigation` → `false`
  - `sanitize_hidden_ocgs` → `false`

Normalization is the only place where input validation occurs. All downstream pipeline stages receive already-validated data.

## 4. Intersection testing

`NormalizedPageTarget` exposes two intersection methods used by the pipeline to decide which content overlaps a target:

- `intersects_rect(rect)` — whether any of the target's quads overlaps an upright rectangle, used for paths and annotations.
- `intersects_quad(quad)` — whether any of them overlaps a quad, used for images and Forms.

Both ask `Quad::intersects_quad`: first the bounding boxes, which settles most pairs, then a separating-axis test over the edges of both shapes. A shared edge is not an overlap. A quad whose corners are not in the order of a convex outline, or that has no area, stands for its bounding box, so a caller who sends the corners in another order selects more, never less. Two corners may also nearly coincide, as in a triangle sent as a quad after some arithmetic. The edge between them points wherever rounding left it, so an edge separates or cuts only when the quad's own corners all lie on its inner side (`supporting_edges`). A rectangle without width or height, a hairline or an empty `/Rect`, counts when it lies inside the target.

The group's union box plays no part. A path or an annotation in the gap between two quads of a group is not under the target.

Image masking maps each target quad into image space by itself. One that is slanted against the pixel grid is masked row by row, so the pixels beside it stay.

### Which glyphs a target selects

`targets_select_glyph(targets, selection, ink_fills_quad, min_glyph_overlap)` is the one rule, for the page and for Forms. It tests the glyph's selection quad, not the upright box around it, so a box on one slanted line leaves the lines beside it alone.

By default any contact selects, with one exception: the outer twentieth of the advance at either end does not count. It is never more than a twentieth of the quad's height (0.04 to 0.05 em on the usual quad), because the quad can be much wider than the letter when it holds character spacing. That is the white space a letter keeps beside its strokes, and without the exception a box around one word would take the first letter of the next as soon as it was a hair too wide. There is no such allowance above and below, since an underscore or a macron is a sliver of ink at the very edge of the quad. Checked against 4,051 glyphs of 16 AFM files: a box drawn tightly around the ink still selects all but one of the glyphs it selected before, a tie accent whose ink lies almost entirely outside its own advance.

The plan option `minGlyphOverlap` exists for hand-drawn boxes: with 10 pt type on 11 pt leading, a box 2 pt too tall on each side grazes the rows above and below. The default does not spare them, because removing too much is the mistake that does not leak. A plain "cover at least this share of the quad" would leak: the ink of a hyphen is a ninth of its quad, so a box drawn exactly around it would leave it in the file. Two questions come before the share:

1. **Can the ink be a sliver of the quad?** `Glyph::ink_fills_selection` says no for letters, digits and spaces. Everything else goes with any contact. A box that comes from the row below and ends at the top of an underscore hides all of it and covers a quarter of its quad, less in a font that draws it lower, so no share is safe for signs. For a plain letter, a target over all the ink covers more than half of the quad whichever way it enters. For a raised or lowered one that `/ToUnicode` gives the plain character (the OpenType features `sups`, `subs`, `sinf`, `numr`, `ordn`) it can be as little as 0.219, the least of 1.25 million outlines in 1,469 font files. That is why `MAX_GLYPH_OVERLAP` is 0.2. A unit test in `interpret.rs` holds the extremes measured against every band `character_band` gives a letter. A letter whose quad is higher than its own band, because the font states a tall or deep line, does not count as one.
2. **Does a target lie in the quad with at least half of its own height?** Then it was drawn on this row, however thin it is, and selects. This also catches a tight box around a sign whose character map calls it a letter, although the quad was made for the letter and the sign may stick out: an accent called "a" does by up to half. It costs no neighbours, because a box of a row's height that lies half in a quad covers far more than 0.2 of it. What it cannot catch is such a sign under a box from the next row; `renamed-glyphs.pdf` pins that limit.

What is left are letters that are only touched from above or below. Targets that reach nothing but the side margin are not counted, here or in the default rule. Those targets have to cover the share of the quad's height between them. `span_across` measures each in the glyph's own frame, where the quad is the unit square, and only over the glyph's advance: a box along a line it follows badly lies elsewhere at its far end. What reaches furthest up from the bottom and what reaches furthest down from the top are added, so overlapping targets do not count twice. The share is of the height and not of the area, because a box that takes half of the advance is on this row and has to remove the glyph.

### Targets outside the page

A target may lie outside the visible area. Search finds text there, since it is in the file and any extractor prints it, and one such match must not stop the rest of the plan. The target is applied like any other and the report carries a warning. Another warning counts the characters that stay outside the visible area of a touched page.

## 5. The three redaction modes

| Mode | Text bytes | Glyph positioning | Visual overlay | Use case |
|---|---|---|---|---|
| `Strip` | Removed from stream | Text reflows | None | Minimal output size; layout preservation not required |
| `Redact` | Kern-compensated in place | Preserved | Colored filled quad, plus an optional label | Default; visually marks the redacted region with a solid rectangle |
| `Erase` | Kern-compensated in place | Preserved | None | Clean appearance; redacted areas become blank space without a visible marker |

`Strip` is simpler to implement but changes line lengths and can shift surrounding text. `Redact` and `Erase` both use kern compensation (see [Redaction Application Pipeline](09-redaction-pipeline.md)) to hold the positions of surrounding glyphs constant, which is critical for legal and regulatory documents where layout integrity is a requirement.

## 6. Why it was coded this way

| Decision | Reason |
|---|---|
| `#[serde(tag = "kind")]` on target variants | Produces JSON like `{ "kind": "rect", ... }` that is unambiguous and human-readable. Tag-based discrimination avoids wrapper objects and keeps the TypeScript SDK bindings clean. |
| Three distinct types instead of a generic polygon | `Rect` covers the dominant case with minimal input from callers. `Quad` and `QuadGroup` are progressively more expressive. Keeping `Rect` as a named type prevents callers from needing to compute quad corners for the common case. |
| `QuadGroup` for multi-glyph matches | A text search match spans many glyphs. Returning one target per glyph would produce hundreds of independent targets and complicate overlay generation. Grouping at the target level lets the overlay stage draw one visual region per match. |
| Pre-computed union bounding box in `NormalizedPageTarget` | The extent of a whole group, for code that needs one rectangle. It must not be used to ask what the target covers. |
