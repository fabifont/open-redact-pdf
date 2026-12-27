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
- rejects a `minGlyphOverlap` outside 0 to 0.2
- converts rectangles to canonical quads
- preserves quad groups as independent geometry regions

## What a target covers

A target covers what its quads overlap: not the upright box around a slanted quad, and not the gaps of a group. Corners have to go around the quad in order; other orders are read as the bounding box.

A glyph is removed when a target touches it. Its box spans the advance, is as high as the ink of its character can be (a capital reaches 0.76 em above the baseline, the tail of a `g` 0.24 em below), and slants with the text. It can be higher than the box that search and `getPageGlyphs` return. Only the outer 5% of the advance at either end, and no more than 5% of the box's height, does not count, so the next letter survives a box that is a hair too wide.

### Loose boxes on tight rows

A box with a margin therefore also removes the letters it grazes in the lines above and below. The plan option `minGlyphOverlap`, 0 to 0.2, spares them:

```json
{ "minGlyphOverlap": 0.2, "targets": [] }
```

Above 0, contact is not enough for a **letter, digit or space** when every target that touches it **comes from above or below**, that is, lies outside the glyph's box with more than half of its own height. The targets of the page must then cover at least that share of the box's height between them. Everything else still goes with any contact:

- what a target touches that lies in the glyph's box with at least half of its height, such as a tight box or a strike-through drawn on the row itself
- punctuation, accents and other signs, letters of scripts other than Latin, Greek and Cyrillic, and codes without a character: their ink can be a sliver at the edge of the box, so a target can hide all of it and hardly enter the box
- glyphs a target touches from the side: how much of the width it covers makes no difference

"Above" and "below" are meant across the glyph's own line, so turned and slanted text follows the same rule.

**No covered letter or digit stays.** A target over all the ink of a letter or digit covers more than a fifth of its box, whichever way it comes, and 0.2 is the most the option takes. What can stay is a letter that is covered in part: a box from the next row may hide up to a fifth of the box's height, such as the tail of a `g`, and the letter stays in the file with the rest of it in plain view.

The limit is 0.2 because of superscripts and subscripts. Fonts have small raised and lowered letters and digits, and their character map often calls them by the plain character. In 1,469 font files with 1.25 million outlines of letters and digits, a target from the next row that covers the ink covers at least 0.219 of the box, apart from three misnamed signs (below). With 0.25, 223 superscripts could stay; with 0.5, a superscript number could stay in the file under a painted mark.

**One case is outside this promise: a font whose character map calls a sign a letter.** The rule goes by the character, so such a sign is treated as the letter it is called. A box drawn tightly around it still removes it, unless the font draws the sign wholly outside the box of that letter; then only a higher target does, also without the option (the underscore of Symbol is one). A box that comes from the next row can hide the sign completely and leave it in the file:

| sign, called a letter | box | stays with |
|---|---|---|
| underscore | from the row below | 0.06 and more |
| cedilla, ogonek | from the row below | 0.2 |
| accents that stand alone | from the row above | about 0.1 and more |

These are signs of the twelve standard text fonts, called "a" or "A". The underscore is the one to think of, in a user name or an e-mail address. The three outlines above are accents that a symbol font calls "ŕ". Where character maps cannot be trusted, leave the option out and draw targets as high as the row.

What it saves was measured on words of 52 test files from many generators (LaTeX, browsers, office programs and others), each boxed on its own. The numbers are words whose box also took other letters, and how many letters:

| `minGlyphOverlap` | poppler's word box, 411 words | ink-high box, 411 | poppler's word box, 1,981 words | ink-high box, 1,981 |
|---|---|---|---|---|
| 0 (default) | 29, 76 | 6, 9 | 162, 433 | 20, 29 |
| 0.05 | 17, 54 | 6, 7 | 88, 295 | 20, 22 |
| 0.08 | 12, 25 | 6, 7 | 62, 125 | 20, 22 |
| 0.12 | 11, 21 | 6, 7 | 56, 108 | 20, 22 |
| **0.2** | **9, 14** | **6, 7** | **43, 72** | **20, 22** |

poppler's box is about 1.1 em high, like the text highlight of a viewer. The ink-high box covers the middle half of it. Most of what is still lost at 0.2 are signs of formulas. No word kept a letter that the default removes. A box drawn tightly around the ink of each glyph of the twelve standard text fonts removed the glyph at every value, and so did a box that came from the row above or below and covered the ink.

**Recommended:** 0.2 for boxes drawn by hand, snapped to pixels or taken from a viewer's highlight. Leave the option out when targets come from search, whose quads need no margin, and when nothing a box touches may stay.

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
