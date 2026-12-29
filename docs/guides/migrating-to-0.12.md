---
title: Migrating to 0.12
---

# Migrating to 0.12

Versions up to 0.11.0 could leave targeted text in the file under a painted box, or remove text nobody asked for. 0.12 fixes the causes that are known, checks every result before it returns it, and refuses where it cannot be right. Upgrade, and **redact again what matters**: a file that 0.11.0 or older wrote is not repaired by this.

Four things need your attention in every application:

1. [Errors are classes now](#errors), and there are [more refusals](#new-refusals). Handle both.
2. [Stored coordinates](#coordinates) are wrong on turned, cropped and scaled pages.
3. [Boxes with a margin](#what-a-box-removes) take more letters of the rows beside them, unless you set `minGlyphOverlap`.
4. The [report](#the-report) has the removed text in it. Keep it out of your logs.

## Errors

**Before**, the SDK threw plain strings. **Now** it throws subclasses of `PdfError`, which is an `Error`. The former string is `error.message`.

```ts
// 0.11
try { applyRedactions(handle, plan) } catch (error) {
  if (String(error).startsWith("unsupported feature")) { /* ... */ }
}

// 0.12
try { applyRedactions(handle, plan) } catch (error) {
  if (error instanceof PdfUnsupportedError) { /* error.feature, error.remedy */ }
}
```

**Do:** replace `typeof error === "string"` and tests on the beginning of `String(error)`, which now begins with the class name. Code that reads `error instanceof Error ? error.message : String(error)` keeps working, and matching on words of the message does until a message changes. The [table of classes](../reference/ts-sdk.md#errors) has the fields. From a worker, post `error.toJSON()`.

**Also refused now**, with a `PdfInputError`: a name in a plan, a target or search options that does not exist, and a page index that is no whole number from 0. Up to 0.11 `stripAttachment: true` (without the last `s`) was ignored and the attachments stayed, and `extractText(handle, undefined)` read page 0.

**Do:** take data of your own, such as an `id` or a colour for the screen, out of the targets before you pass them:

```ts
const targets = boxes.map(({ id, ...target }) => target)
```

In **Rust**, `PdfError` has two new variants, `VerificationFailed` and `LimitExceeded`. An exhaustive `match` needs an arm for each. `apply_redactions` reports a target that cannot be used as `UnsupportedOption`, no longer as `Parse`.

## Nothing or everything

**Before**, an apply that failed on page 3 could have changed pages 1 and 2 of the open document. **Now** it changes nothing, and the handle can be used on.

**Do:** drop the code that reopens the document after an error.

## Coordinates

Page space is now what a viewer shows: the size from `getPageSize` equals a PDF.js viewport at `scale: 1`, and everything the engine takes and returns is in it. On a plain page nothing changes. These pages change:

| page | 0.11 | 0.12 | from an old point to a new one |
|---|---|---|---|
| `/Rotate` 90 or 270 | turned the wrong way, so a box on the displayed page removed nothing there | as displayed | `(width - x, height - y)`, with the new page size |
| `/CropBox` inherited from the page tree | ignored | used | subtract its lower left corner |
| `/CropBox` that reaches outside the page | used as it is | cut to the `/MediaBox` | subtract the corner of the cut |
| `/UserUnit` | ignored | multiplies sizes and coordinates | multiply by it |

**Do:** remove any code of yours that turned or shifted coordinates to make up for this. Make stored plans for such pages again rather than converting them; the [target model](../reference/target-model.md#coordinate-system) has the exact rules if you must. A target outside the page was an error; now it is applied and a warning says so.

## Glyph, item and match boxes

- **Character and word spacing** after a glyph is no longer part of its box. In letter-spaced text there are gaps between the boxes of `getPageGlyphs`.
- **Standard fonts without `/Widths`** (Helvetica, Times, Courier, common in generated files) are laid out by their real widths. Up to 0.11 every glyph counted as 0.6 em wide, and boxes were off by whole words.
- **Mirrored text** (a negative size or scaling) can have the corners of its quad in the other direction of rotation.
- **Slanted text** has slanted quads. `quads` of a match are parallelograms, no longer always rectangles.
- A glyph's `text` can be empty: the font does not say what it is. It is still drawn and still removed.

**Do:** draw match quads as polygons. Do not widen glyph boxes to close the gaps: there is nothing in them. Compute coordinates again if you keep them next to a document.

## Text and search

`extractText` reads letter-spaced words as words, and joins separate accents, ligature glyphs, Symbol signs and tabs differently. Search finds more than before: ligatures by their letters, accents however they are drawn, quotes and dashes by the keys of a keyboard, both readings of a doubtful gap. Text in the Symbol font is found by the signs it shows and no longer by the keys that type them: `α`, not `a`.

**Do:** throw away stored offsets (`byteStart`) into the text. Do not assume that `match.text` equals the query. Write regular expressions in plain spelling, and drop workarounds for the cases above: they can match twice.

## What a box removes

**Before**, a glyph was tested with a box lower than its ink. **Now** it is as high as the ink can be, so nothing readable is left at the edge. The price: a box with a margin reaches the letters of the rows above and below more often.

```ts
// Boxes drawn by hand, snapped to pixels, or taken from a viewer's highlight
applyRedactions(handle, { targets, minGlyphOverlap: 0.2 })

// Targets from searchText and searchRegex: leave it out
applyRedactions(handle, { targets })
```

`minGlyphOverlap` goes from 0 to 0.2; more is refused. The [target model](../reference/target-model.md#loose-boxes-on-tight-rows) has what it spares and the measurements.

Other changes in what goes and what stays:

| | 0.11 | 0.12 |
|---|---|---|
| lines, fills, table rows | dropped whole when touched | cut: only the part under the box goes |
| text drawn as outlines | the coordinates stayed in the file | gone; a letter goes whole |
| a Form or image drawn at several places | changed everywhere, or the original stayed | changed where a target is |
| `/ActualText`, `/Alt` and the like | stayed, with the removed text in them | go with what they describe |
| a form field under a box | the drawing went, the value stayed | both go, and any XFA with them |
| a comment under a box, with `removeIntersectingAnnotations: false` | stayed as it was | stays without its text |
| the thumbnail (`/Thumb`) and private application data (`/PieceInfo`) of a page | stayed | go from every page that is changed |
| removed objects | could stay in the file, unreferenced | nothing unreferenced is written |
| slanted text beside a box | could go along | stays |

**Do:** update tests that compare saved files, their sizes or object numbers with earlier output. `pathPaintsRemoved` counts paths that lost a part as well, and `formXObjectsRewritten` counts places, not Forms.

## Limits

A small file could ask for all the memory of a tab, which ended it, or keep it busy for minutes. **Now** every call has [limits](../reference/supported-subset.md#limits) on memory and work, and a document that passes one is refused with a `PdfLimitError` that names it. The defaults are far above what the real documents we measured need. One page with more than 1,000,000 operators or 500,000 glyphs, more than 2,000,000 objects, and files above 384 MiB pass them.

**Do:** handle `PdfLimitError` like any other refusal: the document of the handle is unchanged. If your documents are larger, or your devices smaller, set limits of your own. A file made for it can still take many seconds until it is refused, so run the engine [in a worker](browser-integration.md#in-a-worker) that you can end:

```ts
const handle = openPdfWithLimits(bytes, { glyphs: 2_000_000 })
```

## Hidden layers

`sanitizeHiddenOcgs: true` took hidden layers out of the page itself and then showed all of them. Layers inside Forms, patterns, masks and comments, and images or comments that belong to a layer, **became visible**. Now they are taken out as well, with everything that only hidden content draws.

A document counts as one with hidden layers in more cases: when the usage of a layer hides it on the screen (`/ViewState /OFF`), and when a membership dictionary hides content although no layer is off. Up to 0.11 such documents were redacted without a word about it, and the text you could not see stayed.

**Do:** redact again what was made with this option. Expect the `PdfUnsupportedError` with the remedy `"sanitizeHiddenOcgs"` more often.

## New refusals

A document that 0.11 took may be refused now. In every case 0.11 gave a wrong or uncertain result without a word.

| refused | class | what to do |
|---|---|---|
| a comment or form field on the page still says the removed text | `PdfVerificationError`, check `"residue"`, with `area` | offer to redact that place as well, see below |
| the result is wrong for another reason | `PdfVerificationError` with another check, or without `area` | tell the person it cannot be redacted; report the file |
| text in a font whose widths the file does not give; vertical writing; Type3 or unmapped codes; a composite font without `/Encoding`, or with an embedded CMap that is based on another one than Identity-H, or names its base only in `/UseCMap` | `PdfUnsupportedError` when the page is read or redacted | none; other pages work |
| text in a tiling pattern or soft mask under a target | `PdfUnsupportedError` | a target elsewhere |
| a picture in a tiling pattern under a target that covers only a part of the paint, unless a whole tile is seen beside it; a picture in a soft mask under a target, when the target also takes away something painted through the mask, also a picture that the mask shows through a pattern or a mask of its own, as Chromium prints `mask-image` | `PdfUnsupportedError`, remedy `"unsupportedImageFallback"` | a target over all of it, or ask, then set the option: all of that paint goes, a whole background too |
| the same picture in a soft mask, when an annotation, a pattern or a glyph without resources of its own is drawn with the graphics state of the page | `PdfUnsupportedError`, no remedy | a target over all that is painted through the mask, or beside the picture |
| with `removeIntersectingAnnotations: false`: a kept annotation on a target shows removed text | `PdfVerificationError`, check `"residue"`, with `area` | let it be removed |
| an image inside a Form under a target, at any place it is drawn; a Form that draws itself | `PdfUnsupportedError` | a target elsewhere |
| Forms nested more than 16 deep; soft masks or patterns nested more than 32 deep on a page with a target, in the mode `"redact"` | `PdfUnsupportedError` | none |
| text of font size 0 with character or word spacing under a target | `PdfUnsupportedError` | a target elsewhere, or the mode `"strip"` |
| something the file needs was deleted, or given a new generation, by a later revision of it | `PdfMissingObjectError` | none: the file is damaged. Up to 0.11 the old object was used |
| a file with an object of the highest number there is, 8,388,607, once something was added to it | `PdfUnsupportedError` from `savePdf` | none |
| numbers PDF does not have, absurd nesting, sizes or object numbers, a name of more than 65,536 bytes, a number or an operator of more than 1,024 | an error when the document is opened, or the page is read | none: the file is broken or hostile |
| more memory or work than the [limits](#limits) allow, or a result that is too large to be opened again with them | `PdfLimitError` with `limit` and `allowed` | raise that limit for a document you trust |
| [hidden layers](#hidden-layers) that 0.11 did not notice | `PdfUnsupportedError`, remedy `"sanitizeHiddenOcgs"` | ask, then set the option |
| with `sanitizeHiddenOcgs`: a layer that begins in a Form, pattern, mask or comment and does not end there; one in the glyphs of a Type3 font; a hidden soft mask or pattern that visible content is drawn with; hidden text that clips; text after hidden text whose width is not known, or in a Form that is drawn with different fonts or spacings; a template page with a hidden layer; streams that draw each other more than 32 deep or too often | `PdfUnsupportedError` | none |
| a string, comment or inline image of a page that is cut in two by the end of a content stream | `PdfUnsupportedError` when the page is read, searched or redacted | none: viewers show different things there |
| `minGlyphOverlap` outside 0 to 0.2 | `PdfOptionError` | |

The first is the one people meet. Offer the place, add the target and apply again; there can be more than one place:

```ts
function redact(handle: PdfHandle, plan: RedactionPlan): ApplyReport | RedactionTarget {
  try {
    return applyRedactions(handle, plan)
  } catch (error) {
    if (
      error instanceof PdfVerificationError &&
      error.check === "residue" &&
      error.area &&
      error.pageIndex !== undefined
    ) {
      return { kind: "rect", pageIndex: error.pageIndex, ...error.area } // ask, then add it
    }
    throw error
  }
}
```

Do not answer a refusal by sending the original, or by drawing a box over it.

Some documents work now that did not: unusual fonts that no page shows, targets off the page, `/Contents` and annotation shapes that are rare but legal, Forms nested up to 16 deep, and more. If you special-cased such files, try again without.

## Warnings

There are more of them, and they matter more: removed text that is still said in the outline, in a comment or form field of another page, in the description of a Form beside the box, or in a Form, pattern or soft mask that the page lists; a picture that stays in a soft mask; a box that removed nothing; text outside the visible page. The apply does not change what no box touches, so it can only tell you of these. They never quote what was removed. **The text of other pages is not searched**: look for a name on every page. The warning "fell back to strip mode" is gone, because no apply does that any more.

**Do:** show `report.warnings` to the person who redacts. Do not treat a warning as a failure, and do not match on its words. All of them are [listed here](../reference/ts-sdk.md#warnings). For the outline there is a new option, `stripNavigation: true`, which removes the outline, named destinations and page labels.

## The report

`ApplyReport.targets` is new: for every target the text it removed and how many paths, images and annotations.

**Do:** show it before the file is used. It finds what the engine cannot: a font that lies about its widths. And **do not log it**. Applications that log or send the whole report, which was harmless up to 0.11, would now log the very text that was to disappear:

```ts
const { targets, ...counts } = report
logger.info("redacted", counts)
```

In Rust, `println!("{report:?}")` does the same.

## Loading

With Vite 8 an application built without an error, and then every call failed with `Cannot read properties of undefined (reading '__wbindgen_malloc')`: the package said that its modules have no side effects, and Vite left out the statements that start the wasm module. This is fixed.

**Do:** remove a workaround of yours, such as an alias to glue code of your own. See [Loading the module](browser-integration.md#loading-the-module) for the set-up.

## Saving

Files are written without objects nothing refers to, and without linearization ("fast web view"). `stripMetadata` also removes the XMP of pages, images, Forms and fonts. In Rust, `pdf_writer::save_document` returns a `Result`.

## Rust types

- `ApplyReport`, `RedactionPlan`, `NormalizedRedactionPlan` and `Glyph` have new fields. Build plans with `..Default::default()`.
- `PdfFile::objects` is an `ObjectTable` and `PdfStream::data` a `StreamData`, which are shared between copies of a document. A map or a `Vec` converts with `.into()`, and `change_each` takes the place of `values_mut`. `ContentStream::decoded` and `ParsedPageContent::bytes` are gone.
- `PageBox` has `user_unit`, `ExtractedPageText` a private field, and `PageInfo::resources` is a `SharedDictionary`.
- Names that are not UTF-8 hold private code points (`U+10FE00` and up) where they held `U+FFFD`.
- `PdfErrorDetails::from(&error)` is new: an error as plain data for JSON.

## Coming from before 0.11

These changed earlier and are easy to miss when you skip versions:

| since | change | do |
|---|---|---|
| 0.11 | a signed document is refused | ask, then set `allowInvalidatingSignatures: true` |
| 0.10 | an image that cannot be masked in part is refused; before, it was dropped with a warning | set `unsupportedImageFallback: "remove"` for the old way |
| 0.8 | `TextItem.charStart` and `charEnd` are called `byteStart` and `byteEnd`, and count UTF-8 bytes, no longer characters | read the new names: the old ones are `undefined`. Do not use them with `text.slice`, which is wrong after the first letter outside ASCII |
| 0.8 | `extractText` returns visual reading order; before, the order of the content stream | sort `items` by `byteStart` |
| 0.7 | `overlayText` with the mode `"erase"` is refused; before, it was ignored | leave it out, or use `"redact"` |
| 0.7 | `overlayText` with characters outside Windows-1252, such as `漢`, is refused | use another label |
| 0.7 | an image or deep nesting inside a Form under a target is refused | |

## Checklist

- [ ] errors are caught by class or `kind`, not as strings
- [ ] a `PdfLimitError` is handled
- [ ] targets and plans hold no names of your own
- [ ] a verification error with the check `"residue"` and an `area` leads to an offer, and no error leads to the original being sent
- [ ] own corrections for turned or cropped pages are gone, and stored plans for them are made again
- [ ] no code reads `charStart` and `charEnd`, and `byteStart` and `byteEnd` are taken as bytes
- [ ] `minGlyphOverlap: 0.2` for boxes drawn by hand
- [ ] `report.targets` and `report.warnings` are shown, and `targets` is in no log
- [ ] files that an older version redacted and that matter are redacted again from the original
