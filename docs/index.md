---
title: Open Redact PDF
---

# Open Redact PDF

Open Redact PDF is a browser-first PDF redaction engine implemented in Rust and exposed to browsers through WebAssembly. The project operates on PDF structure instead of flattening pages into images, removes targeted content for a constrained but real subset of PDFs, and preserves unredacted text where the supported subset allows it.

!!! tip "Live demo"
    [Try the redaction engine in your browser →](https://open-redact-pdf.fabifont.dev){ .md-button .md-button--primary }

!!! warning "Redact again what an older version redacted"
    Versions up to 0.11.0 could leave text readable in the file under a painted box, without a warning. 0.12 fixes the causes that are known and checks every result before it returns it, but it does not repair files that exist. [Migrating to 0.12](guides/migrating-to-0.12.md) has what changed.

## Start here

- [Getting started](getting-started.md)
- [Development workflow](development.md)
- [Publishing and deployment](publishing.md)

## Reference

- [Rust API](reference/rust-api.md)
- [TypeScript and WASM API](reference/ts-sdk.md)
- [Canonical target model](reference/target-model.md)
- [Supported PDF subset and failure model](reference/supported-subset.md)
- [Workspace crate map](reference/workspace-crates.md)

## Design and security

- [Architecture](architecture.md)
- [Security model](security-model.md)
- [Why this is not a canvas overlay tool](why-not-overlays.md)
- [Roadmap](roadmap.md)

## Guides

- [Redaction workflow](guides/redaction-workflow.md)
- [Browser integration](guides/browser-integration.md)
- [Migrating to 0.12](guides/migrating-to-0.12.md)
- [Encrypted PDFs](guides/encrypted-pdfs.md)
- [Testing and fixtures](guides/testing-and-fixtures.md)
- [Releasing](guides/releasing.md)

## Engine Internals

Deep technical documentation covering PDF spec concepts, implementation decisions, tradeoffs, and code-level explanations. Start with the reading order guide.

- [Reading order for new contributors](internals/00-reading-order.md)
- [Architecture overview](internals/01-architecture-overview.md)
- [PDF primer](internals/02-pdf-primer.md)
- [Parsing model](internals/03-parsing-model.md)
- [Object model and serialization](internals/04-object-model.md)
- [Graphics state and coordinate systems](internals/05-graphics-state.md)
- [Text system and extraction](internals/06-text-system.md)
- [Search geometry and match modeling](internals/07-search-geometry.md)
- [Redaction target model](internals/08-redaction-targets.md)
- [Redaction application pipeline](internals/09-redaction-pipeline.md)
- [Writer and deterministic output](internals/10-writer.md)
- [WASM/JS boundary design](internals/11-wasm-boundary.md)
- [Security and correctness model](internals/12-security-model.md)
- [Known limitations](internals/13-limitations.md)
- [Glossary](internals/14-glossary.md)
- [PDF spec to code map](internals/15-spec-to-code.md)
- [Top 10 implementation decisions](internals/16-top-ten-decisions.md)

## Current scope

- Unencrypted PDFs, plus Standard Security Handler decryption at V = 1/2 (RC4), V = 4 (AES-128), and V = 5 (AES-256 / R = 5 or R = 6) under either the user or owner password — classic xref tables, PDF 1.5+ cross-reference streams, object streams, and the hybrid `XRefStm` form are all handled
- Unfiltered, `FlateDecode`, `LZWDecode`, `RunLengthDecode`, `ASCII85Decode`, and `ASCIIHexDecode` streams, including chains, the PNG `DecodeParms` predictors at 1, 2, 4, 8, or 16 bits per component, and the TIFF predictor at 8 bits per component only, plus `CCITTFaxDecode` (G4, G3 1D, G3 2D) as the last filter of a chain
- Deterministic full-document rewrites with FlateDecode-compressed content streams
- Form XObjects traversed for text extraction, search, and redaction of text/vector content at each place they are drawn, with nested Forms handled recursively and unsafe inner-image intersections rejected explicitly
- `Type1`, `TrueType`, and `Type0` (`Identity-H` or an embedded CMap) text, with the standard 14 fonts laid out by their AFM widths, and with `ToUnicode`, `WinAnsiEncoding`, `MacRomanEncoding`, `StandardEncoding`, and `/Encoding /Differences` decoding
- Rectangle, quad, and quad-group redaction targets in canonical page space
- A check of every result before it is returned, applies that succeed as a whole or change nothing, and a report of what each target removed
- [Limits](reference/supported-subset.md#limits) on the memory and work a document may cost
- Three redaction modes: `strip`, `redact` (default), and `erase`, with optional labels in `redact` mode set per target or via the plan-level `overlayText` fallback
- Image redaction with pixel-wise masking for partial overlaps across the scanned-document raster subset: raw and packed-filter chains at 1, 2, 4, or 8 bits per component in the device, `CalGray` / `CalRGB`, `ICCBased`, and `Indexed` colour spaces, `CCITTFaxDecode` at 1 bit per component in a gray device space, and `DCTDecode` at 8 bits per component as the sole filter, honouring `/Decode`, with `/SMask` and stencil `/Mask` alpha rewritten over the same region
- An image the masker cannot rewrite is governed by `unsupportedImageFallback`: the default refuses the apply up front rather than costing the caller an image, and `"remove"` drops the invocation with a warning; for a picture in a tiling pattern or soft mask, all that is painted with it
- Hidden-by-default Optional Content Groups are refused by default; callers can opt in via `sanitizeHiddenOcgs: true` to take what the hidden layers cover out of the document before redaction
- Digitally signed documents are detected and refused before anything is modified; `allowInvalidatingSignatures: true` removes the signature structures instead, and `getSignatures` reports what a document carries without applying anything. No signature is preserved by any path, because a full-save rewrite moves every byte its `/ByteRange` covers, and none is cryptographically validated

!!! warning "Fail-explicit design"
    Unsupported features return an explicit error instead of being silently ignored or producing incorrect output.
