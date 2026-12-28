# Writing and Saving Sanitized PDFs

## 1. Overview

The output pipeline is deliberately simple. `pdf_writer::save_document()` wraps `pdf_objects::serialize_pdf()`. The writer produces a clean, single-revision PDF whose cross-reference shape mirrors the input: classic-input PDFs save as classic xref + trailer; xref-stream-shaped inputs save as a `Type /XRef` stream with eligible objects packed into `Type /ObjStm` containers.

## 2. Serialization dispatcher (`serialize_pdf`)

`serialize_pdf` reads `PdfFile.xref_form` (set by the parser based on the section at `startxref`) and dispatches:

- `XrefForm::Classic` → `serialize_classic`
- `XrefForm::Stream` → `serialize_with_xref_stream`

Both paths write the same `%PDF-<version>\n%\xFF\xFF\xFF\xFF\n` header and serialize indirect objects with the same `serialize_value` / `serialize_dictionary` helpers; they differ only in how the cross-reference and the eligible objects are packaged.

Both write every object of `file.objects`. The parser guarantees that the map holds one generation of a number, the one the newest revision names, and no deleted object (see `03-parsing-model.md`). The writer cannot decide this itself: a redaction replaces content objects, and a deleted object with the same number would then look like the live one.

## 2b. What saving may take

A byte of a string can take four in the file (`\\000`) and one of a name three (`#FF`), so a document that fits into memory need not do so when it is written. `charge_for_saving` works out how long all values become and pays for that before the first byte. The save is refused with `LimitExceeded` when it is too much, and so is the apply whose result could not be saved. Values are written straight into the output; those of an object stream go through a buffer of 64 KiB into the compressor, twice, because their offsets come first.

## 3. Classic xref path (`serialize_classic`)

1. Write header.
2. Walk `file.objects` in `BTreeMap` order (deterministic by object number) and emit each indirect object. For streams: update `/Length` to `data.len()`, ensure a newline before `endstream`.
3. Build a classic xref table with one row per object number from 0 to `max_object_number`, with the generation the object is written under. Missing slots emit a free entry (`0000000000 65535 f \n`). ISO 32000-1 §7.5.4 wants this single subsection in a file without updates. When it would take more than 100,000 free entries (`MAX_FREE_ROWS`, 2 MB), `xref_subsections` splits the table into one subsection for each run of numbers in use, so the output grows with the objects and not with the highest number, which the input chooses. Renderers know subsections from every updated file. qpdf 12 passes over an object whose number is above a third of the file size, in such a file as in the input it came from.
4. Write trailer dictionary; **always strip `/Prev` and `/XRefStm`** so readers cannot follow the chain to pre-redaction revisions.
5. Write `startxref <offset>\n%%EOF\n`.

## 4. Modern xref-stream path (`serialize_with_xref_stream`)

1. **Partition.** Split `file.objects` into "compressible" (`PdfObject::Value` with generation 0 that is not signature-shaped, see §5) and "direct" (everything else: streams, generation > 0, signature dictionaries). The Encrypt dict and the original ObjStm containers are already gone: the parser drops both at parse time so their bytes never reach the writer.
2. **Pack into ObjStms.** Group compressible objects into chunks of up to 100 members. For each chunk, build an ObjStm body: a header `objnum_1 offset_1 objnum_2 offset_2 …` followed by the serialized values back-to-back, Flate-compressed. Allocate fresh container object numbers from `file.max_object_number + 1`.
3. **Emit objects.** Write the header, then every direct object, then every freshly-built ObjStm container. Capture each emitted object's byte offset.
4. **Build xref rows.** One row per object number `0..xref_size`, or with more than 100,000 free ones, only for the numbers in use, listed in `/Index` (§7.5.8.2):
   - Object 0: type 0 (free).
   - Each direct object: type 1 (offset, generation).
   - Each compressed member: type 2 (objstm_container_objnum, member_index).
   - Each new ObjStm container: type 1 (offset, 0).
   - The xref-stream object itself: left type 0. Its offset is not known when the table is built, and readers find it through `startxref`.
5. **Pick W array.** Field 1 is always 1 byte (type fits 0..=2). Field 2 is `bytes_to_fit(max(max_offset, highest ObjStm container number))`: a short file with high object numbers needs more bytes for the number than for the offset (typically 3 for small files, 4 for >16 MB, 5 for >4 GB). Field 3 is `bytes_to_fit(max(member_index, max_object_number, highest generation))`.
6. **Build the xref-stream dict.** Carry forward all trailer keys MINUS `/Prev`, `/XRefStm`, `/Encrypt`, `/Length`, `/Filter`, `/DecodeParms`, `/W`, `/Index`, `/Type`. Insert `/Type /XRef`, `/Size`, `/W`, `/Filter /FlateDecode`, and `/Length` (after Flate-compressing the entry body).
7. **Emit the xref-stream object** as the last indirect object; capture its offset as `startxref`.
8. Write `startxref <offset>\n%%EOF\n` (no separate trailer keyword in the stream form).

## 5. Object eligibility for ObjStm packing

Per ISO 32000-1 §7.5.7, object streams cannot contain:

- The xref stream itself.
- Other object streams (nested ObjStms are forbidden).
- Indirect objects with generation != 0.
- Stream objects.

The writer's partition step enforces all of these by inspection: `PdfObject::Stream` always falls into the direct bucket, generation > 0 always falls into direct, and the parser-side cleanup guarantees the Encrypt dict and source ObjStm containers are gone before the writer runs.

One further class stays direct: `must_stay_direct()` (`serializer.rs`) keeps any dictionary carrying `/ByteRange`, `/Type /Sig`, or `/Type /DocTimeStamp` out of the compressible bucket, because a signature dictionary's `/ByteRange` must bracket the literal file bytes of its own `/Contents` and a compressed object stream makes that impossible.

The check walks nested dictionaries and arrays to a depth cap of 32, so a value stays direct when it merely *contains* a signature dictionary inline (an AcroForm field with a direct `/V << /Type /Sig … >>` rather than a reference); it does not follow `PdfValue::Reference`, since a referenced signature dictionary is its own object and is caught on its own pass. The predicate is deliberately over-inclusive and resolves every ambiguous case, including depth exhaustion, toward "direct": a false positive costs a few bytes of file size, while a false negative costs a structurally illegal file.

The guard is unconditional and independent of redaction policy: it does not make a signature valid (a full-save rewrite breaks every digest regardless), it only stops the writer from emitting a structurally illegal file.

## 6. Value serialization (shared)

- **Numbers**: zero fractional part → no decimal point; otherwise 6 decimal places, plus one for each zero that follows the point (at most 15 in all), with trailing zeros trimmed. A small scale such as 1/2048 therefore keeps six significant digits; cut to `0.000488` it would move untouched text. PDF has no infinity and no "not a number"; the parsers refuse both, and one that arithmetic made is written as `null`.
- **Names**: `#XX` hex escapes for every byte outside `!`..`~`, for delimiter characters, and for `#` itself (ISO 32000-1 §7.3.5). One function, `serialize_name`, writes names used as values and as dictionary keys. Bytes that are not UTF-8 come back as they were read (see `decode_name` in `03-parsing-model.md`), so a resource key still matches a content stream that the engine did not rewrite.
- **Strings**: escape `(`, `)`, `\`; named escapes for control characters; octal for non-printable bytes.
- **Dictionaries**: keys written in BTree order (alphabetical).

## 7. Why incremental updates are flattened (both paths)

The writer always produces a single-revision document. This is critical for security:

- `/Prev` and `/XRefStm` removal prevents readers from following the chain to old revisions.
- A redacted document with old revisions would leak the unredacted content to any reader that walks the chain.
- Single revision = simpler output, no revision history, no need to preserve cross-revision invariants.

**The corollary: every save invalidates every digital signature.** Not "a redaction invalidates them", every save. `PdfDocument::save` / `savePdf` on a document opened and not otherwise touched already does it, because the writer is a full rewrite and three separate mechanisms each suffice on their own:

- Objects are re-emitted in `BTreeMap` order at fresh offsets, so the absolute file offsets in a `/ByteRange` stop describing the file.
- A hex `/Contents` token is re-emitted as a literal string with octal escapes, because `PdfString` carries no hex flag (§6, "Strings"). A measured 130-byte hex token came back as 258 bytes, so the gap the `/ByteRange` brackets is the wrong width even before the offsets are considered.
- Flattening the `Prev` chain destroys the signed byte image of an incrementally-signed document outright.

None of this is fixable inside a full-save writer. Preserving a signature needs an appending writer that leaves every earlier byte alone, which is the opposite of the property this section exists to guarantee. So the engine does not try: `apply_redactions` refuses a signed document by default and strips signatures under `allow_invalidating_signatures`, and `save()` stays permitted and documented as an invalidator, with `PdfDocument::signatures()` / `getSignatures` as the pre-check. The guard in §5 is orthogonal to all of it: it stops the writer emitting a *structurally illegal* file, it never makes a signature survive.

## 8. Parse-time cleanup of dangling objects

To support both the leak-prevention property and the writer's mirror-input-shape goal, the parser drops three classes of objects after their content has been consumed:

- **Encrypt dictionary** — `decrypt_document_if_encrypted` removes it from `file.objects` immediately after the trailer's `/Encrypt` reference is stripped. Without this, the decrypted password verifiers (`/O`, `/U`, `/OE`, `/UE`, `/Perms`) would survive as a dangling unreferenced object in the saved file.
- **ObjStm containers** — `materialize_object_streams` removes each ObjStm container after copying its members into the top-level objects map. Without this, the writer would re-emit the original Flate-compressed bytes — which mirror the pre-redaction state of every member dictionary.
- **Linearization** — the parameter dictionary and its hint streams describe the byte layout of the input. `drop_linearization` removes them, because the output has another layout and is not linearized.

## 9. What the writer emits for stream data

The writer does not compress or decompress stream payloads. `serialize_classic` and `serialize_with_xref_stream` emit each `PdfObject::Stream`'s `data` verbatim, updating only `/Length`. Whatever filter chain the stream dictionary declares is the filter chain the bytes are already in.

Compression therefore happens at two other places:

- **The redaction engine**, at the moment it builds a stream. `write_page_contents_without_removal` (rewritten page content) and the Form XObject copy-on-write path both run the serialized operators through `pdf_objects::flate_encode` and insert `/Filter /FlateDecode`. If `flate_encode` fails they fall back to the raw bytes and insert no `/Filter`, so the dictionary always matches the payload. `image_mask` likewise re-encodes masked raster pixels with `flate_encode` (`FlateDecode`) or as `DCTDecode` for JPEG input.
- **The writer itself**, for the two structures it produces from scratch: the xref stream body and every ObjStm body, both Flate-compressed in `serializer.rs` because the spec expects them compressed.

The practical consequence is that saved output carries no plaintext content-stream bytes from the rewrite. Streams the engine never touched keep their original filter chain and payload; the writer only rewrites their `/Length` and appends a newline before `endstream` when the payload does not already end in one.

## 10. The pdf_writer crate

Still a one-function passthrough (`save_document` → `serialize_pdf`). It exists as a named boundary:

- Allows future enhancements (object renumbering, writer-side stream re-compression, linearization) without touching `pdf_objects`.
- Keeps the dependency graph clean: callers depend on `pdf_writer`, not on `pdf_objects` serialization internals.

## 11. What would break

| Omission | Consequence |
|---|---|
| Not removing `/Prev` | Old unredacted content accessible via Prev chain — security violation |
| Writing a dictionary key without escapes | A key with a space or a delimiter ends early: the resource is lost, or the file no longer parses |
| Not updating `/Length` | Readers cannot find `endstream`; file corrupted |
| `HashMap` instead of `BTreeMap` | Non-deterministic output order; tests become flaky |
| Not flattening to single revision | Pre-redaction content survives in the file |
| Not dropping the Encrypt dict on parse | Decrypted password verifiers leak into saved bytes |
| Not dropping ObjStm containers on parse | Pre-redaction state of structural dictionaries leaks via the original compressed bytes |
| Mismatching `W` widths in xref stream | Readers misalign rows and decode wrong offsets |
| A row for every number up to the highest | An object numbered 8,388,607 makes a 168 MB file out of one kilobyte |
| Forgetting to compress ObjStm bodies | Saved file is bigger than input; some readers reject uncompressed ObjStm |
| Packing a signature dictionary into an ObjStm | Structurally illegal per ISO 32000-1 §7.5.7: a `/ByteRange` cannot bracket bytes that only exist compressed inside a container |
