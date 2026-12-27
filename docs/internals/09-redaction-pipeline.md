# Redaction Application Pipeline

## 1. Entry point

`apply_redactions(file, pages, plan)` in `crates/pdf_redact/src/redact.rs`.

Accepts the parsed PDF file, the extracted page representations, and a `NormalizedRedactionPlan`. Returns a modified in-memory PDF ready for serialization by `pdf_writer`.

## 2. Phase 1: Global operations

Global operations run once before any per-page work, in the order below.

### `validate_overlay_labels`

Encodes every label the plan carries and derives each labelled target's concrete text frame. Both can fail, and both are asked before the document is touched, so a plan rejected for an unencodable character or unusable geometry leaves the file exactly as it was.

### `scan_signatures` and the signature gate

The document's signature structures are scanned once (`pdf_objects::signatures::scan_signatures`, see `04-object-model.md`) and the result is reused by both halves of the policy, so the walk happens exactly once per apply. The scan is read-only and costs a catalog lookup plus a field-tree walk, which is far less than the image pre-flight below, so asking it first is free correctness.

`reject_signed_document` runs unless the plan sets `allow_invalidating_signatures`. It fires on the *presence* of a signed structure anywhere in the document, never on whether a target overlaps its appearance: an invisible widget and a fieldless `/Perms` signature are no less signed for being ungeometrable. The refusal is `PdfError::Unsupported`, matching every other document-property refusal, and its message names each signed field and the option that gets past it.

`reject_signed_xfa_document` runs next and fires **even under the opt-in**. An `/AcroForm /XFA` document keeps its form and signature state in XML this engine does not rewrite, so removing the field tree would still emit a document presenting as signed at the XFA layer. It is keyed on a signed entry, not on any signature field: an XFA form carrying an unsigned placeholder protects nothing.

Both checks are read-only and both run before any mutation, so a refused plan leaves the document byte-identical. Only signed structures are counted. A `/FT /Sig` field with no `/V` and a signing-in-progress reservation (an all-zero `/ByteRange` and `/Contents`) protect nothing, so refusing on either would reject every ordinary e-signature template and teach callers to set the opt-in unconditionally, which would destroy the option's meaning.

### `preflight_image_support`

Runs only under `UnsupportedImageFallback::Error`, which is the default. `apply_redactions` mutates in place, so by the time the per-page mask loop reaches an image whose codec the mask path cannot rewrite, earlier pages, the Form rewrites, and the metadata strip have already run, and a refusal there would hand the caller a half-redacted document. The pre-flight walks the same image invocations the neutralizer will walk, and for each partial overlap runs `check_partial_mask_support`: the base image's resolved `ImageSpec` through `check_mask_support`, then the same question for an `/SMask` target and for a stencil `/Mask` stream. Nothing is decoded and nothing is written.

It shares one gate with the apply path (`image_spec::check_mask_support`) precisely so the two cannot answer differently. Any support decision a dictionary alone can settle belongs on both sides; a check only the apply path knows about is drift the promise cannot survive.

Two non-codec conditions are refused here as well, for the same transactional reason rather than as codec fallbacks: an unknown XObject name, and an inline image intersecting a target. The inline case is not a policy question at all, since under `Remove` the neutralizer refuses the identical image mid-loop.

The residue the pre-flight cannot see, and which therefore still surfaces mid-apply, is everything that needs a decode or a deeper walk: a `DCTDecode` image that fails once decoded, an intersecting image inside a Form XObject, an unsupported operator (`ensure_supported_operators` runs per page inside the loop), and an unreadable font (`analyze_page_text`). Pre-flighting the operator check is a one-line change and is deliberately not made: the pre-flight is scoped to the question the fallback option governs.

### `reject_hidden_optional_content` / `sanitize_hidden_optional_content`

Once the two read-only checks above have passed, the catalog's `/OCProperties` is inspected, still before any page is modified. If it declares Optional Content Groups that are off in the default configuration — either via a non-empty `/OFF` array or via `/BaseState /OFF` / `/Unchanged` — the engine's default behaviour is to refuse the document with `PdfError::Unsupported`. Hidden-layer content that the user never saw cannot be targeted through the visible glyph list, so silently redacting only the visible portion would be a correctness hole.

Setting `sanitize_hidden_ocgs: true` on the plan replaces the rejection with an in-place sanitization pass:

1. Collect the set of hidden OCG object refs from the catalog (`/OFF`, or `/BaseState /OFF` minus `/ON`).
2. For each page, resolve `/Resources /Properties` to the set of names that map to hidden OCGs.
3. Walk each page content stream, tracking marked-content nesting, and strip `BDC /OC /<name> ... EMC` blocks whose name is in the hidden set.
4. Rewrite the catalog's `/OCProperties /D` to clear `/OFF` and set `/BaseState /ON`, so the saved output no longer advertises the hidden state.

Form XObject content is not rewritten yet — a warning is emitted on any sanitized page that also has XObjects so callers can audit.

The sanitization pass re-serializes the page from its parsed operations, so it carries inline images through the same way the redaction rewrite does: a `BI ... ID ... EI` run outside a hidden block survives the pass verbatim.

### `strip_signatures`

Mutation begins here, and only when the plan opted in and the scan found something signed. This is the first phase that writes.

It removes, for each signed structure: the field, unlinked from `/AcroForm /Fields` or from its parent's `/Kids` with an emptied parent unlinked in turn; the `/V` signature dictionary and everything it names, including the PKCS#7 `/Contents` blob, which carries the signer's certificate chain, common name and often their email; the widget annotations, unlinked from both the page dictionary's `/Annots` and `PageInfo::annotation_refs`; the widgets' `/AP` appearance streams, which are the visible "signed by X" stamp; the catalog's `/Perms /DocMDP` and `/UR3`, dropping `/Perms` when it empties; the catalog's `/DSS` validation store, which holds the signers' certificates and is reachable from nothing else; and `/AcroForm /SigFlags`, dropping `/AcroForm` entirely when `/Fields` empties. Both the direct and indirect spellings of `/AcroForm`, `/Perms`, `/Fields`, `/Kids` and `/Annots` are handled, because a rewrite that handled only one would silently do nothing on the other.

Nothing is deleted by name. Everything the structure owns is collected as a sweep candidate, everything is unlinked first, and then `prune_unreachable_objects` deletes the candidates the trailer can no longer reach, so a `/DR` resource dictionary or `/DA` font shared with a surviving form field is not dragged out with the signature. The traversal that collects candidates does not follow `/P`, `/Parent`, or a signature reference dictionary's `/Data`, which point back out at the page, the field above, and the object the signature was computed over (normally the catalog itself).

The sweep here is deliberately **not** the `prune_unreferenced_objects` fixpoint used by the copy-on-write path (§7). That one asks whether anything still points at a candidate, and a signature field's `/Kids` and its widget's `/Parent` point at each other: once both are unlinked they keep each other alive and no fixpoint over that question ever includes either, so the saved file would still carry the blob hanging off the pair. `prune_unreachable_objects` walks forward from the trailer instead, which has no such blind spot and makes the same promise about shared objects: anything another live path still names is still reachable.

The result is then verified rather than assumed. `verify_signatures_removed` checks that each signed structure's field, `/V` and widgets are actually gone from `file.objects`, and fails the apply with `Unsupported` naming the survivor if any is not. This is what keeps the promise that a reported `RemovedSignature` is a structure gone from the saved bytes: unlink-then-sweep removes a signature only when nothing the trailer still reaches names it, and this engine does not rewrite every structure a PDF may point from. The ordinary case is a tagged document, where a `/StructTreeRoot` element carrying `/K << /Type /OBJR /Obj <widget> >>` keeps the widget alive, the widget keeps its `/V` alive, and the signer's certificate chain would ship inside a file whose report said it was removed. Only the core references are checked, never the whole candidate set, because a `/DR` resource or an `/AP` stream another field still names is supposed to survive.

Unlike the phase 1 gates, this check runs after mutation has begun, so a document refused here can already be partly rewritten. That is the same residual class as an image that only fails once decoded, and the alternative is a report that lies.

Running before the per-page loop is what makes `signatures_removed` and `annotations_removed` disjoint by construction: see §9.

### `strip_metadata`

Removes `/Info` from the trailer and every XMP `/Metadata` stream: the catalog's, and those of single pages, images, Forms and fonts. The catalog's `/PieceInfo`, private data of the authoring program, goes with them. Both can contain author names, titles, creation timestamps and software identifiers. An entry called `Metadata` is only taken when it names a metadata stream, because it can also be the name of a resource.

### `strip_attachments`

Removes the attached files: the `/EmbeddedFiles` tree under the catalog's `/Names`, the `/Collection` that presents it, and every `/AF` list of associated files, which usually names the same files. The other trees under `/Names`, destinations above all, stay. `/Names` goes only when nothing is left in it.

A file is deleted when nothing else in the document reaches it. One that a file attachment annotation also uses stays with that annotation. On a page the plan touches, the annotation step removes every file attachment annotation.

## 3. Phase 2: Per-page processing

For each page that has at least one redaction target, the engine runs the following steps in order.

### Step 1: `analyze_page_text`

Extracts all glyphs from the page with their page-space positions and dimensions. This is the same extraction path used by the search subsystem, ensuring that what the engine sees during redaction matches what the user saw when they identified the match.

### Step 2: `parse_page_contents`

Parses the page content stream into a structured list of PDF operators and their operands.

### Step 3: `ensure_supported_operators`

Checks every operator in the content stream against a whitelist of operators the engine understands. Any unknown operator causes an explicit error rather than silent pass-through. This prevents an attacker or a malformed PDF from smuggling content through an unrecognized operator.

The check takes a `ContentScope` (`Page` or `Form`) because one operator is legal in exactly one of them: `BI` (an inline image) is admitted on a page and refused inside a Form XObject, where the rewrite would have to reproduce the run inside a copied stream. On a page the run is re-emitted verbatim by `serialize_operations`, which is what makes a redaction elsewhere on the page leave the image intact instead of destroying it.

### Step 4: `load_xobjects`

Identifies all XObjects referenced by `Do` operators in the content stream and classifies each as an Image XObject or a Form XObject.

### Step 5: `collect_glyph_removals`

Asks `targets_select_glyph` for each glyph's selection quad (see [Redaction Target Model](08-redaction-targets.md)). Selected glyphs are recorded for removal. The result is a set of glyph indices that should not appear in the output stream.

### Step 6: `rewrite_text_operations`

Walks the content stream operators. For text-painting operators (`Tj`, `TJ`, `'`, `"`), removes or compensates each glyph that appears in the removal set. The exact behavior depends on the redaction mode (see kern compensation below).

### Step 7: `neutralize_vector_operations`

Scans path construction and painting operators. If the accumulated path's bounding box intersects any target, the painting operator is replaced with `n` (no-paint), which discards the path without drawing it.

### Step 8: `neutralize_image_operations`

For each `Do` operator referencing an Image XObject, transforms the unit square `[0,0,1,1]` by the current CTM to find the image's page-space footprint. The pass distinguishes three cases:

1. **No overlap** — leave the `Do` intact.
2. **Full cover** — the union of intersecting target AABBs (mapped back to image-unit-square space) contains the entire `[0,1] × [0,1]`. The `Do` is replaced with `n` and the XObject is marked for deferred removal (current behaviour, unchanged).
3. **Partial overlap** — the targeted region maps to a strict sub-rectangle of the image. The pass records a `PendingImageMask` with the original `ObjectRef`, the image-space pixel rectangle, and the redaction's `fill_color`.

A fourth case sits outside that split: an inline image (`BI`/`ID`/`EI`). Its samples live in the content stream rather than in an XObject, so neither partial masking nor invocation-level removal can reach them. One that does not intersect a target is re-emitted verbatim; one that does refuses the apply under both fallback policies.

After the per-page neutralization completes, pending masks are grouped by their original `ObjectRef` (one page can invoke the same image several times with different targets, and one masked copy has to carry every rectangle) and each group is applied via `apply_partial_masks_for_image`:

1. Resolve the image's `ImageSpec` against the file: colour space through `/Resources /ColorSpace`, indirect references, `[/ICCBased ...]` and `[/Indexed ...]` arrays included.
2. Pass the stream and the spec through `image_mask::mask_image_region_multi`, which routes on the filter chain. The packed path decodes through `decode_stream` (any chain of the text-safe filters, predictors included, plus `CCITTFaxDecode` terminating the chain), paints every pixel rectangle at the image's native bit depth (1, 2, 4, or 8), inverse-maps the fill through `/Decode`, and re-encodes as predictor-free `FlateDecode` with `/DecodeParms` dropped. The JPEG path decodes via `jpeg_decoder` and re-encodes via `jpeg_encoder` at quality 85, keeping `/Filter /DCTDecode`. An `Indexed` image is masked in index space: the fill joins the palette when the depth leaves a free code point, and otherwise the nearest entry is written and a `palette_note` comes back for the report.
3. Compute the alpha rewrites, still against an untouched document. An `/SMask` is rewritten fully opaque and a stencil `/Mask` fully painted over the same region, rescaled outward onto the alpha's own grid so no fringe survives; a colour-key `/Mask` array is instead dropped from the copy with a warning. Every fallible step runs before the first insertion, so an alpha the engine cannot read leaves the document exactly as it found it.
4. Allocate fresh `ObjectRef`s for the masked stream and each rewritten alpha; insert them into `file.objects` and point the copy's `/SMask` and `/Mask` at the new alphas.
5. Repoint every page `Resources.XObject` name that reached the original at the new ref, cloning any intermediate indirect dictionary so other pages keep the original. Each ref the rewrite displaced (the original image, its alphas, and every dictionary cloned past) is registered as a sweep candidate.

`check_mask_support` returning `PdfError::Unsupported` (`JBIG2Decode`, `JPXDecode`, `Lab` / `Separation` / `DeviceN`, `/ImageMask true` as a base image, 16 bpc, an array-valued `/DecodeParms`, `/Decode` on a JPEG or `Indexed` image, a fax stream that is not 1-bit `DeviceGray`), or the same verdict on an alpha, is where the plan's `unsupported_image_fallback` applies. Under `Error`, the default, the apply returns; the dict-level pre-flight has normally already refused, so what reaches here is the residue only a decode can see. Under `Remove` the group falls back to whole-invocation neutralization (each `Do` is rewritten to `n` and the original stream is queued for removal), the invocations are subtracted from the masked count, and a warning naming the XObjects and the reason is pushed onto the report.

A `PdfError::Corrupt` is not routed through the policy at all and aborts the apply, by design: a codec the engine declines is a policy question, a file that contradicts itself is not.

Three counters keep the three page-level outcomes apart, so a caller can never mistake a fallback for an intended removal:

| Counter | Outcome |
|---|---|
| `image_draws_removed` | Full cover: the targets spanned the whole image, so dropping the `Do` was the intended result |
| `image_draws_masked` | Partial overlap masked pixel-wise in a copy-on-write copy of the image stream |
| `image_draws_removed_unsupported` | Partial overlap that could not be masked, so the whole invocation was dropped. Always paired with a warning naming the XObject |

The third counter has two sources, and only one of them is governed by `unsupported_image_fallback`:

- `ImageOverlap::Unsupported`, meaning the pixel geometry could not be computed (a non-invertible CTM, a dimension outside the `u32` pixel grid, a NaN span), feeds it directly at neutralization time under either policy. There is no image format to opt into or out of here, so the option says nothing about it. An overlap too small to fill a pixel is deliberately not in this bucket: it is widened to a single pixel and masked, because over-redacting by less than a pixel is safe and losing a whole scan to a grazing target is not.
- A `mask_image_region_multi` failure, meaning the codec is outside the masking subset, moves an already-counted invocation from the second counter to the third, and only under `Remove`. Under the default `Error` there is no report at all, because the apply returns.

Full-coverage removal is codec-blind for the same reason: covering an image entirely reads none of its samples, so the first counter never consults the option either.

Inside Form XObject content streams the geometry pass still detects image intersections, but apply returns `PdfError::Unsupported` as soon as it finds one. Per-Form image masking/removal needs a deeper copy-on-write rewrite of the Form's nested `Resources.XObject`; rewriting only the `Do` would stop rendering while retaining recoverable raster bytes. The three counters above therefore describe successful page-level image work only: Form-contained image work produces no report because the apply does not succeed.

### Step 9: `remove_annotations`

If `remove_annotations` is enabled in the plan (default: true), parses each annotation's `Rect`, transforms it to page space, and checks for intersection with any target. FileAttachment annotations are always removed regardless of intersection, because attached files bypass the content-stream redaction entirely. Annotations without a `Rect` entry are conservatively removed unless they are Link annotations.

### Step 10: `serialize_operations`

Converts the modified operator list back to content-stream bytes.

### Step 11: Overlay stream (Redact mode only)

If the mode is `Redact`, the rewritten operations are wrapped in a `q` / `Q` pair and `overlay_stream_bytes` produces the bytes that paint filled colored quads, plus any labels, over each target. Both halves are concatenated into the single new content stream written in Step 12; the overlay is not a separate stream object.

### Step 12: Write new content stream

The new content bytes replace the page's content stream. Old content stream object references are queued for deferred removal.

## 4. Kern compensation (the heart of Redact/Erase modes)

When a glyph is removed in Redact or Erase mode, the surrounding text must not shift. PDF text positioning depends on each glyph's advance width; removing a glyph shortens the line.

`build_compensated_array(string, removed_indices, glyph_starts)` converts a `Tj` string into a `TJ` array:

1. Iterates through each character in the string.
2. If the character is in the removal set, accumulates its `Glyph::advance_units` in `kern_accum`: the advance width plus `1000 × (Tc + Tw) / Tfs`, in 1/1000 em, with `Tw` only where it applies (ISO 32000-1 §9.4.4). Horizontal scaling cancels out, because it scales the `TJ` number too. At font size 0 with spacing no number can hold the place, and the apply is refused.
3. If the character is not removed, and `kern_accum > 0`, emits a negative kern entry `PdfValue::Number(-kern_accum)` before emitting the character's byte. In the TJ operator, a negative number moves the text position to the right by that many thousandths of a text-space unit, compensating for the missing glyph width.
4. Emits the kept character's byte as a string fragment.
5. Changes the operator from `Tj` to `TJ`.

The `'` and `"` operators (move-to-next-line variants of `Tj`) produce side effects on the text position that are not safely reproducible through kern compensation alone. These fall back to Strip mode with a warning logged.

## 5. Vector neutralization

The engine simulates the current transformation matrix (CTM) through the content stream:

- `q` — pushes a copy of the CTM stack.
- `Q` — pops the CTM stack.
- `cm` — concatenates a matrix onto the current CTM.

Path construction operators (`m`, `l`, `c`, `v`, `y`, `h`, `re`) accumulate path segments into a working path bounding box. The `v` and `y` bezier shorthands are expanded into full three-point `CurveTo` segments by inferring the control point the operator omits: `v` reuses the current path point as its first control point, and `y` reuses the endpoint as its second. Both therefore contribute to the bounding box exactly as a spelled-out `c` would.

On any paint operator (`S`, `s`, `f`, `F`, `f*`, `B`, `B*`, `b`, `b*`), the engine inflates the path bounding box by the current stroke width, scaled to page space by `/UserUnit` but not yet by the CTM, and tests it against all targets. If any target intersects, the paint operator is replaced with `n`. The path is discarded; the surrounding non-intersecting paths are unaffected.

## 6. Image neutralization

For a `Do` operator referencing an Image XObject, the engine:

1. Takes the unit square corners `(0,0)`, `(1,0)`, `(1,1)`, `(0,1)`.
2. Applies the current CTM to transform them to page space (images are placed by setting the CTM before calling `Do`).
3. Computes the axis-aligned bounding box of the transformed corners.
4. Tests against all targets.
5. Maps every hit back into the image's unit square through the inverse transform and classifies the overlap as full, partial, or ungeometrable, which is the three-way split Step 8 above describes. A full cover replaces the `Do` with `n` and adds the XObject reference to the deferred-removal set; a partial overlap becomes a pending pixel rectangle; an unreadable geometry falls back to the removal path loudly.

Form XObjects are handled intersection-aware. Each Form carries a `BBox` and an optional `Matrix`. At neutralization time the Form's rectangle is transformed through `Matrix × current CTM × page transform` and compared against the redaction targets.

When the resulting quad does not touch any target, the Form is left untouched and the page redacts normally. When it does touch a target, the engine allocates a per-page copy of the Form (a new `ObjectRef` with a cloned stream dictionary), rewrites the copy's content stream to strip the targeted glyph bytes — using the glyphs that were already tagged with that Form's ref during extraction — and re-emits the bytes with FlateDecode compression. The page's `Resources.XObject` entry is then rewritten on the page dictionary to point at the per-page copy, so other pages that still use the original Form are unaffected.

If the Form's content itself invokes another Form whose bounding quad also intersects a target, the rewrite recurses: the inner Form is copied too, its content is rewritten, and the outer Form's own `Resources.XObject` is repointed at the inner copy. Recursion is capped at depth 8; exceeding the cap returns `PdfError::Unsupported` rather than leaving deeper content untouched. After the text rewrite, vector neutralization runs with the Form's invocation CTM threaded in as the base. The image pass detects inner Image XObjects, but any intersection returns `Unsupported` because the nested raster stream cannot yet be safely masked or removed.

Text extraction and search still recurse into Form XObjects — see `06-text-system.md §1`. The pipeline above is the redaction side of the story.

## 7. Deferred cleanup

Old content streams and neutralized Image XObjects are not removed during per-page processing. They are removed in a single pass after all pages have been processed.

This is necessary because PDF objects are shared by reference. A logo image used on every page of a document is stored as one XObject referenced from every page. If that XObject is removed when the first page is processed, all subsequent pages will reference a missing object and the output PDF will be corrupt.

Deferring to a post-loop cleanup also makes the page loop idempotent: each page sees a consistent object graph.

### The copy-on-write sweep

Copy-on-write leaves originals behind, and the writer emits every object the file holds whether or not anything still reaches it. An unmasked image, an untouched alpha, an unredacted Form, or a stale `/Resources` dictionary that still names one of them would therefore ship inside the "sanitized" output. So every ref a rewrite displaced, on any rewiring path, is registered as a sweep candidate: original images, their `/SMask` and stencil `/Mask` streams, original Forms both outer and nested, and every resource or `/XObject` dictionary a rewrite cloned past.

`prune_unreferenced_objects` then drops each candidate that no live object reaches. It runs to a fixpoint rather than in one pass, because a candidate can be reachable only through another: an alpha is reached through its image's dictionary, and whether that reference is live depends on whether the image itself survives. Counting a reference from a dead image would keep a replaced alpha alive; ignoring a reference from a live one would drop the alpha of an image another page still draws.

What the sweep deliberately does not do is rewrite or drop resources it cannot prove are private to the redacted page. A `/Resources` dictionary shared with, or inherited from, an ancestor `/Pages` node keeps the original reachable, and breaking it would break a page that was never redacted. `report_surviving_originals` therefore checks, after the sweep, which displaced originals are still in `file.objects` and pushes a warning for each, worded per kind: an image discloses unmasked pixels, a Form unredacted operations, and a nested Form is named by object number because it answers to no page resource name of its own.

## 8. Overlay generation

`overlay_stream_bytes(targets, color, page_transform, final_ctm, overlay)` produces the bytes for the Redact-mode colored rectangle overlay and its labels.

The overlay bytes are concatenated after the rewritten page operations, and those operations are wrapped in `q` / `Q` first. The wrap is what makes the overlay safe: whatever CTM, clipping path, or color the page content left active is discarded by the `Q`, so the overlay starts from the page's initial graphics state. The engine therefore passes `Matrix::identity()` as `final_ctm` and does not simulate the page's trailing CTM at all.

Steps:

1. Invert `final_ctm`. With the `q` / `Q` wrap in place this is the identity matrix, but a singular matrix still returns `PdfError::Unsupported` rather than painting in an unknown space.
2. Invert `page_transform` (the crop-box and rotation normalization applied to convert PDF coordinates to normalized page space), compose it with the inverse final CTM, and emit the result once as `cm`. All following paths and text matrices stay in normalized page space. Applying the page transform to the full coordinate system, rather than only transforming label origins numerically, keeps text upright on pages with `/Rotate`.
3. Emit `q` to save the graphics state, then the composed `cm` from step 2.
4. Emit `rg` with the fill color.
5. For each target quad: emit the `m` / `l` / `h` path sequence followed by `f` to paint the filled quadrilateral.
6. If any label is to be painted, emit `rg` again with white or black, whichever contrasts with the fill by perceived brightness. For each target with a label (its own `label`, else the plan-level `overlay_text`), choose its largest usable concrete parallelogram quad, emit a `q`, the quad's `m` / `l` / `h` path plus `W n`, then a `BT` / `Tf` / `Tm` / `Tj` / `ET` block oriented on the quad axes, and a `Q`. See §8a.
7. Emit `Q` to restore the graphics state.

## 8a. Label painting

Labels are only reachable in Redact mode, because that is the only branch that calls `overlay_stream_bytes` with overlay parameters.

Before any page is touched, `validate_overlay_labels` runs `overlay_label::encode_overlay_label` over the plan-level `overlay_text` and every target `label`, and verifies that every target receiving a label has a usable concrete quad. The encoder maps each character to its WinAnsi (cp1252) byte, keeps printable ASCII verbatim, escapes `(`, `)`, and `\`, and writes every other byte as `\ooo`. A character with no WinAnsi byte returns `PdfError::UnsupportedOption` naming each offending character, so a rejected plan leaves the document exactly as it was. WinAnsi is the required alphabet because the overlay font is a Type1 Helvetica with `/Encoding /WinAnsiEncoding`, allocated once per document by `ensure_overlay_font` and registered into each labelled page's `Resources.Font` under `_ORP_Overlay`.

`label_frame` derives an affine text frame from a non-degenerate parallelogram quad. A `QuadGroup` chooses the largest usable member, never its union bounding box, so the label cannot cross a gap and cover unrelated content. A labelled target with no usable member returns `UnsupportedOption`. The selected quad's first-to-second edge is the text x-axis and its first-to-fourth edge is the y-axis; `Tm` carries those normalized axes so rotated and skewed targets receive correspondingly oriented labels.

`overlay_metrics::fit_label_size` picks the font size from the encoded bytes and the selected quad's local width and height:

- the height rule is 60% of the bounds height,
- the width rule is `bounds_width / (advance_ems + 0.5)`, where the `0.5` covers the 0.25 em side margins,
- the smaller of the two is clamped to `[4.0, 14.0]`.

If the clamped size still overflows the local width, or if its AFM-derived glyph ink height still overflows the local height, the fit is marked clipped. Per-byte y-bounds include descenders and accented caps; the baseline is chosen to center the combined ink box vertically. The concrete quad's `W n` clip means an overflowing label is visually truncated rather than painted outside the redacted area, and each clipped target is reported as an `OverlayLabelClip { page_index, target_index }` where `target_index` is the target's `plan_index`, its position in the caller's original `targets` vector. The clip is a visual bound only: the full label string is in the `Tj` operand, so it extracts and searches in full.

Per-byte advance widths come from the AFM table that extraction uses for standard Helvetica (`pdf_text::helvetica_winansi_width`), vertical ink bounds from the same AFM file. Euro, whose original AFM entry has no ink box, uses the full Helvetica font bounding box conservatively. Undefined cp1252 slots are not emitted by the encoder and use the same fallback.

## 8b. Text beside the glyphs

`other_text.rs` and the modules under `other_text/` deal with the copies of a page's text that no text-showing operator draws.

**Marked content and the page, `clean_page`, after the new content stream is written.** The stream of the page and of each rewritten Form is compared with its original, mark by mark (`marks.rs`). It does not matter which step made a difference: a removed glyph, path or image, a masked image, or a change inside a Form that is drawn there. Every `BDC` around a difference loses `/ActualText`, `/Alt`, `/E` and `/Phoneme` (ISO 32000-1 14.9.3 to 14.9.5). A named property list is written into the content stream without them, and dropped from the page's own copy of `/Properties` when no mark uses the name any more. If other pages share or inherit the dictionary it came from, it stays there, and a warning says so when it quotes removed text. A `DP` point or a `BDC` with nothing painted in it covers nothing that could change. It loses the text when a changed mark is right around it, or when the text quotes what was removed. An image that was masked keeps its name; it is told by its object number, which is above every number the file had when the page's first step began.

**The structure tree, `structure.rs`, once after the last page.** `clean_page` leaves what it found in `PageRemovals::changes`, because a walk through the tree and a sweep of the file cost more than the rest of a page. The `/MCID` of each changed mark is looked up twice, through the `/K` entries from the root and through the `/ParentTree`, and the elements of both answers lose the same four entries. So do all their ancestors, whose text stands for everything below. The title `/T` goes only when it quotes removed text. An `/MCR /Stm` or `/OBJR` that names a rewritten Form is pointed at the copy; otherwise it would keep the original in the file. The `/OBJR` of an annotation the page no longer has is dropped. A mark in a Form can also be listed as a mark of the page, if the page does not use the number itself. Where neither lookup finds an owner, elements lose the text that quotes removed text, wherever they are, and a warning says so. A page or Form with `/StructParents` that the parent tree has no entry for, or a tree nested more than 128 deep, cannot be read: then every element of the document loses its replacement text and a warning says so.

**Hidden layers.** `sanitize_hidden_ocgs` strips its layers before any page is looked at. It records the marks each content stream lost something from (`StrippedLayers`) and cleans the same property lists and elements, on pages without a target too.

**Annotations.** A pop-up whose annotation was removed goes too, and a reply loses its `/IRT`, because either would keep the removed annotation in the file. So does a pop-up that no annotation of the page claims, by `/Parent` or `/Popup`. When the plan keeps annotations, one that lies on a removed glyph loses `/Contents`, `/RC` and `/Subj`. Its appearance stays.

**The page dictionary.** `/Thumb`, a picture of the page as it was, and `/PieceInfo`, the private data of the program that made it, are removed from every touched page.

**Navigation, `clean_navigation`, once after the last page.** With `strip_navigation`, `/Outlines`, both kinds of named destinations, `/PageLabels` and the `/I` of each article thread are removed. Links and actions that used a name are given the destination itself first, so they still work. Without it, titles, names and label prefixes are compared with the removed text, and one warning names the kinds that quote it, never the text. A word counts from four bytes up wherever it occurs, and one of three only when it stands alone.

**Patterns and soft masks, `refuse_text_behind_paint`.** The Form step asks first, before anything on the page is changed. One walk follows the page and every Form it draws, as extraction does: from the place of each `Do`, with the colours current there, and with the resources of the callers behind the Form's own. A paint is refused when it is made with a tiling pattern whose cell shows text and meets a target, wherever in the cell the text is. That is a filled path, a line with its width, a stencil image, or a letter that a target removes. The text of a soft mask is placed where the mask puts it, and refused when a target meets one of its glyphs, whether or not anything is painted through it there, because poppler extracts it either way. For the same reason a Form is searched for masks even when no target meets its box. A page whose resources lead to no pattern cell and no mask is not walked. `paint_source_contains_text` is the same question without the geometry, for a step that wants to cut a paint.

What a step unlinks here is deleted by `prune_unreachable_objects`, so an object that something else uses stays.

## 9. Annotation removal

For each annotation on the page:

1. Parse the annotation's `Rect` array (PDF rectangle in the page's user space).
2. Transform the rectangle to normalized page space using the page transform.
3. Test it against the quads of all targets. The union box of a quad group is not used.
4. If any intersection: mark the annotation for removal from the page's `Annots` array.

Additional rules applied regardless of intersection:

- **FileAttachment annotations** are always removed. They reference embedded files that exist outside the content stream and would survive content-stream redaction intact.
- **Annotations without a `Rect`** are conservatively removed, with the exception of Link annotations (which are positional by definition and cannot contain content).

This sweep is geometric and knows nothing about signatures: it reads `/Rect` and `/Subtype`, never `/FT`, `/V` or `/T`. It does not need to. `strip_signatures` runs in §2, before this loop, and takes every signature widget out of both the page dictionary and `PageInfo.annotation_refs`, which is the list this sweep iterates. A stripped signature widget is therefore invisible here, and `signatures_removed` and `annotations_removed` are disjoint by construction rather than by arithmetic, including in the case where the caller both opted in and drew a target over the widget's own rectangle.

Leaving this sweep to handle signature widgets instead would have been the worst of the options available: it rewrites only the page's `/Annots` and never calls `file.objects.remove`, so the signature's *appearance* would be deleted while all of its *claims* stayed in the saved bytes.

## 10. Why it was coded this way

| Decision | Reason |
|---|---|
| Deferred cleanup | Prevents removal of shared XObjects before all referencing pages are processed. Removing during the loop corrupts the object graph. |
| Operator whitelist instead of blacklist | Unknown operators are rejected with an explicit error. A blacklist approach would silently pass through operators the engine does not understand, potentially allowing redacted content to survive in an unrecognized form. |
| Kern compensation | Legal and regulatory documents depend on layout stability. Removing glyphs without compensation shifts surrounding text, changes line breaks, and may alter the visible meaning of adjacent content. |
| `q` / `Q` wrap around the rewritten page content | The overlay bytes follow the page content in the same stream, and that content may leave any CTM, clipping path, or color active. The wrap discards all of it, so the overlay draws from the page's initial graphics state instead of the state the content happened to end in. |
| Clipping each label to one concrete target quad | Even a label held at the 4pt legibility floor can overflow a narrow target. The exact quad clip truncates it inside already-redacted geometry; using a quad group's union box would allow ink to cross unredacted gaps. |
| FileAttachment always removed | File attachments contain the attached file's bytes directly in the PDF. They do not appear in the content stream and are invisible to content-stream redaction. Always removing them closes the data exfiltration path. |

## 11. What would break

- **Removing objects during the page loop:** Shared XObjects (logos, repeated images) disappear before other pages use them. The output PDF references missing objects and is corrupt in any conforming viewer.
- **Not wrapping the rewritten content in `q` / `Q`:** The overlay inherits whatever the page content left active. A stray clipping path re-clips every overlay rectangle to some earlier shape and a stray CTM moves them off the targets, so the redaction visual is defeated even though the content underneath was removed.
- **Substituting a placeholder glyph for an unencodable label character:** The painted label and the text-layer string would disagree, and the label would silently misrepresent what was redacted. The encoder returns `UnsupportedOption` instead.
- **Not removing FileAttachment annotations:** The attached file survives redaction. An adversary with access to the output PDF can extract the original unredacted document from the attachment.
- **Using a blacklist for operators:** Any operator not in the blacklist passes through silently. A PDF crafted with a non-standard operator carrying redacted text would survive the pipeline unchallenged.
