---
title: Redaction Workflow
---

# Redaction Workflow

## End-to-end pipeline

1. Parse the PDF structure
2. Traverse the page tree and normalize page boxes
3. Parse page content streams into operations
4. Extract glyph geometry and searchable text
5. Normalize authoring input into canonical page-space targets
6. Remove or neutralize intersecting text, vectors, images, and annotations
7. Paint visible redaction fills
8. Save a new deterministic PDF

## Manual rectangles

Manual rectangle authoring is a UI convenience layer. The engine still receives canonical page-space targets, not DOM coordinates.

## Search-driven redaction

Search works in visual glyph order and returns quad groups. These can be passed directly into `apply_redactions`.

## Redaction modes

The `mode` field on `RedactionPlan` controls the visual and structural output:

| Mode | Bytes removed | Overlay painted | Surrounding text |
|---|---|---|---|
| `strip` | yes | no | shifts to fill gap |
| `redact` | yes (blank space) | yes | stays in place |
| `erase` | yes (blank space) | no | stays in place |

`redact` is the default when `mode` is omitted. The fill color for the overlay defaults to black and can be overridden via `fill_color` / `fillColor`.

## Apply semantics

- text glyphs intersecting a target are removed or replaced according to the selected mode
- intersecting path paints are neutralized
- image draws fully covered by targets are removed at invocation level; partial overlaps are masked pixel-wise inside a copy-on-write copy of the image stream, alpha channels included, and the pixel subset the masker covers is listed in the [supported subset](../reference/supported-subset.md)
- an image the masker cannot rewrite is a policy decision, not a silent one. `unsupportedImageFallback` defaults to `"error"`, which refuses the apply, with a read-only pre-flight catching the blockers the image dictionaries can answer (filter chain, colour space, bit depth, `/Decode`, the `/DecodeParms` shape, and the same checks on an `/SMask` or stencil `/Mask`) before any page is modified. Set it to `"remove"` to drop such invocations instead, counted in `imageDrawsRemovedUnsupported` with a warning naming the image and the blocker. This is the setting a scanned-document workflow wants when finishing the job matters more than keeping an image the engine cannot read
- a partial overlap whose pixel geometry cannot be computed removes the whole invocation whatever the policy says, and so does a full cover, because neither reads any samples
- inline images (`BI`/`ID`/`EI`) survive a redaction elsewhere on the page unchanged; one that intersects a target fails the apply under both policies, because its samples are in the content stream rather than in a rewritable object
- Form XObjects whose bounding quad intersects a target are redacted via per-page copy-on-write for text and vector paint, with nested Forms recursing up to depth 8. Exceeding that depth, or intersecting an Image XObject inside a Form, fails explicitly because the nested raster stream cannot yet be removed or masked safely
- documents with hidden-by-default Optional Content Groups are refused by default so hidden-layer content cannot slip through; `sanitizeHiddenOcgs: true` opts into stripping the gated content instead
- optional annotation removal can strip intersecting annotation objects from touched pages
- in `redact` mode a Helvetica label is oriented inside one concrete target quad, auto-sized from exact WinAnsi advances and AFM-derived vertical ink metrics, and coloured for contrast against the fill. Each target's own `label` wins over the plan-level `overlayText`; a label that still overflows at the smallest allowed size is clipped to that quad and reported in `overlayLabelsClipped`, while its full text stays in the text layer. Quad groups use their largest usable member instead of the union bounds; labelled arbitrary quads that are not parallelograms fail explicitly
- label text must be encodable in `WinAnsiEncoding`; anything outside it fails the apply with `UnsupportedOption` before the document is modified

## Save semantics

The writer emits a new PDF with a full save. Rewritten content streams are FlateDecode-compressed. The output does not rely on hidden references back to the original file, and xref streams + object streams from the input are flattened into a single classic xref table with inline indirect objects.
