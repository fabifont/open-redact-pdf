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

- **simple-text.pdf** — baseline Type1 Helvetica with `WinAnsiEncoding`
- **multi-page.pdf** — multi-page traversal
- **rotated-text.pdf** — page rotation + rotated CTMs
- **vector-heavy.pdf** — path painting and vector bounds
- **vector-vy-curves.pdf** — `v`/`y` Bezier shorthand coverage
- **image-xobject.pdf** — Image XObject invocation redaction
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

## Differential extraction harness

A developer-only pytest suite under `tests/differential/` grades text extraction against independent PDF text extractors. It is not part of the shipped engine and is not run by `just test`, CI's Rust job, or the release verification job, all of which stay Python-free.

The harness drives the `orp-devtool` JSON CLI one page at a time and compares the extracted text against an oracle using order-insensitive metrics. Sequence diffs are never used, because oracles reorder lines on dense pages.

### Oracles

- **poppler** (`pdftotext`) is the primary oracle. Install `poppler-utils`. Tests marked `poppler` skip when the binary is missing.
- **PyMuPDF** is an optional secondary oracle. Tests marked `pymupdf` skip when the module is missing.

Both are copyleft and neither is shipped. `pdftotext` is invoked as a subprocess with no linking, and PyMuPDF is imported only inside `tests/differential/oracles/`. See `tests/differential/README.md` for the full licensing note.

### Running it

```bash
just test-diff        # committed fixture corpus
just test-diff-local  # fixtures plus the gitignored local corpus
```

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

Thresholds live in `tests/differential/thresholds.toml` and were measured, not guessed.

Gate D is the character-loss canary and its band is two-sided on purpose: the ratio is unbounded above, so an extractor that emitted every glyph twice would score 2.0. Do not relax it to a lower bound only. Gate G exists because gates A through C all improve monotonically as a word-gap threshold drops, so without it a tuning pass could shatter real words and still look better.

A few fixture pages cannot be graded against poppler, for four distinct reasons. Three of them are poppler dropping content that is really there: optional-content visibility, which poppler applies and this engine deliberately does not; sub-point row merging; and one surrogate-pair decode. The fourth runs the other way: on `diagonal-text.pdf` poppler does not drop the 45-degree line, it shreds it into eight fragments (six two-character and two one-character), so the oracle *invents* tokens rather than losing them. `ORACLE_DIVERGENT` in `tests/differential/test_extract_spacing.py` records those exemptions keyed by fixture **and** by gate, each one backed by a measured out-of-band value. Gate pairs that are in band are not exempt, so gate C still grades the dense-layout fixtures, where it currently scores a perfect recall and Jaccard and is the strongest regression signal the committed corpus has for visual ordering.

Gate D never skips. On an exempt page it drops its upper bound and still enforces its lower bound. That is sound because the three content-dropping divergences all run one way: poppler losing content can only make extraction look richer than the oracle, never poorer, so keeping the lower bound means losing the hidden optional-content block or the surrogate pair is still caught. The shredding divergence does not push gate D at all, since fragmenting a line changes token shape but not the non-space character count; gate D measures exactly that count, sits in band at 1.0000 on `diagonal-text.pdf`, and stays fully graded there. Only the gates that compare token shape (A, C, and G) are silenced on that page, and gate G is the one that lands *below* its band, at 0.2500, because this engine emits the two real tokens while the oracle emits eight false ones.

### Producer-pattern fixtures

The committed corpus used to be unable to detect the word-break defect at all: every fixture wrote explicit space glyphs, so extraction that inferred no word breaks still scored well on them, and only the local corpus exposed it. Two fixtures close that gap by reproducing the producer patterns that emit no space glyph:

- **positional-word-gaps.pdf** places each word with its own `Td`. `Mario` occupies 72 to 108 and `Rossi` starts at 112, a 4pt gap that must break; the control line has `Pa` ending at 86.4 and `olo` starting at 86.9, a 0.5pt gap below the 1.152pt threshold that must stay one token. Each line is anchored with `Tm` rather than an absolute `Td` on purpose: a `Td` with a non-zero `ty` raises the content-order line-break flag, and that break would supply a token boundary the extractor never actually inferred, hiding the defect the fixture exists to reproduce.
- **tj-kerned-words.pdf** expresses the same gap as a `TJ` adjustment, `-900` at 12pt, or 10.8pt of pen movement. Its control is a `-20` intra-word kern worth 0.24pt, which is what stops a fix from treating every `TJ` adjustment as a word break.

### Gate status

`python3 -m pytest tests/differential --corpus all` reports **402 passed, 14 skipped, 0 xfailed**. There are no xfails left in the harness at all: every gate in `test_extract_spacing.py` and `test_encoding.py` is a plain assertion, so a regression fails rather than quietly returning to xfail. Gate E's last holdout was the encoding hole in `sanitized-4.pdf`, closed by reading the built-in encoding of embedded Type1C font programs; `KNOWN_ENCODING_HOLE` is now an empty registry kept for the next one. Gate E also carries a second, inverted registry: `DELIBERATELY_UNDECODABLE` names fixtures whose bytes have no decodable source by construction, where the gate asserts that the replacement characters are *present* so the fixture cannot silently stop reproducing what it was built for. The 14 skips are exactly the `ORACLE_DIVERGENT` entries above minus the gate D ones, which never skip.

The committed-fixture run (`just test-diff`) has no local corpus: **252 passed, 14 skipped**.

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
pnpm --filter @fabifont/open-redact-pdf build
pnpm --filter open-redact-pdf-demo-web build
pnpm --filter open-redact-pdf-demo-web test
```
