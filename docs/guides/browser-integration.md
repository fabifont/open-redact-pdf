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
7. Call `applyRedactions`
8. Call `savePdf`
9. Offer the returned bytes as a download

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
