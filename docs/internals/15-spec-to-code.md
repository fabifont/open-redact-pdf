# PDF Spec Concepts Mapped to Code

This page is a quick-reference index mapping PDF specification concepts to their implementation locations in this repository. Use it when reading the spec alongside the source, or when tracing a bug back to the relevant code.

Spec references use ISO 32000-1:2008 section numbers.

---

## Concept Map

| PDF Concept | Spec Reference | Repository Location | Key Types / Functions |
|---|---|---|---|
| File structure | ISO 32000 7.5 | `crates/pdf_objects/src/parser.rs` | `parse_pdf`, `parse_header`, `find_startxref` |
| Cross-reference table | ISO 32000 7.5.4 | `crates/pdf_objects/src/parser.rs` | `parse_xref_table`, `parse_xref_section`, `XrefEntry` |
| Incremental updates | ISO 32000 7.5.6 | `crates/pdf_objects/src/parser.rs` | `parse_xref_table` (Prev chain loop) |
| Indirect objects | ISO 32000 7.3.10 | `crates/pdf_objects/src/types.rs` | `ObjectRef`, `PdfObject`, `PdfFile::get_object` |
| Object types | ISO 32000 7.3 | `crates/pdf_objects/src/types.rs` | `PdfValue` enum |
| Stream objects | ISO 32000 7.3.8 | `crates/pdf_objects/src/types.rs`, `stream.rs` | `PdfStream`, `decode_stream` |
| FlateDecode | ISO 32000 7.4.4 | `crates/pdf_objects/src/stream.rs` | `decode_stream` (inflate) |
| Document catalog | ISO 32000 7.7.2 | `crates/pdf_objects/src/document.rs` | `DocumentCatalog`, `build_document` |
| Page tree | ISO 32000 7.7.3 | `crates/pdf_objects/src/document.rs` | `collect_pages`, `PageInfo` |
| Page objects | ISO 32000 7.7.3.3 | `crates/pdf_objects/src/document.rs` | `PageInfo { page_ref, resources, page_box, content_refs }` |
| MediaBox / CropBox / UserUnit | ISO 32000 7.7.3.3, 14.11.2 | `crates/pdf_graphics/src/geometry.rs` | `PageBox { media_box, crop_box, rotate, user_unit }`, `PageBox::visible_area` |
| Coordinate systems | ISO 32000 8.3 | `crates/pdf_graphics/src/geometry.rs` | `Matrix`, `transform_point`, `PageBox::normalized_transform` |
| CTM | ISO 32000 8.3.4 | `crates/pdf_text/src/interpret.rs`, `crates/pdf_redact/src/vector.rs`, `images.rs`, `forms.rs` | `ctm` variable, `cm` operator handler |
| cm operator | ISO 32000 8.4.4 | `crates/pdf_text/src/interpret.rs` | `cm` handler: `ctm = matrix.multiply(ctm)` |
| Graphics state stack | ISO 32000 8.4.2 | `crates/pdf_graphics/src/state_stack.rs`, `crates/pdf_text/src/interpret.rs` | `StateStack`, `q`/`Q` handlers, `ctm_stack` |
| Content streams | ISO 32000 7.8.2 | `crates/pdf_content/src/content.rs` | `parse_content_stream`, `Operation` |
| Text state | ISO 32000 9.3 | `crates/pdf_text/src/interpret.rs` | `RuntimeTextState` |
| Text-showing operators | ISO 32000 9.4.3 | `crates/pdf_text/src/interpret.rs` | `show_text` function |
| BT/ET | ISO 32000 9.4.1 | `crates/pdf_text/src/interpret.rs` | `BT` handler (resets matrices only) |
| Text matrix (Tm) | ISO 32000 9.4.2 | `crates/pdf_text/src/interpret.rs` | `text_state.text_matrix` |
| Text rendering mode | ISO 32000 9.3.6 | `crates/pdf_text/src/interpret.rs` | `text_state.text_render_mode`, `visible` flag |
| Glyph positioning | ISO 32000 9.4.4 | `crates/pdf_text/src/interpret.rs` | `show_text` advance computation |
| TJ operator | ISO 32000 9.4.3 | `crates/pdf_text/src/interpret.rs`, `crates/pdf_redact/src/text_ops.rs` | `TJ` handler, `rewrite_text_operations` |
| Simple fonts | ISO 32000 9.6 | `crates/pdf_text/src/font/mod.rs` | `SimpleFont`, `load_single_font` |
| Standard 14 font widths | ISO 32000 9.6.2.2 | `crates/pdf_text/src/font/std14.rs` | `StandardFont` |
| Glyph widths, `/MissingWidth` | ISO 32000 9.2.4, 9.8.1 | `crates/pdf_text/src/font/mod.rs` | `simple_widths` |
| Type0 fonts | ISO 32000 9.7 | `crates/pdf_text/src/font/mod.rs` | `CompositeFont`, `load_composite_font` |
| Built-in font encoding | ISO 32000 9.6.6.2 | `crates/pdf_text/src/cff_encoding.rs` | `parse_builtin_encoding`, `apply_builtin_encoding` |
| Embedded CMaps | ISO 32000 9.7.5.3, 9.7.6.2 | `crates/pdf_text/src/font/cmap.rs` | `CodeMap`, `read_encoding_cmap` |
| ToUnicode | ISO 32000 9.10.3 | `crates/pdf_text/src/font/cmap.rs` | `parse_to_unicode_cmap` |
| CID widths | ISO 32000 9.7.4.3 | `crates/pdf_text/src/font/mod.rs` | `parse_cid_widths` |
| ExtGState | ISO 32000 8.4.5 | `crates/pdf_text/src/font/scope.rs`, `interpret.rs` | `ResourceScopes::graphics_state_font`, `gs` operator handler |
| Inline images | ISO 32000 8.9.7 | `crates/pdf_content/src/content.rs` | `capture_inline_image` |
| XObjects | ISO 32000 8.8 | `crates/pdf_redact/src/forms.rs` | `load_xobjects`, `XObjectKind` |
| Annotations | ISO 32000 12.5 | `crates/pdf_redact/src/annotations.rs` | `remove_annotations` |
| Interactive form field tree | ISO 32000 12.7.3 | `crates/pdf_objects/src/signatures.rs` | `scan_signatures` (`/Kids` walk, `/FT` inherited through `/Parent`) |
| Digital signatures | ISO 32000 12.8 | `crates/pdf_objects/src/signatures.rs`, `crates/pdf_redact/src/signatures.rs` | `SignatureScan`, `SignatureEntry`, `reject_signed_document`, `strip_signatures` |
| Path construction | ISO 32000 8.5.2 | `crates/pdf_content/src/content.rs` | `PathSegment` enum |
| Path painting | ISO 32000 8.5.3 | `crates/pdf_content/src/content.rs` | `PaintOperator` enum |
| Cutting paths (filling rules, line width, caps, joins, dashes) | ISO 32000 8.4.3, 8.5.3, 8.5.4 | `crates/pdf_redact/src/vector.rs`, `vector/cut.rs` | `PaintWalk`, `PaintJob`, `Blade`, `Pen` |
| Marked content | ISO 32000 14.6 | `crates/pdf_content/src/content.rs` | `BMC`/`BDC`/`EMC` passthrough |

---

## Concepts This Engine Does NOT Implement

The following PDF features are explicitly out of scope. Encountering any of these in a document will result in an explicit error or silent passthrough, depending on the subsystem. No partial or best-effort support is provided.

- **Encryption** (ISO 32000 7.6) — standard security handler, public-key security handler, and crypt filters are all unsupported. Any `Encrypt` key in the trailer causes rejection.
- **Digital signature verification** (ISO 32000 12.8): no signature is ever validated. Nothing here parses a PKCS#7 blob, checks a digest, builds a certificate chain, or consults a revocation list, and no plan option turns that on. What *is* implemented is structural: signature fields, signature dictionaries, catalog `/Perms /DocMDP` and `/UR3`, and `/DSS` are found by `scan_signatures` and reported through `signatures()`; a document carrying at least one signed structure is refused before anything is modified; and `allowInvalidatingSignatures` removes those structures instead. Preservation is impossible rather than unimplemented: the writer is a full-save rewrite, so every `/ByteRange` in the file stops describing the file it lives in. That applies to `save()` on its own as much as to a redaction. See `docs/reference/supported-subset.md` for the refusal predicate in prose and `scan_signatures` in `crates/pdf_objects/src/signatures.rs` for the exact rule, and `12-security-model.md §3` for what it does and does not promise.
- **Optional content / layers** (ISO 32000 8.11) — `crates/pdf_redact/src/ocg/`. Documents that hide content are rejected; `sanitize_hidden_ocgs` takes the content out. Groups count by the default configuration and by `/Usage /View` (8.11.4.4), membership dictionaries by `/P` and `/VE` (8.11.2.2), and content by marks, by `/OC` of XObjects and by `/OC` of annotations (8.11.3). `/Intent`, other configurations (`/Configs`) and the usage categories for language, zoom, user and export are not looked at.
- **JavaScript actions** (ISO 32000 12.6.4.16) — no JavaScript engine is present. JavaScript actions are passed through unexamined.
- **Forms / AcroForms** (ISO 32000 12.7): form fields are not extracted, filled, or redacted at the field level, and field values are not searched. The field tree itself *is* walked, but for one question only: `scan_signatures` descends `/AcroForm /Fields` through `/Kids` with `/FT` inherited through `/Parent`, to find fields whose effective `/FT` is `/Sig`. Every other field type is passed over, and a widget annotation is otherwise handled by the geometric annotation sweep, which reads `/Rect` and `/Subtype` and never `/FT`, `/V`, or `/T`. XFA form state is XML this engine does not rewrite at all; an XFA document carrying a signature is refused outright.
- **Multimedia** (ISO 32000 13) — sound, video, 3D, and rich media annotations are not interpreted.
- **Transparency and blending** (ISO 32000 11) — transparency groups, soft masks, and blend modes are parsed as content operators but their effect on rendering is not modeled. A page is refused when text of a soft mask lies under a target, or when a mask cannot be read.
- **Type3 fonts** (ISO 32000 9.6.5) — glyph procedures defined as content streams are not executed.
- **CFF / OpenType fonts** — CFF (Compact Font Format) embedded font programs are not parsed for advance widths or outlines. Only the built-in `Encoding` table of a `/FontFile3` `/Subtype /Type1C` program is read, and only for a simple font whose dictionary names no base encoding (ISO 32000 9.6.6.2); see `crates/pdf_text/src/cff_encoding.rs`.
- **Pattern and shading fills** (ISO 32000 8.7) — passed through uninterpreted. A path is cut whatever it is painted with, except that a tiling pattern over a target is refused unless it is known to hold no text.
