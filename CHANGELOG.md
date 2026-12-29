# Changelog

All notable changes to this project are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to pre-1.0 [Semantic Versioning](https://semver.org/spec/v2.0.0.html):
under `0.x.y`, every minor bump may include behavioural changes that callers should review.

## [0.12.0] — 2026-12-29

**Redact again what matters.** Versions up to 0.11.0, with 0.6.0 the last one published before this, could draw a box and leave the text under it in the file, where anyone who copies or extracts the text can read it. There was no warning. It happened:

- in fonts that do not state their widths, which are common in generated files, and in spaced, mirrored or unusually encoded text;
- on pages turned by 90 or 270 degrees, and on some cropped ones: the box removed something else, or nothing;
- in Forms and images that are drawn at several places, and in text drawn as outlines;
- beside the page itself: in descriptions for screen readers, comments, form fields, thumbnails, patterns, and layers that are switched off.

They could also damage what nobody asked for: table lines and fills went whole, text beside a box moved, and an image or page that another page shares disappeared. A file that an older version wrote is not repaired by an upgrade: redact it again from the original.

0.12 fixes the causes that are known. It also checks every result before it returns it: what was removed, what stayed and where, that nothing is left under a target, and that the page does not say the removed text elsewhere. A result that fails is refused, and an apply that fails for any reason leaves the document as it was. A check cannot find everything; [the security model](docs/security-model.md#current-limitations) says what it misses.

**What breaks**, and what to do. [Migrating to 0.12](docs/guides/migrating-to-0.12.md) has the details and a checklist.

- **Errors.** The SDK throws subclasses of `PdfError` instead of strings. Catch them by class or `kind`; the former string is `message`. In Rust `PdfError` has the new variants `VerificationFailed` and `LimitExceeded`.
- **Coordinates** on pages with `/Rotate` 90 or 270, an inherited or oversized `/CropBox`, or `/UserUnit` are now those a viewer shows. Remove corrections of your own, and make stored plans for such pages again.
- **Glyph, item and match boxes** leave out the spacing after a letter, use the real widths of the standard fonts, and are slanted for slanted text. Draw the quads as polygons, and compute stored boxes again.
- **Boxes with a margin** take more letters of the rows beside them, because a glyph is tested as high as its ink. Set `minGlyphOverlap: 0.2` for boxes drawn by hand; leave it out for targets from a search.
- **Text and search.** Extracted text and the offsets into it change, and a search finds more. Throw stored offsets away.
- **Names** in a plan, a target or options that do not exist are refused. Keep an `id` of your own out of the targets.
- **The report** has the removed text of each target in `targets`. Show it to the person who redacts, and never log it.
- **New warnings** say where removed text is still quoted, which box removed nothing, and what was kept. Show them, and do not match on their words.
- **Removed along**: the form field and value behind a widget, descriptions of what goes, and the thumbnail and private data of a changed page.
- **Left alone**: what no box touches. A copy of the removed text in a Form beside the box, in something the page lists, such as a pattern beside the box, or in the name of a layer gives a warning and stays. So does a picture in a soft mask when nothing that a box touches is painted through the mask.
- **Rust types**: new fields in `Glyph`, `ApplyReport`, `RedactionPlan`, `NormalizedRedactionPlan` and `PageBox`; `PdfFile::objects`, `PdfStream::data` and `PageInfo::resources` are shared types; `save_document` returns a `Result`; `ContentStream::decoded` and `ParsedPageContent::bytes` are gone.

**What is refused now**, always with a reason: a comment or form field that still says removed text, or a kept annotation on a target that shows it (the error has its place, so you can offer to redact it too); fonts whose widths the file does not give, composite fonts without `/Encoding` or with a CMap based on another one, vertical writing and unmapped codes; text or pictures in a tiling pattern or soft mask that a target takes paint from, also with `unsupportedImageFallback` when a stamp is drawn with the same mask; layers hidden in ways 0.11 did not notice; numbers PDF does not have; and documents beyond the limits, or whose redacted file would be.

**New options.** `minGlyphOverlap` (0 to 0.2, default 0) spares letters that a loose box only touches from the row above or below. `stripNavigation` removes the outline, named destinations and page labels. `openPdfWithLimits` and `open_with_limits` change the [limits on memory and work](docs/reference/supported-subset.md#limits); one that is passed is a `PdfLimitError`. A file made for it can take many seconds until then: run the engine in a worker that you can end.

**What it still cannot do**: text in Type3 fonts and images inside Forms under a target are refused, and scans cannot be searched. Text on other pages, in attached files and in the names of tags and fonts is not looked at. [Known limitations](docs/internals/13-limitations.md) has the full list.

**The browser bundle grew** from 572,096 to about 659,000 bytes gzipped. The fixes, the check of every result and the limits cost more than that; a better build took the rest back.

A `fix` below can also be about something that no released version had.

### Added

- **text**: Record on each glyph which placement of a Form drew it
- **targets**: Honour minGlyphOverlap
- **redact**: Strip outlines, destination names and page labels
- **redact**: Leave the document unchanged when an apply fails
- **redact**: Check the result of an apply before returning it
- **redact**: Report what each target removed
- **Breaking.** **objects**: One budget for everything a file can multiply
- **Breaking.** **wasm**: Typed errors, and the per-target report in the SDK: the SDK throws Error subclasses instead of strings. The former string is the message.
- **orp-devtool**: Plan options as flags and typed refusals
- **demo**: What each box removed, and refusals in plain words
- **Breaking.** **ts-sdk**: Refuse names and page indexes that do not exist: a plan, target or options object with a name of the caller's own, such as an `id`, is refused.

### Fixed

- **shared**: Keep the bytes of a name that is not UTF-8
- **objects**: Escape names used as dictionary keys
- **objects**: Write cross-reference entries that match their objects
- **objects**: Keep small numbers at six significant digits
- **shared**: Keep deleted and replaced objects out of the document
- **text**: Refuse an unsupported font where its text is shown
- **text**: Read CMaps by their syntax and follow embedded /Encoding CMaps
- **text**: Take advance widths from the file or the AFM, never from a guess
- **text**: Bound what the ranges of a ToUnicode CMap expand to
- **text**: Lay out tabs, em dashes and Symbol as the renderers do
- **text**: Count character and word spacing in the place a removed glyph held
- **text**: Separate the pen advance, the layout box and the selection box of a glyph
- **graphics**: Ignore an unmatched Q as renderers do
- **text**: Scope fonts, resources and saved states as renderers do
- **text**: Refuse Forms nested more than 16 deep instead of skipping them
- **text**: Make the selection box as high as the ink of its character
- **text**: Keep a large font bounding box out of the rows of a text font
- **text**: Cover the tail of an italic f and accents on tall letters
- **text**: Remove text after a Q in a text object where any renderer draws it
- **Breaking.** **graphics**: Make page space the page a viewer displays: page sizes, targets, and text, search and signature geometry change on such pages; all others keep their coordinates. A point (x, y) on a /Rotate 90 or 270 page is now (width - x, height - y). Callers that compensated must stop, and stored plans for such pages must be made again. PageBox has a new field, user_unit.
- **objects**: Read indirect annotation and content arrays
- **demo**: Draw targets where the engine reads them
- **targets**: Test targets against shapes, not bounding boxes
- **targets**: Apply targets outside the visible page area
- **graphics**: Keep a nearly repeated corner from hiding a target
- **targets**: Cap the side bearing by the height of the glyph
- **objects**: Pass over annotation entries that are no annotation
- **shared**: Scale the stroke width by the user unit
- **objects**: Refuse numbers PDF does not have
- **objects**: Bound what the numbers in a file can cost
- **objects**: Write sparse cross-reference tables as subsections
- **objects**: Drop the linearization dictionary on load
- **text**: Resolve references inside the /W of a CID font
- **objects**: Halve the rows cross-reference streams may hold
- **objects**: Keep the free numbers of a cross-reference table as bits
- **objects**: Leave the strings of a cross-reference stream alone
- **writer**: Refuse to save objects above the highest number
- **objects**: Decode a content stream once and pay for every filter
- **objects**: Pay for values by the memory they take
- **objects**: Charge the list an array grows in
- **content**: End names at braces and keep a # that is no escape
- **redact**: Hold the place of what ' and " lose
- **redact**: Draw unbalanced pages as they were, with the mark on the target
- **redact**: Write the matrices of marks and labels in full
- **redact**: Rewrite text operators in one pass
- **redact**: Keep Forms, soft masks and patterns from hiding the mark
- **redact**: Leave out an EMC that ends nothing
- **shared**: An XObject that is not in the file draws nothing
- **redact**: Redact a Form at each place it is drawn and leave no original behind
- **redact**: Mask the pixels of an image under each target and nothing between
- **redact**: Remove popups with their notes and find annotations that stay upright
- **redact**: Leave alternates and private data out of a redacted copy
- **redact**: Refuse a Form that draws itself by a name of its caller
- **redact**: Mask an image at each place by the targets there
- **redact**: Pair fields and popups with what names them from either side
- **redact**: Cut paths at the target instead of dropping them
- **redact**: Cut overlapping targets out of a path without leaving outlines that cancel
- **redact**: Leave no hairline behind where a path is cut
- **redact**: Cut strokes of no width and thick ones under many targets
- **redact**: Remove letters left out of a filled shape whole
- **redact**: Write the pieces of a line with caps in the order of the line
- **redact**: Keep other name trees and shared files when stripping attachments
- **redact**: Remove the replacement text of removed content
- **redact**: Find the text that patterns and soft masks show
- **redact**: Refuse a Form that inherits a pattern with text
- **redact**: Refuse the text of masks and patterns wherever a page paints with them
- **redact**: Find the owner of removed content in every structure tree
- **redact**: Clean up after the hidden layers that sanitizeHiddenOcgs strips
- **redact**: Draw a Form with the graphics state its caller sets
- **pdf_text**: Give a match on slanted text the shape of its glyphs
- **pdf_text**: Find text by what a reader sees
- **pdf_text**: Limit the parts of a ligature glyph name
- **pdf_text**: Find letter-spaced words with kerned pairs, on turned pages and beside a column
- **targets**: Never let minGlyphOverlap keep a covered glyph
- **targets**: Limit minGlyphOverlap to what no covered letter is below
- **redact**: Forget a pop-up that was taken off the page
- **redact**: Strip a hidden layer through all the streams it runs through
- **redact**: Clean every description on the page that says removed text
- **redact**: Refuse no correct output in the check of paths
- **content**: Take the last operands when an operator has too many
- **redact**: Refuse annotations, originals and parts of removed text left behind
- **limits**: Share what a saved graphics state holds, and pay for copies of one large object
- **limits**: Twice as many Form draws, and curves under a target at what they cost
- **redact**: Pay for each round in which removed objects empty others
- **limits**: What an apply adds to the document counts until the apply ends
- **objects**: Every filter stops at its limit, and a lifted limit ends
- **limits**: Steps grow with the pages a plan has targets on
- **content**: Refuse a string, comment or image cut in two by a stream boundary
- **redact**: Take hidden layers out of everything the document draws
- **redact**: Read hidden text by itself in streams that no page draws
- **redact**: Find the font of a Form without names that nothing draws
- **redact**: Let go of hidden images that only an undrawn Form names
- **redact**: Refuse hidden text whose width differs where its Form is drawn
- **redact**: Take what only a hidden layer draws out of the file
- **redact**: Refuse a soft mask that a hidden layer sets for visible content
- **redact**: Accept a target over the one visible place of what a hidden layer draws too
- **redact**: An apply that passes a limit without a word leaves the document alone
- **limits**: What taking hidden layers out costs is paid for, and a long document may take more
- **open-redact-pdf**: Recoverable areas, blameless files, no vain remedies
- **orp-devtool**: Refuse unknown plan names and forgotten flag values
- **ts-sdk**: A quick start that builds with Vite
- **ts-sdk**: Start the wasm module under Vite 8
- **open-redact-pdf**: Every refusal of hidden layers names the option that lifts it
- **pdf_objects**: Refuse revision 5 or 6 encryption under another version instead of panicking
- **redact**: Pay for the names, widgets and shared objects of signature fields
- **redact**: Copy a destination into its links only when it is one
- **redact**: Never take the page tree for an annotation
- **objects**: Pay for long names, strings and tokens before they are read or written
- **redact**: Find a removed name in PDFDocEncoding, and one divided at a line end
- **redact**: Let go of pictures in patterns and masks, and of what no page draws
- **redact**: Warn of every other string that says removed text
- **demo**: Ask again for each document, and keep the open one when another does not open
- **ts-sdk**: Optional fields may be undefined, as they arrive
- **redact**: Pay for the search in long strings, and for saving what an apply returns
- **redact**: Take no memory for strings that are too long to name a destination
- **objects**: Pay for what a reference leads to, each time it is followed
- **redact**: Find the picture that a soft mask shows through a pattern or another mask
- **redact**: Read a name or number tree once, and pay for each string that is compared
- **redact**: Search arrays of their own, a direct document information and every string of a mark
- **redact**: Keep what appearances, masks and glyphs find in the resources of the page
- **redact**: Take no resources of another page for an annotation or a form field
- **objects**: Take a widget that the catalog names for an annotation
- **redact**: See a whole tile that begins a rounding error outside its path
- **redact**: Change nothing that content beside the targets shares
- **redact**: Say what helps against a mask that something else borrows
- **redact**: Bound what shared names, lists and resources cost
- **redact**: Keep a soft mask that shows nothing under the target
- **redact**: Do not call text unseen that can be seen beside the target
- **redact**: Count the glyphs removed from Forms until the page is done
- **redact**: Charge for looking up long names what it takes
- **redact**: Read a Form again for its names once it was cleaned
- **redact**: End the search beside the pages after a million steps

### Performance

- **objects**: Walk a chain of hybrid sections in linear time
- **redact**: Name the copies of a Form in linear time
- **redact**: Keep fewer copies of a page while it is rewritten
- **redact**: Keep the check of the output smaller in the bundle
- **redact**: A page can draw a Form ten thousand times without copying all their names
- **redact**: The names a page has are copied for a Form only when it names some of its own
- **redact**: Keep the pages without their layers as bytes until all are read
- **redact**: Read the widths of hidden text only where text goes on after it
- **text**: A font without widths is measured without reading its table 256 times
- **objects**: Room for the whole file is made once, and a JPEG needs no thread pool
- **wasm**: Order the functions of the bundle for the compressor
- **graphics**: Share one sort between the callers that order indices
- **redact**: Encode masked JPEGs with one encoder instead of nine
- **wasm**: Leave out two passes of LLVM that hide repetitions
- **wasm**: Fold constant offsets into loads and stores
- **wasm**: Put functions that resemble each other side by side
- **wasm**: Drop the messages of panics, which nobody can read
- **redact**: Find a page outside the page tree without going through all pages
- **redact**: Ask once what the resources that all pages share lead to
- **redact**: Compare no resources when they are read again after a strip

### Changed

- **text**: Move CMap reading into font/cmap.rs
- **text**: Move simple-font encodings into font/encoding.rs
- **text**: Move font resource lookup into font/scope.rs
- **text**: Move font loading and decoding into font/mod.rs
- **text**: Move search into search.rs
- **text**: Move visual ordering into display.rs
- **text**: Move the interpreter into interpret.rs
- **redact**: Move content-stream helpers into content.rs
- **redact**: Move the object sweeps into objects.rs
- **redact**: Move the signature policy into signatures.rs
- **redact**: Move hidden optional content into ocg.rs
- **redact**: Move metadata and attachment stripping into other_text.rs
- **redact**: Move annotation removal into annotations.rs
- **redact**: Move the overlay into overlay.rs
- **redact**: Move vector paint into vector.rs
- **redact**: Move text operators into text_ops.rs
- **redact**: Move image masking into images.rs
- **redact**: Move Form XObject rewriting into forms.rs
- **graphics**: Share one save stack between the content walkers
- **redact**: Leave only the order of the steps in apply_redactions
- **text**: Give a glyph separate layout, selection and advance fields
- **redact**: Carry the overlap, navigation and per-target report types
- **redact**: Place the call sites for the coming redaction steps
- **text**: Reserve font/std14.rs for the standard font widths
- **redact**: Let the form and annotation steps edit what they displace
- **redact**: Record the removed glyphs per page and per form
- **redact**: Place the call for the visible-area warning
- **text**: Carry a font's ascent and descent
- **shared**: Refuse a TJ adjustment that is not a finite number
- **shared**: Drop StateStack::resetting_to
- **shared**: Say what the public glyph box and text contain
- **text**: Drop the unread ascent and descent of a font
- **shared**: Keep the image edge test on the image
- **shared**: Write the overlay matrix with twelve decimals
- **shared**: Limit the copies pages make of shared objects
- **shared**: Give the content parser the limits of the object parser
- **shared**: Let save_document fail
- **shared**: Share one copy of the resources between pages
- **shared**: Read a # that is no escape as part of a name
- **shared**: Say when the original of a Form was balanced
- **shared**: Name EMC in the comment on the original of a Form
- **shared**: Let the sweep see the pages and the Form step keep its names
- **redact**: Spare the bundle some map types
- **shared**: Let other crates read a quad's convex outline
- **redact**: Write the path cuts with plain loops
- **shared**: Let other steps list the references in a value
- **shared**: Refuse text behind a paint before the vector step
- **shared**: Say what stripNavigation does
- **shared**: Let the Form step note the last object number of the file
- **shared**: Add stripNavigation to the TypeScript plan type
- **redact**: Share the indices of the paint walk and the tree cleaner
- **shared**: Read Symbol, ZapfDingbats and expert glyphs as what they show
- **shared**: Read the unused codes of WinAnsiEncoding as bullets
- **shared**: Tell the selection rule whether a glyph's ink fills its box
- **shared**: Ask of a letter's own box whether its ink fills it
- **redact**: Ask the text question for patterns only
- **redact**: Drop the steps and arguments that do nothing
- **shared**: OpenPdfWithLimits in the wasm module and the SDK
- **shared**: A certificate without its key is an error, and docs of the memory measured
- **redact**: One kind of key for what was looked at with which names
- **shared**: Remove a leftover of a merge

### Build

- **wasm**: Find wasm-opt where wasm-pack keeps it on other systems
- Ship the licence texts and third-party notices with the packages
- **release**: The changelog says what breaks, and a tag needs it
- Run all tests although one fails
- **release**: Check the npm token first, and publish the crates after the package
- **wasm**: Keep the paths of the machine out of the bundle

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


