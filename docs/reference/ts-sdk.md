---
title: TypeScript and WASM API Reference
---

# TypeScript and WASM API Reference

The browser-facing API lives in `@fabifont/open-redact-pdf`.

## Initialization

### `initWasm(): Promise<void>`

Loads the generated wasm module. Call this once before opening PDFs.

The package is an ES module that imports its `.wasm` file. Vite needs `vite-plugin-wasm` for that, webpack 5 before 5.109 `experiments.asyncWebAssembly`, and Node has to be 22.19, 24.5 or newer. See [Loading the module](../guides/browser-integration.md#loading-the-module).

## Document handle

### `openPdf(input: Uint8Array): PdfHandle`

Parses an unencrypted PDF, or an encrypted PDF whose user password is empty, and returns an opaque handle used by the rest of the API.

### `openPdfWithPassword(input: Uint8Array, password: string): PdfHandle`

Opens an encrypted PDF using the supplied password. The password is tried first as the user password, then as the owner password; if neither authenticates, the call throws a [`PdfPasswordError`](#errors), as `openPdf` does for a document that needs one. The password is interpreted as UTF-8 bytes. For unencrypted documents the password is ignored.

### `openPdfWithCertificate(input: Uint8Array, certDer: Uint8Array, privateKeyDer: Uint8Array): PdfHandle`

Opens a PDF that was encrypted for the holder of a certificate (`/Filter /Adobe.PubSec`). `certDer` is the X.509 certificate in DER, and `privateKeyDer` its RSA private key as PKCS#8 in DER, which is what `subtle.exportKey("pkcs8", key)` returns; convert PEM and PKCS#12 first. Only RSA recipients are supported.

It throws a [`PdfPasswordError`](#errors) when the key opens none of the recipients of the document, and a `PdfUnsupportedError` when the document needs a password instead, or was encrypted in a way the engine [does not read](../guides/encrypted-pdfs.md#supported-configurations). For an unencrypted document the certificate is ignored. Neither buffer is stored or sent anywhere.

### `freePdf(handle: PdfHandle): void`

Releases the memory held by a document handle. Call this before replacing a handle (e.g., when reopening a different file) to avoid leaking wasm heap memory.

### `getPageCount(handle: PdfHandle): number`

Returns the page count for the parsed PDF.

### `openPdfWithLimits(input: Uint8Array, limits: Partial<ResourceLimits>, credential?): PdfHandle`

Opens a PDF under other limits on memory and work than the [defaults](supported-subset.md#limits). Every later call on the handle keeps to them too. `credential` is `{ password }` or `{ certDer, privateKeyDer }`, and is left out for a document that is not encrypted. A certificate without its key is a [`PdfInputError`](#errors), and so is a limit that does not exist or is no whole number from 0. A document that passes a limit is a [`PdfLimitError`](#errors), here or in a later call.

```ts
const handle = openPdfWithLimits(bytes, { glyphs: 2_000_000 });
```

With the defaults the memory of the module was measured to grow to 1.5 GB at most, of the four a tab can have; a document of 380 MB took 1.1. `memory` is an estimate of what the engine holds and not the size of that memory, which can be twice as large, so lower it to less than half of what a device can spare. Limits for bytes above 2 GiB count as 2 GiB. Raise the limit a refusal names only for a document that is known to be that large: a tab that runs out of memory is gone, with everything in it.

### `getPageSize(handle: PdfHandle, pageIndex: number): PageSize`

Returns the size of the page as it is displayed, in points: after crop box, rotation and `/UserUnit`. It equals the size of a PDF.js viewport at `scale: 1`. See the [target model](target-model.md#coordinate-system).

### `getSignatures(handle: PdfHandle): DocumentSignatures`

Returns the digital signatures the document carries. Computed on demand, not cached: `applyRedactions` can remove signatures, so an answer kept from before it ran would be stale.

`signedCount` is what a caller checks before saving. A full-save rewrite renumbers every object and moves every byte offset, so no signature survives a round trip through this engine, whether or not anything was redacted.

Detection is structural and independent of geometry. A signature with a zero-sized widget, one with no widget at all, and one reachable only through the catalog's `/Perms` with no form field anywhere are all reported, and all three protect the file exactly as much as one that draws a visible stamp. Do not treat a missing `bbox` as a missing signature.

## Text inspection

### `extractText(handle: PdfHandle, pageIndex: number): PageText`

Returns extracted text and geometry for the requested page. `text` comes back in visual reading order: glyphs are clustered into lines along their own baseline, lines are ordered down the page, and word breaks are inferred from inter-glyph gaps. Results are cached per-page on the document handle, so repeated `extractText` / `searchText` calls on the same page skip the content-stream walk.

The Rust facade also exposes a content-stream-order mode for debugging producer quirks (`extract_text_with_options`). The wasm boundary does not: `extractText` is always visual order.

### `getPageGlyphs(handle: PdfHandle, pageIndex: number): Glyph[]`

Returns per-glyph geometry for a page, in content-stream draw order. Derived from the same per-page cache as `extractText`, so calling both costs one page walk.

Draw order is not the visual reading order `extractText` returns. It is the order the glyphs exist in, which is why it can carry every glyph including the invisible ones. For reading order, read `extractText(...).text`, or sort `extractText(...).items` by `byteStart`.

This returns one object per glyph, so a dense page yields thousands of them. Treat it as opt-in: request it for the page a tool is actually working on rather than for every page of a document.

### `searchText(handle: PdfHandle, pageIndex: number, query: string, options?: SearchOptions): TextMatch[]`

Searches text in visual glyph order for a literal query and returns match geometry as quad arrays. Reuses the same per-page cache as `extractText`.

Matching is case-insensitive, and whitespace-insensitive in both directions: the query's whitespace runs and the page's both collapse to a single space, so a query matches across a line break without knowing where the break fell. Omitting `options`, or passing `undefined` or `null`, uses the defaults.

### `searchRegex(handle: PdfHandle, pageIndex: number, pattern: string, options?: SearchOptions): TextMatch[]`

Searches the same page text with a regular expression and returns the same match geometry. `options` is optional in the same way `searchText`'s is.

The pattern is Rust `regex` crate syntax, not JavaScript's. Unlike `searchText`, which folds case on both sides, the pattern runs against the page's text in its own case, so `[A-Z]` matches the capitals the page draws and `(?i)` is how case-insensitive matching is asked for.

The page is one line by the time the pattern sees it: line breaks and whitespace runs are already collapsed to single spaces, so `\s` only ever matches one space and ` {2,}` finds nothing. Page text therefore contains no newline at all, and a pattern that can *only* match text containing one throws instead of silently finding nothing, because a silent no-match on a redaction query is a sentence left on the page. That is decided from what the pattern compiled to rather than from how it was typed, so `\n`, `\x0a`, `[\n]`, and `foo\nbar` throw, while everything with a newline-free match is accepted: `[^\n]+` (which takes the whole page), `.`, `(?s).`, `\s`, `\S`, `\d`, `\D`, `\w`, and `\W`.

The collapsing pass rewrites every whitespace character, not only the line break, so a tab, a carriage return, a form feed, a vertical tab, or a no-break space spelled literally in a pattern compiles and then finds nothing. Only the newline is refused outright. Should a construct evade the analysis, the only consequence is likewise that it finds nothing.

Three things throw rather than returning an empty array: a pattern that does not compile, a pattern whose compiled form exceeds the size cap (a huge bounded repetition such as `(?:ab){65535}`), and a pattern with no newline-free match. Backreferences and lookaround do not exist in this syntax and always throw, and so do the Unicode property classes `\p{...}` and `\P{...}`, whose tables are compiled out of the shipped wasm bundle to keep it down.

That size cap bounds the compiled program, not the time the search takes. A twelve-character pattern such as `[\s\S]{5000}` compiles well under it and then takes seconds on a large page. `searchRegex` is synchronous and blocks whichever thread calls it, so run it in a web worker when the tab has to stay responsive.

Zero-width matches are dropped, so `a*` returns nothing rather than one empty match per position.

## Redaction

### `applyRedactions(handle: PdfHandle, plan: RedactionPlan): ApplyReport`

Applies redactions to the document of the opened handle. It succeeds as a whole or changes nothing: when it throws, the document is what it was before the call, and the handle can be used on. The per-page text cache is cleared before the call returns so later `extractText` / `searchText` calls reflect the rewritten content streams.

A document carrying a signature that still protects bytes throws a [`PdfUnsupportedError`](#errors). Set `allowInvalidatingSignatures: true` on the plan to redact it anyway, destroying the signatures; what was destroyed comes back in `signaturesRemoved`. `getSignatures` answers which of the two a document needs.

An apply whose result does not pass the engine's own check throws a [`PdfVerificationError`](#errors).

### `savePdf(handle: PdfHandle): Uint8Array`

Serializes the sanitized PDF as a new byte array.

Saving invalidates every digital signature the document carries, even when nothing was redacted: the writer is a full save, so every byte a `/ByteRange` covers moves, a hex `/Contents` token is re-emitted at a different length, and any incremental-update chain is flattened. It is permitted rather than refused so a signed document can still be round-tripped for inspection, but it returns bytes and no report, so nothing warns at this point. `getSignatures` is the pre-check; `applyRedactions` does refuse, because it has a plan to opt into and a report to speak through.

## Errors

Every function throws a subclass of `PdfError` when the engine refuses. Branch on the class or on `kind`, both of which are stable. `message` is for people and can change with any release.

```ts
import { applyRedactions, PdfPasswordError, PdfUnsupportedError, PdfVerificationError } from "@fabifont/open-redact-pdf"

try {
  return applyRedactions(handle, plan)
} catch (error) {
  if (error instanceof PdfUnsupportedError && error.remedy) {
    return askToAllow(error.remedy)               // "sanitizeHiddenOcgs", ...
  }
  if (
    error instanceof PdfVerificationError &&
    error.check === "residue" &&
    error.area &&
    error.pageIndex !== undefined
  ) {
    // A comment or form field there says the removed text as well.
    return offerTarget({ kind: "rect", pageIndex: error.pageIndex, ...error.area })
  }
  throw error
}
```

| class | `kind` | when | more fields |
|---|---|---|---|
| `PdfParseError` | `"parse"` | the bytes are no PDF, or a part cannot be read; never about the plan | |
| `PdfCorruptError` | `"corrupt"` | the file contradicts itself | |
| `PdfMissingObjectError` | `"missingObject"` | the file refers to something it does not contain | |
| `PdfPasswordError` | `"invalidPassword"` | the password or certificate does not open it, or one is needed | |
| `PdfUnsupportedError` | `"unsupported"` | the file, or the place under a target, needs something the engine does not do | `feature`, `remedy?` |
| `PdfVerificationError` | `"verificationFailed"` | the engine found its own result wrong and dropped it | `check`, `reason`, `pageIndex?`, `area?` |
| `PdfLimitError` | `"limitExceeded"` | the document asks for more memory or work than the limits allow | `limit`, `allowed` |
| `PdfPageIndexError` | `"invalidPageIndex"` | no such page | `pageIndex` |
| `PdfOptionError` | `"unsupportedOption"` | a plan value, a target or a search pattern that cannot be used: a target without an extent, or with a coordinate that is no number or beyond ±10^12 | |
| `PdfInputError` | `"invalidInput"` | a plan or options object of the wrong shape, one with a name that does not exist, such as `stripAttachment`, or a page index that is no whole number from 0 | |

- `feature` says in words what is not supported. It can name fields and resources of the document.
- `remedy` is the plan option that lets the apply go ahead: `"allowInvalidatingSignatures"`, `"sanitizeHiddenOcgs"` (both to be set to `true`) or `"unsupportedImageFallback"` (`"remove"`). Each of them removes more than was asked for, so ask the person first. Without `remedy` no option is known to help. A signed XFA form is refused with every option and names none.
- `limit` is the name of a field of `ResourceLimits` ([list](supported-subset.md#limits)) and `allowed` its value, or for `"steps"` in an apply that value with the `pageSteps` on top. [`openPdfWithLimits`](#openpdfwithlimitsinput-uint8array-limits-partialresourcelimits-credential-pdfhandle) raises it.
- `check` is one of the checks of [Self-verification](../internals/09-redaction-pipeline.md#9b-the-check-of-the-output). `reason` is one of a fixed set of sentences and never quotes the document.
- `area` is `{ x, y, width, height }` in page space, around the comment or form field the failure is about, and at least 1 wide and high. With the check `"residue"`, a target there completes the plan. There can be more than one such place, and the next apply then names the next. A verification error with another check, or without an `area`, is a fault of the engine or a file it does not get right: please report it.

`error.toJSON()` returns all of it as a plain object of type `PdfErrorDetails`. An `Error` that crosses `postMessage` keeps only its message, so post that object from a worker.

What the engine did not throw comes as it is: an `Error` before `initWasm()` or for a freed handle, and a `WebAssembly.RuntimeError` when the module ran out of memory. After the latter the module cannot be used on; reload the page, or drop the worker it runs in.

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
  stripNavigation?: boolean
  minGlyphOverlap?: number
  sanitizeHiddenOcgs?: boolean
  unsupportedImageFallback?: "error" | "remove"
  allowInvalidatingSignatures?: boolean
}
```

| option | default | what it does | what it costs |
|---|---|---|---|
| `mode` | `"redact"` | see [`RedactionMode`](#redactionmode) | `"strip"` moves the rest of the line |
| `fillColor` | black | colour of the mark and of masked image parts, 0 to 255 each | |
| `overlayText` | none | label for targets without their own | |
| `removeIntersectingAnnotations` | `true` | removes comments, links and form fields a target touches | `false` keeps their appearance, which can show removed text |
| `stripMetadata` | `false` | removes the document information and XMP | title and author are gone |
| `stripAttachments` | `false` | removes embedded files, except one that a file attachment annotation on a page without a target also uses | the files are gone |
| `stripNavigation` | `false` | removes the outline, named destinations and page labels | no bookmarks |
| `minGlyphOverlap` | `0` | spares letters of the rows above and below a loose box | a letter there that is hidden up to that share stays |
| `sanitizeHiddenOcgs` | `false` | accepts hidden layers and removes them | the layers are gone |
| `unsupportedImageFallback` | `"error"` | `"remove"` drops an image that cannot be masked, and paint with a picture in its pattern or soft mask | the whole image, or the whole background, is gone |
| `allowInvalidatingSignatures` | `false` | accepts a signed document and removes the signatures | the signatures are gone |

A name that is not in this list is refused with a `PdfInputError`, in the plan as in a target or in `fillColor`: a misspelled option would otherwise do nothing in silence. Keep data of your own, such as an `id`, beside the target and not in it.

`minGlyphOverlap` takes 0 to 0.2 and is refused outside. By default whatever a target touches goes, so a box with a margin takes letters of the rows above and below along. Set 0.2 for boxes drawn by hand or taken from a viewer's text highlight. Leave it out for targets from `searchText` and `searchRegex`, whose quads need no margin. The [target model](target-model.md#loose-boxes-on-tight-rows) has the exact rule and measurements.

`stripNavigation: true` removes the outline, named destinations, page labels and the information about article threads. Links by name are rewritten to their destination, so they still work. Without it these stay, and when they quote removed text `warnings` says which of them do, never what they say.

Setting `sanitizeHiddenOcgs: true` lets redaction run on documents that hide Optional Content: by a layer that is off in the default configuration or that its usage hides on the screen, or by a membership dictionary. Before redaction the engine takes out what the hidden layers cover, on every page and in the Forms, patterns, masks and annotation appearances it draws, with the images and annotations that belong to such a layer and everything that only hidden content draws. Then it shows all layers, so the output does not say that something is hidden. What is seen on the screen but not printed stays. A hidden annotation or form field goes with its text and value and is not counted in `annotationsRemoved`.

`allowInvalidatingSignatures: true` opts in to redacting a document that carries digital signatures, destroying them in the process. Without it such a document is rejected before anything is modified. A full-save rewrite relocates every byte the signatures' `/ByteRange` digests cover, so no signature can survive redaction: the choice is between refusing and removing, and there is no third outcome in which the document comes back both redacted and signed. Setting it on a document that carries no signature is a no-op rather than an error, it does not reach an unsigned signature field or a signing-in-progress placeholder, because neither protects anything, and it does not get an XFA form past the refusal. What it destroyed is listed in `signaturesRemoved`. Call `getSignatures` before the apply to know whether a document needs it.

`unsupportedImageFallback` decides what happens when a target partially overlaps an image whose format the mask path cannot rewrite. It decides the same for a picture in a tiling pattern or a soft mask that a target takes paint from, because such a picture is never cut: with `"remove"` all that the path paints with the pattern goes, such as a whole background, or all that is shown through the mask. `"error"` (the default) refuses the apply with an `Unsupported` error. The blockers readable from the image dictionaries (filter chain, colour space, bit depth, `/Decode`, the `/DecodeParms` shape, and the same checks on an `/SMask` or stencil `/Mask`) are caught before any page is rewritten. A `DCTDecode` image that only fails once decoded (corrupt bytes, 16-bit samples), an alpha whose samples cannot be written exactly, a fax stream whose `/DecodeParms` geometry contradicts the image's own `/Width` or `/Height`, and an intersecting image inside a Form XObject are reported later. Either way an apply that fails changes nothing, and the handle is safe to reuse. `"remove"` drops each such image invocation entirely, counting it in `imageDrawsRemovedUnsupported` and recording a warning that names the image and the blocker. Full-coverage removals never depend on this option, because covering an image entirely reads none of its samples, and neither does an overlap whose pixel geometry could not be computed.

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

- `text`: the glyph's decoded text, a single character in the supported subset. Empty when the font says the code has no text; the glyph still draws and is still removed under a target. Also empty for the second entry of a glyph that renderers draw in two different places, which happens after a `Q` inside a text object.
- `bbox`: axis-aligned bounds in normalized page space.
- `quad`: the glyph's four corners, which unlike `bbox` keep rotation and skew. Its width is the font's advance width: character and word spacing after the glyph are not in it. The first edge runs in the writing direction.
- `visible`: false when the glyph was drawn in text rendering mode 3 (invisible), as in the text layer of a scanned page. Invisible glyphs are reported because redaction still has to remove them, but they never appear in extracted text or in search results.
- `widthUnits`: raw advance width in 1/1000 em font units, before the text matrix, font size, and horizontal scaling are applied.

Unlike the other payloads the engine serializes, glyph geometry is already camelCase on the wire, so `widthUnits` crosses the wasm boundary under that name. `TextItem` is not: the engine emits `byte_start` / `byte_end` and the SDK normalizes them to `byteStart` / `byteEnd`, the same way it normalizes `page_index` to `pageIndex`.

### `DocumentSignatures`

Returned by `getSignatures`.

```ts
type DocumentSignatures = {
  signedCount: number
  unsignedFieldCount: number
  fields: SignatureField[]
  sigFlags?: number
  hasPermsDocMdp: boolean
  hasPermsUr3: boolean
  hasDss: boolean
  hasXfa: boolean
}
```

- `signedCount`: signature structures a save would invalidate. Zero means nothing in the document is currently protected.
- `unsignedFieldCount`: signature fields that have never been signed. A `"placeholder"` is not counted here: it has a value, it is simply a reservation.
- `fields`: one entry per signature structure, signed or not, including the ones reachable only through the catalog's `/Perms` rather than through a form field.
- `sigFlags`: raw `/AcroForm /SigFlags`. Evidence only, never the reason a document is refused: a document can carry `/SigFlags 3` with no signature, and a real signature with no `/AcroForm` at all. Read `signedCount` instead.
- `hasPermsDocMdp` / `hasPermsUr3`: whether the catalog's `/Perms` names a certification or a usage-rights signature.
- `hasDss`: whether the catalog carries a `/DSS` document security store, which holds signer certificates and revocation data.
- `hasXfa`: whether the form carries XFA, form state living in XML that this engine cannot rewrite.

Like every payload the engine serializes, this one crosses the boundary as plain data. Unlike most of them it needs no renaming: the Rust type is already camelCase, so the SDK hands it through untouched. An absent optional therefore arrives as `undefined`, not as `null`.

### `SignatureField`

```ts
type SignatureField = {
  name?: string
  signed: boolean
  kind: SignatureKind
  subFilter?: string
  docMdpPermissions?: number
  pageIndex?: number
  bbox?: { x: number; y: number; width: number; height: number }
}
```

- `name`: fully-qualified field name, the `/T` chain joined with `.`. Absent when the field carries no name, which is legal, and for a signature reached only through `/Perms`, which has no field at all.
- `signed`: true when this structure covers bytes a save would relocate.
- `subFilter`: the signature's `/SubFilter`, which names the format of the blob rather than anything about its validity.
- `docMdpPermissions`: a certification signature's `/DocMDP` permission level (1, 2 or 3), saying how much later change the certifier permitted.
- `pageIndex`: the page the signature's first widget is on. Absent when the signature has no widget or when no page lists it.
- `bbox`: the widget's rectangle in normalized page space, the same frame `Glyph.bbox` and `TextMatch` quads use. Present only when `pageIndex` is: a widget no page lists has no page box to normalize against.

### `SignatureKind`

```ts
type SignatureKind =
  | "approval"
  | "certification"
  | "docTimeStamp"
  | "usageRights"
  | "placeholder"
  | "unsigned"
```

- `"approval"`: an ordinary signature over the document.
- `"certification"`: the author signature named by `/Perms /DocMDP` or carrying a `/DocMDP` transform, which also declares how much later change is allowed.
- `"docTimeStamp"`: an RFC 3161 document timestamp.
- `"usageRights"`: a Reader-enabling signature, usually reached through `/Perms /UR3`.
- `"placeholder"`: a signing-in-progress reservation. The value is present but covers nothing, so nothing is protected. This is an affirmative shape and never a fallthrough for "not signed": it requires a signature blob that is absent or all-zero, so a real one is never labelled a placeholder.
- `"unsigned"`: a signature field carrying no value.

### What `searchText` matches

A literal query is matched by what a reader sees:

- Upper and lower case are equal, and any run of spaces and line breaks is one space.
- A ligature is its letters: `office` finds a page that draws `ﬃ`. A glyph can only be removed whole, so a match on part of a ligature covers all of it.
- An accented letter is the same whether the page draws one character or a letter and an accent. Accents count: `Muller` does not find `Müller`.
- Straight and typographic quotes are equal, and so are hyphens, dashes and the minus sign.
- Letter-spaced words are words. Where a gap can be letter spacing or a space, both match, and a literal query decides on each gap by itself.
- A hyphen at the end of a line matches as part of the text and as a mark of the line break.

Search cannot promise to find every place a name is shown: a scan, outlined or invisible text, a font with a wrong character map or another spelling is missed. Look at the page after a search-driven redaction.

`searchRegex` keeps the page's case and runs over the page both as it is and in plain spelling (letters for ligatures, `'` and `"` for quotes, `-` for dashes, `...` for an ellipsis). Write patterns in plain spelling.

### `SearchOptions`

Accepted by `searchText` and `searchRegex`. Every field is optional; an omitted object means the defaults.

```ts
type SearchOptions = {
  wordBoundary?: boolean
}
```

When `wordBoundary` is `true`, a match is kept only where it is not glued to a surrounding word: the character immediately before the match and the one immediately after it must not be alphanumeric. Searching `eta` on a page reading `Beta Gamma` then finds nothing, while `beta` still finds the word. Defaults to `false`.

Each side is tested only when the matched text's own edge character on that side is alphanumeric, so a query ending in `)` already carries its own separator and `(secret)` matches inside `a(secret)b`. The test runs on the same normalized text the match was found in, so a line break, a hyphenation join, and a run of spaces all read as the single space they normalize to. For `searchRegex` the edges tested are the matched substring's own.

Two limits worth knowing before reaching for it:

- The test is defined over alphanumeric characters, **not** over the regex crate's `\b`, which counts `_` as a word character. `_secret_` is bounded under `wordBoundary` and is not under `\b`, so combining the two on underscored text will disagree.
- It is meaningful only for space-separated scripts. CJK ideographs are alphanumeric, so a query inside a run of unspaced CJK text is glued on both sides and returns zero matches. Leave the option off for those scripts.

### `TextMatch`

```ts
type TextMatch = {
  text: string
  pageIndex: number
  quads: Array<[Point, Point, Point, Point]>
}
```

One quad per run of matched glyphs on a visual line, tight in that line's own writing direction, so a match on a rotated or diagonal line is a rotated quad and not an axis-aligned box around it. On slanted text the quad leans with the letters. The four points are always a parallelogram walked with the first edge along the writing direction, which is what lets them be passed straight to a `quadGroup` target and stamped with a label in the line's orientation. Quads are ordered top-to-bottom, then along the baseline.

`text` is the page's own characters in the page's own case, but not a raw slice of `PageText.text`: the marks the joining pass skipped are absent, whitespace runs are collapsed to a single space, and the result is trimmed. A caller reads back `Overflow` and `Cantabile Andante` where the page prints `Over-` / `flow` and `Cantabile -` / `Andante`. The field never carries a newline, so it renders inline safely. Both search functions populate it the same way, so a regex match's `text` is likewise collapsed and can be shorter than the span its quads cover.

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
  signaturesRemoved: RemovedSignature[]
  targets: TargetReport[]
  warnings: string[]
}
```

`targets` says what each target removed, one entry for every target of the plan in its order. See [`TargetReport`](#targetreport).

`warnings` are sentences for the person who redacts, not codes to branch on. They count pages and targets from 0 and never quote removed text. Show them all; the kinds are listed [below](#warnings).

`imageDrawsRemoved` counts the Image XObject draws removed whole because the targets covered the entire image. It counts intended full-coverage removals only and is disjoint from `imageDrawsRemovedUnsupported`.

`imageDrawsMasked` counts the Image XObject draws whose stream was rewritten in place to mask only the targeted pixel region, via copy-on-write so images shared across pages are unaffected. An image's `/SMask` alpha and stencil `/Mask` are copy-on-written and rewritten over the same region as part of the same masked draw, so an image whose information lives in its alpha is redacted rather than left legible.

`imageDrawsRemovedUnsupported` counts the Image XObject draws removed whole because a partial overlap could not be masked, either because the image format is outside the supported masking subset or because its geometry could not be computed. Every one of them is accompanied by a warning naming the XObject. Only the first source is governed by `unsupportedImageFallback`, and only its `"remove"` setting ever produces a report at all, since `"error"` throws instead.

All three `imageDraws*` counters cover page-level image work. If a target intersects an Image XObject inside a Form XObject, apply throws an explicit unsupported error instead of retaining an unreported raster stream.

`formXObjectsRewritten` counts the redacted copies of Form XObjects: one for each place on a page where a target removed something from a Form. Forms inside a Form are not counted on their own.

`overlayLabelsApplied` counts the overlay labels painted, including both per-target `label` values and the plan-level `overlayText` fallback.

`overlayLabelsClipped` lists the targets whose label did not fit inside its selected concrete quad even at the smallest allowed font size. `targetIndex` is the position of the target in the plan's `targets` array, not its position within the page. The clip is visual only: the label is painted inside that quad, while the full label text still lands in the page's text layer, so a clipped label extracts and searches in full. A labelled target must contain a non-degenerate parallelogram quad; quad groups use the largest such member, and unsupported geometry is rejected before mutation.

`signaturesRemoved` lists the signature structures destroyed under `allowInvalidatingSignatures`, one entry per structure. It is empty on every other apply, including on a document whose only signature fields were never signed, so an empty array is never evidence that a signature survived: without the opt-in a signed document is refused instead. Older vendored wasm bundles omit the field on the wire, and the SDK normalizes that to an empty array, so callers can iterate it without a null check.

### `TargetReport`

```ts
type TargetReport = {
  planIndex: number
  glyphsRemoved: number
  removedText: string
  pathsRemoved: number
  imagesRemoved: number
  annotationsRemoved: number
}
```

A second opinion on every box: show the person `removedText` before they use the file, or compare it with the text your viewer sees under the target. The engine cannot notice by itself that a font states wrong widths or characters, and this can.

- `planIndex`: position in the plan's `targets`, and in this list.
- `glyphsRemoved`: counted like `textGlyphsRemoved`.
- `removedText`: in reading order, with a space or a line break where the page has one or where text in between was kept. Invisible text, such as the text layer of a scan, comes last. Text of an annotation or image is not in it. **It is the sensitive text itself.** Do not log it, store it or send it anywhere, and keep it out of error reports and analytics.
- `pathsRemoved`: painted paths that lost all or part of their paint to this target.
- `imagesRemoved`: draws of images it removed or masked.
- `annotationsRemoved`: annotations it touches, and a pop-up or note that went along. File attachments and annotations without a place count for no target.

What lies under two targets counts for both, so the sums can be larger than the totals of the report.

### Warnings

| says | means |
|---|---|
| target N removed nothing | the box missed, or covers paint the engine does not count: look at it |
| target N lies outside the visible page area | it was applied; the coordinates may be wrong |
| characters outside the visible page area stay | text nobody sees is in the file and can be extracted |
| removed text is still quoted in the outline, destinations or page labels | set `stripNavigation` |
| removed text is still said elsewhere in the document | the places are named by their kind: a comment or field on a page without a target, a link, a tooltip, a choice, a name of a script or file, a script, metadata |
| some removed characters have no Unicode value | nobody could look for them in comments, fields and titles: look yourself |
| annotation(s) that the plan keeps lie on a target | viewers show them above the mark |
| comments, fields or a description have a word in common with the removed text | they stay; the first one's place is given |
| an annotation that no viewer shows said removed text and was removed | |
| a form field keeps its value | another widget of it was not redacted |
| ... remains referenced by content that was not redacted | an original image, Form, pattern or soft mask is still drawn at another place, a stamp for example, and is still in the file |
| what some stamps, patterns, soft masks or glyphs are drawn with could not be read, so an original was kept | comes with the one above. What cannot be read, or is too much to read, may use any name of the page |
| the original content of a redacted page is also drawn by another page | **the removed text is still in the file**, on that page |
| a removed annotation is also shown on another page | it is still there |
| replacement text of removed content is still in a property list | the file still describes it, where only extraction finds it |
| removed text is still said by the description or a property of marked content in a Form that no target touches | the same, in a header or a logo for example: a target over something the Form draws takes it out |
| removed text is still said by a Form, a pattern or a soft mask that the resources of the page list | a copy that no target touches: it can be seen beside the targets, in a tiled background for example, or on another page, or only by whoever takes the file apart. Look at the page |
| Forms, patterns and soft masks are too many to be searched | there may be such a copy |
| the structure tree does not say which element owns some of the removed content | descriptions of other content were removed to be safe |
| intersecting images were removed at invocation level | they were covered whole |
| image(s) removed entirely, or colour-key `/Mask` dropped, or nearest palette entry used | the picture lost more, or looks different, than asked |
| image(s) are covered in part at too many places for a copy each | at the other places they lost what is covered at any |
| drawn path(s) lost a whole shape | it was covered only in part, and could have been a letter |
| drawn path(s) painted with a picture in a tiling pattern went whole | the plan allows it by `unsupportedImageFallback` |
| what is painted through the soft mask is not shown any more | the same, for a picture in the mask |
| a picture in the soft mask lies under a target and is not removed from the file | nothing that a target touches is painted through the mask, so nothing of the picture was to be seen there. It can be taken out of the file |
| a Form, mask or pattern closed or opened more than it should | the file was faulty and other viewers may now show it differently |
| the XFA description of the form was removed | it repeats all values |
| the XFA description of the form stays | it can repeat what the pages say, and was not searched |
| a hidden layer was removed and what is left could not be checked | look at the page |
| something only a hidden layer draws stays in the file, because a page that cannot be read has a name for it | the hidden content can still be taken out of the file by whoever looks for it |

### `RemovedSignature`

```ts
type RemovedSignature = {
  fieldName?: string
  kind: SignatureKind
  subFilter?: string
  widgetsRemoved: number
}
```

- `fieldName`: fully-qualified field name, the `/T` chain joined with `.`. Absent for a field carrying no name, which is legal, and for a signature reached only through the catalog's `/Perms`, which has no field to be named by.
- `kind`: the same `SignatureKind` `getSignatures` reports, so a caller can line up what the document carried against what the apply destroyed. `"placeholder"` and `"unsigned"` never appear here, because neither protects anything and neither is stripped.
- `subFilter`: the removed signature's `/SubFilter`.
- `widgetsRemoved`: widget annotations unlinked with it, zero for a document timestamp and for any other signature that never had a widget. Disjoint from `annotationsRemoved`: signature widgets are gone before the per-page annotation sweep runs, so it never sees them and never counts them twice.

What was removed is listed rather than counted because a bare number could not tell a destroyed certification from an approval, nor an unnamed field from a `/Perms` signature with no field at all. There is no companion counter; `signaturesRemoved.length` is the count, matching `overlayLabelsClipped`. Every entry is a structure that is unlinked and then swept from the saved bytes rather than left in place; the signature's own field, value dictionary, and widget objects are checked absent afterwards rather than assumed gone, so if anything the engine does not rewrite still reaches one of them the apply throws naming the survivor instead of reporting it as removed. The appearance streams, `/Perms`, and `/DSS` are swept by the same pass but not each re-verified.

On the wire this entry is snake_case (`field_name`, `sub_filter`, `widgets_removed`), matching its snake_case `ApplyReport` container, and the SDK renames it. The SDK's `RawApplyReport` spells the two optional members `string | null`, which is the widest shape rather than the observed one: `serde_wasm_bindgen` emits a Rust `None` as `undefined`, not as `null`, so what actually arrives from the wasm bundle for an unnamed field is `undefined`. The normalizer coalesces with `?? undefined`, which is why both spellings land on `fieldName?: string` and a caller never has to test for two kinds of absence. The same `undefined`-not-`null` rule governs `DocumentSignatures` and `SignatureField`, which are handed through without renaming at all; only `orp-devtool`, which serializes through `serde_json` instead, writes a literal `null`.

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

const report = applyRedactions(handle, {
  targets,
  mode: "redact",
  stripMetadata: true,
  stripAttachments: true,
})

const output = savePdf(handle)
freePdf(handle)
```

## Related docs

- [Browser integration](../guides/browser-integration.md)
- [Canonical target model](target-model.md)
