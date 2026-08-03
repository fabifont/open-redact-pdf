---
title: TypeScript and WASM API Reference
---

# TypeScript and WASM API Reference

The browser-facing API lives in `@fabifont/open-redact-pdf`.

## Initialization

### `initWasm(): Promise<void>`

Loads the generated wasm module. Call this once before opening PDFs.

## Document handle

### `openPdf(input: Uint8Array): PdfHandle`

Parses an unencrypted PDF, or an encrypted PDF whose user password is empty, and returns an opaque handle used by the rest of the API.

### `openPdfWithPassword(input: Uint8Array, password: string): PdfHandle`

Opens an encrypted PDF using the supplied password. The password is tried first as the user password, then as the owner password; if neither authenticates, the call throws. The password is interpreted as UTF-8 bytes. For unencrypted documents the password is ignored.

### `freePdf(handle: PdfHandle): void`

Releases the memory held by a document handle. Call this before replacing a handle (e.g., when reopening a different file) to avoid leaking wasm heap memory.

### `getPageCount(handle: PdfHandle): number`

Returns the page count for the parsed PDF.

### `getPageSize(handle: PdfHandle, pageIndex: number): PageSize`

Returns the normalized page-space size.

## Text inspection

### `extractText(handle: PdfHandle, pageIndex: number): PageText`

Returns extracted text and geometry for the requested page. `text` comes back in visual reading order: glyphs are clustered into lines along their own baseline, lines are ordered down the page, and word breaks are inferred from inter-glyph gaps. Results are cached per-page on the document handle, so repeated `extractText` / `searchText` calls on the same page skip the content-stream walk.

The Rust facade also exposes a content-stream-order mode for debugging producer quirks (`extract_text_with_options`). The wasm boundary does not: `extractText` is always visual order.

### `getPageGlyphs(handle: PdfHandle, pageIndex: number): Glyph[]`

Returns per-glyph geometry for a page, in content-stream draw order. Derived from the same per-page cache as `extractText`, so calling both costs one page walk.

Draw order is not the visual reading order `extractText` returns. It is the order the glyphs exist in, which is why it can carry every glyph including the invisible ones. For reading order, read `extractText(...).text`, or sort `extractText(...).items` by `byteStart`.

This returns one object per glyph, so a dense page yields thousands of them. Treat it as opt-in: request it for the page a tool is actually working on rather than for every page of a document.

### `searchText(handle: PdfHandle, pageIndex: number, query: string): TextMatch[]`

Searches text in visual glyph order and returns match geometry as quad arrays. Reuses the same per-page cache as `extractText`.

## Redaction

### `applyRedactions(handle: PdfHandle, plan: RedactionPlan): ApplyReport`

Applies redactions in place to the opened handle. The per-page text cache is cleared before the call returns so later `extractText` / `searchText` calls reflect the rewritten content streams.

### `savePdf(handle: PdfHandle): Uint8Array`

Serializes the sanitized PDF as a new byte array.

## Canonical types

### `RectTarget`

```ts
type RectTarget = {
  kind: "rect"
  pageIndex: number
  x: number
  y: number
  width: number
  height: number
  label?: string
}
```

### `QuadTarget`

```ts
type QuadTarget = {
  kind: "quad"
  pageIndex: number
  points: [Point, Point, Point, Point]
  label?: string
}
```

### `QuadGroupTarget`

```ts
type QuadGroupTarget = {
  kind: "quadGroup"
  pageIndex: number
  quads: Array<[Point, Point, Point, Point]>
  label?: string
}
```

### Per-target `label`

`label` is the placeholder text stamped over that target's fill in `"redact"` mode. When it is absent the plan-level `overlayText` is used instead. The call throws before the document is modified when:

- the label is an empty string
- the label is combined with `mode: "strip"` or `mode: "erase"`, neither of which paints an overlay
- the label contains characters outside `WinAnsiEncoding`, since the overlay font is Helvetica with `/Encoding /WinAnsiEncoding`. The error names each offending character
- the target has no non-degenerate parallelogram quad from which a safe text frame can be derived. Quad groups use their largest usable concrete member rather than their union bounds

Only `"redact"` paints an overlay. A plan that sets a target `label` or a plan-level `overlayText` together with `"strip"` or `"erase"` is rejected with `UnsupportedOption` rather than having the text silently dropped.

### `RedactionMode`

```ts
type RedactionMode = "strip" | "redact" | "erase"
```

Controls the visual and structural output of text redaction:

- `"strip"` — physically removes the targeted bytes; surrounding text shifts to fill the gap. No overlay is painted.
- `"redact"` — replaces targeted text with blank space and paints a colored overlay over the region. **(default)**
- `"erase"` — replaces targeted text with blank space but paints no overlay, leaving a visible gap.

### `RedactionPlan`

```ts
type RedactionPlan = {
  targets: RedactionTarget[]
  mode?: RedactionMode
  fillColor?: { r: number; g: number; b: number }
  overlayText?: string | null
  removeIntersectingAnnotations?: boolean
  stripMetadata?: boolean
  stripAttachments?: boolean
  sanitizeHiddenOcgs?: boolean
}
```

Setting `sanitizeHiddenOcgs: true` lets redaction run on documents whose catalog declares Optional Content Groups that are off in the default configuration. The engine strips `BDC /OC /<name> ... EMC` content referenced by any hidden OCG from every page before redaction, then clears the catalog's hidden-layer state on save.

### `PageText`

```ts
type PageText = {
  pageIndex: number
  text: string
  items: TextItem[]
}
```

`text` is in visual reading order. `items` are not: there is one item per text-showing *operation*, in the order the content stream draws them. That is not one per operator, because a `TJ` array yields one item per string element it contains. Sort them by `byteStart` to walk them in approximate reading order.

### `TextItem`

```ts
type TextItem = {
  text: string
  bbox: { x: number; y: number; width: number; height: number }
  quad?: [Point, Point, Point, Point]
  byteStart: number
  byteEnd: number
}
```

`byteStart` and `byteEnd` are offsets into the visual-order page text measured in **UTF-8 bytes**, not in JavaScript string units, so they are not directly usable with `String.prototype.slice` on text containing non-ASCII characters. Slice with a UTF-8 view of the text, or use the offsets purely as ordering keys.

For an item whose glyphs stayed adjacent in visual order, the common case, the range covers exactly the item's own `text`. When visual ordering moved another item's glyphs, or an inferred word break, in between, the range widens to the smallest span holding all of the item's characters, so it spans a little more. Widened ranges can overlap each other, which is why sorting by `byteStart` gives approximate rather than exact reading order.

### `Glyph`

Returned by `getPageGlyphs`, never as part of `PageText`.

```ts
type Glyph = {
  text: string
  bbox: { x: number; y: number; width: number; height: number }
  quad: [Point, Point, Point, Point]
  visible: boolean
  widthUnits: number
}
```

- `text`: the glyph's decoded text, a single character in the supported subset.
- `bbox`: axis-aligned bounds in normalized page space.
- `quad`: the glyph's four corners, which unlike `bbox` keep rotation and skew.
- `visible`: false when the glyph was drawn in text rendering mode 3 (invisible), as in the text layer of a scanned page. Invisible glyphs are reported because redaction still has to remove them, but they never appear in extracted text or in search results.
- `widthUnits`: raw advance width in 1/1000 em font units, before the text matrix, font size, and horizontal scaling are applied.

Unlike the other payloads the engine serializes, glyph geometry is already camelCase on the wire, so `widthUnits` crosses the wasm boundary under that name. `TextItem` is not: the engine emits `byte_start` / `byte_end` and the SDK normalizes them to `byteStart` / `byteEnd`, the same way it normalizes `page_index` to `pageIndex`.

### `TextMatch`

```ts
type TextMatch = {
  text: string
  pageIndex: number
  quads: Array<[Point, Point, Point, Point]>
}
```

One quad per run of matched glyphs on a visual line, tight in that line's own writing direction, so a match on a rotated or diagonal line is a rotated quad and not an axis-aligned box around it. The four points are always a parallelogram walked with the first edge along the writing direction, which is what lets them be passed straight to a `quadGroup` target and stamped with a label in the line's orientation. Quads are ordered top-to-bottom, then along the baseline.

### `ApplyReport`

```ts
type ApplyReport = {
  pagesTouched: number
  textGlyphsRemoved: number
  pathPaintsRemoved: number
  imageDrawsRemoved: number
  imageDrawsMasked: number
  imageDrawsRemovedUnsupported: number
  annotationsRemoved: number
  formXObjectsRewritten: number
  overlayLabelsApplied: number
  overlayLabelsClipped: { pageIndex: number; targetIndex: number }[]
  warnings: string[]
}
```

`imageDrawsRemoved` counts the Image XObject draws removed whole because the targets covered the entire image. It counts intended full-coverage removals only and is disjoint from `imageDrawsRemovedUnsupported`.

`imageDrawsMasked` counts the Image XObject draws whose stream was rewritten in place to mask only the targeted pixel region, via copy-on-write so images shared across pages are unaffected.

`imageDrawsRemovedUnsupported` counts the Image XObject draws removed whole because a partial overlap could not be masked, either because the image format is outside the supported masking subset or because its geometry could not be computed. Every one of them is accompanied by a warning naming the XObject.

All three `imageDraws*` counters cover page-level image work. If a target intersects an Image XObject inside a Form XObject, apply throws an explicit unsupported error instead of retaining an unreported raster stream.

`formXObjectsRewritten` counts the per-page Form XObject copies produced by copy-on-write redaction — one per Form whose `BBox × Matrix × CTM` intersected a target.

`overlayLabelsApplied` counts the overlay labels painted, including both per-target `label` values and the plan-level `overlayText` fallback.

`overlayLabelsClipped` lists the targets whose label did not fit inside its selected concrete quad even at the smallest allowed font size. `targetIndex` is the position of the target in the plan's `targets` array, not its position within the page. The clip is visual only: the label is painted inside that quad, while the full label text still lands in the page's text layer, so a clipped label extracts and searches in full. A labelled target must contain a non-degenerate parallelogram quad; quad groups use the largest such member, and unsupported geometry is rejected before mutation.

## Example

```ts
import {
  initWasm,
  openPdf,
  freePdf,
  searchText,
  applyRedactions,
  savePdf,
} from "@fabifont/open-redact-pdf"

await initWasm()
const handle = openPdf(bytes)

const matches = searchText(handle, 0, "account")
const targets = matches.map((match) => ({
  kind: "quadGroup" as const,
  pageIndex: match.pageIndex,
  quads: match.quads,
  label: "[ACCOUNT]",
}))

applyRedactions(handle, {
  targets,
  mode: "redact",
  stripMetadata: true,
  stripAttachments: true,
})

const sanitized = savePdf(handle)
```

## Related docs

- [Browser integration](../guides/browser-integration.md)
- [Canonical target model](target-model.md)
