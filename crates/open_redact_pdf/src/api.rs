use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pdf_graphics::Size;
use pdf_objects::limits::{Limit, within};
use pdf_objects::{
    PageInfo, ParsedDocument, PdfResult, parse_pdf_with_credential, scan_signatures, shortened,
};
use pdf_redact::apply_redactions;
use pdf_targets::{NormalizedRedactionPlan, normalize_plan};
use pdf_text::{
    ExtractedPageText, analyze_page_text, search_page_regex, search_page_text_with_options,
};
use pdf_writer::save_document;
use serde::{Deserialize, Serialize};

use crate::error_details::{Remedy, remedy_for};

/// Normalized page size in PDF user-space units.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageSize {
    /// Page width after crop-box translation and page rotation normalization.
    pub width: f64,
    /// Page height after crop-box translation and page rotation normalization.
    pub height: f64,
}

impl From<Size> for PageSize {
    fn from(value: Size) -> Self {
        Self {
            width: value.width,
            height: value.height,
        }
    }
}

/// Extracted text content and geometry for a single page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageText {
    /// Zero-based page index.
    pub page_index: usize,
    /// Human-readable page text assembled from the supported extraction subset.
    pub text: String,
    /// Structured text items with bounding geometry suitable for later
    /// authoring tools, one per text-showing operation in the order the
    /// content stream draws them. An operation is not an operator: a `TJ`
    /// array yields one item per string element, so a single operator can
    /// produce several items. Draw order is not the order the items'
    /// `byte_start` offsets run in. Sorting by `byte_start` gets close to
    /// reading order, but only approximately: an item's byte range widens
    /// to cover anything visual ordering placed between its own first and
    /// last character, so two items' ranges can overlap and no sort of
    /// whole items can separate them.
    pub items: Vec<TextItem>,
}

/// Geometry for a single laid-out glyph, in normalized page space.
///
/// This is a stable projection of the engine's internal glyph record, not
/// the record itself: the internal one also carries the content-stream
/// coordinates the redaction rewriter needs (which operator, which byte
/// range, which Form XObject), and those are implementation detail that
/// must stay free to change.
///
/// Retrieved through [`PdfDocument::page_glyphs`], which is deliberately a
/// separate call from [`PdfDocument::extract_text`]: a dense page yields
/// one of these per glyph, so it is opt-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphInfo {
    /// The glyph's decoded text. A single character in the supported
    /// subset, held as a `String` so the type survives future decoding
    /// that maps one glyph to several characters. Empty when the font says
    /// the code has no text, and for the second place of a glyph that
    /// renderers draw in two; a target there still removes the glyph.
    pub text: String,
    /// Axis-aligned bounds of the glyph in normalized page space. As wide
    /// as the font's advance: character and word spacing after the glyph
    /// are not in it.
    pub bbox: Rect,
    /// The glyph's four corners in normalized page space, which unlike
    /// [`GlyphInfo::bbox`] keep the rotation and skew of the text matrix.
    pub quad: Quad,
    /// False when the glyph was drawn in text rendering mode 3 (invisible),
    /// as in the text layer of a scanned page. Invisible glyphs are
    /// reported because redaction still has to remove them, but they are
    /// excluded from extracted text and from search results.
    pub visible: bool,
    /// Raw advance width in 1/1000 em font units, before the text matrix,
    /// font size, and horizontal scaling are applied.
    pub width_units: f64,
}

/// What a document carries in the way of digital signatures.
///
/// A stable projection of the engine's internal signature scan, not the
/// scan itself: that one also carries the object references the strip
/// pass needs, which are implementation detail that must stay free to
/// change. Retrieved through [`PdfDocument::signatures`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSignatures {
    /// Signature structures a save would invalidate. Zero means no
    /// signature in the document currently protects anything.
    pub signed_count: usize,
    /// Signature fields that have never been signed. A placeholder left
    /// by an interrupted signing is not counted here: it has a value, it
    /// is simply a reservation.
    pub unsigned_field_count: usize,
    /// One entry per signature structure, signed or not, including the
    /// ones reachable only through the catalog's `/Perms`.
    pub fields: Vec<SignatureField>,
    /// Raw `/AcroForm /SigFlags`, `None` when absent. Evidence only:
    /// never the reason a document is refused.
    pub sig_flags: Option<i64>,
    pub has_perms_doc_mdp: bool,
    pub has_perms_ur3: bool,
    pub has_dss: bool,
    pub has_xfa: bool,
}

/// One signature-bearing structure of a document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureField {
    /// Fully-qualified `/T` chain joined with `.`; `None` when the field
    /// carries no `/T`, which is legal, and for a signature reached only
    /// through the catalog's `/Perms`, which has no field at all.
    pub name: Option<String>,
    /// True when this structure covers bytes a save would relocate.
    pub signed: bool,
    pub kind: SignatureKind,
    /// The signature dictionary's `/SubFilter`, which names the format of
    /// the blob rather than anything about its validity.
    pub sub_filter: Option<String>,
    /// A certification signature's `/DocMDP` `/TransformParams` `/P`: 1,
    /// 2 or 3, saying how much change the certifier permitted.
    pub doc_mdp_permissions: Option<i64>,
    /// The page the signature's first widget is on, `None` when it has no
    /// widget or when no page lists it.
    pub page_index: Option<usize>,
    /// The widget's rectangle in normalized page space, the same frame
    /// [`GlyphInfo::bbox`] and match quads use. `Some` only when
    /// [`SignatureField::page_index`] is: a widget no page lists has no
    /// page box to normalize against, and reporting its raw rectangle
    /// would put two coordinate systems in one field.
    ///
    /// Geometry is never what detection depends on. A signature with a
    /// zero-sized widget, or with no widget at all, protects exactly as
    /// much as one that draws a stamp.
    pub bbox: Option<Rect>,
}

/// Parsed PDF document handle used for inspection, redaction, and save.
pub struct PdfDocument {
    parsed: ParsedDocument,
    /// What each call may take, from the one that opened the document on.
    limits: ResourceLimits,
    /// What the document takes of [`ResourceLimits::memory`].
    held: usize,
    /// Per-page cached results of [`analyze_page_text`]. Successive
    /// `extract_text` / `search_text` calls on the same page reuse the
    /// cached extraction instead of walking the content stream again;
    /// `apply_redactions` clears the cache since the underlying content
    /// streams are about to be rewritten. It holds no more glyphs than one
    /// page may have, because a file can have any number of large pages.
    text_cache: Mutex<HashMap<usize, Arc<ExtractedPageText>>>,
}

impl PdfDocument {
    /// Opens an unencrypted PDF from raw bytes, or an encrypted PDF
    /// whose user password is empty. For encrypted PDFs that require a
    /// user- or owner-supplied password, use
    /// [`PdfDocument::open_with_password`].
    pub fn open(bytes: &[u8]) -> PdfResult<Self> {
        Self::open_with_password(bytes, b"")
    }

    /// Opens an encrypted PDF from raw bytes using the supplied password.
    /// The password is tried first as the user password, then as the
    /// owner password; if neither authenticates, the function returns
    /// [`pdf_objects::PdfError::InvalidPassword`]. For unencrypted
    /// documents the password is ignored.
    pub fn open_with_password(bytes: &[u8], password: &[u8]) -> PdfResult<Self> {
        let credential = PdfCredential::Password(password);
        Self::open_with_limits(bytes, credential, ResourceLimits::default())
    }

    /// Opens an Adobe.PubSec-encrypted PDF using the recipient's X.509
    /// certificate and matching RSA private key, both DER-encoded
    /// (PKCS#8 for the private key, the standard form returned by most
    /// browser key-management APIs). Returns
    /// [`pdf_objects::PdfError::InvalidPassword`] when no recipient blob
    /// in the PDF unwraps with the supplied private key. For
    /// password-encrypted documents this returns
    /// [`pdf_objects::PdfError::Unsupported`]: use
    /// [`PdfDocument::open_with_password`]. An unencrypted document
    /// opens, and the certificate is ignored.
    pub fn open_with_certificate(
        bytes: &[u8],
        cert_der: &[u8],
        private_key_der: &[u8],
    ) -> PdfResult<Self> {
        let credential = PdfCredential::Certificate {
            cert_der,
            private_key_der,
        };
        Self::open_with_limits(bytes, credential, ResourceLimits::default())
    }

    /// Opens a PDF under limits of the caller's choice instead of the
    /// defaults, which every later call on the document keeps to as well.
    ///
    /// A document that passes one is refused with
    /// [`PdfError::LimitExceeded`], which names the limit. Raise the ones a
    /// known document needs; lower them where less memory is there than the
    /// defaults count on. That is one gigabyte natively. The memory of the
    /// WebAssembly module was measured to grow to 1.5 GB at most. An
    /// unencrypted document takes any credential.
    pub fn open_with_limits(
        bytes: &[u8],
        credential: PdfCredential<'_>,
        limits: ResourceLimits,
    ) -> PdfResult<Self> {
        let parsed = within(&limits, || parse_pdf_with_credential(bytes, credential))?;
        Ok(Self {
            held: parsed.memory(),
            parsed,
            limits,
            text_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Runs one call under the limits, with the document in memory.
    fn within_limits<T>(&self, work: impl FnOnce() -> PdfResult<T>) -> PdfResult<T> {
        within(&self.limits, || {
            limits::charge(Limit::Memory, self.held)?;
            work()
        })
    }

    /// The limits the document was opened with.
    pub fn limits(&self) -> &ResourceLimits {
        &self.limits
    }

    /// Returns the number of pages in the parsed document.
    pub fn page_count(&self) -> usize {
        self.parsed.pages.len()
    }

    /// Returns the normalized page size for a zero-based page index.
    pub fn page_size(&self, page_index: usize) -> PdfResult<PageSize> {
        let page = self
            .parsed
            .pages
            .get(page_index)
            .ok_or(pdf_objects::PdfError::InvalidPageIndex(page_index))?;
        Ok(page.page_box.size().into())
    }

    /// Extracts page text and geometry for the current supported subset,
    /// in visual reading order.
    pub fn extract_text(&self, page_index: usize) -> PdfResult<PageText> {
        self.extract_text_with_options(page_index, &ExtractOptions::default())
    }

    /// Extracts page text and geometry for the current supported subset,
    /// choosing the order the text is assembled in.
    ///
    /// The option changes `text` only. `items`, including their text,
    /// their geometry, and their `byte_start` / `byte_end`, are identical in
    /// both modes, because an item's offsets record where its glyphs
    /// landed *visually*, which is a property of the page and not of the
    /// string this call happened to return.
    ///
    /// So with [`TextOrder::Visual`] (the default, and what
    /// [`PdfDocument::extract_text`] returns) `text.get(byte_start..byte_end)`
    /// slices the string in this same [`PageText`]. With
    /// [`TextOrder::ContentStream`] it does not: the offsets still index
    /// the visual string, which that call did not return. Callers that
    /// want both the content-stream string and sliceable offsets should
    /// call [`PdfDocument::extract_text`] for the second.
    pub fn extract_text_with_options(
        &self,
        page_index: usize,
        options: &ExtractOptions,
    ) -> PdfResult<PageText> {
        let extracted = self.cached_page_text(page_index)?;
        let text = match options.order {
            TextOrder::Visual => extracted.text.clone(),
            TextOrder::ContentStream => extracted.content_order_text.clone(),
        };
        Ok(PageText {
            page_index,
            text,
            items: extracted.items.clone(),
        })
    }

    /// Returns per-glyph geometry for a page, in the order the content
    /// stream draws the glyphs.
    ///
    /// That is *not* the visual reading order [`PdfDocument::extract_text`]
    /// returns. Draw order is the order the glyphs exist in, so it can
    /// carry every glyph, including the invisible ones that visual
    /// ordering has no row for. Callers that want reading order should
    /// read [`PageText::text`], which is already in it, or sort
    /// [`PageText::items`] by [`TextItem::byte_start`]. The items are in
    /// draw order too; only their offsets carry the visual order.
    ///
    /// Separate from `extract_text` on purpose: a dense page returns
    /// thousands of these, so paying for them should be a decision, not a
    /// side effect of asking for the text. The result is derived from the
    /// same cached extraction, so calling both costs one page walk.
    pub fn page_glyphs(&self, page_index: usize) -> PdfResult<Vec<GlyphInfo>> {
        let extracted = self.cached_page_text(page_index)?;
        Ok(extracted
            .glyphs
            .iter()
            .map(|glyph| GlyphInfo {
                text: if glyph.has_text {
                    glyph.text.to_string()
                } else {
                    String::new()
                },
                bbox: glyph.bbox,
                quad: glyph.quad,
                visible: glyph.visible,
                width_units: glyph.width_units,
            })
            .collect())
    }

    /// Reports the document's signature structures: how many of them a
    /// save would invalidate, how many signature fields are still blank,
    /// and one [`SignatureField`] per structure.
    ///
    /// Computed on demand and never cached, unlike page text.
    /// [`PdfDocument::apply_redactions`] can remove signatures, so a
    /// cached answer would go stale exactly the way a cached extraction
    /// does, which is why that call clears `text_cache`. The walk is
    /// read-only and touches the field tree rather than any page, so
    /// recomputing it costs a fraction of one page extraction.
    ///
    /// This is the pre-check for [`PdfDocument::save`]: a full-save
    /// rewrite renumbers every object and moves every offset, so no
    /// signature in the document survives a round trip.
    pub fn signatures(&self) -> PdfResult<DocumentSignatures> {
        let scan = self.within_limits(|| scan_signatures(&self.parsed.file, &self.parsed.pages))?;
        Ok(DocumentSignatures {
            signed_count: scan.signed_count(),
            unsigned_field_count: scan.unsigned_field_count(),
            fields: scan
                .entries
                .iter()
                .map(|entry| SignatureField {
                    name: entry.name.clone(),
                    signed: entry.signed,
                    kind: entry.kind,
                    sub_filter: entry.sub_filter.clone(),
                    doc_mdp_permissions: entry.doc_mdp_permissions,
                    page_index: entry.page_index,
                    bbox: entry.bbox,
                })
                .collect(),
            sig_flags: scan.sig_flags,
            has_perms_doc_mdp: scan.perms_doc_mdp.is_some(),
            has_perms_ur3: scan.perms_ur3.is_some(),
            has_dss: scan.dss_ref.is_some(),
            has_xfa: scan.has_xfa,
        })
    }

    /// Searches page text in visual glyph order and returns page-space match geometry.
    ///
    /// Matching is case-insensitive, and whitespace-insensitive in both
    /// directions: a query's own whitespace runs collapse to one space,
    /// and so do the page's, so a query matches across a line break
    /// without knowing where the break fell.
    pub fn search_text(&self, page_index: usize, query: &str) -> PdfResult<Vec<TextMatch>> {
        self.search_text_with_options(page_index, query, &SearchOptions::default())
    }

    /// Searches page text under caller-chosen options.
    ///
    /// See [`SearchOptions::word_boundary`] for the one knob and for what
    /// it does at a match whose own edges are not alphanumeric.
    pub fn search_text_with_options(
        &self,
        page_index: usize,
        query: &str,
        options: &SearchOptions,
    ) -> PdfResult<Vec<TextMatch>> {
        let extracted = self.cached_page_text(page_index)?;
        self.within_limits(|| Ok(search_page_text_with_options(&extracted, query, options)))
    }

    /// Searches page text with a regular expression and returns
    /// page-space match geometry.
    ///
    /// Unlike [`PdfDocument::search_text`], which folds case on both
    /// sides, the pattern runs against the page's text in its own case,
    /// so `[A-Z]` matches the capitals the page draws and `(?i)` is how
    /// case-insensitive matching is asked for.
    ///
    /// The haystack is one line: whitespace runs and line breaks are
    /// already collapsed to single spaces, so `\s` only ever matches a
    /// single space. Page text therefore contains no newline at all, and
    /// a pattern that can *only* match text containing one is rejected
    /// rather than silently finding nothing. The test reads what the
    /// pattern compiled to, so it refuses `\n`, `\x0a`, `[\n]` and
    /// `foo\nbar`, while everything with a newline-free match is
    /// accepted, `[^\n]+`, `.`, `(?s).`, `\s`, `\d`, `\D`, `\w` and `\W`
    /// included. Should a construct evade the analysis, the only
    /// consequence is that it finds nothing, which is also what happens
    /// to a pattern spelling a tab, a carriage return or a no-break
    /// space: those collapse to a plain space too, and are not refused.
    ///
    /// Backreferences and lookaround do not compile, and neither do the
    /// Unicode property classes `\p{...}` and `\P{...}` in the shipped
    /// browser bundle, whose regex build omits those tables. All of them
    /// say so rather than matching nothing.
    ///
    /// [`SearchOptions::word_boundary`] filters the matches the pattern
    /// found, and is defined over [`char::is_alphanumeric`] rather than
    /// the regex crate's `\b`, which counts `_` as a word character.
    ///
    /// The size cap bounds the compiled program, not the search: a small
    /// pattern can pass it and still take seconds on a large page, so
    /// call this off any thread that has to stay responsive.
    ///
    /// See [`pdf_text::search_page_regex`] for the full behaviour.
    ///
    /// # Errors
    ///
    /// [`pdf_objects::PdfError::UnsupportedOption`] when the pattern fails to compile,
    /// when its compiled form is too large, or when every match it could
    /// have would contain a newline.
    pub fn search_regex(
        &self,
        page_index: usize,
        pattern: &str,
        options: &SearchOptions,
    ) -> PdfResult<Vec<TextMatch>> {
        let extracted = self.cached_page_text(page_index)?;
        self.within_limits(|| search_page_regex(&extracted, pattern, options))
    }

    /// Applies a redaction plan to the opened document.
    ///
    /// It succeeds as a whole or changes nothing: after an error the
    /// document is what it was before the call, and can be saved, read or
    /// redacted with another plan. The work is done on a copy that shares
    /// with the document whatever the apply does not change.
    ///
    /// A target that cannot be used is a [`PdfError::UnsupportedOption`]: one
    /// without an extent, or with a coordinate that is no number or more than
    /// 10^12 from the origin.
    pub fn apply_redactions(&mut self, plan: pdf_targets::RedactionPlan) -> PdfResult<ApplyReport> {
        let normalized = self.normalize_plan(plan)?;
        let ParsedDocument { file, pages, .. } = &mut self.parsed;
        let result = within(&self.limits, || {
            limits::charge(Limit::Memory, self.held)?;
            apply_redactions(file, pages, &normalized)
        });
        let mut report = result.map_err(|error| self.without_a_vain_remedy(error))?;
        for warning in &mut report.warnings {
            *warning = shortened(warning);
        }
        self.held = self.parsed.memory();
        // Content streams have been rewritten, so any cached extraction
        // from before the plan applied is stale.
        if let Ok(mut cache) = self.text_cache.lock() {
            cache.clear();
        }
        Ok(report)
    }

    fn cached_page_text(&self, page_index: usize) -> PdfResult<Arc<ExtractedPageText>> {
        if let Ok(cache) = self.text_cache.lock() {
            if let Some(entry) = cache.get(&page_index) {
                return Ok(entry.clone());
            }
        }
        let page = self.get_page(page_index)?;
        let extracted =
            self.within_limits(|| analyze_page_text(&self.parsed.file, page_index, page))?;
        let extracted = Arc::new(extracted);
        if let Ok(mut cache) = self.text_cache.lock() {
            let held: usize = cache.values().map(|page| page.glyphs.len()).sum();
            if (held + extracted.glyphs.len()) as u64 > self.limits.glyphs {
                cache.clear();
            }
            cache.insert(page_index, extracted.clone());
        }
        Ok(extracted)
    }

    /// Saves the current document state as a new deterministic full-save PDF.
    ///
    /// **This invalidates every digital signature the document carries**,
    /// whether or not anything was redacted. A full save re-emits every
    /// object at a fresh byte offset, so the absolute offsets a
    /// `/ByteRange` names stop describing the file; a hex `/Contents`
    /// token also comes back as a literal string of a different length,
    /// and any `Prev` chain is flattened away. Saving is therefore
    /// destructive to a signature in three independent ways, and an
    /// incremental-update writer is the only shape that could preserve
    /// one.
    ///
    /// It is permitted rather than refused on purpose: refusing here
    /// would make the engine unable to round-trip a signed document for
    /// inspection, and this call returns bytes rather than a report, so
    /// there is no channel through which it could warn. Call
    /// [`PdfDocument::signatures`] before saving to know whether that
    /// matters for a given document. [`PdfDocument::apply_redactions`]
    /// does refuse, because it has a plan to opt into and a report to
    /// speak through.
    pub fn save(&self) -> PdfResult<Vec<u8>> {
        self.within_limits(|| save_document(&self.parsed.file))
    }

    fn normalize_plan(
        &self,
        plan: pdf_targets::RedactionPlan,
    ) -> PdfResult<NormalizedRedactionPlan> {
        let sizes = self
            .parsed
            .pages
            .iter()
            .map(|page| page.page_box.size())
            .collect::<Vec<_>>();
        // All that can be wrong with a plan is its values. `Parse` would say
        // that the document cannot be read.
        let plan = normalize_plan(plan, &sizes).map_err(|error| match error {
            PdfError::Parse(reason) => PdfError::UnsupportedOption(reason),
            other => other,
        })?;
        let mut points = plan
            .targets
            .iter()
            .flat_map(|target| &target.quads)
            .flat_map(|quad| quad.points);
        // Not the bounds, in which a coordinate that is no number is lost.
        let is_usable = |value: f64| value.abs() <= MAX_TARGET_COORDINATE;
        if !points.all(|point| is_usable(point.x) && is_usable(point.y)) {
            return Err(PdfError::UnsupportedOption(format!(
                "redaction target coordinates must be numbers from -{MAX_TARGET_COORDINATE} to \
                 {MAX_TARGET_COORDINATE}"
            )));
        }
        Ok(plan)
    }

    /// The refusal of a signed document names the option that accepts one. An
    /// XFA form is refused under that option too, so it is said at once.
    fn without_a_vain_remedy(&self, error: PdfError) -> PdfError {
        let PdfError::Unsupported(feature) = &error else {
            return error;
        };
        if remedy_for(feature) != Some(Remedy::AllowInvalidatingSignatures) {
            return error;
        }
        match (self.signatures(), feature.rsplit_once("; set ")) {
            (Ok(signatures), Some((reason, _))) if signatures.has_xfa => {
                PdfError::Unsupported(format!(
                    "{reason}; the document carries an /AcroForm /XFA as well, which no plan \
                     option accepts together with a signature"
                ))
            }
            _ => error,
        }
    }

    fn get_page(&self, page_index: usize) -> PdfResult<&PageInfo> {
        self.parsed
            .pages
            .get(page_index)
            .ok_or(pdf_objects::PdfError::InvalidPageIndex(page_index))
    }
}

/// How far from the origin a target may reach. Much further out a number no
/// longer holds a place to a point, and one the engine writes cannot be read.
const MAX_TARGET_COORDINATE: f64 = 1e12;

pub use pdf_graphics::{Point, Quad, Rect};
pub use pdf_objects::signatures::SignatureKind;
pub use pdf_objects::{PdfCredential, PdfError, ResourceLimits, limits};
pub use pdf_redact::{ApplyReport, OverlayLabelClip, RemovedSignature, TargetReport};
pub use pdf_targets::{
    FillColor, RedactionMode, RedactionPlan, RedactionTarget, UnsupportedImageFallback,
};
pub use pdf_text::{ExtractOptions, SearchOptions, TextItem, TextMatch, TextOrder};
