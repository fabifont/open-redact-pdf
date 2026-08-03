# Differential extraction harness

A developer-only pytest suite that grades `open-redact-pdf` text extraction
against independent PDF text extractors. It is not part of the shipped
engine, it is not run by `just test`, and it is not needed to build or use
the library.

## What it checks

The suite drives the `orp-devtool` JSON CLI over a corpus of PDFs, one page
per parameter, and compares the extracted text against an oracle with
order-insensitive metrics. The gates and their measured thresholds live in
`thresholds.toml`; `docs/guides/testing-and-fixtures.md` explains what each
one protects against.

Gates that fail today on known-bad inputs call `pytest.xfail` only when the
metric is actually out of bounds, so a later fix flips them to real passes
rather than to XPASS, and a regression after that fix is a plain failure
rather than a return to xfail.

A partial fix that leaves a file out of bounds still reports xfail, which
still looks green. Whoever lands the fix must therefore confirm the xfail
count reaches zero, not merely that the suite is green.

## Running it

```bash
# committed fixture corpus only
just test-diff

# fixtures plus the gitignored local corpus
just test-diff-local
```

Or directly, always naming the `tests/differential` path so pytest picks up
this directory's `pyproject.toml` as its rootdir and registers the markers:

```bash
cargo build --release -p orp-devtool
python3 -m pytest tests/differential -q                 # fixtures
python3 -m pytest tests/differential -q --corpus local  # local corpus only
python3 -m pytest tests/differential -q --corpus all    # both
```

A bare `pytest` from the repository root selects the repository root as
rootdir, never reads this directory's configuration, and warns about
unknown markers. Always pass the path.

Useful options:

- `--corpus {fixtures,local,all}`: which PDFs to parametrize over.
  Defaults to `fixtures`.
- `--strict-oracles`: fail instead of skip when an oracle is missing. Use
  it when you need to know the run actually graded something.
- `ORP_DEVTOOL=/path/to/orp-devtool`: use an existing binary instead of
  building one.

## Oracles

- **poppler** (`pdftotext`) is the primary oracle. Install `poppler-utils`.
  Tests marked `poppler` skip when the binary is absent.
- **PyMuPDF** is optional and secondary. Tests marked `pymupdf` skip when
  the module is absent.

## Licensing

Both oracles are copyleft and neither is shipped:

- `pdftotext` (GPL) is invoked as a subprocess. There is no linking, no
  bundling, and no derived work; the harness only reads its stdout.
- PyMuPDF (AGPL) is imported only inside the `oracles` package, guarded by
  a `try`/`except ImportError`, and only ever installed into a developer's
  test-only virtualenv via the `oracles` extra in `pyproject.toml`.
- Neither appears in the Rust crates, the wasm bundle, the TypeScript SDK,
  or any published artifact.
- When Python bindings land, `tests/differential/` must be excluded from
  the wheel so that no packaging step can pull these dependencies into a
  distributed package.

## Privacy

The local corpus (`Buddy.pdf`, `ING.pdf`, `marzo.pdf`, `sanitized-4.pdf` in
the repository root) is gitignored because those documents contain personal
data. They are opt-in through `--corpus` and are skipped when absent.

Never commit text extracted from them. That includes test fixtures, failure
messages checked into the repository, documentation examples, and pasted
pytest output. Numeric thresholds, ratios, and page counts are fine; the
characters on the page are not.

Gate F is built around that rule. Its query bank is derived from the
oracle's own words every time the suite runs, is held in memory only, and
is never written to disk, cached, or printed. Its failure messages carry
counts, ratios, and length histograms, never a query. Do not add a
`--dump-bank` flag, do not persist the bank to speed the suite up, and do
not widen a failure message to quote the query that missed; the reason the
gate is allowed to grade those four documents at all is that nothing it
derives from them survives the process.

The one committed exception is the repository owner's own name, pinned at
the bottom of `test_search_parity.py` as the blessed literal. Every other
pinned query is corpus-derived and therefore lives in the gitignored
`local-pins.json` beside the tests, loaded at run time and skipped with an
explicit reason when the file is absent. `local-pins.example.json`
documents the schema with fabricated values. Do not move a query from the
local file into the committed suite, whatever it says; a public brand name
is still a fact about what those documents contain.
