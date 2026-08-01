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

Returns extracted text and geometry for the requested page. Results are cached per-page on the document handle, so repeated `extractText` / `searchText` calls on the same page skip the content-stream walk.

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

### `TextMatch`

```ts
type TextMatch = {
  text: string
  pageIndex: number
  quads: Array<[Point, Point, Point, Point]>
}
```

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
