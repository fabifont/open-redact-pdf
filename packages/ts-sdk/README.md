# @fabifont/open-redact-pdf

Typed TypeScript and WebAssembly SDK for `open-redact-pdf`.

## Install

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

## Basic usage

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

`applyRedactions` succeeds as a whole or throws a typed `PdfError` and changes nothing.

- `report.targets` has the text each target removed. It is the sensitive text itself: show it, and keep it out of logs.
- For boxes drawn by hand set `minGlyphOverlap: 0.2`, which spares the rows above and below.
- A `PdfVerificationError` with an `area` says where a comment or form field still has the removed text. A target there completes the plan.
- A `PdfUnsupportedError` with a `remedy` names the plan option that lifts the refusal.

For the full API and integration guidance, see:

- https://fabifont.github.io/open-redact-pdf/reference/ts-sdk/
- https://fabifont.github.io/open-redact-pdf/guides/browser-integration/
- https://fabifont.github.io/open-redact-pdf/guides/migrating-to-0.12/
