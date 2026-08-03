---
title: Roadmap
---

# Roadmap

## Implemented MVP

- Classic xref parsing with incremental update chain support (follows `Prev` pointers)
- Standard Security Handler decryption (V = 1/2 RC4; V = 4 R = 4 with the `/StdCF` crypt filter in `/CFM /V2` or `/CFM /AESV2` mode; V = 5 R = 5 or R = 6 with `/CFM /AESV3`, i.e. AES-256-CBC) under either the user password (including empty) or the owner password — the trailer's `/Encrypt` is consumed at parse time and downstream stages see a plaintext document. R = 6 runs the ISO 32000-2 iterative Algorithm 2.B hash; `/EncryptMetadata false` is honoured on V=4 (Algorithm 2 step-5 `0xFFFFFFFF` suffix and `/Type /Metadata` streams left in plaintext).
- PDF 1.5+ cross-reference streams, object streams, and the hybrid `XRefStm` form
- `FlateDecode` and `LZWDecode` with the TIFF predictor (`/Predictor 2`) and PNG predictors (10–15) via `DecodeParms`, plus `ASCII85Decode`, `ASCIIHexDecode`, and `RunLengthDecode` for text-oriented filter chains (`LZWDecode` honours `DecodeParms /EarlyChange`)
- Page tree traversal with inherited resources, media boxes, crop boxes, and rotation
- Content parsing for common text, path, image, clipping, color, graphics-state, and marked-content operators (including inline images and dictionary operands)
- Simple-font text extraction and search geometry (including fonts set via ExtGState `gs` operator), with `ToUnicode` CMap decoding, `WinAnsiEncoding` + `MacRomanEncoding` + `StandardEncoding` for non-ASCII bytes, `/Encoding /Differences` arrays resolved through an Adobe Glyph List subset, and the built-in `Encoding` table of an embedded `/FontFile3` `/Subtype /Type1C` program for a font whose dictionary names no base encoding. A named base encoding always wins over the program; a truncated or CID-keyed program degrades to `U+FFFD` rather than erroring or guessing
- `Type0` composite font extraction, search, and redaction with `Identity-H` (CID + `ToUnicode`) and Adobe's predefined Unicode-keyed CJK CMaps `UniGB-UCS2-H`, `UniKS-UCS2-H`, `UniJIS-UTF16-H`, and `UniCNS-UTF16-H` — bytes are decoded directly to Unicode (UCS-2 BE or UTF-16 BE, including surrogate-pair SMP scalars); glyph widths fall back to the descendant font's `/DW` for the predefined CMaps
- Anchor-based visual line grouping — each line's tolerance is `height_ref × 0.10` against a fixed first-glyph anchor (no running-mean drift, no 1pt absolute cap), so dense layouts down to sub-1pt row spacing split correctly while mixed-font same-baseline rows still merge
- Rotation-aware extraction and search — every glyph derives its writing direction from its own quad, so lines cluster along their baseline at any angle (0.35 degrees, 45 degrees, or a quarter turn), and lines are ordered against each other in one page-wide frame chosen by total glyph weight, so a rotated watermark or a vertical margin stamp cannot rank the body text on its axis
- Visual reading order by default — `extract_text` assembles the page the way a human reads it, with word breaks inferred from a height-derived inter-glyph gap threshold, so producers that position every word themselves and emit no space glyph still extract and search as words. Content-stream order stays reachable through `extract_text_with_options` for debugging producer quirks
- Item offsets as byte ranges into that visual text, so under the default visual order a `TextItem` can be sliced out of the string the same call returned. The offsets always index the visual string, so under `TextOrder::ContentStream` they index a string that call did not return
- Per-glyph geometry exposed through `PdfDocument::page_glyphs` / `getPageGlyphs`: quad, axis-aligned bounds, advance width, and the invisible-text flag, in content-stream draw order and opt-in so dense pages are not paid for by default
- Cross-reference shape preserved on save — classic-input PDFs round-trip as classic xref + trailer; xref-stream-shaped inputs round-trip as `Type /XRef` streams with eligible objects packed into freshly-built `Type /ObjStm` containers. The parser also drops the Encrypt dictionary after decryption and the original ObjStm containers after materialisation so neither leaks into saved bytes.
- Public-key security handler — `/Filter /Adobe.PubSec` PDFs decrypt via a recipient X.509 certificate plus its RSA private key (DER-encoded, supplied as separate buffers). SubFilters `adbe.pkcs7.s4` (V=4, AES-128) and `adbe.pkcs7.s5` (V=5, AES-256) are supported; key-transport (RSA-PKCS1v15 and RSA-OAEP) recipient infos are matched by `IssuerAndSerialNumber` or `SubjectKeyIdentifier`. Once authenticated the file is decrypted in place and saved without `/Encrypt` (matches the password-handler behaviour).
- Partial Image XObject rewriting — when a redaction target overlaps only part of an Image XObject, the underlying raster is rewritten in place (copy-on-write so multi-page-shared images are unaffected) so the targeted pixel region is replaced with the plan's `fill_color` while the rest of the image survives. Supported formats: raw and `FlateDecode` for `DeviceGray` / `DeviceRGB` / `DeviceCMYK` at 8 bits per component (with optional TIFF/PNG predictors), plus `DCTDecode` (JPEG) for the same colour spaces. Other formats (`Indexed`, `ICCBased`, `JBIG2Decode`, `JPXDecode`, `CCITTFaxDecode`, non-8-bpc) and any decode error fall back to the existing whole-invocation `Do → n` neutralization.
- Form XObject text extraction and search (recursive, with cycle protection and a depth cap)
- Form XObject redaction via per-page copy-on-write for text glyphs and vector paint; nested Forms recurse up to depth 8, while over-depth recursion and intersecting inner Image XObjects fail explicitly
- Redaction refuses documents whose default Optional Content configuration hides any layer (no silent leaks from off-by-default OCGs). Callers can opt in to sanitization via `sanitizeHiddenOcgs: true`, which strips `BDC /OC /<name> ... EMC` content gated by hidden OCGs and clears the catalog's hidden state on save.
- Geometry target normalization for rects, quads, and quad groups
- Three redaction modes: `strip` (remove bytes), `redact` (blank space + overlay), `erase` (blank space, no overlay)
- Overlay labels stamped in `redact` mode, oriented and clipped inside one concrete target quad, auto-sized with exact Helvetica WinAnsi advances and AFM-derived vertical ink metrics, and coloured for contrast against the fill. Each target can carry its own `label` that overrides the plan-level `overlayText`; anything outside `WinAnsiEncoding`, or labelled geometry without a non-degenerate parallelogram quad, is rejected with `UnsupportedOption`. Labels that still overflow at the smallest allowed size are listed in the report, with the full text preserved in the text layer
- Tighter glyph bounding boxes (80% em-square height) to reduce adjacent-line false positives
- Vector path bounds include the `v` and `y` curve shorthands so paths built only from those are still covered
- Deterministic full-save rewrite with FlateDecode-compressed content streams
- WASM bindings and a browser demo
- Demo UI with zoom controls, collapsible pages, search-driven redaction, Form-rewrite count in the report, and in-app error reporting
- Direction-aware match coalescing: matched glyphs are grouped by the visual line they joined and each run becomes one tight quad in that line's own frame, so a quarter-turn line highlights as a single rotated box instead of one box per glyph and a diagonal line covers 64.8 x 14.4 pt along its baseline instead of a 56.0 x 56.0 pt box across its diagonal. Runs still split on a wide along-baseline gap, and upright output is byte-identical
- `cargo-release` workspace configuration (`release.toml`) bumps every crate's version, rewrites the inter-crate `path + version` pins and both `package.json` files, tags and pushes — all in a single command; `scripts/check-release-version.mjs` retains its defence-in-depth verification of the same invariants in CI
- Hyphenation-aware search index: a soft hyphen is always dropped, a word-internal hyphen at a line break joins the two halves so `Over-` / `flow` is found by `overflow`, and a spaced line-end dash is elided so `Cantabile -` / `Andante` stays two words rather than becoming one. Extraction is untouched and still prints every mark the page draws
- Whole-word search through `SearchOptions { word_boundary }` on every surface, defined over `char::is_alphanumeric` and applied identically to literal and regular-expression matches
- Regular-expression search (`search_regex` / `searchRegex`) over a case-preserving twin of the same index, so `[A-Z]` matches the capitals the page draws and `(?i)` is how folding is requested. A pattern that cannot compile, compiles too large, or could only ever match text containing a newline is refused with `UnsupportedOption` rather than answered with an empty list
- Size-tuned release profile and an enforced wasm transfer budget: `scripts/check-wasm-size.mjs` gzips the built bundle and fails past the budget in `scripts/wasm-size-budget.json`, blocking in CI, in the demo deploy, and in the release build. Shipping the profile together with the regex engine leaves the bundle smaller than it was before either landed
- Differential search-parity gate (gate F) in the developer-only harness, which builds its query bank from the oracle's own words at run time and grades what `search_text` can find, on the committed fixtures and on a gitignored local corpus without a page character reaching the repository

## Next priorities

The original MVP roadmap is complete. Future improvements that would broaden coverage beyond the MVP scope:

- Separating-axis quad intersection. Match quads now follow the matched line's own direction, but target-to-glyph intersection still compares axis-aligned bounding boxes, so a rotated target selects every glyph under its bounding box: redacting the `Secret` match on `diagonal-text.pdf` takes eight glyphs where six were matched. A separating-axis test would cut it to six and reduces to AABB overlap for axis-aligned inputs, leaving upright documents untouched. The union-bounds term in `intersects_rect`, which drives vector-path and annotation removal, is a second and separable over-inclusion channel.
- Baseline-aware line membership. A superscript or otherwise raised glyph whose offset exceeds 10% of its neighbours' height starts a visual line of its own, so a query spanning it is not found. Measured as six of the thirteen `ING.pdf` gate F pair misses, registered as `KNOWN_PAIR_SEGMENTATION_GAP`. Admitting a glyph whose baseline agrees with the line even when its centre does not would close it.
- Table-row clustering. Two rows close enough to pass the membership test merge, and the merged reading order splices one row's cells between the halves of the other's. Measured on `Buddy.pdf` and registered as `KNOWN_LINE_CLUSTER_GAP`. Kin to the separating-axis item above: both want a second signal on top of a purely geometric grouping. Fixing either one leaves the other.
- Differential grading for regular-expression and whole-word search. The developer harness's devtool exposes literal search only, so gate F never grades `search_regex` or `SearchOptions { word_boundary }`; both are covered by the Rust integration suite alone. Exposing them through the devtool and deriving pattern banks from the oracle's own words would extend the parity gate to the two newest search surfaces.
- Off-main-thread regex search in the SDK. The compiled-program size cap bounds allocation but not match time, so a small pathological pattern (for example `[\s\S]{5000}`, which compiles under the cap) can take seconds on a large page. `searchRegex` is a synchronous call, so a browser caller should move the wasm instance into a web worker and expose search as a promise, which also enables cancellation.
- Built-in encodings from the font program formats still unread: Type1 `/FontFile` (PFB/PFA), TrueType `/FontFile2` symbolic cmaps, and `/FontFile3` with `/Subtype /OpenType`, a CFF wrapped in an sfnt container that poppler does decode and this engine declines. Bare Type1C `/FontFile3` is already read.
- Vertical writing-mode CMaps (`-V` variants) and registry-keyed predefined CMaps (e.g. `90ms-RKSJ-H`) for Type0 fonts that don't decode directly to Unicode.
- ECDH key-agreement recipients (`KeyAgreeRecipientInfo`) under `/Filter /Adobe.PubSec`, and `/SubFilter /adbe.pkcs7.s3` (V=1 RC4-40, deprecated).
- Partial image rewriting for `Indexed`, `ICCBased`, `JBIG2Decode`, `JPXDecode`, and `CCITTFaxDecode` formats and for `BitsPerComponent` other than 8 (these currently fall back to whole-invocation drop).
- Object renumbering / dead-object garbage collection on save (the writer leaves unreferenced indirect objects in place today).
- Writing encrypted PDFs (the save path always emits a plaintext rewrite).
- Linearized output ("fast web view").

## Documentation policy

When one of these priorities lands, the following docs should be updated in the same change:

- `README.md`
- `docs/reference/supported-subset.md`
- the relevant API reference page under `docs/reference/`
- any affected workflow guide under `docs/guides/`
