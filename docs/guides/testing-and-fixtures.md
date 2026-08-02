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

A few fixture pages cannot be graded against poppler, because poppler's own output drops content that is really there: optional-content visibility, which poppler applies and this engine deliberately does not, sub-point row merging, and one surrogate-pair decode. `ORACLE_DIVERGENT` in `tests/differential/test_extract_spacing.py` records those exemptions keyed by fixture **and** by gate, each one backed by a measured out-of-band value. Gate pairs that are in band are not exempt, so gate C still grades the dense-layout fixtures, where it currently scores a perfect recall and Jaccard and is the strongest regression signal the committed corpus has for visual ordering.

Gate D never skips. On an exempt page it drops its upper bound and still enforces its lower bound, because every measured divergence runs one way: poppler losing content can only make extraction look richer than the oracle, never poorer. Keeping the lower bound means losing the hidden optional-content block or the surrogate pair is still caught.

### Fixture coverage gap

The committed fixture corpus cannot currently detect the word-break defect: every fixture writes explicit space glyphs, so extraction that infers no word breaks at all still scores well on them. Only the local corpus exposes it. Fixtures reproducing the positional-gap producer pattern, where word gaps come from glyph positioning rather than space characters, are required before the fixture corpus can stand alone.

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
