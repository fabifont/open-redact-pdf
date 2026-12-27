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

- Text glyphs a target touches are removed from rewritten text-showing operators. "Touches" ignores the outer 5% of the advance at either end of a glyph, and the caller can ask for more overlap with `minGlyphOverlap`, which can leave a barely covered glyph in the file.
- Every code a page shows can be selected, also one with a negative or zero size, without an advance width, or without a Unicode value. Text whose font cannot be loaded is refused. Text that renderers draw in two places, after a `Q` inside a text object, is removed by a target on either.
- Text outside the visible page area is not hidden from anyone who extracts it. It can be found by search and targeted like the rest, and an apply that touches the page warns when some of it stays.
- Intersecting vector paint operations are neutralized.
- Image draws fully covered by targets are removed at the image invocation level. Partial overlaps are masked pixel-wise inside a copy-on-write copy of the image stream, so the untargeted part of the image survives while the targeted pixels are overwritten with the plan's fill color. An image's `/SMask` alpha and its stencil `/Mask` are copy-on-written and rewritten over the same region, so an image whose information lives in its alpha, a signature composited as a flat colour plus a shape-carrying `/SMask`, is redacted rather than left legible. A colour-key `/Mask` array is dropped from the masked copy, because a range covering the fill would turn the painted block itself invisible.
- Originals displaced by a copy-on-write rewrite, images, alpha streams, Forms, and the resource dictionaries a rewrite cloned past, are swept out of the saved file unless a page still draws them, so an unmasked original cannot ship alongside its masked copy. A resource dictionary that only names one, shared or inherited, does not keep it. An original drawn at a place that was not redacted is kept and reported as a warning: dropping it would break a page that was never redacted, and a caller who is not told cannot decide what to do about it.
- Inline images (`BI`/`ID`/`EI`) survive a redaction elsewhere on the page verbatim rather than being silently dropped, and one that intersects a target refuses the apply under every fallback policy.
- Form XObjects are redacted at each place they are drawn: a placement that meets a target gets a copy with the text glyphs and vector paint removed, and other placements keep the original. Nested Forms are handled recursively within the supported depth. Intersecting images inside Forms are rejected explicitly.
- An apply writes only objects the document reaches, and nothing it removed stays as one: originals of images with their soft masks, rewritten Forms, replaced content streams, and removed annotations with their form fields and values. An original that is still drawn at a place that was not redacted stays, and a warning names it.
- The redacted copy of an image or a Form leaves out alternate images, metadata and the private data of the application that wrote it, because they can repeat what was removed.
- Removing any form field widget removes the XFA description of the form, which repeats all values.
- Documents whose default Optional Content configuration hides any layer are refused by default so hidden-layer text cannot slip through unredacted. Callers can opt in with `sanitizeHiddenOcgs: true`, which strips the content gated by those layers before redaction runs and clears the catalog's hidden state on save.
- Documents carrying a digital signature that still protects bytes are refused before anything is modified, so no apply emits a file whose signature markers outlive the content they cover. `allowInvalidatingSignatures: true` removes those structures instead, field and value dictionary and PKCS#7 blob and widgets and appearance streams and the catalog's `/Perms` and `/DSS`, unlinked first and then swept by forward reachability so a shared resource survives. The signature's own field, value, and widget objects are then checked absent from the saved objects rather than assumed: a signature the strip cannot fully reach, because a reference this engine does not rewrite still points at it, fails the apply naming the survivor instead of reporting a removal that did not happen. `getSignatures` reads the same scan without applying anything.
- Optional intersecting annotations can be removed from touched pages.

## Current limitations

- Partial image rewriting covers raw rasters and chains of `FlateDecode`, `LZWDecode`, `RunLengthDecode`, `ASCII85Decode`, and `ASCIIHexDecode`, at 1, 2, 4, or 8 bits per component in `DeviceGray`, `DeviceRGB`, `DeviceCMYK`, `CalGray`, `CalRGB`, `ICCBased`, or `Indexed`, honouring `/Decode`. PNG predictors run at any of those depths; the TIFF predictor runs at 8 bits per component only. `CCITTFaxDecode` terminating such a chain is covered at 1 bit per component in a gray device space and nothing else, because that is the only thing the codec produces. `DCTDecode` has its own path at 8 bits per component, and only when it is the whole filter chain: that path reads the raw stream bytes, so a wrapper such as `[/ASCII85Decode /DCTDecode]` is refused. What is left outside is `JBIG2Decode`, `JPXDecode`, `Lab`, `Separation`, `DeviceN`, `/ImageMask` stencils used as the base image, 16 bits per component, array-valued `/DecodeParms`, the TIFF predictor at anything but 8 bits per component, a `DCTDecode` wrapped in another filter, and a fax stream declaring anything but 1 bit in a gray device space.
- Removal is no longer the unconditional answer for those. `unsupportedImageFallback` decides: the default, `"error"`, refuses the apply rather than silently costing the caller an image they never asked to lose, and a read-only pre-flight asks the questions the image dictionaries can answer (filter chain, colour space, bit depth, `/Decode`, the `/DecodeParms` shape, and the same set again for an `/SMask` or stencil `/Mask`) before any page is modified. `"remove"` drops each such invocation, counts it in `image_draws_removed_unsupported` separately from intended full-coverage removals, and emits a warning naming the image and the blocker.
- The refusal is transactional only as far as the pre-flight can see. A `DCTDecode` image that fails once decoded, an alpha whose samples cannot be written exactly, a fax stream whose `/DecodeParms` geometry contradicts the image's own `/Width` or `/Height`, an intersecting image inside a Form XObject, an unsupported operator, and an unreadable font all still surface mid-apply, after earlier pages were rewritten. An error is not by itself a promise that the document is unchanged; the handle should be reopened from the original bytes.
- A partial overlap whose pixel geometry cannot be computed (a non-invertible CTM, dimensions outside the supported pixel grid, a NaN span) removes the whole invocation loudly whatever the policy says: there is no image format to opt into or out of. An overlap too small to fill a pixel is not one of those cases and masks a single pixel instead, because over-redacting by less than a pixel is safe and dropping a whole scan over a grazing target is not.
- Image redaction inside a Form XObject is not implemented: if an inner image intersects a target, apply returns `Unsupported` rather than emitting an output that retains recoverable raster bytes. Form recursion beyond the supported depth likewise fails explicitly.
- No digital signature survives this engine, and none is validated. The writer is a full-save rewrite, so every `/ByteRange` in the file stops describing the file: the choice is between refusing and removing, never preserving. `save()` alone does it too, with no plan to opt into and no report to warn through, which is why `signatures()` / `getSignatures` is the documented pre-check. A signed `/AcroForm /XFA` document is refused even under the opt-in, because XFA form state is XML this engine cannot rewrite. Nothing here checks a digest, a certificate chain, or a revocation status: "signed" means the document's structure claims byte coverage.
- Metadata and attachment stripping are opt-in and limited to supported object layouts.
- An advance width is read, never guessed. A page that shows text in a font whose advance widths cannot be known (an embedded program or an unknown font without `/Widths`, a null or non-numeric element, a glyph name the standard font does not have) fails with `Unsupported`, because a redaction placed by a guess removes the wrong letters and leaves the targeted ones under the box. A width that the file states wrongly is followed, as every viewer does. In a standard font without `/Widths`, renderers disagree about tabs and other codes without a glyph and about Symbol under a Latin encoding; the engine lays them out as pdf.js does, and a box drawn on a page from another renderer can be off there ([limitations](internals/13-limitations.md)).
- Composite fonts are limited to `Identity-H`, embedded horizontal CMaps, and the four Unicode-keyed CJK CMaps `UniGB-UCS2-H`, `UniKS-UCS2-H`, `UniJIS-UTF16-H`, and `UniCNS-UTF16-H`; other CID encodings and all vertical (`-V`) variants still fail explicitly.
- Overlay label text is limited to `WinAnsiEncoding`, because the overlay font is Helvetica with `/Encoding /WinAnsiEncoding`. A label outside that repertoire fails the apply with `UnsupportedOption` instead of being substituted, so a stamped label always says exactly what the caller asked for.
- A target receiving a label must contain a non-degenerate parallelogram quad. Arbitrary non-parallelogram redaction geometry remains usable without labels, but cannot safely define the affine text frame and is rejected when labelled.

## Non-goals in the MVP

- pretending to sanitize PDFs outside the supported subset
- whole-page rasterization as a default fallback
- UI-only overlays that leave text searchable underneath
