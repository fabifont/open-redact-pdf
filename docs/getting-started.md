---
title: Getting Started
---

# Getting Started

## Prerequisites

- Rust stable
- `wasm32-unknown-unknown`: `rustup target add wasm32-unknown-unknown`
- `wasm-pack`
- Node.js 22.19+ or 24.5+
- `pnpm` 10+

## Install dependencies

```bash
pnpm install
```

## Verify the workspace

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
pnpm wasm:build
pnpm --filter @fabifont/open-redact-pdf build
pnpm --filter open-redact-pdf-demo-web build
pnpm --filter open-redact-pdf-demo-web test
```

## Run the demo

```bash
pnpm --filter open-redact-pdf-demo-web dev
```

The demo rebuilds the wasm bundle when the Rust or TS SDK inputs are newer than the generated browser artifacts.

## Minimal Rust example

```rust
use open_redact_pdf::{PdfDocument, RedactionPlan, RedactionTarget};

let bytes = std::fs::read("input.pdf")?;
let mut document = PdfDocument::open(&bytes)?;

let report = document.apply_redactions(RedactionPlan {
    targets: vec![RedactionTarget::Rect {
        page_index: 0,
        x: 72.0,
        y: 500.0,
        width: 120.0,
        height: 18.0,
        label: Some("[FULLNAME_1]".to_string()),
    }],
    remove_intersecting_annotations: Some(true),
    strip_metadata: Some(true),
    strip_attachments: Some(true),
    ..Default::default()
})?;

let sanitized = document.save()?;
std::fs::write("sanitized.pdf", sanitized)?;
for target in &report.targets {
    // `target.removed_text` is the sensitive text: show it, never log it.
    println!("target {}: {} glyphs", target.plan_index, target.glyphs_removed);
}
for warning in &report.warnings {
    println!("{warning}");
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Minimal TypeScript example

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

[Other bundlers, workers and Node](guides/browser-integration.md#loading-the-module) need a setting too, or none.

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

When the engine refuses, `applyRedactions` throws a subclass of `PdfError` and the document is unchanged. See [errors](reference/ts-sdk.md#errors) for the classes and what to offer for each.

`searchText` matches a literal query, case-insensitively and across line breaks: the page's whitespace runs and the query's both collapse to a single space, and a word the page hyphenated across a break is joined back together before matching, so `overflow` finds a page that prints `Over-` then `flow`. Ligatures, separate accents, quotes and dashes match their plain spelling. Two ways to narrow or widen that:

```ts
// Whole words only. `eta` no longer matches inside `Beta`.
searchText(handle, 0, "eta", { wordBoundary: true });

// Regular expressions, in Rust `regex` syntax, against the page's own case.
searchRegex(handle, 0, "[A-Z]{2}\\d{2}[ ]?[0-9A-Z]{4}");
```

`searchRegex` throws rather than returning an empty array when a pattern cannot compile or could only ever match text containing a newline, which page text never does. Both functions return the same `TextMatch` shape, so either one feeds `quadGroup` targets the same way. See the [TypeScript and WASM API](reference/ts-sdk.md) reference for the full constraints.

## Next reading

- [Rust API](reference/rust-api.md)
- [TypeScript and WASM API](reference/ts-sdk.md)
- [Browser integration](guides/browser-integration.md)
- [Migrating to 0.12](guides/migrating-to-0.12.md)
