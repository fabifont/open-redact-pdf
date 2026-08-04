# Changelog

All notable changes to this project are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to pre-1.0 [Semantic Versioning](https://semver.org/spec/v2.0.0.html):
under `0.x.y`, every minor bump may include behavioural changes that callers should review.

## [0.11.0] — 2026-08-04

### Added

- **objects**: Scan the signature field tree
- **api**: Expose document signature inspection
- **redact**: Refuse signed documents unless invalidation is allowed
- **sdk**: Surface signature removal in the report and demo

### Fixed

- **writer**: Keep signature dictionaries out of object streams
- **writer**: Keep nested signature dictionaries direct and tighten the guard tests
- **objects**: Refuse a signature blob with no byte range and pin the predicate edges
- **redact**: Refuse when a signature survives the strip through a live back-reference

### Changed

- **redact**: Rename the reachability sweep to its real scope

## [0.10.0] — 2026-08-04

### Added

- **redact**: Mask LZW, RunLength, ASCII85 and ASCIIHex image streams
- **redact**: Mask 1, 2 and 4 bit per component images
- **redact**: Mask Indexed and ICCBased images
- **objects**: Decode CCITTFaxDecode image streams
- **targets**: Add unsupportedImageFallback plan option defaulting to error
- **demo**: Expose the unsupported image fallback toggle

### Fixed

- **redact**: Resolve image colour space references before deciding mask support
- **redact**: Treat null colour space entries as absent when resolving images
- **redact**: Keep packed mask offsets from wrapping on 32-bit targets
- **redact**: Honour /Decode when computing image mask samples
- **redact**: Do not report an exact palette hit as approximated
- **objects**: Reject CCITT streams whose geometry disagrees with the image dict
- **redact**: Mask the alpha channel of partially redacted images
- **redact**: Prune the stale resources dict left by an indirect XObject rewire
- **redact**: Stop stranded resource rewrites from shipping unmasked originals
- **redact**: Prune the original of a copy-on-write redacted Form
- **redact**: Report retained inner Form originals individually
- **text**: Resolve indirect XObject maps during extraction
- **redact**: Resolve indirect Form attributes on the apply path
- **text**: Resolve indirect elements in font and form attribute arrays
- **redact**: Pin the geometry fallback and state the preflight residuals honestly
- **redact**: Clamp degenerate image overlaps to a single pixel
- **redact**: Reject image dimensions that overflow the pixel grid
- **redact**: Reject oversized dimensions when resolving image specs
- **content**: Round-trip inline images on redacted pages
- **redact**: Pre-flight the remaining dictionary readable blockers

### Changed

- **targets**: Derive Default for RedactionPlan
- **redact**: Mask image samples at native bit depth

### Build

- Fail the differential harness when oracles are missing

## [0.9.0] — 2026-08-03

### Added

- **text**: Coalesce match quads along the line direction
- **text**: Join hyphenated and dash split words in the search index
- **text**: Add word boundary search option across the api
- **text**: Add regex search over a case preserving index

### Fixed

- **text**: Reject only patterns that can match a newline
- **text**: Decode type1c builtin encodings for fonts without an encoding entry

### Changed

- **text**: Record visual line membership on extracted pages
- **text**: Extract shared match recovery from literal search

### Build

- Add size tuned release profile and wasm bundle budget
- **ci**: Run the differential harness as an advisory job
- **ci**: Gate the wasm bundle size on the release build

## [0.8.0] — 2026-08-02

### Added

- **text**: Return visual reading order from text extraction
- **text**: Redefine item offsets as byte ranges into the visual text
- Expose per glyph geometry through the facade and sdk

### Fixed

- Give orp-devtool bounded error kinds and a single argv scan
- **text**: Apply word spacing only to single byte code 32
- **text**: Cluster visual lines along the glyph baseline direction
- **text**: Order visual lines stably across writing angles
- **text**: Choose the page reading frame by total glyph weight
- **text**: Lower the word gap threshold to the measured plateau
- Re-export TextItem from the facade
- **text**: Give match quad coalescing a total order
- **ts-sdk**: Drop the inert vendor module declaration

## [0.7.0] — 2026-08-01

### Added

- **targets**: Add optional per-target label to redaction targets
- **redact**: Add Helvetica metrics and width fitted label sizing
- **redact**: Stamp per-target overlay labels with clipping and reporting
- **ts-sdk**: Expose per-target labels and overlay report fields

### Fixed

- **redact**: Count unsupported image fallbacks separately and warn
- **redact**: Refresh page resources after overlay font registration
- **redact**: Encode overlay labels as WinAnsi and reject unencodable text
- **ts-sdk**: Expose masked and unsupported image counters in ApplyReport
- **redact**: Correct Helvetica paren widths in overlay metrics
- **redact**: Report vertically clipped labels and pin overlay clip structure
- **targets**: Reject labels and overlay text in erase mode
- **redact**: Use exact Helvetica widths for the WinAnsi upper range
- **redact**: Preserve copy-on-write image masks when registering overlay fonts
- **redact**: Reject intersecting Form-contained images and over-depth Form recursion explicitly
- **redact**: Clip and orient labels in a concrete target quad with AFM ink metrics

## [0.6.0] — 2026-05-02

### Added

- **text**: Anchor-based visual line grouping for dense layouts
- **writer**: Mirror cross-reference shape on save (xref streams + ObjStm)
- **crypto**: Add Adobe.PubSec public-key security handler
- **redact**: Partial Image XObject rewriting

### Fixed

- **demo-web**: Pass password to pdfjs preview for encrypted PDFs
- **text**: Stricter width rejection and remove search quad padding
- **redact**: Three composition bugs in partial Image XObject rewriting
- **redact**: Isolate overlay from page-level graphics state

## [0.5.0] — 2026-04-23

### Added

- **pdf_objects**: Support LZWDecode filter with EarlyChange 0/1
- **pdf_objects**: Support RunLengthDecode filter
- **pdf_redact**: Accept BX/EX compatibility sections around unknown ops
- **api**: Cache per-page text extraction and invalidate on redaction
- **pdf_objects**: Resolve indirect /Length references for stream framing
- **pdf_text**: Support /Encoding /MacRomanEncoding for simple fonts
- **pdf_text**: Support /Encoding /StandardEncoding for simple fonts

### Fixed

- **pdf_text**: Split 1pt-apart rows in line grouping against float epsilon

## [0.4.0] — 2026-04-22

### Added

- **pdf_objects**: Authenticate user and owner passwords for RC4
- **api**: Thread password through PdfDocument, WASM, and TS SDK
- **pdf_objects**: Add AES-128-CBC primitive and crypt-filter resolution
- **pdf_objects**: Decrypt Standard Security Handler V=4 R=4 (AES-128)
- **pdf_objects**: Add AES-256 primitives and V=5 handler
- **demo**: Password prompt for encrypted PDFs
- **pdf_redact**: Opt-in sanitization of hidden OCG content
- **demo**: Toggle for sanitizeHiddenOcgs in the redaction plan sidebar
- **pdf_objects**: Support ASCII85Decode, ASCIIHexDecode, and filter chains

### Fixed

- **pdf_text**: Compose text-matrix updates in text space

## [0.3.0] — 2026-04-21

### Added

- **pdf_objects**: Decrypt Standard Security Handler V=1/2 R=2/3 (RC4, empty password)

## [0.2.0] — 2026-04-21

### Added

- **parser**: Support xref streams and object streams
- **pdf_text**: Decode simple fonts via ToUnicode and WinAnsiEncoding
- **pdf_text**: Recurse into Form XObjects for text extraction
- **pdf_redact**: Narrow Form XObject error to intersecting targets only
- **pdf_redact**: Include v and y curve shorthands in path bounds
- **pdf_text**: Resolve /Encoding /Differences through a glyph-name table
- **pdf_objects**: Support TIFF predictor (Predictor 2)
- **pdf_redact**: Refuse redaction of documents with hidden OCG layers
- **pdf_redact**: FlateDecode-compress rewritten content streams
- **pdf_redact**: Rewrite Form XObject content on intersecting redactions
- **api**: Report form_xobjects_rewritten from applyRedactions
- **pdf_redact**: Stamp overlayText labels in redact mode
- **pdf_redact**: Recurse into nested Form XObjects on redaction
- **pdf_redact**: Neutralize paint and images inside redacted Forms
- **demo**: Surface form_xobjects_rewritten in the redaction report

## [0.1.0] — 2026-04-11

### Added

- Add browser-first PDF redaction MVP
- **demo**: Auto-rebuild wasm artifacts and improve search overlay
- **pdf_text**: Sort search results in visual glyph order
- Add strip, redact, and erase redaction modes
- **demo**: Add collapsible pages, zoom controls, and improve variable names
- Expand operator allow-list and surface errors in sidebar
- **parser**: Support incremental PDF update chains via Prev pointer

### Fixed

- **demo**: Decouple rendering from text extraction
- **demo**: Clone pdf bytes before pdf.js loads
- Correct demo preview rendering and Type0 search redaction
- Correct search result rendering and graphics operator handling
- Correct saved-PDF overlay placement and browser download
- Resolve critical redaction integrity, security, and correctness issues
- Address remaining pre-release risks across engine, CI, SDK, and demo
- **demo**: Prevent double-free of PdfHandle on reload after redaction
- Correct glyph bounding box overlap and overhaul demo components
- **demo**: Allow page scroll overflow and fix collapsed page display
- **demo**: Keep collapsed page header at full width
- **demo**: Size collapsed page header to match rendered canvas width
- Defer object removal to prevent crash on shared objects across pages
- Support ExtGState fonts and correct BT and q/Q text state behavior
- **pdf_content**: Parse dict operands and skip inline images in content streams
- Correct cm operator CTM concatenation order per PDF spec
- **pdf_text**: Correct search index byte-vs-char offset mapping
- **release**: Require a tag for manual runs

### Changed

- **demo**: Simplify collapsed header layout using gap

### Build

- Run wasm build from root build script
- Add npm and crates.io release workflow
- Add Cloudflare Pages demo deployment and fix internals doc inaccuracies
- Fix cargo fmt violations and update CI action versions
- Fix wrangler-action package manager conflict in deploy workflow
- Opt into Node.js 24 runtime across all GitHub Actions workflows
- Add rust-toolchain, justfile, prettier, and cache wasm-pack in CI
- **ts-sdk**: Rename npm package to @fabifont/open-redact-pdf
- **crates**: Rename workspace packages for publishing
- **release**: Publish crates in dependency order


