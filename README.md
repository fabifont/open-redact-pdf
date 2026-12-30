# Open Redact PDF

A browser-first PDF redaction engine built in Rust and compiled to WebAssembly. Operates on PDF structure rather than flattening pages to images, removes targeted content from content streams, and preserves searchable text outside redacted regions.

**[Live demo](https://open-redact-pdf.fabifont.dev)** · **[Documentation](https://fabifont.github.io/open-redact-pdf)**

> [!IMPORTANT]
> **Upgrade to 0.12, and redact again what matters.** Versions up to 0.11.0 could leave text readable in the file under a painted box, without a warning. A file that an older version wrote is not repaired by an upgrade. The [changelog](CHANGELOG.md) says when this happened, and [migrating to 0.12](https://fabifont.github.io/open-redact-pdf/guides/migrating-to-0.12/) what to change in an application.

**Status:** pre-1.0. A minor version can change behaviour and types, so read the changelog before you upgrade. The engine supports a [subset of PDF](https://fabifont.github.io/open-redact-pdf/reference/supported-subset/) and refuses the rest. No check finds everything: let a person look at the result and at the report before a file is given away.

---

## Key properties

- Redaction removes content from PDF structure — a visible rectangle alone is not a redaction
- Per-target placeholder labels can be oriented and clipped inside a concrete redaction quad, sized with Helvetica glyph metrics
- Text extraction and search work in visual reading order: word gaps expressed only by glyph positioning are recovered, and rotated or angled lines cluster along their own baseline at any angle
- Search covers literal queries, regular expressions, and whole-word matching, and reads a word back together across a line break that hyphenated it
- Per-glyph geometry is available on demand, with quads that keep rotation and skew and a flag for invisible OCR text
- Scanned pages redact pixel-wise: a target covering part of an image rewrites that part of the raster inside a copy-on-write copy, across raw, Flate, LZW, RunLength, ASCII85 and ASCIIHex rasters at 1, 2, 4 or 8 bits per component, CCITT G3/G4 at 1 bit per component in a gray device space, and JPEG at 8 bits per component as the sole filter, in the device, `CalGray`/`CalRGB`, `ICCBased` and `Indexed` colour spaces, honouring `/Decode`
- An image's `/SMask` alpha and stencil `/Mask` are rewritten over the same region, so a signature composited as a flat colour plus a shape-carrying alpha is actually redacted rather than left legible
- An image the masker cannot read is a decision, not a default: `unsupportedImageFallback` refuses the apply up front unless the caller opts into dropping the image
- A digitally signed document is refused before anything is modified rather than quietly rewritten around its signature; `allowInvalidatingSignatures` removes the signature structures instead, and `getSignatures` reports what a document carries beforehand. No path preserves a signature, because a full save moves every byte the `/ByteRange` covers
- Unredacted text stays searchable and selectable where the supported subset allows
- Unsupported features return an explicit error rather than silently corrupting output
- Every apply checks its own result before returning it, and one that fails, for whatever reason, leaves the document unchanged
- The report says what each target removed, the text included, so a person can check it before the file is used; refusals are typed, and name the option that lifts them or the place on the page that is still in the way
- `minGlyphOverlap` keeps a loosely drawn box from taking letters of the rows beside it
- Deterministic full-document rewrite on every save
- The wasm bundle ships under an enforced gzip budget, checked in CI, in the demo deploy, and in the release build

The [security model](https://fabifont.github.io/open-redact-pdf/security-model/) and [supported PDF subset](https://fabifont.github.io/open-redact-pdf/reference/supported-subset/) are documented in full.

## Search

Three ways to find text, all returning the same page-space quads that feed a redaction target:

```ts
searchText(handle, 0, "account");                        // literal, case- and whitespace-insensitive
searchText(handle, 0, "eta", { wordBoundary: true });    // whole words only
searchRegex(handle, 0, "[A-Z]{2}\\d{2}[ ]?[0-9A-Z]{4}"); // Rust regex syntax, page's own case
```

A literal query folds case on both sides and collapses whitespace on both sides, so it matches across a line break without knowing where the break fell. A word the page hyphenated across that break is joined back together first, so `overflow` finds a page printing `Over-` then `flow`, while a spaced dash at a line end is dropped rather than joined, so `Cantabile -` then `Andante` stays two words. Ligatures match their letters, separately drawn accents their accented letter, typographic quotes and dashes the ones on a keyboard, and letter-spaced words are words. Search cannot find what is not text, such as a scan, so look at the page afterwards. Regular expressions run against a case-preserving twin of the same index, and a pattern that cannot compile or could only ever match text containing a newline throws rather than quietly finding nothing. The full constraints are in the [TypeScript](https://fabifont.github.io/open-redact-pdf/reference/ts-sdk/) and [Rust](https://fabifont.github.io/open-redact-pdf/reference/rust-api/) API references.

## Bundle size

The browser bundle is measured as gzipped bytes and gated by `scripts/wasm-size-budget.json`. Adding the regex engine cost 133,648 gzip bytes and the CCITT fax decoder 4,394; a size-tuned `[profile.release]` landed before either and saved more than both, which brought 0.11.0 to 572,096 against the 599,414 of 0.8.0. The redaction fixes and the check of every result in 0.12 cost about 254,000 more. The way the bundle is built (`scripts/optimize-wasm.mjs`) takes about 168,000 of that back, for about 658,000 in all. Those figures are from Node 26; the zlib of Node 22, which CI runs, compresses the same bytes to about 672,000 (and 0.11.0 to about 582,000), and the budget is set for it. The budget is a blocking step in CI, in the demo deploy, and in the release build immediately before the npm publish, so it cannot drift unnoticed. Check it locally with:

```bash
just check-wasm-size
```

Raising the budget is a deliberate act: the new measurement and the reason for the growth belong in the same commit.

## Quick start

```bash
npm install @fabifont/open-redact-pdf
npm install --save-dev vite-plugin-wasm
```

The package imports its `.wasm` file as a module, which Vite cannot do without a plugin:

```js
// vite.config.js
import { defineConfig } from "vite";
import wasm from "vite-plugin-wasm";

export default defineConfig({
  plugins: [wasm()],
  build: { target: "esnext" }, // for the top-level await below, before Vite 7
});
```

[Other bundlers, workers and Node](https://fabifont.github.io/open-redact-pdf/guides/browser-integration/#loading-the-module) need a setting too, or none.

```ts
import {
  applyRedactions,
  freePdf,
  initWasm,
  openPdf,
  savePdf,
  searchText,
} from "@fabifont/open-redact-pdf";

await initWasm();
const handle = openPdf(inputBytes); // a Uint8Array

const report = applyRedactions(handle, {
  targets: searchText(handle, 0, "account").map((match) => ({
    kind: "quadGroup",
    pageIndex: match.pageIndex,
    quads: match.quads,
    label: "[ACCOUNT]",
  })),
  stripMetadata: true,
  stripAttachments: true,
});
const output = savePdf(handle);
freePdf(handle);

// For the person to look at before the file is used. Never log the first.
const removed = report.targets.map((target) => target.removedText);
const warnings = report.warnings;
```

`applyRedactions` succeeds as a whole or throws a typed `PdfError` and changes nothing. A file made to be expensive can take many seconds, up to a minute of processor time in our tests, before it is refused or done: for files from strangers, run the engine in a worker with a time limit. The [getting started guide](https://fabifont.github.io/open-redact-pdf/getting-started/) goes on from here, and [migrating to 0.12](https://fabifont.github.io/open-redact-pdf/guides/migrating-to-0.12/) is for applications on an older version.

## Working on the engine

```bash
# Install JS dependencies
just install

# Full build (wasm → ts-sdk → demo)
just build

# Run all tests
just test

# Start the demo dev server
just dev

# Rebuild the wasm bundle and check it against the gzip size budget
just check-wasm-size
```

See the [getting started guide](https://fabifont.github.io/open-redact-pdf/getting-started/) for prerequisites.

## Packages

| Package | Description |
|---|---|
| [`open-redact-pdf`](https://crates.io/crates/open-redact-pdf) | Rust facade crate with the stable public API |
| [`@fabifont/open-redact-pdf`](https://www.npmjs.com/package/@fabifont/open-redact-pdf) | Typed TypeScript wrapper for the WASM bundle |

## Releases

Every version is published from one tag: the Rust crates to crates.io and `@fabifont/open-redact-pdf` to npm. The [changelog](CHANGELOG.md) says what changed, and [docs/guides/releasing.md](docs/guides/releasing.md) has the steps.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
