---
title: Testing and Fixtures
---

# Testing and Fixtures

## Test layers

### Unit tests

Used for:

- parser correctness
- geometry math
- target normalization
- string serialization and parsing
- search match coalescing

### Integration tests

Used for:

- fixture open
- text extraction
- search-driven targeting
- redaction apply and save
- reopen-after-save verification

## Fixture corpus

The corpus under `tests/fixtures/` exercises every supported path of the engine. Current fixtures:

- **escaped-names.pdf**: resource names, structure-tree keys and name values that need a `#xx` escape, among them two font names that differ only in a byte that is not UTF-8
- **sparse-object-numbers.pdf**: five objects, one of them numbered 3,000,000
- **linearized.pdf**: a linearization dictionary and a hint stream, which must not be saved
- **type0-indirect-widths.pdf**: a composite font whose `/W` consists of references
- **simple-text.pdf** — baseline Type1 Helvetica with `WinAnsiEncoding`
- **multi-page.pdf** — multi-page traversal
- **rotated-text.pdf** — text turned a quarter by its text matrix (`Tm`), on an unrotated page
- **vector-heavy.pdf** — path painting and vector bounds
- **vector-vy-curves.pdf** — `v`/`y` Bezier shorthand coverage
- **vector-header-cells.pdf**, **vector-table-grid.pdf**, **vector-rounded-panel.pdf**, **vector-opaque-cover.pdf**, **vector-scaled-stroke.pdf**, **vector-dashed-rule.pdf**, **vector-outlined-text.pdf**, **vector-hairline.pdf**, **vector-thick-line.pdf**, **vector-knocked-out.pdf**: paths that are cut where a target meets them. **vector-form-line-width.pdf**: a Form that strokes with the line width of its page. Described in `tests/fixtures/specs/vector.mjs`, tested in `tests/integration/redact_vector.rs`
- **image-xobject.pdf** — Image XObject invocation redaction at the full-cover level; partial masking is covered by the in-test builders described below
- **inline-image.pdf** — inline `BI`/`ID`/`EI` + `BDC` with dictionary operand
- **annotations.pdf** — annotation dict removal
- **metadata-attachments.pdf** — `/Info`, `/Metadata`, and embedded-files stripping
- **type0-search.pdf** — `Type0` + `Identity-H` + `ToUnicode` search coverage
- **winansi-font.pdf** — Windows-1252 repertoire beyond ASCII
- **encoding-differences.pdf** — `/Encoding /Differences` + Adobe Glyph List subset
- **mac-roman-encoding.pdf** — `/Encoding /MacRomanEncoding` with Mac-specific bytes (`0xD2`/`0xD3` curly quotes)
- **standard-encoding.pdf** — `/Encoding /StandardEncoding` with the `0x27`/`0x60` = `quoteright`/`quoteleft` quirk
- **cff-builtin-encoding.pdf** — no `/Encoding` in the font dictionary; the built-in Encoding of an embedded `/FontFile3` `/Subtype /Type1C` program is the only source
- **cff-explicit-encoding-wins.pdf** — the same program under `/Encoding /MacRomanEncoding`; the named encoding must win and the built-in table must not be consulted
- **cff-truncated-program.pdf** — the same font dictionary with the program cut short; extraction must degrade to `U+FFFD` rather than error or guess
- **extgstate-font.pdf** — font installed via an ExtGState `gs` operator
- **form-xobject-text.pdf** / **form-xobject-nested.pdf** — Form XObject copy-on-write redaction (single + nested)
- **nested-cm.pdf** — nested `q`/`cm`/`Q` blocks
- **incremental-update.pdf** — incremental update chain (later revision replaces earlier content)
- **xref-object-stream.pdf** — PDF 1.5+ xref stream + object streams
- **ocg-hidden-layer.pdf** / **ocg-hidden-content.pdf** / **ocg-base-state-off.pdf** — Optional Content Group handling (rejection and `sanitizeHiddenOcgs` opt-in)
- **contents-divided.pdf**, **layers-divided.pdf**, **layers-state.pdf**, **layers-drawn.pdf**, **layers-listed.pdf**, **layers-membership.pdf**: page content divided over several streams at places where one construct goes on in the next, and hidden layers that do so, that set state for visible content, that are in Forms, patterns, masks, images and annotations, that draw objects the page lists as well, and that membership dictionaries hide. Described in `tests/fixtures/specs/layers.mjs`, tested in `tests/integration/redact_layers.rs`
- **layers-named-like-text.pdf**, **borrowed-paint.pdf**, **borrowed-by-glyphs.pdf**, **strip-everything.pdf**, **marks-in-forms.pdf**, **masked-drawings.pdf**, **mark-like-a-layer.pdf**: what no target touches and has to stay as it is: a layer with the name of a word, paint and pictures that stamps, a mask and another page share with the page, resources that name metadata, files and destinations, a Form with marks, and drawings behind a soft mask as Figma and Chromium write them. The last one is the opposite: a mark that only calls itself a layer. Described in `tests/fixtures/specs/beside.mjs`, tested in `tests/integration/redact_beside.rs`
- **lzw-content.pdf** — `/Filter /LZWDecode` content stream with default `/EarlyChange 1`
- **run-length-content.pdf** — `/Filter /RunLengthDecode` content stream
- **bx-ex-compat.pdf** — BX/EX compatibility section enclosing an unrecognized operator
- **dense-layout.pdf** — dense tabular layout (4 rows, 2pt apart) to guard visual-line grouping
- **ultra-dense-layout.pdf** — pathological tabular layout (3 rows, 1pt apart) that regressed before the float-epsilon fix to line grouping
- **angled-text.pdf** / **diagonal-text.pdf** — text tilted 0.35 degrees and rotated a full 45 degrees, both written with the five-decimal matrix mantissas a real producer emits. Guard the baseline-direction line clustering: keyed on anything constant only in exact arithmetic, these lines shatter into one cluster per glyph and stop matching entirely
- **word-spacing-tw.pdf** — two lines under `20 Tw`, one simple and one composite, pinning that word spacing reaches the single-byte code 32 and nothing else
- **positional-word-gaps.pdf** — word gaps expressed purely by `Td` positioning, with no space glyph anywhere in the content stream
- **tj-kerned-words.pdf** — the same gaps expressed as `TJ` array adjustments, plus an intra-word kern that must not split
- **hyphen-join.pdf** — prose whose line breaks carry a word-internal hyphen, a spaced line-end dash, and a soft hyphen, plus a mid-line spaced dash that must never be elided. Pins the search index's joining rules while extraction keeps every mark the page prints
- **letter-spacing.pdf**, **kerned-letter-spacing.pdf**, **letter-spacing-rotate-90.pdf**, **letter-spacing-rotate-270.pdf**, **word-space-in-tc.pdf**, **ligatures-and-quotes.pdf**, **accents-over-letters.pdf**, **slanted-font-matrix.pdf**, **symbol-text.pdf**, **tab-in-text.pdf**, **line-end-hyphens.pdf**: text a reader sees otherwise than the file spells it. Described in `tests/fixtures/specs/search.mjs`, tested in `tests/integration/redact_search.rs`, which redacts each match by its own quads and names every glyph that may go
- **std14-\*.pdf**, **widths-\*.pdf**, **fonts-unused.pdf**, **type0-embedded-cmap.pdf**, **tounicode-layouts.pdf**: where advance widths and character codes come from. Described in `tests/fixtures/specs/fonts.mjs`, tested in `tests/integration/redact_fonts.rs`, which builds the pages that are refused, or that renderers lay out differently, by itself: as fixtures they would fail the differential gates
- **signed-approval.pdf**: an approval signature in its commonest shape: `/SigFlags 3`, a widget merged into the signature field (`/FT /Sig /V 7 0 R`) with the `/AP /N` appearance stream a strip has to remove, a `/Type /Sig` dictionary with `/SubFilter /adbe.pkcs7.detached` and a `/ByteRange`, and page text well clear of the widget for a redaction target to hit
- **unsigned-sig-field.pdf**: the same field with no `/V` and `/SigFlags 1`: a signature field that was never signed, so nothing in the file is protected. The control against which a refusal keyed on "there is a signature field" reads as too broad
- **usage-rights-ur3.pdf**: a usage-rights signature reached only through the catalog's `/Perms /UR3`, carrying the `/Reference` with `/TransformMethod /UR3` a real Reader-enabled document hangs off it, with no `/AcroForm` and no field anywhere, so a scan that walks `/AcroForm /Fields` alone sees an unsigned document

### The signature fixtures carry no cryptography

`/Contents` in all three is 128 hex digits of a repeated `AB` pattern, not a PKCS#7 blob, and `/ByteRange` is a fixed quadruple backed by no real offset in the file. The engine reads the structure of a signature (which fields exist, whether one carries `/V`, what the catalog's `/Perms` names) and never the signature bytes, so a synthetic placeholder is the honest stand-in and a real signature would only make the fixtures harder to read. Nothing here verifies, and nothing is meant to. The `{ raw: "<...>" }` escape hatch in `generate-fixtures.mjs` is what lets a hex token be written at all: its text goes into the file verbatim, so the caller owns its syntax.

The rest of the signature matrix is built in-test by `build_signed_pdf(field_entries, sig_entries, catalog_extra, acroform_extra)` in `tests/integration/end_to_end.rs`, on the same reasoning as the image builders below: each variant is one dictionary fragment away from the next. The four strings are spliced verbatim at the end of the widget field, the signature dictionary, the catalog, and the `/AcroForm`, and dictionary parsing is last-wins, so a fragment can also override a key the base shape sets.

### Image fixtures are built in-test, not committed

The partial-image-masking corpus lives in `tests/integration/end_to_end.rs` as parameterized `build_partial_image_*` functions rather than in `tests/fixtures/`. Each one is a one-line variation on the same page (a 32x32 gradient drawn 160pt square at (72, 600) with a text run above it), most of them routed through a shared `build_partial_image_pdf(width, height, image_entries, data)` assembler, so committing forty near-identical binaries would hide the single dictionary entry or byte that distinguishes them. `tests/fixtures/README.md` lists the families in full; the short version is codec chains (Flate, LZW with and without a predictor, RunLength, chained ASCIIHex plus Flate), bit depths (1 bpc gray, 4 bpc RGB under a PNG predictor), colour spaces (named through page resources, `ICCBased`, `Indexed` with and without a free palette slot), `/Decode` inversion, CCITT G4 and G3 2D, JPEG, the alpha set (`/SMask` including a coarser grid, an inverted one, a flat base whose whole shape lives in the alpha, a stencil `/Mask`, both at once, a colour-key range covering the fill, and a shared image across two pages), geometry that cannot be inverted, originals kept alive by shared or inherited resources, and the two refused-codec builders.

**The JBIG2 and JPX fixtures carry placeholder bytes, not real coded data.** `check_mask_support` rejects on the filter name before any decode is attempted, so there is nothing for real bytes to exercise, and a placeholder is the honest stand-in for a codec the engine cannot read. Nobody should mistake them for real-codec fixtures, and encoding real JBIG2 or JPX data into them would not strengthen anything: the assertion would be the same rejection, while implying a decode that never happens.

## Differential extraction harness

A developer-only pytest suite under `tests/differential/` grades text extraction, search and redaction against independent PDF programs. It is not part of the shipped engine and is not run by `just test`, CI's Rust job, or the release verification job, all of which stay Python-free.

### How it runs in CI

CI runs it in a job of its own, `differential`, after the Rust job, over the committed fixtures only, and marked `continue-on-error: true`. It is **advisory**, and the distinction is worth being blunt about: GitHub renders a `continue-on-error` job as a green check whatever the result, so the check mark carries no information. Read the log.

It is advisory rather than blocking because its oracle moves independently of this repository. `pdftotext` comes from the runner image and its version is not pinned, so a poppler release that changes word segmentation would fail these gates without anything in this engine having changed. A gate that a third party can turn red is a gate that gets ignored or disabled, and either outcome is worse than an honest advisory. Anything that must never regress silently belongs in the Rust suite, which is blocking.

The job installs `poppler-utils`, `ghostscript`, `qpdf` and `pytest`, builds `orp-devtool` in release mode, and runs `pytest tests/differential --corpus fixtures -q`. Those are the two steps of the `just test-diff` recipe inlined, so that CI needs no extra tooling; keep the workflow and the justfile in step. The local corpus is never available on a runner, so the local-corpus pins skip there.

The harness drives the `orp-devtool` JSON CLI one page at a time and compares the extracted text against an oracle using order-insensitive metrics. Sequence diffs are never used, because oracles reorder lines on dense pages.

### The devtool

`orp-devtool` is a developer tool and is not published. It prints one JSON object per call:

```bash
orp-devtool info FILE
orp-devtool extract [--page N|all] FILE
orp-devtool search --page N --query TEXT FILE
orp-devtool apply --plan PLAN.json --out OUT.pdf [options] FILE
```

`--password` and `--pretty` work with all of them. `apply` takes every plan option as a flag as well, which wins over the plan file: `--mode`, `--fill-color 255,0,0`, `--overlay-text`, `--min-glyph-overlap 0.2`, `--unsupported-image-fallback remove`, `--keep-annotations`, `--strip-metadata`, `--strip-attachments`, `--strip-navigation`, `--sanitize-hidden-ocgs` and `--allow-invalidating-signatures`. A value that begins with `--` is given as `--overlay-text=--x`. A name in the plan file that no plan has is refused.

What `apply` prints is the [report](../reference/rust-api.md#applyreport). **Its `targets` have the removed text in them.** Treat the output of `apply`, like that of `extract` and `search`, as you treat the document: do not log it, do not attach it to an issue, and delete it when done. The harness keeps counts only.

After a failure the exit code is not 0 and the object is `{"error": {"kind", "message"}}`, with `kind` one of `usage`, `io`, `plan_json` and `engine`. For `engine` there is a `details` as well, the same object the browser package throws ([`PdfErrorDetails`](../reference/ts-sdk.md#errors)).

### Oracles

- **poppler** (`pdftotext`) is the primary oracle. Install `poppler-utils`. Tests marked `poppler` skip when the binary is missing.
- **Ghostscript** (`gs`) and **qpdf** serve gate R only: a second text extractor, a renderer that can leave the text out, and a list of every decoded stream and string. Tests marked `ghostscript` or `qpdf` skip when the binary is missing.
- **PyMuPDF** is an optional secondary oracle. Tests marked `pymupdf` skip when the module is missing.

None is shipped, and all but qpdf are copyleft. The command-line tools are invoked as subprocesses with no linking, and PyMuPDF is imported only inside `tests/differential/oracles/`. See `tests/differential/README.md` for the full licensing note.

### Running it

```bash
just test-diff        # committed fixture corpus
just test-diff-local  # fixtures plus the gitignored local corpus

just test-diff-redaction                # gate R alone
just test-diff-redaction --devtool PATH # gate R on another build of orp-devtool
just grade-redaction PATH FILE_OR_DIR   # gate R's counts for any PDFs
```

`--devtool PATH` works with every recipe above and grades that binary instead of the one in the build directory. `--local-corpus DIR` says where the gitignored documents are when that is not the repository root.

`just test-diff` forwards extra arguments, so `just test-diff -k gate_c -q` works. When invoking pytest directly, always name the `tests/differential` path so that pytest picks up that directory's `pyproject.toml` as its rootdir and registers the markers.

### Gates

| Gate | Metric | Threshold |
|---|---|---|
| A | mean token length, ORP over oracle | in `[0.85, 1.15]` |
| B | rate of tokens longer than 15 characters | `<= 0.05` |
| C | token recall and Jaccard against the oracle | recall `>= 0.95`, Jaccard `>= 0.85` |
| D | non-space character count, ORP over oracle | in `[0.99, 1.01]` |
| G | token count, ORP over oracle | in `[0.90, 1.10]` |
| E | count of U+FFFD replacement characters | `== 0`, no oracle needed |
| F | share of oracle-derived queries that search finds | single words `>= 1.0`, adjacent pairs `>= 0.98` |
| R | what is left of a word after redacting it, and what else changed | every count `== 0`; other words lost to a loose box: see below |

Thresholds live in `tests/differential/thresholds.toml` and were measured, not guessed.

Gate D is the character-loss canary and its band is two-sided on purpose: the ratio is unbounded above, so an extractor that emitted every glyph twice would score 2.0. Do not relax it to a lower bound only. Gate G exists because gates A through C all improve monotonically as a word-gap threshold drops, so without it a tuning pass could shatter real words and still look better.

A few fixture pages cannot be graded against poppler, for several distinct reasons. Three of them are poppler dropping content that is really there: optional-content visibility, which poppler applies and this engine deliberately does not; sub-point row merging; and one surrogate-pair decode. The fourth runs the other way: on `diagonal-text.pdf` poppler does not drop the 45-degree line, it shreds it into eight fragments (six two-character and two one-character), so the oracle *invents* tokens rather than losing them. It does the same to the letter-spaced words of the four `letter-spacing` fixtures and `zero-advance.pdf`, and on `line-end-hyphens.pdf` and `tab-in-text.pdf` it runs words together that the page keeps apart. `ORACLE_DIVERGENT` in `tests/differential/test_extract_spacing.py` records those exemptions keyed by fixture **and** by gate, each one backed by a measured out-of-band value. Gate pairs that are in band are not exempt, so gate C still grades the dense-layout fixtures, where it currently scores a perfect recall and Jaccard and is the strongest regression signal the committed corpus has for visual ordering.

Gate F is the only gate that grades search rather than extraction, and the only one whose ratio is taken over a document rather than a page. It builds a query bank from the oracle's own words at run time and asks how many of them `search_text` can find: every word of four characters or more that is all letters, and every adjacent pair of words on one oracle line whose horizontal gap is at most 0.4 of the taller word's height, folded the way the search index folds text and capped at 60 queries per page. The pair half is deliberately not restricted to letters, because that is what keeps spaced account numbers and IBANs in the bank. The gap filter is what makes it meaningful: without it the bank fills with pairs straddling a column gap, where disagreeing with the oracle is not a defect. Measured on the local corpus, an unfiltered bank scores 1461/1500, a factor of 1.0 scores 1457/1500, and the 0.4 in use scores 1484/1500.

Be precise about the pair half's scope, because the filter decides what it cannot see. A lost positional word gap is outside the bank by construction: on the three fixtures built to reproduce that defect the word gaps measure 0.65, 0.90 and 0.97 of glyph height, well above the 0.4 ceiling, and none of the three contributes a single query. The gap filter is not the only reason, to be exact: two `tc-spread-items.pdf` pairs do pass the geometry test and are then dropped for being shorter than `min_pair_len`. The conclusion is unchanged. A missing line-end dash elision is outside it too, since a dash sits between two oracle lines and a pair never spans two. Both are covered by the Rust integration suite instead. What the pair half does catch is a glyph that leaves its visual line, and a pair of table cells the engine reads in a different order from the oracle. Its real subject is the local corpus.

The bank is derived at run time and never written anywhere, which is what lets gate F grade the gitignored local corpus without a single page character reaching the repository. Failure messages carry counts and ratios only, and the devtool wrapper redacts a `--query` value out of any error it raises. Do not add a flag that dumps the bank.

The pair gate has two parts. The ratio is taken over the document because that is the unit the 0.98 floor was measured against; on a 60-query page the same floor would allow exactly one miss, which is stricter than the measurement supports. A document-wide ratio can then absorb a single collapsed page in a long file, so the second part caps how many queries any one page may miss, currently four against a measured worst in-band page of two (`sanitized-4.pdf` page 0). A file in one of the pair registries xfails on the document ratio before the per-page cap runs, so the cap protects only files without a registry entry; a registered file's regression is bounded instead by the registry floor.

Gate F carries three registries. `ORACLE_DIVERGENT_F` is for queries the oracle makes and no search could find. It is empty: its one entry was a ligature that poppler spells out, and search matches ligatures by their letters now. `KNOWN_PAIR_SEGMENTATION_GAP` records `ING.pdf` at 287/300: seven misses are poppler splitting one word into two boxes, where the engine is right and the query is fictitious, and six are superscripts, where a 5.33 pt glyph raised 3.34 pt above an 8.00 pt word leaves the engine's visual line. `KNOWN_LINE_CLUSTER_GAP` records `Buddy.pdf`, whose own pair rate is perfect and which exists for the cluster-split pin, whose query is corpus-derived and therefore lives in the gitignored `local-pins.json`. All three are conditional, so a fix flips them to real passes rather than to XPASS, and the two that xfail keep a hard floor of 0.95 underneath so that a registered file still fails on a real regression rather than xfailing all the way to zero.

Gate D never skips. On an exempt page it drops its upper bound and still enforces its lower bound. That is sound because the three content-dropping divergences all run one way: poppler losing content can only make extraction look richer than the oracle, never poorer, so keeping the lower bound means losing the hidden optional-content block or the surrogate pair is still caught. The shredding divergence does not push gate D at all, since fragmenting a line changes token shape but not the non-space character count; gate D measures exactly that count, sits in band at 1.0000 on `diagonal-text.pdf`, and stays fully graded there. Only the gates that compare token shape (A, C, and G) are silenced on that page, and gate G is the one that lands *below* its band, at 0.2500, because this engine emits the two real tokens while the oracle emits eight false ones.

### Gate R: redaction correctness

The other gates compare what the engine *reads*. Gate R compares what it *did*. For every word poppler reads on a page, it draws a target over the word, applies the plan with `orp-devtool`, and lets poppler, Ghostscript and qpdf read the saved file. The engine's own extraction has no say in this, because a wrong glyph position is wrong before and after and agrees with itself.

Four questions are asked per document and kind of target:

1. The word is gone: no letter of it is left for poppler or Ghostscript, and it is not spelled in the decoded streams and strings. A string outside the text, such as an `/ActualText`, is not excused because the page shows the same word elsewhere.
2. The picture is clean: in erase mode no ink of the word is left, none appeared elsewhere, no line is left under the target, and nothing but text changed outside it. In redact mode the box is painted on the target and nowhere else. Every other page looks as before.
3. The rest is kept: every other word of the document has its text and its place (0.3 pt), and the file can be read again.
4. Search agreed beforehand: the engine's box for the word matches poppler's within 1 pt along the line.

The kinds of target are the word itself, the word plus 2 pt, two adjacent words, the engine's own search quads, any sign that is drawn as text but that poppler reads no word for, and all occurrences of a repeated word in one plan. Every word of a fixture is a target. From a local document a fixed set of 40 is drawn.

All limits are zero except one. A box on tight rows may touch the lines above and below, and the engine then removes what it touches. How many words that may cost is measured for each kind of target and document and listed under `lost_max` in `thresholds.toml`; a document that is not listed may lose none. The word itself and the word plus 2 pt are also graded with `minGlyphOverlap` at the recommended 0.2 (`tight_sparing`, `loose_sparing`), where the bounds are lower.

`known-redaction-failures.toml` lists the failures that are known, each with its cause and measured counts, and follows the convention above: a listed test xfails only while it is out of bounds. A higher count than the listed one fails. After a fix, print the new entries with `redaction.py --toml` and remove what is gone.

The harness is tested too. Engines that are broken on purpose have to fail on files the real engine handles correctly: one that removes nothing, one that removes the whole page, one that leaves a repeated name in `/ActualText`, one whose black box is too large, one that loses a logo on another page, one that shifts a word by half a point, one that takes a neighbour with every loose box, and one that ignores `minGlyphOverlap`.

`tests/differential/README.md` explains each count and what the gate cannot see.

### Producer-pattern fixtures

The committed corpus used to be unable to detect the word-break defect at all: every fixture wrote explicit space glyphs, so extraction that inferred no word breaks still scored well on them, and only the local corpus exposed it. Two fixtures close that gap by reproducing the producer patterns that emit no space glyph:

- **positional-word-gaps.pdf** places each word with its own `Td`. `Mario` occupies 72 to 108 and `Rossi` starts at 112, a 4pt gap that must break; the control line has `Pa` ending at 86.4 and `olo` starting at 86.9, a 0.5pt gap below the 1.152pt threshold that must stay one token. Each line is anchored with `Tm` rather than an absolute `Td` on purpose: a `Td` with a non-zero `ty` raises the content-order line-break flag, and that break would supply a token boundary the extractor never actually inferred, hiding the defect the fixture exists to reproduce.
- **tj-kerned-words.pdf** expresses the same gap as a `TJ` adjustment, `-900` at 12pt, or 10.8pt of pen movement. Its control is a `-20` intra-word kern worth 0.24pt, which is what stops a fix from treating every `TJ` adjustment as a word break.

### Gate D: what else changed

Gate R asks whether a word is gone. Gate D asks what else happened. It takes words the engine's own search finds, whole spots of paint and a few boxes anywhere, applies each of the three modes with each option that strips something, and fails when

- a page looks different outside the targets, for poppler and, for one plan of each kind, for Ghostscript;
- a word that no target touches is gone, or more than 0.05 pt from its place;
- `qpdf --check` has something to say that it did not say about the original;
- a reference build applies the plan and this one refuses it (`ORP_REFERENCE_DEVTOOL=PATH`, or `--reference PATH` by hand).

It runs with the suite. `damage.py` grades any files with any build:

```bash
python3 tests/differential/damage.py --devtool PATH --reference PATH FILE_OR_DIR...
```

It does not see: anything a reader does not see and `qpdf` does not check, such as a property list, a link or a script; more than 30 pages of a document; a layer that is switched off; a change that the report announces, on the page it names; what an annotation under a target covered; words that touch a target, which gate R grades; the rows of a target in strip mode, which move; a picture that is masked more than it had to be; pages whose crop box is larger than the page. Where a path was cut a change has to be seen by both renderers, because poppler draws what is left of a thin rule lighter than the whole one. Nine fixtures whose words a renderer places or draws otherwise than the file says are graded for structure and refusals only.

### Gate status

The whole suite, gates R and D and their self-tests included, reports **4,695 passed, 1,074 skipped, 109 xfailed** on the committed fixtures, and 4,945, 1,086 and 111 with the four local documents (`--corpus all`) and without their pins. 23 fixtures have an entry in the registry, 14 for limits of the oracles and 9 by design. No entry names a root cause in the engine any more, so a new failure is a new defect. The four local documents pass on 40 words each; one of them has an entry, by design. A skip is a document without a target of that kind, mostly `unread` and `every`.

Without the gates R and D (`--ignore` for `test_redaction.py` and `test_damage.py`), `python3 -m pytest tests/differential --corpus all` reports **1,680 passed, 206 skipped, 1 xfailed**, the local corpus included and without its pins, which pass or, one of them, xfail as well. Every gate in `test_extract_spacing.py` and `test_encoding.py` is a plain assertion, so a regression there fails rather than quietly returning to xfail. Gate E's last holdout was the encoding hole in `sanitized-4.pdf`, closed by reading the built-in encoding of embedded Type1C font programs; `KNOWN_ENCODING_HOLE` is now an empty registry kept for the next one. Gate E also carries a second, inverted registry: `DELIBERATELY_UNDECODABLE` names fixtures whose bytes have no decodable source by construction, where the gate asserts that the replacement characters are *present* so the fixture cannot silently stop reproducing what it was built for.

Both of these xfails belong to gate F, and they are two different defects rather than one. `ING.pdf` on the pair half is the superscript line split: a glyph raised far enough above its neighbours leaves the visual line, which is the line-detection limitation already recorded in `docs/internals/13-limitations.md`, and `sanitized-4.pdf` page 0 misses its two pairs the same way while staying in band. The cluster-split pin on `Buddy.pdf` is a genuine table-row merge, where two rows are clustered into one visual line and cells from one row end up spliced between the two halves of a cell in the other, so a query spanning either row's own text is not found. Fixing either one leaves the other. Of the 90 skips, 40 are the `ORACLE_DIVERGENT` entries above and 50 are gate F: files that produce no bank of one kind or the other.

Gate F scores, measured per document:

| corpus | single words | adjacent pairs |
|---|---|---|
| committed fixtures | 149/149 | 48/48 with the ligature exemption, 48/49 without |
| `Buddy.pdf` | 180/180 | 180/180 |
| `ING.pdf` | 289/289 | 287/300, registered |
| `marzo.pdf` | 360/360 | 359/360 |
| `sanitized-4.pdf` | 644/644 | 658/660 |

`just test-diff` does not parametrize the gates over the local corpus, but the pins run whenever those files are present, so on a machine that has them it reports a few passes more, and one xfail, the cluster-split pin. On a checkout without them the pins skip and it is, again without the gates R and D, **1,523 passed, 206 skipped, 0 xfailed**.

### Local corpus privacy

The local corpus in the repository root is gitignored because those documents contain personal data. Never commit text extracted from them: not as fixtures, not in documentation, not as pasted pytest output. Numeric thresholds and ratios are fine.

## Fixture generation

Fixtures are generated from:

```bash
node tests/fixtures/generate-fixtures.mjs
```

Keep generated PDFs and the generator script aligned when the subset expands.

## Required checks before merge

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
pnpm --filter @fabifont/open-redact-pdf build
pnpm --filter open-redact-pdf-demo-web build
pnpm --filter open-redact-pdf-demo-web test
just check-wasm-size
```

`just check-wasm-size` rebuilds the wasm bundle and gzips it against the budget in `scripts/wasm-size-budget.json`. It is blocking in CI, in the demo deploy, and in the release build immediately before the npm publish, so a change that grows the browser download past the budget fails there whether or not it was run locally. Raising the budget is a deliberate act: put the new measurement and the reason for the growth in the same commit.

`just test-diff` is not on this list. It is advisory (see above), and it needs `python3`, `poppler-utils`, `ghostscript` and `qpdf`, which a contributor may not have. Run it anyway for any change to extraction, search or redaction.
