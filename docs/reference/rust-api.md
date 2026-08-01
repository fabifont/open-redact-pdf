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
- `PdfDocument::open_with_certificate(bytes: &[u8], cert_der: &[u8], private_key_der: &[u8]) -> PdfResult<PdfDocument>`: opens an Adobe.PubSec-encrypted PDF with the recipient's DER-encoded X.509 certificate and PKCS#8 RSA private key. Returns `PdfError::InvalidPassword` when no recipient blob unwraps with the key, and `PdfError::Unsupported` for password-encrypted or unencrypted documents.
- `PdfDocument::page_count(&self) -> usize`
- `PdfDocument::page_size(&self, page_index: usize) -> PdfResult<PageSize>`
- `PdfDocument::extract_text(&self, page_index: usize) -> PdfResult<PageText>` — results are cached per-page; repeated calls on the same page skip the content-stream walk
- `PdfDocument::search_text(&self, page_index: usize, query: &str) -> PdfResult<Vec<TextMatch>>` — reuses the same per-page cache as `extract_text`
- `PdfDocument::apply_redactions(&mut self, plan: RedactionPlan) -> PdfResult<ApplyReport>` — clears the per-page text cache before returning so later extractions reflect the rewritten content streams
- `PdfDocument::save(&self) -> PdfResult<Vec<u8>>`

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

`text` is a human-readable page string assembled from extracted text runs. `items` carry geometry for future authoring workflows such as selection-driven redaction.

### `TextItem`

Re-exported from `pdf_text`.

Important fields:

- `text`
- `bbox`
- `quad`
- `char_start`
- `char_end`

### `TextMatch`

Re-exported from `pdf_text`.

Important fields:

- `text`
- `page_index`
- `quads`

Search results are returned as merged visual match regions rather than raw content-stream character order.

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

Re-exported from `pdf_targets`.

Important fields:

- `targets`
- `mode` — controls visual output (see `RedactionMode`)
- `fill_color`
- `overlay_text`: label stamped on every target that carries no `label` of its own
- `remove_intersecting_annotations`
- `strip_metadata`
- `strip_attachments`
- `sanitize_hidden_ocgs` — opt in to stripping content gated by hidden Optional Content Groups; defaults to refusing such documents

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
- `path_paints_removed`
- `image_draws_removed`: Image XObject draws removed whole because the targets covered the entire image. This counts intended full-coverage removals only and is disjoint from `image_draws_removed_unsupported`
- `image_draws_masked`: Image XObject draws whose stream was rewritten in place to mask only the targeted pixel region, via copy-on-write so images shared across pages are unaffected
- `image_draws_removed_unsupported`: Image XObject draws removed whole because a partial overlap could not be masked, either because the image format is outside the supported masking subset or because its geometry could not be computed. Always accompanied by a warning naming the XObject
- `annotations_removed`
- `form_xobjects_rewritten` — Form XObject per-page copies produced by copy-on-write redaction
- `overlay_labels_applied`: overlay labels painted, counting both per-target `label` values and the plan-level `overlay_text` fallback
- `overlay_labels_clipped`: `Vec<OverlayLabelClip>`, one entry per target whose label did not fit inside its selected concrete quad even at the smallest allowed font size
- `warnings`

The three `image_draws_*` counters cover page-level image work. If a target intersects an Image XObject inside a Form XObject, apply returns `PdfError::Unsupported` instead of retaining an unreported raster stream.

### `OverlayLabelClip`

Re-exported from `pdf_redact`.

```rust
pub struct OverlayLabelClip {
    pub page_index: usize,
    pub target_index: usize,
}
```

`target_index` is the position of the target in the plan's `targets` vector, not its position within the page. The clip is visual only: the label is painted inside the selected concrete target quad, while the full label text is still written into the page's text layer, so a clipped label extracts and searches in full. A labelled target must contain a non-degenerate parallelogram quad; quad groups use the largest such member, and unsupported geometry is rejected before mutation.

### `PdfError`

Re-exported from `pdf_objects`.

Typical categories in the MVP:

- invalid page index
- parse or corruption errors
- unsupported PDF features
- unsupported options
- invalid password — the supplied password does not authenticate as the user or owner password on an encrypted document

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
    fill_color: None,
    overlay_text: None,
    remove_intersecting_annotations: Some(true),
    strip_metadata: Some(true),
    strip_attachments: Some(true),
    sanitize_hidden_ocgs: None,
})?;

let output = document.save()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Related docs

- [Canonical target model](../reference/target-model.md)
- [Supported subset](../reference/supported-subset.md)
