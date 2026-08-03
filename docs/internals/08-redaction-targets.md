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
- Validates that `Rect` dimensions are positive and finite.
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
  - `sanitize_hidden_ocgs` → `false`

Normalization is the only place where input validation occurs. All downstream pipeline stages receive already-validated data.

## 4. Intersection testing

`NormalizedPageTarget` exposes two intersection methods used by the pipeline to decide which content overlaps a target:

- `intersects_rect(rect)` — compares the axis-aligned bounding box of the target's quads against the provided rect. O(1).
- `intersects_quad(quad)` — compares the bounding box of the target's quads against the bounding box of the provided quad. O(1).

Both are AABB approximations. For axis-aligned text (the overwhelmingly common case), the approximation is exact. For rotated text, the bounding box is a conservative over-approximation: it may flag content as intersecting when the actual quads do not overlap. The consequence is a false-positive redaction, which is the safe direction for a security tool, but it is no longer a rare case by construction.

**Rotated targets are now routine.** Match coalescing measures each run in its own line's frame (`07-search-geometry.md §6`), so `search_text` hands back genuinely rotated quads whenever the matched line is rotated, and a caller wiring search straight into a plan feeds them to these two methods. For a match on one line the quad got tighter and the intersection did not: `Quad::intersects_quad` compares bounding rects, and a tight 45-degree quad has the same bounding rect as the axis-aligned box it replaced, so redacting the `"Secret"` match on `diagonal-text.pdf` in strip mode removes the same eight glyphs it always did, the six matched plus the `l` and the space that fall inside the diagonal's bounding box.

Where the change *does* reach removal is a match that spans rows. It now arrives as one quad per row instead of one box over all of them, so several smaller bounding rects replace one large one and less unmatched text falls under them: 14 of the 309 corpus matches remove fewer glyphs when fed back as strip-mode plans, every one downward, with no matched text left behind.

Precise polygon intersection (a separating-axis test) is therefore future work rather than a rejected idea. It would cut that removal to the six matched glyphs, and it reduces to AABB overlap for axis-aligned inputs, so upright documents would be unaffected. Two things have to be decided with it, not after it:

- `intersects_rect` also ORs in `self.bounds`, the union bounding box of the whole quad group. That term drives vector-path and annotation removal, so a diagonal or multi-row group still removes every path and annotation under its union box no matter how tight the individual quads are. Dropping it is a separable behaviour change with its own blast radius.
- Image masking clips each target quad to its bounding rect before inverse-mapping into image space, so a rotated match over an image masks the bounding box either way.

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
| Pre-computed union bounding box in `NormalizedPageTarget` | Intersection tests are called once per glyph per target per page. Storing the bounding box avoids recomputing it on every call. |
