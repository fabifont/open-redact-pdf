---
title: Canonical Target Model
---

# Canonical Target Model

The engine accepts page-space geometry targets, not screen-space UI artifacts.

## Coordinate system

Page space is the page a person sees in a viewer:

- The page is the `/CropBox`, inherited if need be and clipped to the `/MediaBox`, turned clockwise by `/Rotate` and enlarged by `/UserUnit`
- Units are points (1/72 inch) of that displayed page
- The origin is its lower left corner, x runs right and y runs up
- `page_size` / `getPageSize` is its size, which equals a PDF.js viewport at `scale: 1`

Text, glyph, search and signature geometry come back in the same space. A box drawn on the preview only needs its y axis flipped and the preview's zoom divided out.

Up to 0.11.0 coordinates differed on these pages, and plans stored for them have to be made again:

| page | what 0.11.0 did | from a 0.11.0 point to today's |
|---|---|---|
| `/Rotate` 90 or 270 | turned the page the wrong way | `(width - x, height - y)`, with the size of the displayed page |
| `/CropBox` inherited from `/Pages` | ignored it | unrotated: subtract the crop box's lower left corner, as seen from the media box's |
| `/CropBox` reaching outside the `/MediaBox` | did not clip it | unrotated: subtract the clipped lower left corner, as seen from the crop box's |
| `/UserUnit` | ignored it | multiply by the unit |

With `/Rotate` as well, both corners are the ones of the displayed page.

poppler differs in three ways, which matter when `pdftotext -bbox` supplies the boxes:

- It uses the whole media box unless it is given `-cropbox`.
- It ignores `/UserUnit`: multiply what it prints for such a page.
- Where the crop box is longer than the media box along an axis, it uses the media box along that axis. For `/CropBox [20 100 600 500]` on a 400 x 300 page it shows 400 x 300. The engine, PDF.js and Ghostscript show the part both boxes share, 380 x 200, so poppler's coordinates are off by (20, 100) there.

## Target types

### Rectangle targets

Useful for drag-based authoring and coarse manual redaction.

### Quad targets

Useful for text-aligned authoring where a single four-point region is sufficient.

### Quad-group targets

Useful for:

- multi-line text matches
- discontinuous text
- search and regex results
- future OCR or entity-driven workflows

### Optional per-target label

Every target type accepts an optional `label`, the placeholder text stamped inside one concrete target quad in `redact` mode. It takes precedence over the plan-level `overlayText`. Empty labels and labels on a `strip`- or `erase`-mode plan are rejected during normalization. Before apply mutates the document, it also rejects label text outside WinAnsi and targets without a non-degenerate parallelogram quad. Quad groups use their largest usable member rather than their union bounds, so a label never spans unredacted gaps.

## Normalization rules

Normalization is handled by `pdf_targets`.

The normalization layer:

- validates page indices
- rejects empty targets and coordinates that are not finite
- accepts targets outside the visible page; the apply removes what they cover and adds a warning
- rejects a `minGlyphOverlap` outside 0 to 0.5
- converts rectangles to canonical quads
- preserves quad groups as independent geometry regions

## What a target covers

A target covers what its quads overlap: not the upright box around a slanted quad, and not the gaps of a group. Corners have to go around the quad in order; other orders are read as the bounding box.

A glyph is removed when a target touches it. Its box spans the advance, is as high as the ink of its character can be (a capital reaches 0.76 em above the baseline, the tail of a `g` 0.24 em below), and slants with the text. It can be higher than the box that search and `getPageGlyphs` return. Only the outer 5% of the advance at either end, and no more than 5% of the box's height, does not count, so the next letter survives a box that is a hair too wide.

A box with a margin therefore also removes the letters it grazes in the lines above and below. To keep those, set the plan option `minGlyphOverlap` to the share of a glyph's box, 0 to 0.5, that the targets of the page must cover together:

```json
{ "minGlyphOverlap": 0.25, "targets": [] }
```

The price: a glyph covered less than that stays in the file, even under a painted mark. That includes a comma, a full stop or a hyphen in a box drawn tightly around it alone. Leave the option out when targets come from search, whose quads need no margin.

## Why the model is geometry-first

The apply pipeline does not need to know whether a target came from:

- a drag interaction
- a text selection
- a search term
- a regex pipeline
- a future OCR pass

Everything is compiled into page-space geometry before redaction is applied.

## Example

```json
{
  "targets": [
    {
      "kind": "rect",
      "pageIndex": 0,
      "x": 72,
      "y": 500,
      "width": 120,
      "height": 18,
      "label": "[FULLNAME_1]"
    },
    {
      "kind": "quadGroup",
      "pageIndex": 0,
      "quads": [
        [
          { "x": 320, "y": 530 },
          { "x": 378, "y": 530 },
          { "x": 378, "y": 544 },
          { "x": 320, "y": 544 }
        ]
      ]
    }
  ]
}
```
