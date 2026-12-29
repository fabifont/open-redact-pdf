---
title: Redaction Workflow
---

# Redaction Workflow

## End-to-end pipeline

1. Parse the PDF structure
2. Traverse the page tree and normalize page boxes
3. Check for digital signatures before deciding what the plan should say
4. Parse page content streams into operations
5. Extract glyph geometry and searchable text
6. Normalize authoring input into canonical page-space targets
7. Remove or neutralize intersecting text, vectors, images, and annotations
8. Paint visible redaction fills
9. Save a new deterministic PDF

## Signature pre-check

Call `signatures()` / `getSignatures` on the freshly opened document, before building the plan. It is the one question whose answer changes the plan rather than the targets, and it is read-only: it never modifies the document and never costs a content-stream walk.

```ts
const signatures = getSignatures(handle)
if (signatures.signedCount > 0) {
  // The apply will throw unless the plan opts in. Decide here, not in a catch.
}
```

Read `signedCount`, not `sigFlags` and not `fields.length`. A document can carry `/SigFlags 3` with nothing signed, a producer artefact that is common enough to be worth ignoring deliberately, and `fields` includes the signature fields that were never signed and the signing-in-progress reservations, neither of which is refused or stripped because neither protects anything.

What `signedCount > 0` means for the apply:

- Doing nothing: `apply_redactions` fails with an explicit error naming each signed field, before the document is modified. The handle is unchanged and can be saved, extracted from, or searched exactly as before.
- Setting `allowInvalidatingSignatures: true`: the apply proceeds and destroys the signature structures, listing them in `signaturesRemoved`. A full-save rewrite relocates every byte a `/ByteRange` covers, so no plan produces a document that is both redacted and signed. One narrow case still fails after the strip begins: when a live reference this engine does not rewrite (a structure tree's `/OBJR`, for example) keeps a signature object reachable, the apply refuses with an explicit error naming the survivor rather than reporting a removal that did not fully happen, so the caller is never told a signature is gone when it is not.
- If `hasXfa` is also true, neither of the above applies: the apply is refused whatever the plan says, because XFA keeps form and signature state in XML this engine cannot rewrite.

`signatures()` reports structure, never validity. Nothing here checks a digest, a certificate chain, or a revocation status, so a document it calls signed is one whose structure claims byte coverage. Verifying a signature is a job for a tool that does that, run against the original bytes before they reach this engine.

## Manual rectangles

Manual rectangle authoring is a UI convenience layer. The engine still receives canonical page-space targets, not DOM coordinates.

## Search-driven redaction

Search works in visual glyph order and returns quad groups. These can be passed directly into `apply_redactions`. A quad has the shape of the glyphs it was built from, also on rotated and slanted text, so it removes the match and not its neighbours.

No matches does not mean the text is not there. See [what a literal search matches](../reference/ts-sdk.md#what-searchtext-matches).

## Redaction modes

The `mode` field on `RedactionPlan` controls the visual and structural output:

| Mode | Bytes removed | Overlay painted | Surrounding text |
|---|---|---|---|
| `strip` | yes | no | shifts to fill gap |
| `redact` | yes (blank space) | yes | stays in place |
| `erase` | yes (blank space) | no | stays in place |

`redact` is the default when `mode` is omitted. The fill color for the overlay defaults to black and can be overridden via `fill_color` / `fillColor`.

## Apply semantics

- an apply succeeds as a whole or changes nothing, and its result is checked before it is returned. `PdfError::VerificationFailed`, in the SDK `PdfVerificationError`, names the check and the page; the document is what it was. When the check is `residue` and the error has an `area`, a comment or form field there says the removed text or a part of it: add a target over it
- the report says in `targets` what each target removed, the text included. Compare it with what your viewer shows under the box, and never log it. A target that removed nothing gets a warning
- a name can be in the file in places that are not on a page. Comments and form fields of the page that say removed text refuse the apply; the outline, links, tooltips, scripts, metadata, other pages' comments and the like only give a warning with the kind of place. The [security model](../security-model.md#current-limitations) says what is searched and what is not. `stripMetadata`, `stripAttachments` and `stripNavigation` remove the most common ones
- text glyphs a target touches are removed or replaced according to the selected mode; `minGlyphOverlap` spares letters of the rows above and below that a loose box only grazes, see the [target model](../reference/target-model.md#what-a-target-covers)
- a target outside the visible page area is applied and reported in `warnings`; text that stays there on a touched page is reported too
- paths are cut: what they paint under a target goes, what they paint beside it stays. A target over a letter drawn as an outline removes the whole letter
- image draws fully covered by targets are removed at invocation level; partial overlaps are masked pixel-wise inside a copy-on-write copy of the image stream, alpha channels included, and the pixel subset the masker covers is listed in the [supported subset](../reference/supported-subset.md)
- an image the masker cannot rewrite is a policy decision, not a silent one. `unsupportedImageFallback` defaults to `"error"`, which refuses the apply, with a read-only pre-flight catching the blockers the image dictionaries can answer (filter chain, colour space, bit depth, `/Decode`, the `/DecodeParms` shape, and the same checks on an `/SMask` or stencil `/Mask`) before any page is modified. Set it to `"remove"` to drop such invocations instead, counted in `imageDrawsRemovedUnsupported` with a warning naming the image and the blocker. A picture in a tiling pattern or a soft mask is governed by it as well when a target covers a part of what is painted with it, and with `"remove"` all of that paint goes: a whole background, or all that is shown through the mask. This is the setting a scanned-document workflow wants when finishing the job matters more than keeping an image the engine cannot read
- a partial overlap whose pixel geometry cannot be computed removes the whole invocation whatever the policy says, and so does a full cover, because neither reads any samples
- inline images (`BI`/`ID`/`EI`) survive a redaction elsewhere on the page unchanged; one that intersects a target fails the apply under both policies, because its samples are in the content stream rather than in a rewritable object
- Form XObjects are redacted for text and vector paint at each place they are drawn: a placement that meets a target gets a redacted copy, and other placements keep the original. Forms may nest 16 deep. Exceeding that depth, or intersecting an Image XObject inside a Form, fails explicitly because the nested raster stream cannot yet be removed or masked safely
- documents that hide Optional Content are refused by default so hidden-layer content cannot slip through; `sanitizeHiddenOcgs: true` opts into taking the hidden content out instead
- documents carrying a signed structure are refused before any mutation; `allowInvalidatingSignatures: true` strips the field, its signature dictionary and PKCS#7 blob, its widgets and appearance streams, and the catalog's `/Perms` and `/DSS` instead, reporting each in `signaturesRemoved`. A signature the strip cannot fully remove, because something this engine does not rewrite still reaches it, fails the apply naming the survivor rather than reporting a removal that did not happen
- optional annotation removal can strip intersecting annotation objects from touched pages
- in `redact` mode a Helvetica label is oriented inside one concrete target quad, auto-sized from exact WinAnsi advances and AFM-derived vertical ink metrics, and coloured for contrast against the fill. Each target's own `label` wins over the plan-level `overlayText`; a label that still overflows at the smallest allowed size is clipped to that quad and reported in `overlayLabelsClipped`, while its full text stays in the text layer. Quad groups use their largest usable member instead of the union bounds; labelled arbitrary quads that are not parallelograms fail explicitly
- label text must be encodable in `WinAnsiEncoding`; anything outside it fails the apply with `UnsupportedOption` before the document is modified

## Save semantics

The writer emits a new PDF with a full save. Rewritten content streams are FlateDecode-compressed. The output does not rely on hidden references back to the original file, and all revisions of the input become one. A document that came with cross-reference streams is saved with one, and with new object streams; any other gets a classic table.

Saving is what makes a digital signature unrecoverable, and it does so on its own: `open` then `save`, with no plan and no redaction, already relocates every byte a `/ByteRange` covers. `save()` / `savePdf` is permitted on a signed document rather than refused, because refusing would make the engine unable to round-trip one for inspection, but it returns bytes and no report, so nothing warns at that point. The pre-check above is the warning.
