---
title: Rust API Reference
---

# Rust API Reference

The stable Rust entry point is the `open_redact_pdf` crate.

## Core types

### `PdfDocument`

Primary document handle for parsing, inspection, redaction, and save.

```rust
pub struct PdfDocument;
```

Methods:

- `PdfDocument::open(bytes: &[u8]) -> PdfResult<PdfDocument>` — opens an unencrypted PDF, or an encrypted PDF whose user password is empty
- `PdfDocument::open_with_password(bytes: &[u8], password: &[u8]) -> PdfResult<PdfDocument>` — opens an encrypted PDF using the supplied password. The password is tried first as the user password, then as the owner password. Returns `PdfError::InvalidPassword` if neither authenticates.
- `PdfDocument::open_with_certificate(bytes: &[u8], cert_der: &[u8], private_key_der: &[u8]) -> PdfResult<PdfDocument>`: opens an Adobe.PubSec-encrypted PDF with the recipient's DER-encoded X.509 certificate and PKCS#8 RSA private key. Returns `PdfError::InvalidPassword` when no recipient blob unwraps with the key, and `PdfError::Unsupported` for password-encrypted documents. An unencrypted document opens, and the certificate is ignored.
- `PdfDocument::open_with_limits(bytes: &[u8], credential: PdfCredential<'_>, limits: ResourceLimits) -> PdfResult<PdfDocument>`: opens a PDF under other limits on memory and work than the defaults ([list](supported-subset.md#limits)), which every later call on the document keeps to as well. `credential` is `PdfCredential::Password(b"")` for a document that is not encrypted
- `PdfDocument::limits(&self) -> &ResourceLimits`
- `PdfDocument::page_count(&self) -> usize`
- `PdfDocument::page_size(&self, page_index: usize) -> PdfResult<PageSize>`: the size of the page as it is displayed, in points, after crop box, rotation and `/UserUnit` (see the [target model](target-model.md#coordinate-system))
- `PdfDocument::extract_text(&self, page_index: usize) -> PdfResult<PageText>`: returns the page text in visual reading order. Results are cached per-page; repeated calls on the same page skip the content-stream walk
- `PdfDocument::extract_text_with_options(&self, page_index: usize, options: &ExtractOptions) -> PdfResult<PageText>`: the same extraction, with the assembly order chosen by the caller (see `ExtractOptions`)
- `PdfDocument::page_glyphs(&self, page_index: usize) -> PdfResult<Vec<GlyphInfo>>`: per-glyph geometry for a page, in content-stream draw order. Derived from the same cached extraction, so calling it alongside `extract_text` costs one page walk
- `PdfDocument::search_text(&self, page_index: usize, query: &str) -> PdfResult<Vec<TextMatch>>`: literal substring search, case-insensitive and whitespace-insensitive. Reuses the same per-page cache as `extract_text`
- `PdfDocument::search_text_with_options(&self, page_index: usize, query: &str, options: &SearchOptions) -> PdfResult<Vec<TextMatch>>`: the same search under caller-chosen options. `search_text` is this call with `SearchOptions::default()`
- `PdfDocument::search_regex(&self, page_index: usize, pattern: &str, options: &SearchOptions) -> PdfResult<Vec<TextMatch>>`: regular-expression search against a case-preserving index (see `SearchOptions` and the regex constraints below)
- `PdfDocument::signatures(&self) -> PdfResult<DocumentSignatures>`: reports the digital signatures the document carries. Computed on demand and never cached, because `apply_redactions` can remove signatures and a cached answer would go stale
- `PdfDocument::apply_redactions(&mut self, plan: RedactionPlan) -> PdfResult<ApplyReport>` — clears the per-page text cache before returning so later extractions reflect the rewritten content streams
- `PdfDocument::save(&self) -> PdfResult<Vec<u8>>`: emits a deterministic full-save rewrite. It invalidates every digital signature the document carries even when nothing was redacted, and it is permitted rather than refused so a signed document can still be round-tripped for inspection. There is no report to warn through, so `signatures()` is the pre-check

### `PageSize`

```rust
pub struct PageSize {
    pub width: f64,
    pub height: f64,
}
```

Coordinates are expressed in normalized page-space PDF units.

### `PageText`

```rust
pub struct PageText {
    pub page_index: usize,
    pub text: String,
    pub items: Vec<TextItem>,
}
```

`text` is a human-readable page string assembled from the extracted glyphs. `extract_text` assembles it in visual reading order: glyphs are clustered into lines along their own baseline, lines are ordered down the page, and word breaks are inferred from inter-glyph gaps.

`items` carry geometry for authoring workflows such as selection-driven redaction. There is one item per text-showing *operation*, which is not the same as one per operator: a `TJ` array yields one item per string element it contains, so `[(Mario) -900 (Rossi)] TJ` produces two. Items come back in the order the content stream draws them, which is not reading order. Sort them by `byte_start` to walk them in approximate reading order.

### `ExtractOptions`

Re-exported from `pdf_text`. Serialized in camelCase.

```rust
pub struct ExtractOptions {
    pub order: TextOrder,
}
```

`Default` selects `TextOrder::Visual`, which is what `extract_text` uses.

### `TextOrder`

Re-exported from `pdf_text`. Serialized in camelCase, so the two wire values are `"visual"` and `"contentStream"`.

```rust
pub enum TextOrder {
    Visual,        // default
    ContentStream,
}
```

- `Visual`: visual reading order. This is what a human reads and what search indexes.
- `ContentStream`: the order the content stream draws in, which for many producers is neither reading order nor spaced into words. Kept reachable for debugging producer quirks.

The option changes `PageText::text` only. `PageText::items` are identical in both modes, including their `byte_start` / `byte_end`, because an item's offsets record where its glyphs landed visually, which is a property of the page rather than of the string a given call returned. So under `Visual` the offsets slice the `text` in the same `PageText`; under `ContentStream` they do not, because they still index the visual string that call did not return. Callers that want both the content-stream string and sliceable offsets should call `extract_text` for the second.

### `SearchOptions`

Re-exported from `pdf_text`. Serialized in camelCase, so `word_boundary` crosses the wasm boundary as `wordBoundary`.

```rust
pub struct SearchOptions {
    pub word_boundary: bool,
}
```

`Default` is `word_boundary: false`, which is what `search_text` uses.

When `word_boundary` is set, a match is kept only where it is not glued to a surrounding word: the character immediately before the match and the one immediately after it must not be alphanumeric. Searching `eta` on a page reading `Beta Gamma` then finds nothing, while `beta` still finds the word.

Each side is tested only when the matched text's own edge character on that side is alphanumeric. A query ending in `)` already carries its own separator, so it does not additionally demand a non-alphanumeric character after the paren, and `(secret)` matches inside `a(secret)b`. A query that is entirely punctuation is therefore unaffected by the option. The test runs on the same normalized text the match was found in, so a line break, a hyphenation join, and a run of spaces all read as the single space they normalize to, and a query's own leading and trailing whitespace is trimmed before its edge characters are read.

Two things the option is not:

- **It is defined over `char::is_alphanumeric`, not over the regex crate's `\b`.** The two disagree on `_`, which `\b` counts as a word character and `is_alphanumeric` does not, so `_secret_` *is* bounded under `word_boundary` and is *not* under `\b`. Pick one; combining them on underscored text will disagree.
- **It is meaningful only for space-separated scripts.** The boundary test asks for a non-alphanumeric neighbour, and CJK ideographs are alphanumeric, so a query inside a run of unspaced CJK text is glued on both sides and yields zero matches. The supported `UniGB-UCS2-H`, `UniKS-UCS2-H`, `UniJIS-UTF16-H`, and `UniCNS-UTF16-H` CMaps make that reachable on real documents. Leave the option off for those scripts.

### What a literal search matches

A literal query is matched by what a reader sees:

- Upper and lower case are equal, and any run of spaces and line breaks is one space.
- A ligature is its letters: `office` finds a page that draws `ﬃ`. A glyph can only be removed whole, so a match on part of a ligature covers all of it.
- An accented letter is the same whether the page draws one character or a letter and an accent. Accents count: `Muller` does not find `Müller`.
- Straight and typographic quotes are equal, and so are hyphens, dashes and the minus sign.
- Letter-spaced words are words. Where a gap can be letter spacing or a space, both match, and a literal query decides on each gap by itself.
- A hyphen at the end of a line matches as part of the text and as a mark of the line break.

Search cannot promise to find every place a name is shown: a scan, outlined or invisible text, a font with a wrong character map or another spelling is missed. Look at the page after a search-driven redaction.

### Regex search constraints

`search_regex` takes Rust `regex` crate syntax, not JavaScript's, and runs it against the page's own text in its own case, with line breaks and whitespace runs collapsed to single spaces and hyphenation joins applied. It also runs over the same text in plain spelling (ligatures as letters, accented letters as one character, every quote as `'` or `"`, every dash as `-`, an ellipsis as three stops), and a match in either counts. The pattern itself is not rewritten, so write it in plain spelling: one that spells `’` finds only that. `[A-Z]` therefore matches the capitals the page draws, and `(?i)` is how case-insensitive matching is asked for. This is the one place the two searches differ: a literal query still matches case-insensitively.

What the haystack cannot contain:

- **No newlines.** Every line break collapses to a single space before the pattern runs, so `\s` only ever matches one space and `\s+` only ever a run of one. A pattern that can *only* match text containing a newline is rejected with `PdfError::UnsupportedOption` rather than silently never matching, because a silent no-match on a redaction query is a sentence left on the page. The test reads what the pattern compiled to rather than how it was spelled, so every spelling of the codepoint is caught and nothing else is. Rejected: `\n`, `\x0a`, `\u{000a}`, `[\n]`, `foo\nbar`, `\n+`. Accepted, because each has matches that are not newlines: `[^\n]+` (the rest-of-line idiom, which takes the whole page), `.`, `(?s).`, `\s`, `\S`, `\d`, `\D`, `\w`, `\W`, `[[:space:]]`, and `\n*` or `\n?`, which match the empty string.
- **No whitespace other than the plain space.** The collapsing pass rewrites every whitespace character, so a tab, a carriage return, a form feed, a vertical tab, and a no-break space are all a plain space by the time a pattern runs. A pattern spelling one of them literally compiles and then finds nothing; only `\n` is refused outright. Two spaces on the page are also one space in the index, so ` {2,}` finds nothing.

Not every construct compiles. Backreferences and lookaround are absent from the regex crate's syntax and always fail. The Unicode property classes `\p{...}` and `\P{...}` fail too wherever this crate's own feature selection holds, which includes the shipped browser bundle: it asks for `regex` without `unicode-gencat`, `unicode-script`, and `unicode-bool` to keep the bundle down. Cargo unifies features across a build, so a dependency graph that pulls those tables in for another reason gets the classes back. Do not depend on either answer. Every one of these failures is loud.

Zero-width matches are dropped: an empty span has no glyph, so there is nothing to redact and nothing to draw. `a*` and a lone `\b` therefore return no matches rather than one per position.

A pattern that compiles too large is refused, but that cap bounds the compiled program and its allocation, not the time the search takes. A twelve-character pattern such as `[\s\S]{5000}` passes the cap and then takes seconds on a single large page. `search_regex` makes no promise about how long it runs, so call it off any thread that has to stay responsive.

`word_boundary` composes with a pattern, filtering the matches the pattern found by the matched text's own edges.

### `TextItem`

Re-exported from `pdf_text`.

```rust
pub struct TextItem {
    pub text: String,
    pub bbox: Rect,
    pub quad: Option<Quad>,
    pub byte_start: usize,
    pub byte_end: usize,
}
```

`byte_start` and `byte_end` are byte offsets into the visual-order page text, never character counts and never offsets into the content-stream string. Both are char boundaries of that string, so slicing the visual text at that range always succeeds: after `extract_text`, `page.text.get(item.byte_start..item.byte_end)` is always `Some`.

For an item whose glyphs stayed adjacent in visual order, the common case, that slice is exactly `TextItem::text`. When visual ordering moved another item's glyphs, or an inferred word break, in between, the range widens to the smallest span holding all of the item's characters, so the slice contains `text` rather than equalling it. Widened ranges can therefore overlap each other, which is why sorting by `byte_start` gives approximate rather than exact reading order.

### `GlyphInfo`

Returned by `PdfDocument::page_glyphs`. Serialized in camelCase, so `width_units` crosses the wasm boundary as `widthUnits`.

```rust
pub struct GlyphInfo {
    pub text: String,
    pub bbox: Rect,
    pub quad: Quad,
    pub visible: bool,
    pub width_units: f64,
}
```

- `text`: the glyph's decoded text, a single character in the supported subset, held as a `String` so the type survives future decoding that maps one glyph to several characters. Empty when the font says the code has no text; the glyph still draws and is still removed under a target. Also empty for the second entry of a glyph that renderers draw in two different places, which happens after a `Q` inside a text object.
- `bbox`: axis-aligned bounds in normalized page space.
- `quad`: the glyph's four corners, which unlike `bbox` keep the rotation and skew of the text matrix. Its width is the font's advance width: character and word spacing after the glyph are not in it. The first edge runs in the writing direction.
- `visible`: false when the glyph was drawn in text rendering mode 3 (invisible), as in the text layer of a scanned page. Invisible glyphs are reported because redaction still has to remove them, but they are excluded from extracted text and from search results.
- `width_units`: raw advance width in 1/1000 em font units, before the text matrix, font size, and horizontal scaling are applied.

Glyphs come back in content-stream draw order, not in the visual reading order `extract_text` returns. Draw order is the order the glyphs exist in, so it can carry every glyph including the invisible ones that visual ordering has no row for.

This is a separate call from `extract_text` on purpose: a dense page yields one `GlyphInfo` per glyph, so paying for them is opt-in.

### `DocumentSignatures`

Returned by `PdfDocument::signatures`. Serialized in camelCase, so `signed_count` crosses the wasm boundary as `signedCount`.

```rust
pub struct DocumentSignatures {
    pub signed_count: usize,
    pub unsigned_field_count: usize,
    pub fields: Vec<SignatureField>,
    pub sig_flags: Option<i64>,
    pub has_perms_doc_mdp: bool,
    pub has_perms_ur3: bool,
    pub has_dss: bool,
    pub has_xfa: bool,
}
```

- `signed_count`: signature structures a save would invalidate. Zero means nothing in the document is currently protected.
- `unsigned_field_count`: signature fields that have never been signed. A `SignatureKind::Placeholder` is not counted here: it has a value, it is simply a reservation.
- `fields`: one entry per signature structure, signed or not, including the ones reachable only through the catalog's `/Perms` rather than through a form field.
- `sig_flags`: raw `/AcroForm /SigFlags`, `None` when absent. Evidence only, never the reason a document is refused: a document can carry `/SigFlags 3` with no signature, and a real signature with no `/AcroForm` at all.
- `has_perms_doc_mdp` / `has_perms_ur3`: whether the catalog's `/Perms` names a certification or a usage-rights signature.
- `has_dss`: whether the catalog carries a `/DSS` document security store, which holds signer certificates and revocation data and is unreachable from `/AcroForm`.
- `has_xfa`: whether the form carries XFA, form state living in XML that this engine cannot rewrite.

This is a stable projection of the engine's internal signature scan, not the scan itself: that one also carries the object references the redaction pipeline needs, which are implementation detail.

A full-save rewrite renumbers every object and moves every byte offset, so no signature survives a round trip through this engine, whether or not anything was redacted. `signatures()` is the pre-check for that.

### `SignatureField`

```rust
pub struct SignatureField {
    pub name: Option<String>,
    pub signed: bool,
    pub kind: SignatureKind,
    pub sub_filter: Option<String>,
    pub doc_mdp_permissions: Option<i64>,
    pub page_index: Option<usize>,
    pub bbox: Option<Rect>,
}
```

- `name`: fully-qualified `/T` chain joined with `.`. `None` when the field carries no `/T`, which is legal, and for a signature reached only through `/Perms`, which has no field at all.
- `signed`: true when this structure covers bytes a save would relocate.
- `sub_filter`: the signature dictionary's `/SubFilter`, which names the format of the blob rather than anything about its validity.
- `doc_mdp_permissions`: a certification signature's `/DocMDP` `/TransformParams` `/P` (1, 2 or 3), saying how much later change the certifier permitted.
- `page_index`: the page the signature's first widget is on. `None` when the signature has no widget or when no page lists it in its `/Annots`.
- `bbox`: the widget's rectangle in normalized page space, the same frame `GlyphInfo::bbox` and match quads use. `Some` only when `page_index` is: a widget no page lists has no page box to normalize against, and reporting its raw `/Rect` would put two coordinate systems in one field.

Geometry is never what detection depends on. A signature with a zero-sized widget, one with no widget at all, and one reachable only through `/Perms` are all reported, and all three protect the file exactly as much as one that draws a visible stamp.

### `SignatureKind`

Re-exported from `pdf_objects`. Serialized in camelCase, so `DocTimeStamp` crosses the wasm boundary as `"docTimeStamp"`.

```rust
pub enum SignatureKind {
    Approval,
    Certification,
    DocTimeStamp,
    UsageRights,
    Placeholder,
    Unsigned,
}
```

- `Approval`: an ordinary signature over the document.
- `Certification`: the author signature named by `/Perms /DocMDP` or carrying a `/DocMDP` transform, which also declares how much later change is allowed.
- `DocTimeStamp`: an RFC 3161 document timestamp.
- `UsageRights`: a Reader-enabling signature, usually reached through `/Perms /UR3`.
- `Placeholder`: a signing-in-progress reservation. The value is present but its `/ByteRange` or `/Contents` covers nothing, so nothing is protected. This is an affirmative shape and never a fallthrough for "not signed": it requires a `/Contents` that is absent or all-zero, so a real signature blob can never be labelled one.
- `Unsigned`: a `/FT /Sig` field carrying no value.

### `Point`, `Quad`, `Rect`

Re-exported from `pdf_graphics`. All coordinates are in normalized page space.

```rust
pub struct Point { pub x: f64, pub y: f64 }
pub struct Quad { pub points: [Point; 4] }
pub struct Rect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }
```

`Rect`'s `x` / `y` are its bottom-left corner. They are re-exported so callers can name the geometry that `TextItem`, `GlyphInfo`, and `TextMatch` hand back without depending on `pdf_graphics` directly.

### `TextMatch`

Re-exported from `pdf_text`.

Important fields:

- `text`
- `page_index`
- `quads`

Search results are returned as merged visual match regions rather than raw content-stream character order. One quad per run of matched glyphs on a visual line, tight in that line's own writing direction, so a match on a rotated or diagonal line comes back as a rotated quad rather than an axis-aligned box around it. A run splits where the along-baseline gap is wide enough to be a column gap, and quads are ordered top-to-bottom then along the baseline.

`text` is the page's own characters in the page's own case, read out of the same normalized view the match was found in. It is not a raw slice of `PageText::text`: the marks the joining pass skipped are absent, whitespace runs are collapsed to a single space, and the result is trimmed. A caller therefore reads back `Overflow` and `Cantabile Andante` where the page prints `Over-` / `flow` and `Cantabile -` / `Andante`. The field never carries a newline, so it is safe to render inline. Both searches populate it the same way, so a regex match's `text` is likewise collapsed and can be shorter than the span its quads cover.

### `RedactionMode`

Re-exported from `pdf_targets`.

```rust
pub enum RedactionMode {
    Strip,   // remove bytes; text shifts, no overlay
    Redact,  // blank space + colored overlay (default)
    Erase,   // blank space, no overlay
}
```

### `RedactionPlan`

Re-exported from `pdf_targets`. Reading one with serde passes over names it does not know: a caller that takes plans from outside should refuse those itself, as `orp-devtool` and the TypeScript SDK do.

Important fields:

- `targets`: a target without an extent, or with a coordinate that is no number or beyond ±10^12, is refused with `UnsupportedOption`
- `mode` — controls visual output (see `RedactionMode`)
- `fill_color`
- `overlay_text`: label stamped on every target that carries no `label` of its own
- `remove_intersecting_annotations`
- `min_glyph_overlap`: how much of a letter's box, as a share of its height from 0 to 0.2, targets that come from above or below must cover together before it is removed. Spares the rows beside a loose box; 0.2 is the recommended value. Punctuation, signs, and what a target on the glyph's own row touches go at any value. Defaults to 0, any contact. Outside that range the plan is refused with `UnsupportedOption`. See [what a target covers](target-model.md#what-a-target-covers)
- `strip_metadata`
- `strip_attachments`
- `strip_navigation`: removes the outline, named destinations, page labels and the information about article threads. Links by name are rewritten to their destination. Without it, a warning says when they quote removed text
- `sanitize_hidden_ocgs` — opt in to taking out what hidden Optional Content covers, wherever the document draws it; defaults to refusing such documents
- `allow_invalidating_signatures`: opt in to redacting a document that carries digital signatures. Defaults to refusing such a document with `Unsupported`. A full-save rewrite relocates every byte the signatures' `/ByteRange` digests cover, so no signature can survive redaction and the only choice is between refusing and removing; there is no third option in which the document comes back both redacted and signed. Setting it on a document that carries no signature is a no-op, not an error. It does not reach an unsigned `/FT /Sig` field or a signing-in-progress placeholder, because neither protects anything, and it does not get past an `/AcroForm /XFA` document (see `supported-subset.md`). What it removed is reported in `ApplyReport::signatures_removed`
- `unsupported_image_fallback` — what to do when a target partially overlaps an image whose format the mask path cannot rewrite. `UnsupportedImageFallback::Error` is the default: the blockers readable from the image dictionaries (filter chain, colour space, bit depth, `/Decode`, the `/DecodeParms` shape, and the same checks on an `/SMask` or stencil `/Mask`) are caught before any page is rewritten. A `DCTDecode` image that only fails once decoded (corrupt bytes, 16-bit samples), an alpha whose samples cannot be written exactly, a fax stream whose `/DecodeParms` geometry contradicts the image's own `/Width` or `/Height`, and an intersecting image inside a Form XObject are reported later. Either way the document is unchanged. `UnsupportedImageFallback::Remove` drops each such image invocation and records a warning. Full-coverage removals never consult this option, because covering an image entirely reads none of its samples, and neither does an overlap whose pixel geometry could not be computed.

### `RedactionTarget`

Re-exported from `pdf_targets`.

Variants:

- `Rect`
- `Quad`
- `QuadGroup`

Every variant also carries `label: Option<String>` (`label` in JSON, omitted when `None`). It is the placeholder text stamped over that target's fill in `Redact` mode; when it is `None` the plan-level `overlay_text` is used instead. Rules enforced before the document is modified:

- an empty label returns `UnsupportedOption`
- a label combined with `RedactionMode::Strip` or `RedactionMode::Erase` returns `UnsupportedOption`, because neither mode paints an overlay
- a label containing characters outside `WinAnsiEncoding` returns `UnsupportedOption` naming each offending character, because the overlay font is Helvetica with `/Encoding /WinAnsiEncoding`

Only `Redact` paints an overlay. A plan that sets a target `label` or a plan-level `overlay_text` together with `Strip` or `Erase` is rejected with `UnsupportedOption` rather than having the text silently dropped.

### `ApplyReport`

Re-exported from `pdf_redact`.

Important counters:

- `pages_touched`
- `text_glyphs_removed`
- `path_paints_removed`: painted paths that lost all or part of their paint
- `image_draws_removed`: Image XObject draws removed whole because the targets covered the entire image. This counts intended full-coverage removals only and is disjoint from `image_draws_removed_unsupported`
- `image_draws_masked`: Image XObject draws whose stream was rewritten in place to mask only the targeted pixel region, via copy-on-write so images shared across pages are unaffected. An image's `/SMask` alpha and stencil `/Mask` are copy-on-written and rewritten over the same region as part of the same masked draw
- `image_draws_removed_unsupported`: Image XObject draws removed whole because a partial overlap could not be masked, either because the image format is outside the supported masking subset or because its geometry could not be computed. Always accompanied by a warning naming the XObject. Only the first source is governed by `unsupported_image_fallback`, and only its `Remove` setting ever produces a report at all
- `annotations_removed`
- `form_xobjects_rewritten` — redacted copies of Form XObjects: one for each place on a page where a target removed something from a Form. Forms inside a Form are not counted on their own
- `overlay_labels_applied`: overlay labels painted, counting both per-target `label` values and the plan-level `overlay_text` fallback
- `overlay_labels_clipped`: `Vec<OverlayLabelClip>`, one entry per target whose label did not fit inside its selected concrete quad even at the smallest allowed font size
- `signatures_removed`: `Vec<RemovedSignature>`, one entry per signature structure destroyed under `allow_invalidating_signatures`. Empty on every other apply, including on a document whose only signature fields were never signed. Disjoint from `annotations_removed`
- `targets`: `Vec<TargetReport>`, what each target removed, one entry for every target of the plan in its order
- `warnings`

The three `image_draws_*` counters cover page-level image work. If a target intersects an Image XObject inside a Form XObject, apply returns `PdfError::Unsupported` instead of retaining an unreported raster stream.

Five warning kinds are worth reading rather than logging. An `Indexed` image whose palette was already full is masked with its nearest existing entry, so the covered pixels are gone but the block renders in a colour the plan did not ask for. A colour-key `/Mask` array is dropped from the masked copy, because a range covering the fill would turn the painted block itself invisible. An original that was redacted at one place and is still drawn at another stays in the file, with distinct wordings for an image, a Form, a nested Form, a content stream and an annotation, and a form field keeps its value while a widget that was not redacted shows it; the unredacted bytes are still in the output. A comment, form field or description that has a word in common with the removed text stays, and the warning says where the first is. And every unsupported-format removal under `UnsupportedImageFallback::Remove` names the image and the blocker.

### `TargetReport`

Re-exported from `pdf_redact`.

```rust
pub struct TargetReport {
    pub plan_index: usize,
    pub glyphs_removed: usize,
    pub removed_text: String,
    pub paths_removed: usize,
    pub images_removed: usize,
    pub annotations_removed: usize,
}
```

A second opinion on every box: show the user `removed_text`, or compare it with the text another PDF library sees under the target before you save. The engine cannot notice by itself that a font states wrong widths or characters, and this can. A target that removed nothing also gets a warning.

- `plan_index` is the position in the plan's `targets`, and the position in this list.
- `glyphs_removed` counts codes, as `text_glyphs_removed` does.
- `removed_text` is in reading order, with a space or a line break where the page has one or where text between was kept. Invisible text, such as the text layer of a scan, comes last. Text of an annotation or image is not in it. **It is the sensitive text itself.** Do not log it, store it or send it anywhere.
- `paths_removed` counts painted paths that lost all or part of their paint to this target, `images_removed` the draws of images it removed or masked, inline images not among them because those refuse the apply.
- `annotations_removed` counts the annotations it touches, and a pop-up or note that goes along with one of them. File attachments and annotations without a `/Rect` are removed whatever the targets are and count for none.

What lies under two targets counts for both, so the sums can be larger than the totals of the report. In JSON the names are those of the fields, in snake case.

### `OverlayLabelClip`

Re-exported from `pdf_redact`.

```rust
pub struct OverlayLabelClip {
    pub page_index: usize,
    pub target_index: usize,
}
```

`target_index` is the position of the target in the plan's `targets` vector, not its position within the page. The clip is visual only: the label is painted inside the selected concrete target quad, while the full label text is still written into the page's text layer, so a clipped label extracts and searches in full. A labelled target must contain a non-degenerate parallelogram quad; quad groups use the largest such member, and unsupported geometry is rejected before mutation.

### `RemovedSignature`

Re-exported from `pdf_redact`.

```rust
pub struct RemovedSignature {
    pub field_name: Option<String>,
    pub kind: SignatureKind,
    pub sub_filter: Option<String>,
    pub widgets_removed: usize,
}
```

One entry per signature structure the `allow_invalidating_signatures` opt-in destroyed. `field_name` is the fully-qualified `/T` chain joined with `.`, and is `None` both for a field that carries no `/T`, which is legal, and for a signature reached only through the catalog's `/Perms`, which has no field to be named by. `widgets_removed` counts the widget annotations unlinked with it, and is zero for a document timestamp and for any other signature that never had a widget.

`kind` is the same `SignatureKind` `signatures()` reports, so a caller can compare what was there before the apply with what the apply removed. `Placeholder` and `Unsigned` never appear here: neither protects anything, so neither is stripped.

What was removed is listed rather than counted because a bare count could not tell a destroyed certification signature from an approval, nor an unnamed field from a `/Perms` signature with no field at all. There is no companion counter; `signatures_removed.len()` is the count, matching `overlay_labels_clipped`.

Every entry is a structure that is gone from the saved bytes, not merely unlinked: the field, its signature dictionary and PKCS#7 blob, its widgets and their appearance streams, and the catalog-level `/Perms` and `/DSS` entries are all swept, because the writer emits every object the file holds and an unlinked one would still ship.

The signature's own field, value dictionary, and widget objects are then checked absent rather than assumed. If anything the engine does not rewrite still reaches one of them, a tagged document's `/StructTreeRoot` pointing at the widget through an `/OBJR` being the ordinary case, the apply fails with `Unsupported` naming the survivor instead of producing a `RemovedSignature` for it. The appearance streams, `/Perms`, and `/DSS` are swept by the same pass but not each re-verified individually.

### `ResourceLimits`

What a file may ask of the engine: a struct of `u64` fields with a `Default`, listed under [limits](supported-subset.md#limits). It reads from JSON in camel case, where fields may be left out and an unknown one is an error.

```rust
let limits = ResourceLimits {
    glyphs: 2_000_000,
    ..ResourceLimits::default()
};
let document = PdfDocument::open_with_limits(&bytes, PdfCredential::Password(b""), limits)?;
```

`limits::measured(&limits, work)` runs `work` and returns how much of each limit it used, as another `ResourceLimits`. It is the way to find out what a kind of document needs.

### `PdfError`

Re-exported from `pdf_objects`.

Typical categories in the MVP:

- invalid page index
- parse or corruption errors
- unsupported PDF features
- unsupported options
- a failed verification: `VerificationFailed { check, page_index, reason, area }`. The engine checks the result of every apply and found it wrong. `check` is one of `ledger`, `stillness`, `emptiness`, `mark`, `references`, `residue` and `layers` ([what they ask](../internals/09-redaction-pipeline.md#9b-the-check-of-the-output)), `page_index` is `None` when it is not about one page, `reason` is a fixed sentence that never has content of the document in it, and `area` is the place of the annotation it is about, as left, lower, right and upper edge in page space, which are equal for an annotation without an extent; `PdfErrorDetails` turns it into a rectangle that can be a target. The document is unchanged. For `residue` with an `area` the caller can help: a comment or form field there says the removed text or a part of it, and a target over it completes the plan
- a limit passed: `LimitExceeded { limit, noun, allowed }`. The document asks for more memory or work than `ResourceLimits` allows. `limit` is the name of the field in camel case, such as `glyphs`, `noun` says what it counts and `allowed` how many there may be. The document is unchanged. `open_with_limits` raises it
- invalid password — the supplied password does not authenticate as the user or owner password on an encrypted document

### `PdfErrorDetails`

`PdfErrorDetails::from(&error)` is a `PdfError` as plain data with serde, for callers on the other side of JSON or wasm. The TypeScript SDK throws it, `orp-devtool` prints it, and its fields are described in the [SDK reference](ts-sdk.md#errors). It has a stable `kind` in camel case, the `message`, and the parts of the error in fields of their own. `Unsupported` has `remedy: Option<Remedy>`, the plan option that lifts the refusal, and `VerificationFailed` has its `area` as a `Rect` at least 1 wide and high, so that it can be a target. `InvalidInput` is for layers that read plans from outside; no `PdfError` becomes it.

## Example

```rust
use open_redact_pdf::{PdfDocument, RedactionMode, RedactionPlan, RedactionTarget};

let mut document = PdfDocument::open(&bytes)?;
let matches = document.search_text(0, "account")?;

let targets = matches
    .into_iter()
    .map(|match_| RedactionTarget::QuadGroup {
        page_index: match_.page_index,
        quads: match_.quads.into_iter().map(|quad| quad.points).collect(),
        label: Some("[ACCOUNT]".to_string()),
    })
    .collect();

document.apply_redactions(RedactionPlan {
    targets,
    mode: Some(RedactionMode::Redact),
    remove_intersecting_annotations: Some(true),
    strip_metadata: Some(true),
    strip_attachments: Some(true),
    ..Default::default()
})?;

let output = document.save()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Related docs

- [Canonical target model](../reference/target-model.md)
- [Supported subset](../reference/supported-subset.md)
