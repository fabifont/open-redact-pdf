# Differential extraction harness

A developer-only pytest suite that grades `open-redact-pdf` against
independent PDF programs: its text extraction, its search, and whether a
redacted word is really gone. It is not part of the shipped
engine, it is not run by `just test`, and it is not needed to build or use
the library.

## What it checks

The suite drives the `orp-devtool` JSON CLI over a corpus of PDFs, one page
per parameter, and compares the extracted text against an oracle with
order-insensitive metrics. The gates and their measured thresholds live in
`thresholds.toml`; `docs/guides/testing-and-fixtures.md` explains what each
one protects against.

`test_redaction.py` is the gate for redaction itself (gate R). It redacts
every word of the corpus one at a time and has poppler, Ghostscript and qpdf
read the saved file. See "Redaction correctness" below.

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
- `--devtool PATH`: grade this binary instead of building one, for example
  the build of another branch. `ORP_DEVTOOL=PATH` does the same; the option
  wins.
- `--local-corpus DIR`: where the gitignored PDFs are, when it is not the
  repository root, as in a second worktree. They are only read.

## What else changed

`test_damage.py` is gate D, the opposite question to gate R: with every mode
and every option that strips something, is anything outside the targets drawn
differently, is a word moved, does `qpdf --check` complain, does this build
refuse what another applied? `damage.py` runs it by hand on any files:

```bash
python3 tests/differential/damage.py --devtool PATH --reference PATH FILE_OR_DIR...
ORP_REFERENCE_DEVTOOL=PATH just test-diff -k gate_d
```

What it does not see is in `docs/guides/testing-and-fixtures.md`.

## Redaction correctness

```bash
just test-diff-redaction                          # build this checkout and grade it
just test-diff-redaction --devtool PATH           # grade another build
just test-diff-redaction --devtool PATH -k simple-text
just grade-redaction PATH some.pdf some-directory # any PDFs, no verdict, just counts
```

The second and third form use the fixtures of *this* checkout. To grade a
branch on its own fixtures, give `grade-redaction` that directory.

For each word that poppler reads, one plan with one target is applied, and
these are counted. The unit is a target, except that `lost` and `moved` count
words and that a changed picture of another page counts once per page.

| question | count | meaning |
|---|---|---|
| is the word gone? | `text`, `text_gs` | poppler or Ghostscript still reads a letter of it |
| | `bytes` | it is still spelled in a content stream or a string of the file, or the file holds an object that its cross-reference table does not list |
| | `navigation` | it is still in an outline, destination name, page label, `/Info` or XMP metadata, with `stripNavigation` and `stripMetadata` on |
| | `refused` | apply returned an error or crashed |
| is the picture clean? | `ink_left` | text ink is left where the word was |
| | `ink_new` | text ink appeared where there was none, or changed on another page |
| | `edge` | a line or edge that is not text is still under the target |
| | `graphics` | something that is not text changed outside the target, on any page. In redact mode this includes a black box that is too large |
| | `mark` | redact mode did not paint its box on the target |
| is the rest kept? | `lost`, `moved` | other words, on any page, that are gone or incomplete, or somewhere else |
| | `unreadable` | the engine or an oracle cannot read the saved file |
| did search agree? | `search_none`, `search_off` | search does not find the word, or not where it is shown |
| | `frame` | pages whose size the engine and the renderer disagree about |
| not a failure | `unsure` | a string outside the text still spells the word, and another occurrence may own it |

The targets are `tight` (the word from end to end, as high as its ink),
`loose` (the oracle's box plus 2 pt), `pair` (two adjacent words), `search`
(the engine's own quads for the word, in redact mode; the others use erase),
`unread` (a sign drawn as text that poppler reads no word for) and `every`
(all occurrences of a word that is shown more than once, in one plan).
`tight_sparing` and `loose_sparing` are the first two again with
`minGlyphOverlap` at the value the documentation recommends
(`recommended_overlap` in `thresholds.toml`): the word still has to go, and
fewer neighbours may.

`every` exists because a name is usually repeated. An `/ActualText` that
still spells it after one occurrence was redacted may belong to the other
one, so that target is `unsure`. After all of them were redacted nothing may
be left. If no occurrence's redaction removes the string, `tight` and `loose`
count it as `bytes` as well.

The limit is zero for every failure except `lost`. The engine removes every
glyph a target touches, so a box on tight rows costs letters of the rows
beside it. `lost_max` in `thresholds.toml` holds the measured number for each
kind of target and document; a document that is not listed may lose none.

Another page is rendered only when its content, resources or annotations
differ from the original's, and once for each such difference.

Known failures are listed in `known-redaction-failures.toml` with a cause
and their measured counts. A listed test xfails while it is out of bounds
and passes once it is not. A count above the listed one fails, and so does
any failure that is not listed.

- `tight_sparing` and `loose_sparing` go by the entry of `tight` and `loose`
  unless they have their own.
- Causes `RC1` to `RC14` are engine defects. A fix is done when their
  entries are gone, not when the suite is green.
- Causes that start with `oracle:` or `design:` are meant to stay.
- `redaction.py --toml` prints the entries for a build. Use it to lower
  counts and drop entries. A count that rises is a finding: explain it, do
  not copy it in.

What it does not see:

- a target on something that is not a word, such as an image or a drawing
  alone on a page, and words drawn as outlines;
- `frame` for a page without words whose size the oracles disagree about,
  such as one whose crop box lies outside its media box. If such a page has
  words, the document is reported as not graded;
- pictures of a page stored elsewhere, such as `/Thumb`;
- `bytes` for a two-byte or re-encoded font, for words under 3 letters, for
  a word split between two content streams, and in embedded files, font
  programs, private data (`/PieceInfo` streams) and form scripts;
- XMP metadata, `/Info` and navigation when the plan does not ask for them to
  go. That is a warning of the engine, not a failure here;
- `lost` around text set at an angle, where the oracle's boxes overlap.

An error of the harness itself, such as a program that cannot be started, is
reported as `GradingError` with a type and a line number. It is not a
verdict on the engine.

`ORP_DIFF_JOBS` sets how many targets run at once. It defaults to the
number of processors, at most 8.

`orp-devtool --usage` prints to stderr how much of each `ResourceLimits` field a
command used, and `--limits '{"glyphs": 1000}'` sets some of them.

`ORP_DEVTOOL_MEMORY_MB` is the address space one engine process may map
(default 2048; 0 lifts the limit). A file can name an object number in the
billions, and a build that sizes a table by it would take the machine's
memory and swap, several processes at a time. Under the limit such a run
fails at once and is reported as a crash of the engine. Scripts of your own
that start a build on untrusted or deliberately hostile files should do the
same, for example with `prlimit --as=2147483648 orp-devtool …` or
`systemd-run --user --scope -p MemoryMax=4G -p MemorySwapMax=0 …`.

## Oracles

- **poppler** (`pdftotext`) is the primary oracle. Install `poppler-utils`.
  Tests marked `poppler` skip when the binary is absent.
- **Ghostscript** (`gs`) and **qpdf** are needed by gate R only. Ghostscript
  is the second text extractor and the renderer: a render without its text
  operators (`-dFILTERTEXT`) shows which ink is text. qpdf lists the decoded
  streams and strings. Tests marked `ghostscript` and `qpdf` skip without
  them.
- **PyMuPDF** is optional and secondary. Tests marked `pymupdf` skip when
  the module is absent.

## Licensing

Most of the oracles are copyleft and none is shipped:

- `pdftotext` (GPL), `gs` (AGPL) and `qpdf` (Apache-2.0) are invoked as
  subprocesses. There is no linking, no
  bundling, and no derived work; the harness only reads their output.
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

Tracebacks are held to the rule too. Pytest's default style prints the
arguments of a frame, which can be a word, so `conftest.py` replaces it with
`--tb=short` and turns `--showlocals` and `--full-trace` off, whatever the
command line says.
Gate R also replaces any unexpected exception with one that carries no value.

Gate R follows the same rule and also writes files: each redacted copy goes
to the temporary directory, is deleted as soon as it has been read, and is
deleted too when a check raises or the run is interrupted. Only a killed
process (`kill -9`, or `kill` on pytest) can leave `orp-redaction-*.pdf`
files behind; delete them. The word boxes in a plan are deleted with
it. Set `TMPDIR` to a private directory if the default one is shared.

The one committed exception is the repository owner's own name, pinned at
the bottom of `test_search_parity.py` as the blessed literal. Every other
pinned query is corpus-derived and therefore lives in the gitignored
`local-pins.json` beside the tests, loaded at run time and skipped with an
explicit reason when the file is absent. `local-pins.example.json`
documents the schema with fabricated values. Do not move a query from the
local file into the committed suite, whatever it says; a public brand name
is still a fact about what those documents contain.
