---
title: Browser Integration
---

# Browser Integration

## Recommended layering

- Use PDF.js or another viewer only for preview rendering and user interaction
- Keep redaction logic in `@fabifont/open-redact-pdf`
- Convert UI events into canonical page-space geometry before calling `applyRedactions`

## Typical flow

1. Load PDF bytes from a file input
2. Call `initWasm()`
3. Open the document with `openPdf(bytes)`
4. Read page sizes and render the preview with a viewer
5. Call `getSignatures(handle)` and tell the user what saving will cost them
6. Convert pointer or search results into `RectTarget`, `QuadTarget`, or `QuadGroupTarget`
7. Call `applyRedactions`, and turn a refusal into something the person can do
8. Show what each box removed, and the warnings
9. Call `savePdf`
10. Offer the returned bytes as a download

## Loading the module

The package is an ES module that imports its `.wasm` file ([ESM integration](https://github.com/WebAssembly/esm-integration)). What has to run it:

| | needs |
|---|---|
| Vite | [`vite-plugin-wasm`](https://github.com/Menci/vite-plugin-wasm); without it the build fails with `"ESM integration proposal for Wasm" is not supported` |
| webpack 5 | `experiments: { asyncWebAssembly: true }`, on by itself since 5.109 |
| Node | 22.19, 24.5 or newer; it warns that such imports are experimental |

The Vite set-up is tested here with Vite 7 and was tried in a browser with 7.3 and 8.1; webpack's is taken from its documentation. For Vite, a module worker needs the plugin a second time:

```js
// vite.config.js
import { defineConfig } from "vite";
import wasm from "vite-plugin-wasm";

export default defineConfig({
  plugins: [wasm()],
  build: { target: "esnext" },
  worker: { format: "es", plugins: () => [wasm()] },
});
```

`target` is for a top-level `await initWasm()`, which the default of Vite before 7 does not take.

## Before the file leaves the browser

`applyRedactions` returns, for every target, the text it removed. Show it next to the box. It is the one check the engine cannot make by itself: it reads positions from the font, and a font that lies about them makes a box remove other letters than the ones under it.

```ts
const report = applyRedactions(handle, plan)
for (const { planIndex, removedText, glyphsRemoved } of report.targets) {
  showBox(planIndex, removedText, glyphsRemoved)
}
report.warnings.forEach(showWarning)
```

`removedText` is the secret itself. Render it and forget it: no log, no analytics, no error report, no request. Add `ApplyReport` to whatever your error reporter scrubs.

Read the saved bytes again with your viewer, and let the person look, before anything is uploaded.

## When an apply is refused

A refused apply has changed nothing, so the person can add a box or tick an option and try again with the same handle. The [error classes](../reference/ts-sdk.md#errors) say what to offer:

| error | offer |
|---|---|
| `PdfUnsupportedError` with a `remedy` | the option of that name, with what it costs. Do not set it silently |
| `PdfUnsupportedError` without one | nothing will help here: say so, and do not send the file as if it were redacted |
| `PdfVerificationError` with an `area` | mark the place and offer to redact it as well: a comment or form field there says the removed text |
| `PdfVerificationError` without one | other boxes may work; ask for a report of the file |
| `PdfLimitError` | say that the document is too large or too complex. For one that is known to be that large, open it again with a higher `limit` by [`openPdfWithLimits`](../reference/ts-sdk.md#openpdfwithlimitsinput-uint8array-limits-partialresourcelimits-credential-pdfhandle), never for a file from a stranger |
| `PdfPasswordError` | ask for the password |
| `PdfOptionError`, `PdfInputError` | a fault of the application, or a value a person typed, such as a label or a pattern. The document is fine |

Never fall back to the original file, and never draw a rectangle over it instead.

The demo does all of this in about 100 lines, in [`refusal.ts`](https://github.com/fabifont/open-redact-pdf/blob/main/apps/demo-web/src/refusal.ts) and [`Sidebar.tsx`](https://github.com/fabifont/open-redact-pdf/blob/main/apps/demo-web/src/components/Sidebar.tsx).

## Boxes drawn by hand

A box has a margin, and on tight lines it touches the letters above and below, which then go as well. Offer `minGlyphOverlap: 0.2` for such boxes; the demo has it as a setting. See the [target model](../reference/target-model.md#loose-boxes-on-tight-rows) for what it spares.

## In a worker

An apply can take seconds, a hostile file a minute, and more on a busy machine, and every call is synchronous. For files from strangers run the engine in a worker, and call `worker.terminate()` when it takes longer than you allow. In a worker, which needs [a setting](#loading-the-module), post `error.toJSON()` to the page: an `Error` loses its class and fields on the way.

## Signed documents

`applyRedactions` throws on a document whose signatures still protect bytes, before anything is modified. That is the engine refusing to hand back a file that looks signed and is not, and it is the default because a full-save rewrite moves every byte the signatures cover: the choice is between refusing and removing, never between removing and preserving.

Two things follow for a browser UI:

- Call `getSignatures` once after opening and drive a banner from `signedCount`. That count, not `sigFlags`, is what says a document is signed: a document can declare `/SigFlags 3` and carry no signature, and carry a real signature with no `/AcroForm` to declare it in. `sigFlags` is evidence to show, never the trigger.
- Offer the opt-in as an explicit control rather than a constant. The demo sends `allowInvalidatingSignatures: true` only when its checkbox is checked, so an unchecked box carries the engine's own default instead of restating it, and reports `report.signaturesRemoved` back to the user afterwards. Wiring the flag on unconditionally would turn the refusal off for every document and give the option nothing left to mean.

The refusal arrives as a thrown error like any other unsupported condition, so a UI that already surfaces `applyRedactions` failures needs no new error path, only a message the user can act on.

## Coordinate conversion

The demo converts preview coordinates into page-space using:

- the rendered viewport scale
- the page height from `getPageSize`
- a bottom-left page origin

That is all: `getPageSize` and a PDF.js viewport at `scale: 1` describe the same page, rotated, cropped and `/UserUnit` pages included. Do not undo the page's rotation yourself. The demo compares the two sizes before it lets anyone draw, because targets drawn on a page the engine reads differently would miss.

Do not pass screen-space pixels directly into the engine.

## Rebuilding browser artifacts

When Rust or wasm-facing code changes:

```bash
pnpm wasm:build
pnpm --filter @fabifont/open-redact-pdf build
pnpm --filter open-redact-pdf-demo-web dev
```
