# Redaction Application Pipeline

## 1. Entry point

`apply_redactions(file, pages, plan)` in `crates/pdf_redact/src/redact.rs`.

Accepts the parsed PDF file, the extracted page representations, and a `NormalizedRedactionPlan`, and leaves a redacted document in their place, ready for serialization by `pdf_writer`.

All steps below work on a clone. It replaces the caller's document after the last of them, so an error at any point leaves that document as it was, byte for byte when saved. The clone shares every object, stream and resource dictionary with the original until one of them changes (`ObjectTable`, `SharedDictionary`), so it takes little memory.

## 2. Phase 1: Global operations

Global operations run once before any per-page work, in the order below.

### `validate_overlay_labels`

Encodes every label the plan carries and derives each labelled target's concrete text frame. Both can fail, and both are cheap, so they are asked first.

### `scan_signatures` and the signature gate

The document's signature structures are scanned once (`pdf_objects::signatures::scan_signatures`, see `04-object-model.md`) and the result is reused by both halves of the policy, so the walk happens exactly once per apply. The scan is read-only and costs a catalog lookup plus a field-tree walk, which is far less than the image pre-flight below, so asking it first is free correctness.

`reject_signed_document` runs unless the plan sets `allow_invalidating_signatures`. It fires on the *presence* of a signed structure anywhere in the document, never on whether a target overlaps its appearance: an invisible widget and a fieldless `/Perms` signature are no less signed for being ungeometrable. The refusal is `PdfError::Unsupported`, matching every other document-property refusal, and its message names each signed field and the option that gets past it.

`reject_signed_xfa_document` runs next and fires **even under the opt-in**. An `/AcroForm /XFA` document keeps its form and signature state in XML this engine does not rewrite, so removing the field tree would still emit a document presenting as signed at the XFA layer. It is keyed on a signed entry, not on any signature field: an XFA form carrying an unsigned placeholder protects nothing.

Only signed structures are counted. A `/FT /Sig` field with no `/V` and a signing-in-progress reservation (an all-zero `/ByteRange` and `/Contents`) protect nothing, so refusing on either would reject every ordinary e-signature template and teach callers to set the opt-in unconditionally, which would destroy the option's meaning.

### `preflight_image_support`

Runs only under `UnsupportedImageFallback::Error`, which is the default. It asks before the pages are worked through what the per-page mask loop would only find out at the image itself: whether its codec can be rewritten. The pre-flight walks the same image invocations the neutralizer will walk, and for each partial overlap runs `check_partial_mask_support`: the base image's resolved `ImageSpec` through `check_mask_support`, then the same question for an `/SMask` target and for a stencil `/Mask` stream. Nothing is decoded and nothing is written.

It shares one gate with the apply path (`image_spec::check_mask_support`) precisely so the two cannot answer differently. Any support decision a dictionary alone can settle belongs on both sides; a check only the apply path knows about is drift the promise cannot survive.

One condition that is no codec question is refused here as well: an inline image intersecting a target. It is not a policy question at all, since under `Remove` the neutralizer refuses the identical image mid-loop. An XObject this engine cannot handle (a direct one, an unknown subtype, a reference to something that is not a stream) is refused here when the page draws it. One that is only named, or that is not in the file, is not.

The residue the pre-flight cannot see, and which therefore surfaces later, is everything that needs a decode or a deeper walk: a `DCTDecode` image that fails once decoded, an intersecting image inside a Form XObject, an unsupported operator (`ensure_supported_operators` runs per page inside the loop), and an unreadable font (`analyze_page_text`).

### `reject_hidden_optional_content` / `sanitize_hidden_optional_content`

Once the two read-only checks above have passed, the catalog's `/OCProperties` is inspected, still before any page is modified. If the document hides optional content (ISO 32000-1 8.11), the engine's default behaviour is to refuse it with `PdfError::Unsupported`. Content that the user never saw cannot be targeted through what the page shows, so silently redacting only the visible portion would be a correctness hole.

`ocg/membership.rs` decides what is hidden. A layer is when one of these says so, because then some reader has not seen it:

- `/D`: the group is in `/OFF`, or `/BaseState` is `/OFF` or `/Unchanged` and it is not in `/ON`. `/OFF` wins over `/ON`.
- the group's `/Usage /View /ViewState /OFF`, with or without the `/AS` that 8.11.4.4 asks for. pdf.js hides the group either way, poppler and Ghostscript never. `/PrintState /OFF` and `/ExportState /OFF` do not count: the content is on the screen, so it can be seen and targeted.
- a membership dictionary (`/OCMD`), by `/VE` or else by `/OCGs` with `/P`. One without groups counts as hidden unless `/P` is `/AllOn` or `/AllOff`: the standard gives it no effect, poppler and pdf.js hide its content. It can hide content though no group is off, and that is refused as well.

Setting `sanitize_hidden_ocgs: true` on the plan replaces the refusal with a pass that takes the hidden content out (`ocg/strip.rs`):

1. `ocg/survey.rs` goes through everything that is drawn: each page as one content, whatever its number of streams, with its Forms, tiling patterns, the groups of soft masks, and the appearances of annotations, nested ones included, and the glyphs of Type3 fonts, wherever the font is written. It finds the marks `/OC /<name> BDC ... EMC` whose name leads to a hidden layer, by the resources in force there, and the XObjects that name one in their own `/OC`. It also notes what hidden content uses by a name, through any number of other objects: Forms, images with their masks, tiling patterns, soft masks and graphics states. Nothing is changed yet, so every refusal comes first. Each stream is parsed once (`ocg/steps.rs`), however many sets of names it is drawn with.
2. `ocg/reduce.rs` takes the hidden sections out. A hidden section paints nothing, but its operators count: fonts, matrices, colours and clips it sets stay set, and its text moves the pen. (Ghostscript does not move it.) So those stay when something after them can depend on them. A `q ... Q` or `BT ... ET` that is hidden as a whole leaves nothing but text settings, a path stays only when it clips, as `n`, and hidden text becomes the number of a `TJ` array only when visible text goes on after it on the same line. A path whose paint is visible stays whole. A colour, pattern or graphics state stays only when something visible is painted with it (`ocg/unused.rs`).
3. A page gets a new content stream, because another page can draw the old ones and give their names another meaning. A Form, pattern, mask or appearance is written in place.
4. Annotations in a hidden layer, by their own `/OC` or that of the appearance they show (`/N`, by `/AS`), go with their pop-ups, and the fields and values of widgets go with them. They are not in `annotations_removed`, which counts what targets removed. When only another appearance is hidden, such as the pressed look or the other state of a check box, that one becomes empty and the annotation stays.
5. What only hidden content uses is taken out of every resource dictionary and goes with the sweep (§8), also when the page lists it and nothing draws it. Fonts stay, as they do for removed text. If a page that cannot be read, or a template, has a name for such an object, it stays with a warning.
6. The names of hidden layers leave every `/Properties`. Content that was visible *because* a layer is hidden (`/P /AllOff`, `/Not`) loses its mark and stays.
7. `/OCProperties /D` loses `/OFF`, `/ON` and `/AS` and gets `/BaseState /ON`, and the hidden groups lose their `/Usage`, so the output does not say that anything is hidden.

It refuses, with nothing changed: a hidden layer that begins in a Form, pattern, mask or appearance and does not end there (in pdf.js and Ghostscript it goes on after it, in poppler not); a Form that uses its caller's names and is drawn once where they hide its content and once where they show it; hidden optional content in the glyphs of a Type3 font or in what they draw, or a glyph that cannot be read; a pattern that a hidden section sets and that a Form after it may paint with; a soft mask that a hidden section sets for visible content (poppler and pdf.js then hide the group of the mask, Ghostscript does not), or in one `gs` with settings that visible content needs; a page outside the page tree, such as a template, whose resources lead to a hidden layer; hidden text that adds to the clip (`Tr` 4 to 7); hidden text that visible text goes on after, when its font cannot be read, or when it is in a Form that takes other fonts or spacings from its callers at different places; drawn streams nested more than 32 deep, drawn with more than 16,384 different sets of names, or decoding to far more than the size of the file explains.

A stray `EMC` in a Form that is drawn inside a hidden layer does not end that layer. pdf.js and Ghostscript show what comes after it, and it goes.

The sanitization pass re-serializes the page from its parsed operations, so it carries inline images through the same way the redaction rewrite does: a `BI ... ID ... EI` run outside a hidden block survives the pass verbatim.

### `strip_signatures`

The first step that writes, and only when the plan opted in and the scan found something signed.

It removes, for each signed structure: the field, unlinked from `/AcroForm /Fields` or from its parent's `/Kids` with an emptied parent unlinked in turn; the `/V` signature dictionary and everything it names, including the PKCS#7 `/Contents` blob, which carries the signer's certificate chain, common name and often their email; the widget annotations, unlinked from both the page dictionary's `/Annots` and `PageInfo::annotation_refs`; the widgets' `/AP` appearance streams, which are the visible "signed by X" stamp; the catalog's `/Perms /DocMDP` and `/UR3`, dropping `/Perms` when it empties; the catalog's `/DSS` validation store, which holds the signers' certificates and is reachable from nothing else; and `/AcroForm /SigFlags`, dropping `/AcroForm` entirely when `/Fields` empties. Both the direct and indirect spellings of `/AcroForm`, `/Perms`, `/Fields`, `/Kids` and `/Annots` are handled, because a rewrite that handled only one would silently do nothing on the other.

Nothing is deleted by name. Everything the structure owns is collected as a sweep candidate, everything is unlinked first, and then `prune_unreachable_objects` deletes the candidates the trailer can no longer reach, so a `/DR` resource dictionary or `/DA` font shared with a surviving form field is not dragged out with the signature. The traversal that collects candidates does not follow `/P`, `/Parent`, or a signature reference dictionary's `/Data`, which point back out at the page, the field above, and the object the signature was computed over (normally the catalog itself).

The sweep walks forward from the trailer, as the one in §7 does. To ask whether anything still points at a candidate would not do: a signature field's `/Kids` and its widget's `/Parent` point at each other, so once both are unlinked they keep each other alive, and the saved file would still carry the blob hanging off the pair. The walk makes the same promise about shared objects: anything another live path still names is still reachable.

The result is then verified rather than assumed. `verify_signatures_removed` checks that each signed structure's field, `/V` and widgets are actually gone from `file.objects`, and fails the apply with `Unsupported` naming the survivor if any is not. This is what keeps the promise that a reported `RemovedSignature` is a structure gone from the saved bytes: unlink-then-sweep removes a signature only when nothing the trailer still reaches names it, and this engine does not rewrite every structure a PDF may point from. The ordinary case is a tagged document, where a `/StructTreeRoot` element carrying `/K << /Type /OBJR /Obj <widget> >>` keeps the widget alive, the widget keeps its `/V` alive, and the signer's certificate chain would ship inside a file whose report said it was removed. Only the core references are checked, never the whole candidate set, because a `/DR` resource or an `/AP` stream another field still names is supposed to survive.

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

Parses the page content into a structured list of PDF operators and their operands. The parts of a `/Contents` array are one content (ISO 32000-1 7.8.2): they are joined before anything is parsed, so an operation, a `BT ... ET`, a `q ... Q`, a marked-content sequence or a path can begin in one part and end in another. Everything that reads a page goes through this function.

The parts may only be divided between two tokens, so white space is put between them, as poppler and Ghostscript do. A number, name or operator that was cut in two is therefore read as two tokens, and an operator that is none is refused in the next step. A string, a comment or the data of an inline image that runs on in the next part is an error: viewers draw different pages from it. pdf.js puts nothing between the parts, so two numbers divided without white space are one number there.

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

Scans path construction and painting operators. A path that meets a target loses what it paints there and the coordinates that describe it, and keeps the rest. See section 5.

### Step 8: `neutralize_image_operations`

For each `Do` operator referencing an Image XObject, transforms the unit square `[0,0,1,1]` by the current CTM to find the image's page-space footprint. The pass distinguishes three cases:

1. **No overlap** — leave the `Do` intact.
2. **Full cover** — the target quads, each mapped into the image's unit square and taken together, leave nothing of `[0,1] × [0,1]` out. The `Do` is replaced with `n` and the image is named as displaced for the final sweep.
3. **Partial overlap** — the targets leave something of the image out. The pass records the `Do` and one `CoveredPart` for each target quad: its outline in the image's unit square. Pixel rows are worked out only while masking, after the samples were found to be there, because `/Height` is just a number in the file.

A fourth case sits outside that split: an inline image (`BI`/`ID`/`EI`). Its samples live in the content stream rather than in an XObject, so neither partial masking nor invocation-level removal can reach them. One that does not intersect a target is re-emitted verbatim; one that does refuses the apply under both fallback policies.

After that, the uses of an image are grouped by the pixels that are covered (`MaskedImageUses`), and `mask_image` writes one copy for each group. So an image drawn at two places is masked at each by the targets there. The copies of one image on one page are limited to 256 and to 2^27 declared pixels together, but there is always one; past the limit the last copy also takes the parts of all further places, which masks more than the targets cover, and the report says so. Each target quad masks the pixels under it and nothing between two targets; a quad that is slanted against the pixel grid is masked row by row.

1. Resolve the image's `ImageSpec` against the file: colour space through `/Resources /ColorSpace`, indirect references, `[/ICCBased ...]` and `[/Indexed ...]` arrays included.
2. Pass the stream and the spec through `image_mask::mask_image_region_multi`, which routes on the filter chain. The packed path decodes through `decode_stream` (any chain of the text-safe filters, predictors included, plus `CCITTFaxDecode` terminating the chain), paints every pixel rectangle at the image's native bit depth (1, 2, 4, or 8), inverse-maps the fill through `/Decode`, and re-encodes as predictor-free `FlateDecode` with `/DecodeParms` dropped. The JPEG path decodes via `jpeg_decoder` and re-encodes via `jpeg_encoder` at quality 85, keeping `/Filter /DCTDecode`. An `Indexed` image is masked in index space: the fill joins the palette when the depth leaves a free code point, and otherwise the nearest entry is written and a `palette_note` comes back for the report.
3. Compute the alpha rewrites, still against an untouched document. An `/SMask` is rewritten fully opaque and a stencil `/Mask` fully painted over the same region, rescaled outward onto the alpha's own grid so no fringe survives; a colour-key `/Mask` array is instead dropped from the copy with a warning. Every fallible step runs before the first insertion, so an alpha the engine cannot read leaves the document exactly as it found it.
4. Allocate fresh `ObjectRef`s for the masked stream and each rewritten alpha; insert them into `file.objects` and point the copy's `/SMask` and `/Mask` at the new alphas.
5. Point the masked `Do` operations at their copies (`draw_copies`). The name keeps its place for one of them when nothing else the page draws uses the original. Otherwise the copies get new names: the page may draw the image where no target is, or a Form without an entry of that name may look it up in the page's resources. The `/XObject` dictionary is written into the page as a direct one, so other pages keep the original. The original is named in `Displaced::originals`.

`check_mask_support` returning `PdfError::Unsupported` (`JBIG2Decode`, `JPXDecode`, `Lab` / `Separation` / `DeviceN`, `/ImageMask true` as a base image, 16 bpc, an array-valued `/DecodeParms`, `/Decode` on a JPEG or `Indexed` image, a fax stream that is not 1-bit `DeviceGray`), or the same verdict on an alpha, is where the plan's `unsupported_image_fallback` applies. Under `Error`, the default, the apply returns; the dict-level pre-flight has normally already refused, so what reaches here is the residue only a decode can see. Under `Remove` the group falls back to whole-invocation neutralization (each `Do` is rewritten to `n` and the original is named as displaced), and a warning naming the XObjects and the reason is pushed onto the report.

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

If `remove_annotations` is enabled in the plan (default: true), takes off the page each annotation whose `Rect` meets a target. §9 has the rules.

### Step 10: `serialize_operations`

Converts the modified operator list back to content-stream bytes.

### Step 11: Overlay stream (Redact mode only)

If the mode is `Redact`, the rewritten operations are balanced and wrapped in a `q` / `Q` pair (§8) and `overlay_stream_bytes` produces the bytes that paint filled colored quads, plus any labels, over each target. Both halves are concatenated into the single new content stream written in Step 12; the overlay is not a separate stream object.

### Step 12: Write new content stream

The new content bytes replace the page's content stream. Old content stream object references are queued for deferred removal.

## 4. Kern compensation (the heart of Redact/Erase modes)

When a glyph is removed in Redact or Erase mode, the surrounding text must not shift. PDF text positioning depends on each glyph's advance width; removing a glyph shortens the line.

`rewrite_text_operations` puts a `TJ` array in the place of the operand:

1. Kept bytes stay strings. Each removed code becomes the number `-Glyph::advance_units`: the advance width plus `1000 × (Tc + Tw) / Tfs`, in 1/1000 em, with `Tw` only where it applies (ISO 32000-1 §9.4.4). Horizontal scaling cancels out, because it scales the `TJ` number too. At font size 0 with spacing no number can hold the place, and the apply is refused.
2. Numbers that meet are added up, those the array already had included. A gap is one number, and the widths of the single letters that went cannot be read from it.
3. `Tj` becomes `TJ`. The other two are written out as the operators they stand for (§9.4.3): `'` as `T*` `TJ`, and `"` as `Tw` `Tc` `T*` `TJ`. So the line starts where it did, the spacing `"` sets stays set, and the gap is held as for `Tj`.

An operator can become several, and the removals are keyed by operation index, so the function works from the last operation to the first. It is the first step that may change how many operations there are.

Strip mode takes the bytes out, keeps the operator, and lets the rest of the line close up.

## 5. Vector neutralization

`vector.rs` follows the graphics state (`PaintWalk`) and collects each path from its first construction operator to its paint operator. `vector/cut.rs` holds the geometry. The state is the CTM, the line width, caps, joins, miter limit and dash pattern (from their operators or from `gs`), and whether a colour is a pattern.

The path stays in its own user space and the targets are mapped into that space. There the pen is a circle whatever the matrix does to it, and every coordinate that is not cut keeps the number the file has.

**What counts as met.** A fill meets a target when an edge of it runs through the target, or when the target lies in an area the filling rule paints (ISO 32000-1 8.5.3.3). The empty inside of a frame is not paint. A stroke meets it when the band along a segment, a cap or a join reaches into it: half the line width to each side, and up to the miter limit at a corner (8.4.3). A line of width 0 is the thinnest a device can draw, so it is met wherever its centre runs through the target. Contact that is only an edge in common does not count, and a path that is not met is written back untouched.

**What is left of a met path:**

| the path | what is written |
|---|---|
| wholly inside one target | nothing |
| fill, target inside a subpath | the subpath, and the target drawn the other way round as a hole |
| fill, edge under the target | for each side of the target the part of the subpath beyond it, cut where its lines and curves cross that side |
| stroke | the parts of the line before and behind the target; of a thick straight line also the bands that pass beside it and between targets above each other, as strokes of their own width |
| fill and stroke in one operator | each cut by its own edges, the fill first |
| a letter-like shape, see below | nothing |

The cut is exact, for curves and slanted shapes too: a Bézier curve is split at the parameter where it crosses the side. It keeps the winding number of every point outside the target and makes it zero inside, so the filling rule still holds. No side of the result runs through a target or through an empty area, not even as two sides that cancel out, because renderers show those as a hairline: what a cut leaves of a concave shape becomes separate outlines, and holes are added after all cuts that divide an outline. For curves in a stroke the ends of the cut are found by halving, and up to 1/512 of the curve more is lost at each end. The cut runs 0.001 points outside the target, so that a second apply of the same plan finds nothing.

Dashes start anew in every subpath, so each piece of a dashed line gets a phase of its own, and the dashes behind the target stay where they were. A line with round or square caps keeps them at its own ends. A new end is square to the line, because a cap could stick out where the line had a corner; a piece that has one end of the line leaves room for the cap at the other. Dashes keep their caps, and leave room for them.

**Letters drawn as outlines.** A shape that is no upright rectangle, and of whose bounding box targets cover a quarter or more, goes whole, with the holes in it. What stuck out of the target could still tell which letter it was. Each shape is judged by its own box, so a letter that is a hole in a panel goes too: the panel is painted there and the target is cut out of it. A hole that takes up a quarter to three quarters of the shape around it takes that shape with it, because filling it could hide what shows through. One that takes up more makes the shape around it a frame, which is only cut. If a part of such a shape was in the clear, the report has a warning. In strokes, single segments and lines made of horizontal and vertical segments are exempt.

**Clips** (8.5.4). A path that clips goes on clipping. Its outline is cut like a fill if it is no rectangle: everything that showed through it under the target is gone anyway. It never goes whole, because all that shows through it would go too. A rectangle stays as it is. If nothing is left of the outline, an empty rectangle is written, because no outline at all would mean no clipping.

**Paths that paint nothing**, ended by `n` or by the end of the stream, are dropped if they touch a target. They are not counted.

**Patterns.** The content stream of a tiling pattern (8.7.3) can show text. `other_text::look_into_pattern` answers that before anything painted with one is cut, and unless it says no the apply is refused. It also says whether the cell has a picture: an image, an inline image, or a drawing, which is a path with a curve or with two lines one after the other. A cell is kept or not as a whole, so when a cut leaves some of the paint, the picture stays readable in the file. Then the paint goes whole or the apply is refused, by `unsupported_image_fallback`. The exception is `shows_a_tile`: when one tile lies whole inside the path and the clip, and beside all targets, the cell has nothing in it that the page hides. The clip is only known while it is made of upright rectangles, the boxes of the Forms on the way included. A shading pattern has no content stream and is cut like a colour. The text of soft masks (11.6.5.3) is judged once for the whole page before this step, by where its glyphs are: `refuse_text_behind_paint`, below.

A matrix without an inverse draws the path as a line or a dot. If that meets a target the whole path goes.

`path_paints_removed` counts the painted paths that lost all or part of their paint.

A Form starts with the graphics state at its `Do` (8.10.1), so a line in it can have the width, the dash pattern and the pattern colour its caller set. `forms.rs` runs the same `PaintWalk` over the operations of the caller and hands the state on. Names of graphics states and patterns that the Form does not define are looked up in the resources of its callers, as extraction does for fonts.

## 6. Image neutralization

For a `Do` operator referencing an Image XObject, the engine:

1. Takes the unit square corners `(0,0)`, `(1,0)`, `(1,1)`, `(0,1)`.
2. Applies the current CTM to transform them to page space (images are placed by setting the CTM before calling `Do`).
3. Computes the axis-aligned bounding box of the transformed corners.
4. Tests against all targets.
5. Maps every target quad that hits back into the image's unit square through the inverse transform and classifies the overlap as full, partial, or ungeometrable, which is the three-way split Step 8 above describes. Several targets make a full cover only if together they leave nothing out. A full cover replaces the `Do` with `n` and names the image as displaced; a partial overlap becomes a list of pixel rectangles; an unreadable geometry falls back to the removal path loudly.

Form XObjects are handled before the page's own text, by `FormPass` in `forms.rs`. It walks the operations as extraction does and keeps the path of `Do` operations it came by, which is the `Glyph::invocation` of the glyphs it meets. A Form is therefore handled once for each place it is drawn at, with the matrix and the glyphs of that place.

A placement is looked into when a target meets its `/BBox` (through `Matrix × CTM × page transform`), or any glyph it or a Form inside it shows. The second test matters for text outside the box: it is clipped away, but it can be copied. A `/BBox` that is missing or malformed says nothing, so the placement is always looked into.

The content is then rewritten like a page's: nested Forms first, then text, then vector paint with the placement's CTM as the base. If that changes nothing, the original stays. If it does, the result becomes a new object, and the `Do` is given a new name for it (`Fm1-1`), because the old name can still be in use by another placement. The new entries go into a direct `/XObject` dictionary of the stream that draws them, so nobody who shares the old one sees them. A Form without `/Resources` uses those of its caller, and a name a Form does not define is looked up in its callers, as extraction does.

`MAX_FORM_REDACTION_DEPTH` is 16, the depth at which extraction refuses a page. A Form that draws itself, which no legal file has, is refused when a target removes something from it: the copy is another object, so it would draw the original once more. The name it uses can be that of any caller, so the check (`FormPass::draws_itself`) follows the `Do` operators with all names in force. The image pass detects inner Image XObjects, but any intersection returns `Unsupported` because the nested raster stream cannot yet be safely masked or removed.

Text extraction and search still recurse into Form XObjects — see `06-text-system.md §1`. The pipeline above is the redaction side of the story.

## 7. What stays in the file

No page step deletes an object. PDF objects are shared by reference: a logo on every page is one XObject, and two pages can even have one content stream. So each step only names in `Displaced` what must not stay on its account, and `Displaced::sweep` decides once, after the last page. The named objects are the content streams the pages had, the images and Forms a page no longer draws or draws a copy of, and the annotations taken off a page.

1. `prune_unreachable_objects` drops every object the trailer does not lead to. The writer emits whatever `file.objects` holds, so this is what removes an original together with its soft mask, a replaced `/Resources` or `/Annots` object, and also what an older revision of the file left behind without freeing it.
2. A displaced object can still be reached by something that does not draw it: a resource dictionary shared by all pages, a form field, the structure tree. `DrawnObjects` follows the `Do` operators of every page that could reach it (`LeadingTo` finds those pages from the far end, once). It errs on the side of "used": what a font, a pattern, a soft mask or an appearance stream reaches is taken whole, and so are the resources of a page whose content cannot be read. An entry with a borrowed name (below) counts as used.
3. If no page draws the object, `unlink_objects` removes every reference to it, and the first step runs again. Two references are special. A structure element that names a Form as the stream of its content (`/Stm`) is pointed at the redacted copy, and one that stands for a removed object (`/OBJR`) goes itself.
4. If a page does draw it, it stays, and the report has a warning, worded by kind: an image discloses unmasked pixels, a Form unredacted operations, and a nested Form is named by object number because it answers to no page resource name of its own.

**Borrowed names.** An appearance, a soft mask, a cell or a glyph procedure should have resources of its own. One that does not finds its names in those of the page, and then something far from every target is drawn with an entry the page itself has no use for any more. So a step that changes what a name means asks `BorrowedNames` first. That reads all such content of the document, once and only when somebody asks, and notes the names it uses without defining them. For a property list it also reads the Forms that the resources of the page lead to, which can use the name as well. Each name is held once, whatever its length. The search ends after 8 million steps, so that a long document does not use up what one page may cost, and then, as with content that cannot be read, every name counts as borrowed. A pattern, a mask or a property list with a borrowed name stays, a masked image gets a name of its own, and the report says what stays in the file. Whose resources a name is looked up in is not worked out: a name that is borrowed anywhere counts as borrowed from every page.

What the resources of a changed page list and the page does not draw as a Form is not taken out. Two versions of that step lost pictures that were in use. `residue::beside_the_pages` reads the text of such Forms, cells and masks instead, and warns when it says what was removed.

A redacted copy of an image or a Form keeps only the entries the standard says it is drawn with (`drop_retellings`). `/Alternates`, `/Ref`, `/OPI`, `/Metadata`, `/PieceInfo` and what programs add on their own would lead from the copy to unmasked pixels or to the removed text.

## 8. Overlay generation

`overlay_stream_bytes(targets, color, page_transform, final_ctm, overlay)` produces the bytes for the Redact-mode colored rectangle overlay and its labels.

The overlay bytes are concatenated after the rewritten page operations, and those operations are wrapped in `q` / `Q` first. The wrap is what makes the overlay safe: whatever CTM, clipping path, or color the page content left active is discarded by the `Q`, so the overlay starts from the page's initial graphics state. The engine therefore passes `Matrix::identity()` as `final_ctm` and does not simulate the page's trailing CTM at all.

The wrap only holds if the content cannot reach it, so `wrapped_page_content` balances the content first:

- A `Q` without a `q` is left out. Renderers ignore it (it is not legal, §8.4.2), but inside the wrap it would restore the state the page began with, and the text after it would lose its font and matrix. An `EMC` that ends nothing is left out as well.
- At the end of the content it closes what is still open: a path without a paint operator (`n`), a text object (`ET`), marked content (`EMC`, because its layer could hide the mark) and each saved state (`Q`).
- `balance_drawn_streams` does the same to what the page draws: Forms, the groups of soft masks, and tiling patterns, nested ones included. It changes them in place, also where no target touches them. Extraction and poppler give each of them a state of its own, so nothing changes there, but other viewers let a fault in one reach the page. pdf.js lets a stray `Q` restore what the *page* saved, which would undo the wrap, and in a soft mask it then fails to draw the page. In pdf.js and Ghostscript marked content left open goes on after the stream, so a hidden layer would hide the mark. An `EMC` before the mark is not enough for that: pdf.js skips the end of a Form or group while a layer hides it, and the save that belongs to it is never undone. A stray `EMC` goes for the same reason: it would end the layer of the Form around it, and pdf.js would then finish a group it never began, which stops it from drawing the page.

The saved page then looks in every viewer as it does in poppler and as extraction reads it. pdf.js or Ghostscript may have drawn the original differently, for example without the text after a Form that left a hidden layer open. `ApplyReport.warnings` therefore names the page when a stray `Q` or `EMC` was taken out of such a stream, or a layer (`/OC`) closed in it. A stream shared with a page that has no target changes there too. More than 32 of these streams nested in each other are refused.

In `Erase` and `Strip` mode nothing is painted after the content. It is neither wrapped nor balanced, and what the page draws stays as it is.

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

**Marked content and the page, `clean_page`, after the new content stream is written.** The stream of the page and of each rewritten Form is compared with its original, mark by mark (`marks.rs`). It does not matter which step made a difference: a removed glyph, path or image, a masked image, or a change inside a Form that is drawn there. Every `BDC` around a difference loses `/ActualText`, `/Alt`, `/E` and `/Phoneme` (ISO 32000-1 14.9.3 to 14.9.5). A named property list is written into the content stream without them, and dropped from the page's own copy of `/Properties` when no mark uses the name any more. If other pages share or inherit the dictionary it came from, it stays there, and a warning says so. A layer (`/OC`) is no property list with text: its name is not compared, and its marks are never rewritten. A `DP` point or a `BDC` with nothing painted in it covers nothing that could change. It loses the text when a changed mark is right around it, or when the text quotes what was removed. An image that was masked keeps its name; it is told by its object number, which is above every number the file had when the page's first step began.

**Descriptions of something else.** `needles.rs` puts the removed codes together to runs of text, with what the page still shows taken out. A mark or a structure element of the page that says such a run, as whole words in any spacing and case, loses that string even when nothing it covers changed, under whatever key and however deep: the `/Alt` of a figure can repeat the name beside it, and nobody can put a target over an `/Alt`. This goes for the content of the page and for redacted copies of Forms. A Form that no target touches is not copied for it; the check of the output finds the string and warns.

**The structure tree, `structure.rs`, once after the last page.** `clean_page` leaves what it found in `PageRemovals::changes`, because a walk through the tree and a sweep of the file cost more than the rest of a page. The `/MCID` of each changed mark is looked up twice, through the `/K` entries from the root and through the `/ParentTree`, and the elements of both answers lose the same four entries. So do all their ancestors, whose text stands for everything below. The title `/T` goes from the element that holds the mark, and from the others when it quotes removed text. An `/MCR /Stm` or `/OBJR` that names a rewritten Form is pointed at the copy; otherwise it would keep the original in the file. The `/OBJR` of an annotation the page no longer has is dropped. A mark in a Form can also be listed as a mark of the page, if the page does not use the number itself. Where neither lookup finds an owner, elements lose the text that quotes removed text, wherever they are, and a warning says so. A page or Form with `/StructParents` that the parent tree has no entry for, or a tree nested more than 128 deep, cannot be read: then every element of the document loses its replacement text and a warning says so.

**Hidden layers.** `sanitize_hidden_ocgs` strips its layers before any page is looked at. It records the marks each page and Form lost something from (`StrippedLayers`) and cleans the same property lists and elements, on pages without a target too.

**Annotations.** A pop-up whose annotation was removed goes too, and a reply loses its `/IRT`, because either would keep the removed annotation in the file. So does a pop-up that no annotation of the page claims, by `/Parent` or `/Popup`. When the plan keeps annotations, one that lies on a removed glyph loses `/Contents`, `/RC` and `/Subj`. Its appearance stays, with a warning, and with a refusal when it shows removed text.

**The page dictionary.** `/Thumb`, a picture of the page as it was, and `/PieceInfo`, the private data of the program that made it, are removed from every touched page.

**Navigation, `clean_navigation`, once after the last page.** With `strip_navigation`, `/Outlines`, both kinds of named destinations, `/PageLabels` and the `/I` of each article thread are removed. Links and actions that used a name are given the destination itself first, so they still work. Without it, titles, names and label prefixes are compared with the removed text, and one warning names the kinds that quote it, never the text. A word counts from four bytes up wherever it occurs, and one of three only when it stands alone.

**Patterns and soft masks, `refuse_text_behind_paint`.** The Form step asks first, before anything on the page is changed. One walk follows the page and every Form it draws, as extraction does: from the place of each `Do`, with the colours current there, and with the resources of the callers behind the Form's own. A paint is refused when it is made with a tiling pattern whose cell shows text and meets a target, wherever in the cell the text is. That is a filled path, a line with its width, a stencil image, or a letter that a target removes. The text of a soft mask is placed where the mask puts it, and refused when a target meets one of its glyphs, whether or not anything is painted through it there, because poppler extracts it either way. For the same reason a Form is searched for masks even when no target meets its box. A page whose resources lead to no pattern cell and no mask is not walked. `look_into_pattern` is the same question without the geometry, for a step that wants to cut a paint.

**Pictures behind paint, `settle_paint_sources`.** When all steps on a page are done, the same walk counts the paints that use each cell and each mask, once over the original and once over the result. The operator that sets a pattern or a mask stays in the content when the paint after it goes, and so its name has to go on meaning something: pdf.js drops the rest of a page behind a pattern it cannot find. So a cell or mask that nothing on the page uses any more is replaced by an empty one, in the resources of the page and of the redacted copies of its Forms, and the original is displaced like an image (§7). For a mask that is still in use the walk looks for pictures under a target, placed as the text of a mask is; one that has any refuses the apply, or is replaced by an empty group, which lets nothing through. That is only when a paint through it was changed: it lies in a redacted copy of a Form, is gone, or meets a target on the page itself. Otherwise nothing of the picture was to be seen under a target, and the mask stays, with a warning.

What a step unlinks here is deleted by `prune_unreachable_objects`, so an object that something else uses stays.

## 9. Annotation removal

For each annotation on the page:

1. Parse the annotation's `Rect` array (PDF rectangle in the page's user space). The array and its numbers may be references.
2. Transform the rectangle to normalized page space using the page transform. An annotation with the NoRotate flag is tested a second time at the place it has when a viewer draws it upright on a turned page.
3. Test it against the quads of all targets. The union box of a quad group is not used.
4. If any intersection: take the annotation out of the page's `Annots` array and name it as displaced.

An annotation whose object is not in the file is no annotation and is not counted.

Additional rules applied regardless of intersection:

- **FileAttachment annotations** are always removed. They reference embedded files that exist outside the content stream and would survive content-stream redaction intact.
- **Annotations without a `Rect`** are conservatively removed, with the exception of Link annotations (which are positional by definition and cannot contain content).
- **Annotations no viewer shows** (hidden, without a size, or beside the visible page) go when their comment or form field says removed text, with a warning. A user could not know where to put a target for them, and the check of the output (§9b) would refuse the page.
- **Popups** go with the annotation whose text they show. The popup's `/Parent` or the annotation's `/Popup` is enough to pair them. A target on a popup that is open (`/Open true`) also takes that annotation; one on a closed popup takes the popup alone, because its rectangle is usually an empty place in the margin.

A form field that loses its last widget is removed as well (`fields_without_widgets`), up to the first parent that has other kids. Fields are found by the `/Parent` of the widget and by the `/Kids` of the fields in `/AcroForm`, because either can be missing. It has to go because nobody sees it any more while its `/V` still has the value. While another widget shows the field, the value stays and the report says so. When any widget goes, `/AcroForm /XFA` goes too, with a warning, because it holds every value of the form a second time.

This sweep is geometric and knows nothing about signatures: it reads `/Rect` and `/Subtype`, never `/FT`, `/V` or `/T`. It does not need to. `strip_signatures` runs in §2, before this loop, and takes every signature widget out of both the page dictionary and `PageInfo.annotation_refs`, which is the list this sweep iterates. A stripped signature widget is therefore invisible here, and `signatures_removed` and `annotations_removed` are disjoint by construction rather than by arithmetic, including in the case where the caller both opted in and drew a target over the widget's own rectangle.

Leaving this sweep to handle signature widgets instead would not be enough: it knows nothing of the catalog's `/Perms` and `/DSS`, so claims of the signature would stay in the saved bytes.

A target that removed nothing gets a warning after the loop: a box that took no text, paint, image or annotation is often a box in the wrong place.

`ApplyReport::targets` says what each target removed. The text comes from the page as it was extracted, before the glyphs are handed to the steps (`target_report.rs`): a removed glyph belongs to every target that selects it alone, or, with `min_glyph_overlap`, to all that touch it when only together they cover enough. The steps for paths, images and annotations credit the targets that met each thing as they go.

## 9b. The check of the output

`verify.rs`, called by `apply_redactions` after the sweep, with the document as it was and as it would be saved. Everything before this point can be wrong in a way that looks right: an operation index off by one, a Form rewritten for all its places, a `Q` that undoes the wrapper. Each check asks for the result and not for the steps.

| Check | Question | Fails the apply |
|---|---|---|
| `ledger` | Does each content stream, at each place it is drawn, show the codes it showed before without exactly the removed ones? Was each removed code touched by a target? Are the paths and images that no target comes near all there, in the same order and place? | yes |
| `stillness` | Is each code that stays within 0.05 pt of its place, with its direction and size? In strip mode the place is the one it moves to when the gaps close. | yes |
| `emptiness` | Does a code (by `targets_select_glyph`, with the plan's `min_glyph_overlap`), an edge of a filled path, a line with its width, an image or, unless the plan keeps them, an annotation that stays reach into a target? An image may when it is a copy of this apply whose samples, and those of its masks, are all the same there. | yes |
| `mark` | In redact mode, is every quad filled on its target in the plan's colour, unclipped and outside marked content, is nothing painted after it but the labels, and does no `Q` lack its `q`? | yes |
| `references` | Does a reference lead to an object that was there before and is not now? Are the pages of the page tree those it had, in the same order? Can they be read again as opening the file does, and does a page without a target still have its fonts, colour spaces and shadings? | yes |
| `residue` | Is there an object in the file that nothing leads to? Is an original of redacted content still there, without a warning that says it is in use elsewhere? Does a page with a target have its `/Thumb` or `/PieceInfo`? | yes |
| `residue` | Does replacement text, the title of a structure element, a comment, a field value or the appearance of an annotation that the plan keeps on a target say a removed run of text, four letters or digits at least, or a part of one? | on a page with a target, unless the page still shows that text itself; a warning elsewhere, for a mark in a Form that no target touches, and for a single word in common |
| `residue` | Does any other string in the objects of the document say it, an outline title, a script, the metadata, the content of a page outside the page tree, or a Form, cell or mask that a changed page lists? | no: a warning that names the kind of place |
| `layers` | With `sanitize_hidden_ocgs`: is a path or image there that a hidden layer painted, or any that was not there on a page without a target? Does an `/OC` or `/Properties` entry still name a layer that was hidden? Does a content stream, the glyphs of Type3 fonts included, still have a mark by the name of one? Is an object still in the file that only hidden content drew? | yes |

**What it shares.** The object parser, the content tokenizer, the code tables of the fonts (`pdf_text::CodeTable`), `targets_select_glyph`, and for `residue` the comparison of strings (`needles.rs`). The state walker (`verify/walk.rs`) is its own: matrices, `q` and `Q`, the text state and both ways viewers treat the pen after a `Q` inside a text object. Extraction, the vector step and the image step each have another one. It reads `/Contents` and `/Resources` from the page object and not from the `PageInfo` the steps keep. So a fault has to be made twice to stay hidden. A wrong advance width is the exception: the font says it on both sides, see [limitations](13-limitations.md).

**How it compares.** The first walk goes over the original and leaves out what `RemovedContent` lists. It answers the glyph half of `emptiness` on the way and keeps 40 bytes for each code that stays, and 40 for each painted path and image that is more than a point, or ten times its line, away from every target. Those have to come up again in the second walk in the same order. What comes up besides them is not counted, because a path that was cut leaves pieces there. The second walk goes over the output and compares code by code. With `sanitize_hidden_ocgs` the first walk also leaves out what the hidden layers cover, in Forms as well, on every page whose resources lead to one. So a hidden word that is left fails `ledger`, a hidden path or image `layers`, and a layer that was cut in the wrong place `ledger` or `stillness`. Which layers are hidden is worked out again from the original, by the same code (`Layers`); the numbers the remaining operations had come from the pass, and a wrong one makes the codes differ.

What a layer drew through other objects is worked out from the original by a walk of its own (`verify/drawing.rs`): each Form, image, pattern, mask and graphics state that hidden content uses has to be gone, unless the output draws it. That walk shares with the pass how a stream is split into steps, and `Layers`.

Patterns, masks and appearances are looked through for marks, names and what they draw, but what they paint themselves is not compared. A hidden path or text that is left in one of them without its mark is not noticed. Colours are not compared, so neither is a hidden plain colour that stays set; a pattern or mask that the output still sets counts as drawn.

**What it costs.** The two walks make an apply 10 to 100 % slower: 1.4 s become 2.4 s for a target on each of 400 pages, natively, and 2.7 s become 5.4 s in wasm. These times are of the version that introduced the check. It holds one page at a time, after the last is rewritten, and what it holds counts for the limits: the [parsing model](03-parsing-model.md) has the memory an accepted document takes at most.

**Masked images.** `Grid::is_even` compares the samples under all the targets of a copy with one another, each pixel once however many draws put it there. A JPEG is re-encoded at quality 85 with halved colour, so its samples are compared twice: 18 pixels inside the masked part to within 4, and 2 pixels inside to within 80. What the surroundings leave 2 pixels inside was measured with noise and print of full contrast around boxes from 3 to 80 pixels: 31 at most.

**What it says.** `PdfError::VerificationFailed { check, page_index, reason, area }`. The reason is a `&'static str`, so no text of the document can get into it. The area is the place of the annotation it is about, if it is about one.

**What it does not see.** Colours, clips and font programs of what stays; paint without an edge under a target; how much a path or image lost that a target comes near; pages without a target, apart from references, unused objects and stripped layers. [The security model](../security-model.md#current-limitations) has the list for callers.

**How it is tested.** `apply_with_fault`, behind the feature `fault-injection`, rewrites the document for another plan or lets a test change the result before the check. `tests/integration/redact_verify.rs` breaks the output for each check on purpose and expects the refusal.

A failure is a fault of the engine, or a file it does not get right. The document is unchanged (§1).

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
