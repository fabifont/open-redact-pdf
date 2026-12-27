# Glossary

This document defines every term used across the internals documentation. Keep it open as a reference tab while reading the other docs. Terms within a definition that are themselves defined here are written in **bold** on their first appearance in that entry.

---

## PDF Specification Terms

### AABB (Axis-Aligned Bounding Box)
A rectangle whose sides are parallel to the x and y axes, used to approximate the extent of an arbitrarily oriented shape. Target tests use it as a quick first check only; the answer comes from the quads (`08-redaction-targets.md §4`).

### BT / ET (Begin Text / End Text)
Operator pair that brackets a text object in a **content stream**. `BT` resets the **text matrix** and **line matrix** to the identity matrix but does not reset font, size, or spacing parameters. `ET` is a no-op in this engine. See `06-text-system.md` for why `BT` must not reset the full text state.

### ByteRange
An array of four integers in a **signature dictionary**, `[a b c d]`, naming the two spans of the file the signature covers: bytes `a`..`a+b` and `c`..`c+d`. The gap between them is the `/Contents` hex string holding the signature blob, which cannot cover itself. Because the spans are absolute file offsets, any full-file rewrite invalidates them. The engine treats a range as well-formed when it is exactly four non-negative integers with `b > 0` and `c > b`. It is read together with `/Contents`, never alone: a range that is all-zero or absent next to an absent or all-zero blob is a signing-in-progress reservation, while any range that is malformed, or missing beside a real blob, counts as signed. See `04-object-model.md §6`.

### CID (Character Identifier)
A numeric index into a **composite font**'s character set. With `Identity-H` encoding, the CID is the two-byte big-endian integer read directly from the string operand. CIDs are mapped to Unicode via the **ToUnicode** CMap.

### CMap
A PostScript-derived mapping structure that translates character codes to Unicode scalar values or glyph names. In PDF, CMaps appear as stream objects and are referenced from a font's `ToUnicode` entry, or from the `Encoding` entry of a composite font, where they map codes to CIDs. See `02-pdf-primer.md §11`.

### cm operator
A content stream operator that concatenates a new affine matrix onto the **CTM**. Takes six numbers `a b c d e f`. The new matrix is **pre-multiplied**: `CTM' = M_new * CTM_old`. See `05-graphics-state.md §4` for why the multiplication order is critical.

### Composite font (Type0)
A font that uses variable-width glyph codes (**CIDs**) instead of single-byte codes. Type0 fonts carry a `DescendantFonts` array and a `ToUnicode` CMap. See `06-text-system.md §1` for the encodings this engine supports.

### Content stream
A **stream** object (or array of stream objects) attached to a page via its `/Contents` entry. It contains a sequence of **operators** and **operands** in postfix notation that instruct a renderer how to draw the page. See `02-pdf-primer.md §8`.

### CropBox
A rectangle (in **user space** points) defining the visible region of the page shown to users. Defaults to **MediaBox** when absent. This engine clips it to the MediaBox, uses the result as the visible page boundary and removes the crop offset in **normalized page space**. See `02-pdf-primer.md §7`.

### CTM (Current Transformation Matrix)
The accumulated affine matrix that maps **user space** coordinates to **device space** (or, in this engine, to **normalized page space**). Updated by the `cm` operator; saved and restored by `q`/`Q`. Represented as **`Matrix`** in the codebase. See `05-graphics-state.md §1`.

### Device space
The final output coordinate system — pixels on a screen or dots on a printer. In this engine, content is not rendered to device pixels; the engine's equivalent terminal space is **normalized page space**.

### DocMDP
Document Modification Detection and Prevention: the transform method of a certification signature, the one signature that declares which later changes are permitted. It appears as a `/Reference` entry with `/TransformMethod /DocMDP` inside the **signature dictionary**, and the certified document's catalog names that same dictionary from `/Perms /DocMDP`. Its `/TransformParams /P` is 1 (no changes allowed), 2 (form fill-in and signing) or 3 (also annotations), recorded by the scan as `doc_mdp_permissions`. Compare `/UR3`, the usage-rights entry that enables Reader features rather than restricting changes.

### Embedded file
A file attached to a PDF document via the `Names/EmbeddedFiles` name tree. Embedded files exist outside the **content stream** and are invisible to content-stream redaction. `strip_attachments` removes them, except a file that an annotation on an untouched page also uses.

### Encoding (built-in)
The `Encoding` table inside a font program rather than inside the PDF font dictionary. PDF 32000-1 § 9.6.6.2 makes it the base encoding of a simple font whose dictionary names none. This engine reads it for bare CFF programs embedded as `/FontFile3` with `/Subtype /Type1C`, mapping code → GID through the table, GID → SID through the CFF charset, and SID → glyph name through the predefined standard strings or the font's String INDEX. See `06-text-system.md §1` and `crates/pdf_text/src/cff_encoding.rs`.

### Encoding (font)
The mapping from byte values in a string operand to glyph codes. Simple fonts use a single-byte encoding; this engine supports `WinAnsiEncoding`, `MacRomanEncoding`, and `StandardEncoding` fully, plus `/Encoding` dictionaries with a `/Differences` array resolved through an Adobe Glyph List subset, plus the **built-in encoding** of an embedded Type1C font program when the font dictionary names no base encoding. Composite fonts use multi-byte encodings; this engine supports `Identity-H` only.

### ExtGState
A named graphics state parameter dictionary stored in the page's `/Resources/ExtGState` subdictionary. Applied with the `gs` operator. Can carry a `Font` array that sets the current font and size; the engine loads the font when `gs` selects it. See `06-text-system.md §1`.

### Filter
A compression or encoding algorithm applied to a **stream**'s raw bytes. Multiple filters can be chained (e.g. `[/ASCII85Decode /FlateDecode]`). The engine supports `FlateDecode`, `ASCII85Decode`, `ASCIIHexDecode`, `LZWDecode` (with `DecodeParms /EarlyChange`), and `RunLengthDecode` in any order, plus `CCITTFaxDecode` as the last filter of such a chain; any other filter causes `decode_stream` to return an explicit `PdfError::Unsupported`. `DCTDecode` is the one codec read outside `decode_stream`, by the image mask path over the raw stream bytes.

### Font descriptor
A dictionary associated with a font object that describes global font metrics and properties: `FontBBox`, `Ascent`, `Descent`, `CapHeight`, `Flags`, and a reference to the embedded font program. This engine reads `/MissingWidth` for codes outside `/Widths`, and `/FontFile3`, but only to read a Type1C program's **built-in encoding**. `/Ascent`, `/Descent` and `/FontBBox` tell it whether a font is one of large delimiters, and how far below and above the baseline the box tested for removal reaches where the character does not say. The box search and callers see does not depend on them. See `06-text-system.md §3`.

### Form XObject
A self-contained reusable content unit stored as a **stream** with its own operators, resources, and coordinate space. Invoked with the `Do` operator. Text extraction and search recurse into Form XObjects (applying the Form's `Matrix` to the CTM and preferring the Form's `Resources` over the page's). Redaction is intersection-aware and copy-on-write: each placement whose `/BBox` or text a target meets gets a copy with the targeted text glyphs and vector paint rewritten; other placements keep the original. Nested Forms are handled recursively up to depth 16, with the outer copy drawing the redacted inner copy. Over-depth recursion and intersecting Image XObjects inside Forms fail explicitly. Pages sharing the original remain unaffected. See `06-text-system.md §1` and `09-redaction-pipeline.md §6`.

### Generation number
A 16-bit integer paired with an **object number** to form an **object reference**. Increments when an object is deleted and reused; almost always 0 in modern PDFs.

### Glyph
The visual representation of a character. In this engine, each glyph has a decoded Unicode character, a bounding quad in **normalized page space**, an advance width, and a visibility flag (`Tr=3` means invisible). Represented as **`Glyph`** in `crates/pdf_text`, and exposed to callers as **`GlyphInfo`** through `PdfDocument::page_glyphs`.

### Glyph space
The coordinate system internal to a font, typically in 1/1000 em units. A glyph's local rectangle is expressed in glyph space and is transformed to **text space** by the font size scaling, then to **user space** by the **text matrix**, then to **normalized page space** by the **CTM** and **page transform**.

### Image XObject
A stream containing raster pixel data. Placed on the page by setting the **CTM** before calling `Do`; the image maps to a 1×1 unit square in user space. An image whose page-space footprint is fully covered by targets has its `Do` replaced with `n`; a partial overlap has the targeted pixel region masked inside a copy-on-write copy of the stream, together with any `/SMask` alpha or stencil `/Mask` it carries. When the raster format is outside the supported subset the plan's `unsupportedImageFallback` decides: the default refuses the apply, and `"remove"` falls back to the same whole-invocation removal with a warning. An overlap whose pixel geometry cannot be computed removes the invocation under either policy. See `09-redaction-pipeline.md §6`.

### Incremental update
A revision appended to an existing PDF file without rewriting earlier content. A new xref table and trailer are appended; the trailer's `/Prev` key chains back to the previous xref. This engine reads the full `Prev` chain and flattens it into a single object map; the output is always a single-revision file. See `02-pdf-primer.md §5`.

### Indirect object
A PDF object given a permanent identity through an object number and generation number, allowing other objects to reference it. Written as `N G obj ... endobj`; referenced as `N G R`. See `02-pdf-primer.md §2`.

### MediaBox
A required rectangle (in **user space** points) defining the physical page boundary. A page without a MediaBox is malformed. Standard US Letter: `[0 0 612 792]`. See `02-pdf-primer.md §7`.

### Object number
A positive integer that uniquely identifies an **indirect object** within a file. Together with the **generation number** it forms an **object reference**.

### Object reference
A pair `(object_number, generation)` used to look up an **indirect object** in the **xref table**. Written as `N G R` in PDF syntax. Represented as **`ObjectRef`** in the codebase.

### Object stream
A stream that contains multiple compressed **indirect objects** packed together (PDF 1.5+). The dictionary has `/Type /ObjStm`, `/N` (member count), and `/First` (byte offset of the first member body within the decoded stream). The header region lists `(object_number, relative_offset)` pairs for each member. Streams cannot be stored inside an object stream (nested ObjStm is forbidden by ISO 32000-1 § 7.5.7). The engine materializes each member into the regular object table during parsing.

### Operand
A PDF value (number, name, string, array, or dictionary) that precedes an **operator** in a **content stream**. PDF uses postfix notation: operands come before the operator they apply to.

### Operator
An ASCII keyword in a **content stream** that performs a drawing, state-change, or text-painting action. Examples: `cm`, `Tf`, `Tj`, `S`, `Do`. See `02-pdf-primer.md §8`.

### Page tree
A balanced tree of Pages nodes and Page leaf nodes rooted at the document catalog's `/Pages` entry. Inheritable properties (`MediaBox`, `Resources`, `Rotate`, `CropBox`) flow from ancestors to descendants. The engine flattens this tree into a `Vec<PageInfo>` during document parsing.

### Postfix notation
The operator ordering used by PDF content streams: operands are listed before the operator they apply to. Also called reverse Polish notation.

### q / Q operators
Operators that push and pop the **graphics state** stack. `q` saves a copy; `Q` restores the previous copy. In the text extraction path the engine saves both the **CTM** and the full **text state** on each `q`. See `05-graphics-state.md §5` and `06-text-system.md`.

### Resources dictionary
A dictionary on a page (or inherited from a page tree ancestor) that maps resource names to their objects: fonts (`/Font`), XObjects (`/XObject`), graphics state parameters (`/ExtGState`), and others. Content stream operators refer to resources by name (e.g. `/F1 Tf`).

### Rotate
An integer page entry (0, 90, 180, or 270) specifying the clockwise rotation to apply when displaying the page. The engine applies this rotation inside **`PageBox::normalized_transform()`** so that all output coordinates are in a consistent frame. See `05-graphics-state.md §6`.

### Signature dictionary
The value of a **signature field**'s `/V`: the dictionary holding the signature itself. Its `/ByteRange` names the spans of the file covered, `/Contents` holds the PKCS#7 blob (which carries the signer's certificate chain, and usually a name and an email address), and `/SubFilter` names the format: `adbe.pkcs7.detached` for an ordinary signature, `ETSI.RFC3161` for a document timestamp. It may also carry `/Reference` entries declaring a transform method such as **DocMDP** or `/UR3`. A signature dictionary is never packed into an **object stream**, because its `/ByteRange` has to bracket the literal bytes of its own `/Contents`. See `10-writer.md`.

### Signature field
An interactive form field whose effective `/FT` is `/Sig`, reached from the catalog's `/AcroForm /Fields` and possibly nested under parent fields. `/FT` is inheritable through `/Parent`, so a terminal signature field may carry no `/FT` of its own. The field may be *merged* with its widget annotation into one dictionary or *split* from it through `/Kids`. A field with no `/V` has never been signed and protects nothing. The engine walks these in `crates/pdf_objects/src/signatures.rs`; see `04-object-model.md §6`.

### Simple font (Type1, TrueType)
A font that uses one byte per glyph code. Width data comes from the `Widths` array indexed by `code - FirstChar`, or from the built-in AFM table for a standard 14 font without one. See `06-text-system.md §1`.

### Stream
A PDF object consisting of a dictionary followed by a sequence of bytes (possibly compressed). Streams are used for page content, images, fonts, and the xref table itself. Represented as **`PdfStream`** in the codebase. See `02-pdf-primer.md §3`.

### Text matrix (Tm)
An affine matrix that defines the current text position and orientation within **user space**. Set by the `Tm` operator; advanced horizontally by each glyph's advance width. Distinct from the **line matrix**, which tracks the start of the current line. See `06-text-system.md §2`.

### Text rendering mode (Tr)
An integer graphics state parameter controlling how glyphs are painted: 0 = fill (normal), 1 = stroke, 2 = fill+stroke, 3 = invisible (no pixels drawn). Mode 3 is used for OCR text layers. The engine includes invisible glyphs in redaction but excludes them from search results. See `06-text-system.md §4`.

### Text rise (Ts)
A vertical offset added to the baseline before placing a glyph. Used for superscripts and subscripts. Stored in **`RuntimeTextState`** as `text_rise`.

### Text space
The local coordinate system for glyph placement, defined by the **text matrix** relative to **user space**. A glyph's local rectangle is expressed in text space and transformed to user space by the text matrix.

### TJ operator
A text-showing operator that accepts an array of strings and numeric kern adjustments. Negative numbers shift the text position to the right (reducing spacing); positive numbers add space. The kern compensation logic in redact/erase mode produces TJ arrays from Tj strings. See `09-redaction-pipeline.md §4`.

### Tj operator
A text-showing operator that accepts a single byte string. Each byte is one glyph code for simple fonts; two-byte pairs are CIDs for composite fonts.

### ToUnicode CMap
A CMap stream in a font object that maps glyph codes to Unicode scalar values. Without it, non-ASCII text in composite fonts cannot be decoded. The engine parses `ToUnicode` into a `BTreeMap<u16, String>`. See `02-pdf-primer.md §11`.

### Trailer dictionary
A dictionary at the end of each PDF revision that provides the root entries: `/Root` (document catalog reference), `/Size` (total object count), and optionally `/Prev` (byte offset of previous xref) and `/Encrypt`. The engine reads the trailer to bootstrap document parsing. See `02-pdf-primer.md §1`.

### User space
The coordinate system in which a page's content stream is written. Origin is conventionally at the bottom-left; y increases upward. All drawing operators express coordinates in user space. Units are points (1 point = 1/72 inch). See `05-graphics-state.md §1`.

### Width units
Glyph advance width expressed in 1/1000 em (text units). Looked up from the font's `Widths` array or the AFM table of the standard 14 fonts (simple fonts), or `DW`/`W` entries (composite fonts). Used to advance the **text matrix** after each glyph and to compute kern compensation during redaction.

### XObject
A self-contained reusable content unit referenced by name and invoked with the `Do` operator. Two subtypes are relevant: **Image XObject** (raster pixels) and **Form XObject** (arbitrary operators). See `02-pdf-primer.md §13`.

### Xref stream
A compressed **stream** object (`/Type /XRef`) that replaces the plain-text **xref table** in PDF 1.5+. Entries are fixed-width binary rows of `(type, field2, field3)` whose widths come from the stream dictionary's `/W` array. Type 0 is a free entry, type 1 is an uncompressed object (field2 = byte offset, field3 = generation), and type 2 is a compressed object (field2 = the object number of the enclosing **object stream**, field3 = zero-based index within that stream). The engine parses xref streams and treats them interchangeably with classic xref sections; `Prev` and `XRefStm` links are followed identically in both directions.

### Xref table (cross-reference table)
A fixed-width table near the end of a PDF revision that maps **object numbers** to their byte offsets in the file. Allows O(1) random access to any object. Each entry is 20 bytes: `OOOOOOOOOO GGGGG N\r\n`. See `02-pdf-primer.md §4`.

---

## Engine Concepts

### 80%/12% heuristic
The approximation used for glyph bounding box height when no font metric data is parsed: the box spans 80% of the font size, starting 12% below the baseline. Keeps bounding boxes clear of adjacent lines for normal body text without requiring font file parsing. See `06-text-system.md §7`.

### Allow invalidating signatures
The plan option (`allowInvalidatingSignatures` / `allow_invalidating_signatures`) that turns the **signature gate** from a refusal into a removal. Default false. It does not preserve anything: a full-save rewrite destroys every signature either way, so the only choice is between refusing and removing. It does not reach an unsigned `/FT /Sig` field or a `Placeholder`, because neither protects anything, and it does not get an XFA document with a signature past the gate. Setting it on an unsigned document is a no-op rather than an error. See `09-redaction-pipeline.md §2`.

### Apply pipeline
The sequence of operations performed by `apply_redactions` to produce a redacted PDF from a parsed document and a **normalized redaction plan**. Phases: read-only gates (overlay labels, the **signature gate**, the image pre-flight, optional content), then global mutations (the signature strip, metadata, attachments), then per-page processing (glyph removal, vector neutralization, image neutralization, annotation removal, overlay generation). All of it happens on a copy of the document that takes the original's place at the end, so an apply that fails changes nothing. See `09-redaction-pipeline.md`.

### Byte offset (vs. char offset)
The engine stores `byte_start`/`byte_end` on `TextItem` as byte offsets into the UTF-8 visual-order page text, not as character counts, and the search index indexes its position map by UTF-8 byte of the normalized text for the same reason. This is necessary because Rust string indexing is byte-based. Using character offsets caused a real bug (commit `fc85fcf`) where matches on non-ASCII text pointed to the wrong glyphs.

### Conservative annotation removal
The policy of removing annotations that lack a `/Rect` entry (except Link annotations) regardless of whether they intersect a redaction target. Applied because annotations without geometry may still carry sensitive metadata. See `09-redaction-pipeline.md §9` and `12-security-model.md §4`.

### Content-stream order
The order a page's operators appear in the content stream, and therefore the order glyphs are drawn and `TextItem`s are produced. For many producers it is neither reading order nor spaced into words: a layout engine that positions every word itself emits no space glyphs at all. Retained on `ExtractedPageText` as `content_order_text` and reachable through `ExtractOptions { order: TextOrder::ContentStream }`. Never a substitute for **visual reading order**.

### Cycle detection
A guard applied in page tree traversal, `Prev` chain following, and reachable-reference collection to prevent infinite loops caused by malformed or adversarial PDFs with circular object references.

### Deferred removal
The technique of collecting object references to be deleted (old content streams, neutralized image XObjects) during per-page processing and executing the actual removal in a single post-loop pass. Required because PDF objects are shared by reference; removing a shared XObject during one page's processing would corrupt references from other pages. See `09-redaction-pipeline.md §7`.

### Displaced original
Any object an apply took away from a page: an Image XObject dropped or masked, a rewritten Form XObject (outer or nested), the page's old content stream, a removed annotation. After the page loop, everything the document no longer reaches is dropped, and references to a displaced original that no page draws are removed. One that a page still draws is kept and reported as a warning instead. See `09-redaction-pipeline.md §7`.

### Erase mode
A **redaction mode** in which targeted glyphs are removed with kern compensation so surrounding text does not shift, but no colored overlay is painted. The visual result is blank space where the text was. Compare **Redact mode** and **Strip mode**.

### Fail-explicit philosophy
The engine's rule that unsupported PDF features must return `PdfError::Unsupported` or `PdfError::UnsupportedOption` rather than silently degrading. Silent degradation in a redaction context is a security defect: unredacted content may pass through without any error signal. See `12-security-model.md §5`.

### Final CTM
The transformation left active at the end of a rewritten page content stream. The engine no longer simulates it: the rewritten operations are balanced and wrapped in a `q` / `Q` pair, so the graphics state is back to the page's initial CTM by the time the **overlay stream** bytes run, and `overlay_stream_bytes` is called with the identity matrix. See `09-redaction-pipeline.md §8`.

### Glyph advance
The horizontal distance by which the **text matrix** advances after a glyph is placed. Computed as `(width_units / 1000) * font_size + character_spacing [+ word_spacing if space] * (horizontal_scaling / 100)`. See `06-text-system.md §3`.

### Glyph quad
A four-point polygon in **normalized page space** representing the bounding parallelogram of a single glyph. Produced by transforming the glyph's local rectangle through the full transform chain. Stored in **`Glyph`** and used for intersection testing and overlay generation.

### Graphics state stack
A LIFO stack of **graphics state** snapshots managed by `q` and `Q` operators. In `pdf_text`, both the **CTM** and the **text state** are pushed; in `pdf_redact`, only the CTM is pushed. Implemented as `Vec` to guarantee LIFO order.

### Kern compensation
The technique of converting the string of `Tj`, `'` or `"` to a `TJ` array when glyphs are removed, inserting negative kern adjustments equal to the removed glyphs' advance widths and the character and word spacing after them. Preserves horizontal text positioning so that surrounding text does not shift after removal. See `09-redaction-pipeline.md §4`.

### Normalized page space
The engine's canonical coordinate space for all glyph quads, match rectangles, and redaction targets. Origin is at the corner of the **CropBox**; page rotation is already applied; all coordinates are non-negative. Produced by applying the **page transform** to user-space coordinates. See `05-graphics-state.md §1`.

### Normalized redaction plan
The validated, page-space representation of a **redaction plan** after `normalize_plan` has processed it. All targets are expressed as **`NormalizedPageTarget`** structs with quads in **normalized page space** and pre-computed bounding rectangles. Represented as **`NormalizedRedactionPlan`**.

### Operator whitelist
A fixed set of PDF content stream operators that the engine recognizes on pages undergoing redaction. Any operator not in the whitelist causes a hard error rather than silent pass-through. This prevents unknown operators from carrying redactable content that escapes the pipeline undetected. See `09-redaction-pipeline.md §3` and `12-security-model.md §4`.

### Overlay label
The placeholder text stamped inside one concrete target quad in **Redact mode**, taken from the target's own `label` or, when it has none, from the plan-level `overlay_text`. Painted with a shared Type1 Helvetica registered under `_ORP_Overlay`, so label text must encode to `WinAnsiEncoding`. Sized by `fit_label_size` from exact advances and AFM-derived vertical metrics, oriented on the selected quad's axes, and clipped to that quad, with the full string always present in the text layer. Quad groups use their largest usable parallelogram member rather than their union bounds. See `09-redaction-pipeline.md §8a`.

### Overlay stream
The bytes appended after a page's rewritten content stream in **Redact mode**, inside the same content stream object rather than a separate one. Contains the path and `f` commands that paint a filled quadrilateral over each target, plus the optional **overlay label** for each. Geometry and text remain in **normalized page space**; one composed inverse page/final-CTM matrix maps the entire overlay coordinate system back to PDF user space. The `q` / `Q` wrap around the rewritten page operations guarantees the surrounding graphics state is the page's initial one. See `09-redaction-pipeline.md §8`.

### Page space
Shorthand for **normalized page space** when used in prose. Coordinates in this space represent positions in the visible area of the page, with the origin at the lower-left corner of the CropBox and rotation already applied.

### Page transform
The matrix produced by **`PageBox::normalized_transform()`** that converts from PDF **user space** to **normalized page space**. Accounts for the CropBox offset and the `/Rotate` value. All geometry passing through the text extraction and redaction pipelines is ultimately expressed in this space. See `05-graphics-state.md §6`.

### Pre-multiplication
The matrix multiplication order required for the `cm` operator: `CTM' = M_new * CTM_old`. In code: `ctm = matrix.multiply(ctm)`. The opposite order (post-multiplication) produces incorrect coordinates for nested `cm` sequences. See `05-graphics-state.md §4`.

### Redact mode
The default **redaction mode**. Targeted glyphs are removed with **kern compensation** so surrounding text does not shift, and a colored **overlay stream** is appended to paint a filled rectangle over each target. The visual result is a solid colored bar with no text visible or selectable beneath it.

### Redaction mode
One of three choices controlling how text glyphs are removed: **Strip**, **Redact** (default), or **Erase**. The mode is set in the **redaction plan** and stored in the **normalized redaction plan**. See `crates/pdf_targets/src/targets.rs`.

### Redaction plan
The caller-supplied JSON-serializable input that specifies targets, mode, fill color, and optional global operations (strip metadata, strip attachments, sanitize hidden OCGs, **unsupported image fallback**, **allow invalidating signatures**). Validated and converted to a **normalized redaction plan** by `normalize_plan`. Represented as **`RedactionPlan`**.

### Unsupported image fallback
The plan option (`unsupportedImageFallback` / `unsupported_image_fallback`) deciding what happens when a target partially overlaps an image whose format the mask path cannot rewrite. `Error` is the default and refuses the apply, backed by a read-only dict-level pre-flight that runs before any page is modified; `Remove` drops each such invocation and records a warning. It governs the codec question only: a full cover reads no samples, and a partial overlap whose pixel geometry could not be computed has no format to opt into, so both remove regardless. See `09-redaction-pipeline.md §2`.

### Row-vector convention
The mathematical convention chosen to match the PDF specification directly: points are represented as row vectors `[x, y, 1]` and transformed by right-multiplying by the matrix. Applied consistently in **`Matrix::transform_point`** and all matrix composition in the engine. See `05-graphics-state.md §3`.

### Search index
A per-page view built over **`ExtractedPageText`** that supports whitespace-normalizing search. It borrows the page's stored display arrays rather than rebuilding them, and maintains a mapping from byte positions in the normalized text back to glyph indices so that a match can be converted to a set of page-space quads.

One is built for each way the page can be read, at most three for a literal search and seven for a regex (see **readings** in `07-search-geometry.md §3`). Those of a literal search are **lowercased** with `char::to_lowercase`. Those of a regex are **case-preserving**, because a pattern spells its own case and `[A-Z]` against a folded haystack would match nothing without saying so. Ligatures, separate accents, quotes and dashes are folded, diacritics are not, so "é" does not match "e". Offsets are not interchangeable between indexes, since folding can change a character's byte length.

All apply a **join mask** and the same whitespace collapsing before emitting anything. See `07-search-geometry.md §3`.

### Join mask
The per-display-character flags the search index computes before emitting text, marking positions that are line-break artefacts rather than page content. Three rules: a soft hyphen (U+00AD) is always skipped, along with a line break following it; a `-` between two alphabetic characters and a line break is *joined*, dropping both the dash and the break so `Over-` / `flow` indexes as `overflow`; and a `-` preceded by whitespace and followed by a line break is *elided*, dropping only the dash so `Cantabile -` / `Andante` indexes as two words. Another reading keeps the dash. Masked characters are absent from the normalized text and from `TextMatch::text` but still sit inside the display span a match covers, so their glyphs still carry the match geometry. The mask exists only in the search index; extraction keeps every mark the page prints. Defined as `build_join_mask` in `crates/pdf_text/src/search.rs`. See `07-search-geometry.md §3`.

### `SearchOptions`
Caller-facing knobs for one search call, accepted by both `search_page_text_with_options` and `search_page_regex`. One field: `word_boundary`, which keeps a match only where the characters immediately around it are not alphanumeric, so `eta` stops matching inside `Beta`. Each side is tested only when the matched text's own edge on that side is alphanumeric, so a query that already ends in punctuation carries its own separator. Defined over `char::is_alphanumeric` and therefore deliberately different from the regex crate's `\b`, which counts `_` as a word character. Meaningless for unspaced scripts: CJK ideographs are alphanumeric, so the option yields zero matches there. Serialized in camelCase, so the wire name is `wordBoundary`. Defined in `crates/pdf_text/src/text.rs`.

### Signature gate
The read-only refusal that runs before any mutation in `apply_redactions`: `scan_signatures` walks the field tree once, `reject_signed_document` fails with `PdfError::Unsupported` when the scan found at least one signed structure and the plan did not set **allow invalidating signatures**, and `reject_signed_xfa_document` fails whatever the plan says. It fires on the *presence* of a signature, never on whether a target overlaps its appearance: an invisible widget and a fieldless `/Perms` signature are no less signed for being ungeometrable. See `09-redaction-pipeline.md §2`.

### Strip mode
A **redaction mode** in which targeted glyph bytes are physically removed from the content stream with no kern compensation and no overlay. Surrounding text shifts left to fill the gap. Use only when layout preservation is not required.

### Text state
The collection of text-rendering parameters that persist across text objects: font, font size, character spacing, word spacing, horizontal scaling, leading, text rise, and text rendering mode. Part of the graphics state; saved and restored by `q`/`Q`. Represented as **`RuntimeTextState`** in `pdf_text`. See `06-text-system.md §2`.

### Vector neutralization
Cutting the area of the targets out of the paths that paint there. A path outside every target is written back untouched, one inside goes completely, and of any other the part outside stays. The engine follows the graphics state through the content stream to know where a path is and how wide its strokes are. See `09-redaction-pipeline.md §5`.

### Visual reading order
The order extracted glyphs are assembled in so that they form the sequence a human would read: clustered into lines along each glyph's own baseline direction, ordered down the page in one common frame, with word breaks inferred from inter-glyph gaps. It is the default extraction order and the order the search index operates on, and it is computed once per page at assembly rather than separately by each consumer. Contrast **content-stream order**, the order the operators draw in, which `TextOrder::ContentStream` still exposes for debugging. See `06-text-system.md §5` and `07-search-geometry.md`.

### Word-gap threshold
The rule that inserts a synthetic space between two glyphs on the same visual line: the along-baseline gap between them must exceed `min(previous_height, glyph_height).max(1.0) × WORD_GAP_HEIGHT_RATIO`, with the ratio currently `0.12`. Derived from glyph height rather than from the font's space advance, because the producers this rule exists for emit no space glyph whose width could be measured. See `13-limitations.md`.

---

## Rust Types

### `ApplyReport`
A summary of the operations performed by one successful call to `apply_redactions`. Fields: `pages_touched`, `text_glyphs_removed`, `path_paints_removed`, `image_draws_removed`, `image_draws_masked`, `image_draws_removed_unsupported`, `annotations_removed`, `form_xobjects_rewritten`, `overlay_labels_applied`, `overlay_labels_clipped`, `signatures_removed`, `targets`, `warnings`. `path_paints_removed` counts painted paths that lost all or part of their paint. The three page-level image counters are disjoint: full-coverage removals, partial overlaps masked pixel-wise, and partial overlaps that could not be masked and were dropped whole. The third has two sources, and only the codec one is governed by the **unsupported image fallback**; under its `Error` default there is no report at all, because the apply returns. Intersecting images inside Forms fail the apply instead of producing a report. `signatures_removed` is a `Vec<`**`RemovedSignature`**`>` rather than a counter, and is disjoint from `annotations_removed` by construction: the strip runs before the per-page loop, so the annotation sweep never sees a signature widget. Defined in `crates/pdf_redact/src/redact.rs`.

### `TargetReport`

One entry of `ApplyReport.targets`: what one target of the plan removed, with the removed text itself. For a caller to compare with its own viewer, never to log. See `09-redaction-pipeline.md`.

### `Color`
An RGB triple (`r: u8, g: u8, b: u8`) used for the fill color of the **overlay stream**. `Color::BLACK` is the default redaction color. Defined in `crates/pdf_graphics/src/geometry.rs`.

### `DocumentCatalog`
A pair of `ObjectRef` values — the catalog object and the pages tree root — extracted during document parsing. Stored inside **`ParsedDocument`**. Defined in `crates/pdf_objects/src/document.rs`.

### `DocumentSignatures`
The public, stable projection of a **`SignatureScan`**, returned by `PdfDocument::signatures` and by `getSignatures`. Fields: `signed_count`, `unsigned_field_count`, `fields` (a `Vec<`**`SignatureField`**`>`), `sig_flags`, `has_perms_doc_mdp`, `has_perms_ur3`, `has_dss`, `has_xfa`. Computed on demand and never cached, because `apply_redactions` can remove signatures and a cached answer would go stale exactly as the text cache would. `sig_flags` is evidence only and never the reason a document is refused. Serialized in camelCase. Defined in `crates/open_redact_pdf/src/api.rs`.

### `ExtractOptions`
The caller-facing knobs for a single extraction call. One field today, `order: TextOrder`, defaulting to `TextOrder::Visual`. Serialized in camelCase. Defined in `crates/pdf_text/src/text.rs`, re-exported from the facade crate.

### `ExtractedPageText`
The output of one page's text extraction pass. Contains `text` (the page in **visual reading order**), `content_order_text` (the same glyphs in **content-stream order**), a `Vec<TextItem>`, a `Vec<Glyph>`, and the two parallel display arrays the visual pass produced: `display_chars` and `display_to_glyph`. The engine only ever builds one through the private `assemble` constructor, which derives the display arrays, the text, and the item byte ranges in a single pass so they cannot drift apart. The fields are public for reading. Consumed by the search subsystem and by `collect_glyph_removals` in the redaction pipeline. Defined in `crates/pdf_text/src/text.rs`.

### `Glyph`
A single decoded glyph with its Unicode character, bounding `Rect`, bounding `Quad` in normalized page space, `operation_index`, `GlyphLocation`, visibility flag (`visible`), `width_units`, and `source_form` (set when the glyph came from inside a Form XObject, in which case the location fields index that Form's content stream and not the page's). Internal to the engine; the public projection of it is **`GlyphInfo`**. Defined in `crates/pdf_text/src/text.rs`.

### `GlyphInfo`
The public, stable projection of a **`Glyph`**, returned by `PdfDocument::page_glyphs` in content-stream draw order. Fields: `text`, `bbox`, `quad`, `visible`, `width_units`. It deliberately omits the content-stream coordinates (`operation_index`, `GlyphLocation`, `source_form`) that the redaction rewriter needs, because those are implementation detail that must stay free to change. Serialized in camelCase, so `width_units` crosses the wasm boundary as `widthUnits`. Defined in `crates/open_redact_pdf/src/api.rs`.

### `GlyphLocation`
An enum describing where within the content stream a glyph's bytes are located: `Direct` (inside a `Tj` string operand) or `Array` (inside a `TJ` array element). Used by the redaction path to find and remove specific bytes. Defined in `crates/pdf_text/src/text.rs`.

### `GraphicsState`
A minimal graphics state snapshot used by the content stream interpreter in `pdf_content`. Tracks the **CTM** and stroke width. Distinct from `RuntimeTextState`, which tracks the full text state. Defined in `crates/pdf_content/src/content.rs`.

### `Matrix`
A 3×3 affine matrix in six-element row-major form `[a, b, c, d, e, f]`. Used for every coordinate transform in the engine: CTM, text matrix, page transform. Key methods: `multiply`, `transform_point`, `inverse`, `identity`, `translate`, `scale`, `rotate_degrees`. Defined in `crates/pdf_graphics/src/geometry.rs`. See `05-graphics-state.md §2`.

### `NormalizedPageTarget`
A validated, page-space redaction target for a single page. Contains `page_index`, a `Vec<Quad>` of page-space quads, a pre-computed bounding `Rect`, the optional **overlay label**, and `plan_index` (the target's position in the caller's original `targets` vector, carried so per-target outcomes such as a clipped label can be reported against the input). Used by all intersection tests in the apply pipeline. Defined in `crates/pdf_targets/src/targets.rs`.

### `NormalizedRedactionPlan`
The validated, engine-ready form of a **`RedactionPlan`**. Contains a `Vec<NormalizedPageTarget>`, resolved **`RedactionMode`**, `Color`, and boolean flags for annotation removal, metadata stripping, attachment stripping, hidden-OCG sanitization, and signature invalidation, each resolved from its `Option` with an explicit default. Defined in `crates/pdf_targets/src/targets.rs`.

### `ObjectRef`
A pair `(object_number: u32, generation: u16)` that uniquely identifies an **indirect object**. Used as the key type in `PdfFile::objects`. Defined in `crates/pdf_objects/src/types.rs`.

### `Operation`
A single parsed content stream instruction: an `operator: String` and a `Vec<PdfValue>` of operands. The engine operates on `Vec<Operation>` slices throughout the redaction pipeline. Defined in `crates/pdf_content/src/content.rs`.

### `OverlayLabelClip`
One entry of `ApplyReport.overlay_labels_clipped`: `page_index` plus `target_index`, where `target_index` is the target's position in the caller's original `targets` vector (its `NormalizedPageTarget::plan_index`), not its position within the page. It means the label's actual Helvetica ink did not fit its selected concrete quad at the 4pt floor and was visually clipped. Defined in `crates/pdf_redact/src/redact.rs`.

### `PageBox`
The geometric description of one page: `media_box: Rect`, `crop_box: Rect`, and `rotate: i32`. Provides `normalized_transform()` to produce the **page transform** matrix and `size()` to compute the visible page dimensions. Defined in `crates/pdf_graphics/src/geometry.rs`.

### `PageInfo`
A flattened, inheritance-resolved description of one page: `page_ref`, `resources`, `page_box`, `content_refs`, and `annotation_refs`. Built by `collect_pages` during document parsing. Defined in `crates/pdf_objects/src/document.rs`.

### `PageSearchIndex`
An internal struct built per page by the search subsystem. Stores normalized text, a mapping from normalized positions to display positions (indexed by UTF-8 byte), and the **join mask** it was built under. See **Search index**. Not part of the public API. Defined in `crates/pdf_text/src/search.rs`.

### `ParsedDocument`
The top-level result of parsing a PDF file: a `PdfFile`, a `DocumentCatalog`, and a `Vec<PageInfo>`. The engine's entry-point types accept or return this. Defined in `crates/pdf_objects/src/document.rs`.

### `ParsedPageContent`
The result of decoding and tokenizing one page's content stream(s): raw bytes and a `Vec<Operation>`. Produced by `parse_page_contents`. Defined in `crates/pdf_content/src/content.rs`.

### `PaintOperator`
An enum of path-painting operators: `Stroke`, `Fill`, `FillEvenOdd`, `StrokeFill`, `StrokeFillEvenOdd`, `CloseStroke`, `CloseFill`, `CloseFillEvenOdd`, `NoPaint`. `CloseFill` and `CloseFillEvenOdd` stand for `b` and `b*`, which also stroke. Vector neutralization reads the operators themselves and does not use it. Defined in `crates/pdf_content/src/content.rs`.

### `PathSegment`
An enum of path construction commands: `MoveTo`, `LineTo`, `CurveTo`, `Rect`, `ClosePath`. Vector neutralization has a segment type of its own, in `crates/pdf_redact/src/vector/cut.rs`. Defined in `crates/pdf_content/src/content.rs`.

### `PdfDictionary`
A type alias for `BTreeMap<String, PdfValue>`. Keys are PDF names without the leading `/`, as `decode_name` returns them. Deterministic key ordering (from `BTreeMap`) is important for reproducible serialization. Defined in `crates/pdf_objects/src/types.rs`.

### `PdfError`
The engine's unified error enum. Variants: `Parse` (malformed input), `Corrupt` (structurally invalid PDF), `Unsupported` (valid PDF but out of scope), `UnsupportedOption` (unsupported plan option), `InvalidPageIndex`, `MissingObject`. Defined in `crates/pdf_objects/src/error.rs`.

### `PdfFile`
The raw, flattened in-memory representation of a parsed PDF. Contains `version: String`, `objects: BTreeMap<ObjectRef, PdfObject>`, `trailer: PdfDictionary`, and `max_object_number: u32`. All incremental update chains have been resolved; the newest definition of each object wins. Defined in `crates/pdf_objects/src/types.rs`.

### `PdfObject`
An enum with two variants: `Value(PdfValue)` for ordinary objects and `Stream(PdfStream)` for stream objects. The value stored in `PdfFile::objects` for each `ObjectRef`. Defined in `crates/pdf_objects/src/types.rs`.

### `PdfStream`
A stream object: `dict: PdfDictionary` (the stream dictionary) and `data: Vec<u8>` (the raw, still-encoded bytes as read from the file). Decoding (e.g., FlateDecode inflation) happens on demand via `decode_stream`. Defined in `crates/pdf_objects/src/types.rs`.

### `PdfString`
A wrapper around `Vec<u8>` representing a PDF literal or hex string. Byte-oriented because PDF strings are not required to be UTF-8. Provides `to_lossy_string()` for display purposes. Defined in `crates/pdf_objects/src/types.rs`.

### `PdfValue`
The enum of all non-stream PDF value types: `Null`, `Bool`, `Integer`, `Number`, `Name`, `String`, `Array`, `Dictionary`, `Reference`. Used everywhere the engine works with PDF objects and content stream operands. Defined in `crates/pdf_objects/src/types.rs`.

### `Point`
A 2D coordinate `(x: f64, y: f64)` in whatever space the context implies (user space, page space, etc.). Used as the element type of `Quad` and the argument type of `Matrix::transform_point`. Defined in `crates/pdf_graphics/src/geometry.rs`.

### `Quad`
A four-point polygon `[Point; 4]` representing the parallelogram bounding box of a glyph or redaction target in normalized page space. Intersection is tested on the quad itself, with the separating axis theorem. Defined in `crates/pdf_graphics/src/geometry.rs`.

### `Rect`
An axis-aligned rectangle `(x: f64, y: f64, width: f64, height: f64)`. The `x`,`y` fields are the bottom-left corner in whatever coordinate space the context implies. Provides `normalize()` (flip negative dimensions), `intersects()`, `union()`, and `to_quad()`. Defined in `crates/pdf_graphics/src/geometry.rs`.

### `RedactionMode`
An enum with three variants: `Strip`, `Redact` (default), `Erase`. Controls how text glyphs are removed and whether an overlay is drawn. Defined in `crates/pdf_targets/src/targets.rs`.

### `RedactionPlan`
The caller-supplied redaction request. Carries a `Vec<RedactionTarget>`, optional `RedactionMode`, optional `FillColor`, and optional boolean flags. Validated by `normalize_plan` into a **`NormalizedRedactionPlan`**. Defined in `crates/pdf_targets/src/targets.rs`.

### `RedactionTarget`
An enum of caller-supplied target shapes: `Rect` (axis-aligned rectangle), `Quad` (arbitrary four-point polygon), `QuadGroup` (multiple quads on one page). All coordinates are in **normalized page space**. Defined in `crates/pdf_targets/src/targets.rs`.

### `RemovedSignature`
One entry of `ApplyReport.signatures_removed`: `field_name` (the fully-qualified `/T` chain, `None` for an unnamed field and for a `/Perms` signature that has no field at all), `kind`, `sub_filter`, and `widgets_removed`. Listed rather than counted, following **`OverlayLabelClip`**, because a bare string or a bare number could not distinguish a destroyed certification from an approval, nor an unnamed field from a fieldless one. There is no companion counter: `.len()` is the count. Every entry is a structure verified absent from `file.objects`, not merely unlinked. `Placeholder` and `Unsigned` never appear, because neither is stripped. Serialized snake_case, matching its snake_case `ApplyReport` container. Defined in `crates/pdf_redact/src/redact.rs`.

### `RuntimeTextState`
The full text state tracked during content stream interpretation in `pdf_text`. Extends the minimal `TextState` with `font: Option<String>` and `text_render_mode: i64`. Saved and restored on each `q`/`Q`. See `06-text-system.md §2`.

### `SignatureEntry`
The internal record for one signature-bearing structure, produced by `scan_signatures`. Carries the object references the strip pass needs (`field_ref`, `parent_ref`, `value_ref`, `widget_refs`) alongside the descriptive fields the facade projects (`name`, `kind`, `signed`, `sub_filter`, `doc_mdp_permissions`, `page_index`, `bbox`). `field_ref` is `None` for a signature reached only through the catalog's `/Perms`; `bbox` is in **normalized page space** and is `Some` only when `page_index` is. Defined in `crates/pdf_objects/src/signatures.rs`.

### `SignatureField`
The public, stable projection of a **`SignatureEntry`**, one element of `DocumentSignatures.fields`. Fields: `name`, `signed`, `kind`, `sub_filter`, `doc_mdp_permissions`, `page_index`, `bbox`. It deliberately omits every object reference, which is engine detail the strip pass needs and a caller cannot act on. Serialized in camelCase. Defined in `crates/open_redact_pdf/src/api.rs`.

### `SignatureKind`
What a detected signature structure is: `Approval` (an ordinary signature), `Certification` (the one `/DocMDP` signature that declares which later changes are permitted), `DocTimeStamp` (an RFC 3161 document timestamp, often with no widget at all), `UsageRights` (a `/Perms /UR3` entry enabling Reader features), `Placeholder` (a `/V` whose `/ByteRange` and `/Contents` are a signing-in-progress reservation, so nothing is protected), and `Unsigned` (a `/FT /Sig` field carrying no `/V`). The last two are reported and never refused or stripped: there is nothing about them to invalidate. Serialized in camelCase, so the wire values are `"approval"`, `"certification"`, `"docTimeStamp"`, `"usageRights"`, `"placeholder"`, `"unsigned"`. Defined in `crates/pdf_objects/src/signatures.rs` and re-exported from the facade.

### `SignatureScan`
The whole result of one read-only pass over a document's signature structures: `entries` (a `Vec<`**`SignatureEntry`**`>`), `acroform_ref`, `sig_flags`, `has_xfa`, `perms_doc_mdp`, `perms_ur3`, and `dss_ref`, with `signed_count()`, `unsigned_field_count()`, and `is_signed()` on top. Produced once per apply by `scan_signatures` and consumed by both the refusal gate and the strip pass, so the field-tree walk happens exactly once. Defined in `crates/pdf_objects/src/signatures.rs`.

### `TextItem`
The output of a single text-showing operation. Fields: `text` (coalesced Unicode string), `bbox` (bounding rect in page space), `quad`, `byte_start`, and `byte_end` (byte offsets into the **visual reading order** page text, resolved at page assembly). Items stay in **content-stream order**; only their offsets carry the visual order, and because visual ordering can move a run's glyphs apart, a range is the smallest span containing the item's characters and may be wider than the item's own `text`. Defined in `crates/pdf_text/src/text.rs`.

### `TextOrder`
Which of the two orders an extraction call reports: `Visual` (the default, and what `extract_text` returns) or `ContentStream`. Selects `PageText::text` only; the items and their offsets are identical either way. Serialized in camelCase, so the wire values are `"visual"` and `"contentStream"`. Defined in `crates/pdf_text/src/text.rs`.

### `TextMatch`
A search result. Fields: `text`, `page_index`, and `quads` (a `Vec<Quad>` covering the matched glyphs in page space). One quad per run of matched glyphs on a visual line, tight in that line's own writing direction and so rotated when the line is, with a run split where the along-baseline gap is wide enough to be a column gap. Quads are emitted in reading order: display-line order across lines, along-baseline order within one.

`text` is a normalized reading rather than a slice of `PageText::text`: it is in the page's own case, but the characters the **join mask** skipped are dropped, whitespace runs are collapsed to one space, and the result is trimmed. So a caller reads back `Overflow` and `Cantabile Andante` where the page prints `Over-` / `flow` and `Cantabile -` / `Andante`. It never carries a newline. A match that is entirely whitespace has an empty `text` and real quads.

Returned by `search_page_text`, `search_page_text_with_options`, and `search_page_regex`, all three identically. Defined in `crates/pdf_text/src/search.rs`.

### `XrefEntry`
A parsed entry from the **xref table**: `offset: usize`, `generation: u16`, `in_use: bool`. Defined in `crates/pdf_objects/src/types.rs`.
