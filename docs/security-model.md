---
title: Security Model
---

# Security Model

## What counts as redaction

For this project, redaction means the output PDF no longer contains the redacted text or content in referenced page content that remains accessible after save. A visible overlay is only valid after the underlying targeted content has been removed or neutralized.

## Redaction mode semantics

Three modes are supported; all modes remove or neutralize targeted content before any visual treatment:

- **`strip`** — targeted text bytes are physically removed from text-showing operators; no overlay is painted.
- **`redact`** (default) — targeted text is replaced with blank space in the operator stream; a colored fill is painted over the region.
- **`erase`** — targeted text is replaced with blank space; no overlay is painted, leaving a visible gap.

The key invariant across all modes is that the underlying content is removed or neutralized first. The overlay in `redact` mode is a UI affordance, not a substitute for structural removal.

Placeholder labels follow the same rule. In `redact` mode a label may be stamped inside a concrete filled target quad, taken from the target's own `label` or the plan-level `overlayText`. The label is real page text written into the rewritten content stream, so it is extractable and searchable by design: it describes what was removed, it does not conceal anything. Labels never affect which content is removed. The label is oriented with the selected quad and clipped to that exact shape; quad groups use one concrete member rather than their union bounds.

## Current guarantees

- Intersecting text glyphs are removed from rewritten text-showing operators.
- Intersecting vector paint operations are neutralized.
- Image draws fully covered by targets are removed at the image invocation level. Partial overlaps are masked pixel-wise inside a copy-on-write copy of the image stream, so the untargeted part of the image survives while the targeted pixels are overwritten with the plan's fill color.
- Form XObjects whose bounding quad intersects a target are redacted via per-page copy-on-write for text glyphs and vector paint, with nested Forms handled recursively within the supported depth. Intersecting images inside Forms are rejected explicitly.
- Documents whose default Optional Content configuration hides any layer are refused by default so hidden-layer text cannot slip through unredacted. Callers can opt in with `sanitizeHiddenOcgs: true`, which strips the content gated by those layers before redaction runs and clears the catalog's hidden state on save.
- Optional intersecting annotations can be removed from touched pages.

## Current limitations

- Partial image rewriting covers raw, `FlateDecode`, and `DCTDecode` rasters at 8 bits per component in `DeviceGray`, `DeviceRGB`, or `DeviceCMYK`. Anything else (`Indexed`, `ICCBased`, `JBIG2Decode`, `JPXDecode`, `CCITTFaxDecode`, other bit depths), and any partial overlap whose pixel geometry cannot be computed, falls back to removing the whole image invocation. At page level the fallback is never silent: it is counted in `image_draws_removed_unsupported` separately from intended full-coverage removals, always emits a warning naming the XObject, and the original image object is deleted from the document.
- Image redaction inside a Form XObject is not implemented: if an inner image intersects a target, apply returns `Unsupported` rather than emitting an output that retains recoverable raster bytes. Form recursion beyond the supported depth likewise fails explicitly.
- Metadata and attachment stripping are opt-in and limited to supported object layouts.
- Composite fonts are limited to `Identity-H` with a `ToUnicode` map plus the four Unicode-keyed CJK CMaps `UniGB-UCS2-H`, `UniKS-UCS2-H`, `UniJIS-UTF16-H`, and `UniCNS-UTF16-H`; other CID encodings and all vertical (`-V`) variants still fail explicitly.
- Overlay label text is limited to `WinAnsiEncoding`, because the overlay font is Helvetica with `/Encoding /WinAnsiEncoding`. A label outside that repertoire fails the apply with `UnsupportedOption` instead of being substituted, so a stamped label always says exactly what the caller asked for.
- A target receiving a label must contain a non-degenerate parallelogram quad. Arbitrary non-parallelogram redaction geometry remains usable without labels, but cannot safely define the affine text frame and is rejected when labelled.

## Non-goals in the MVP

- pretending to sanitize PDFs outside the supported subset
- whole-page rasterization as a default fallback
- UI-only overlays that leave text searchable underneath
