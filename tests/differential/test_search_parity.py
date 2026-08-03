"""Gate F: search parity against the poppler oracle, plus the public pins.

Gate F asks one question: of the words poppler reads in a document, how
many can the engine's search actually find? The query bank is derived from
the oracle at runtime and never persisted, so the gate covers the whole
corpus, including the four gitignored local PDFs, without a single page
character ever reaching the repository. See the Privacy section of
README.md before adding any dump or cache of the bank.

The bank has two halves. Single words catch a decoding or index defect: a
word poppler reads and the engine cannot find is a hole in the search
index. Adjacent pairs catch a spacing or line-clustering defect: the engine
has to agree with the oracle about where one word ends and the next begins,
which is the property the whole extraction stack exists to get right. The
pair bank is not restricted to letters, which is what keeps spaced account
numbers and spaced IBANs in it.

Unlike every other gate here, gate F grades a document rather than a page.
The bank is still built per page and still capped per page, so a long
document contributes proportionally; only the ratio is taken over the
whole file. That is the unit the 0.98 pair floor was measured against, and
applying a floor calibrated on documents to a single page would change what
it means: on a 60-query page it would allow one miss, which is a stricter
gate than the measurement supports and would fail pages that are within
band as documents. Per-page attribution is not lost, because the failure
message reports which pages the misses came from.

The pins at the bottom are the opposite trade: a handful of fixed literals,
oracle-free, cheap, and safe to commit. They run on file existence rather
than on --corpus, because gating them behind --corpus local would mean the
default run on the maintainer's own machine silently does not execute the
highest-value regressions in the suite.
"""

import re
import tomllib
from collections import Counter
from pathlib import Path

import conftest
import devtool
import metrics
import pytest
from oracles import poppler

THRESHOLDS = tomllib.loads((Path(__file__).parent / "thresholds.toml").read_text())
GATE_F = THRESHOLDS["gate_f"]

REPO_ROOT = Path(__file__).resolve().parents[2]

GATE_F_SINGLE, GATE_F_MULTI = "F-single", "F-multi"

# A pair whose words sit closer than this many points is still one pair;
# poppler occasionally reports boxes that touch or overlap by a hair.
MIN_PAIR_GAP = -0.1

# Unicode-aware "all letters": no digits, no underscore, no punctuation.
ALPHABETIC = re.compile(r"[^\W\d_]+")

_LIGATURE = (
    "poppler decomposes U+FB01 to the ASCII pair fi while the engine keeps "
    "the ligature codepoint it read from ToUnicode, so the oracle's pair "
    "query is unfindable by construction. Search performs no Unicode "
    "normalization by design, which is recorded in docs/internals/"
    "13-limitations.md; NFKC on both sides of this gate would hide the "
    "divergence rather than grade it"
)

# Pages poppler cannot grade on gate F, keyed by fixture and then by half of
# the gate, following the ORACLE_DIVERGENT convention in
# test_extract_spacing.py so that a clearing sweep finds every registry.
#
# Only the pair half of encoding-differences.pdf is exempt. Its single-word
# bank is one query that passes, and leaving that graded is the whole point
# of splitting the registry by half rather than by file: measured on the
# committed corpus, single-word is 88/88 with this entry in place and the
# pair half is 48/48, against 48/49 without it.
#
# diagonal-text.pdf needs no entry. Poppler shreds its 45-degree line into
# fragments shorter than min_single_word_len, so the page produces no bank
# at all and self-skips. The two OCG fixtures need no entry either: poppler
# sees a subset of what the engine sees, and gate F only asks the engine to
# find what poppler found, so they stay graded and are useful signal.
# type0-utf16-h.pdf self-skips on an empty bank because poppler reads
# nothing there.
#
# This entry is permanent. No task deletes it; a future engine that folded
# ligatures in the search index would.
ORACLE_DIVERGENT_F = {
    "encoding-differences.pdf": {GATE_F_MULTI: _LIGATURE},
}

# Files with a known visual-line clustering defect, kept as a named registry
# next to the ones in test_extract_spacing.py and test_encoding.py.
#
# Buddy.pdf merges two table rows into one visual line and then sorts along
# the row axis, which splices an amount and two dates between the halves of
# a two-word description. The engine's normalized page text puts the two
# halves 26 characters apart where poppler puts them adjacent, so no
# whitespace-collapsing search can join them.
#
# This is permanent for this branch and is tracked as a separate table-row
# clustering follow-up. It is deliberately not an acceptance criterion of
# any task here: nothing in this plan turns it green, and pretending
# otherwise would make some other task look like it failed.
#
# Buddy.pdf's own pair rate is 180/180 = 1.0000, so the conditional xfail on
# the multi-word gate never fires; the registry is what the synthetic phrase
# pin at the bottom of this file hangs on.
KNOWN_LINE_CLUSTER_GAP = {"Buddy.pdf"}

# Files where the pair gate is out of band because the engine and poppler
# disagree about whether a single character belongs to the word beside it.
#
# Measured on ING.pdf: 287/300 = 0.9567. Twelve of the thirteen misses have
# a one-character half, in both directions. Five are pairs poppler splits
# off the front of a word that the engine reads whole, where the engine is
# the one that is right and the query is fictitious. Six are a word next to
# a one-character table cell that poppler puts on one line and the engine
# separates. Exactly one miss, a nine-character and a three-character half
# the engine runs together, is an ordinary lost word gap.
#
# This is NOT the hyphenation gap the research synthesis predicted here. The
# line-end dash elision landed and works: the synthetic phrase pin below is
# green because of it. It cannot move this number, because pair queries are
# built from words inside a single poppler line and a line-end dash by
# definition sits between two lines. The synthesis reached the hyphen
# diagnosis from a classifier that only asked whether the space-stripped
# pair appears in the engine's text, which is true for a word poppler split
# as well as for a word the engine glued.
#
# Not fixed by any task in this plan. Tracked with the table-row clustering
# follow-up, since the six table-cell misses are the same defect.
KNOWN_PAIR_SEGMENTATION_GAP = {"ING.pdf"}


def pytest_generate_tests(metafunc):
    """One parameter per corpus file, for the two document-level gates.

    conftest.py parametrizes `pdf_page` for the per-page gates; this hook is
    local to this module and adds the per-document axis without changing
    that. Page counts are read at test time rather than at collection time,
    so this needs no built binary to collect.
    """
    if "pdf_file" not in metafunc.fixturenames:
        return
    corpus = conftest.corpus_files(metafunc.config)
    metafunc.parametrize("pdf_file", corpus, ids=[pdf.name for pdf in corpus])


def _divergence(pdf, half):
    return ORACLE_DIVERGENT_F.get(pdf.name, {}).get(half)


def _require_gradable(pdf, half):
    reason = _divergence(pdf, half)
    if reason is not None:
        pytest.skip(f"{pdf.name} gate {half}: {reason}")


def _downsample(queries):
    """Deduplicate preserving order, then take an even stride through it.

    A stride needs no RNG and therefore no seed to pin, so the bank is
    reproducible from the oracle's output alone.
    """
    unique = list(dict.fromkeys(queries))
    limit = GATE_F["max_queries_per_page"]
    if len(unique) <= limit:
        return unique
    return unique[:: max(1, len(unique) // limit)][:limit]


def single_word_bank(pdf, page):
    """Every oracle word long enough and alphabetic enough to grade.

    Alphabetic-only keeps this half about words rather than about runs of
    punctuation, and the length floor drops queries so short they would
    match somewhere on almost any page.
    """
    queries = []
    for line in poppler.page_words(pdf, page):
        for word in line:
            folded = metrics.fold_query(word.text)
            if len(folded) >= GATE_F["min_single_word_len"] and ALPHABETIC.fullmatch(folded):
                queries.append(folded)
    return _downsample(queries)


def multi_word_bank(pdf, page):
    """Adjacent oracle words that are one plain space apart.

    The geometry filter is what makes this half meaningful. Without it the
    bank fills with pairs that straddle a column gap or a tab stop, where
    disagreeing with the oracle is not a defect. Measured on the local
    corpus: naive same-line bigrams score 0.9467, pair_gap_factor 1.0 scores
    0.9613, and 0.4 scores 0.9787.
    """
    queries = []
    for line in poppler.page_words(pdf, page):
        for left, right in zip(line, line[1:]):
            gap = right.x_min - left.x_max
            if not MIN_PAIR_GAP <= gap <= GATE_F["pair_gap_factor"] * max(
                left.height, right.height
            ):
                continue
            folded = metrics.fold_query(f"{left.text} {right.text}")
            if len(folded) >= GATE_F["min_pair_len"]:
                queries.append(folded)
    return _downsample(queries)


def _found(devtool_bin, pdf, page, query):
    return bool(devtool.search(devtool_bin, pdf, page, query))


def _misses(devtool_bin, pdf, page, bank):
    return [query for query in bank if not _found(devtool_bin, pdf, page, query)]


def _miss_shape(devtool_bin, pdf, missed):
    """Classify misses without quoting a single character of them.

    Whether each half is findable on its own, whether the space-stripped
    pair appears in the engine's own text, and how short the shortest half
    is are enough to tell an oracle segmentation artifact from a real
    spacing defect, and all three are counts.
    """
    both_halves_findable = 0
    concatenation_present = 0
    shortest_half = Counter()
    for page, query in missed:
        halves = query.split(" ")
        shortest_half[min(len(half) for half in halves)] += 1
        if len(halves) == 2 and all(_found(devtool_bin, pdf, page, half) for half in halves):
            both_halves_findable += 1
        text = metrics.fold_query(devtool.extract(devtool_bin, pdf, page)["text"])
        if "".join(halves) in "".join(text.split()):
            concatenation_present += 1
    pages = Counter(page for page, _ in missed)
    return (
        f"{both_halves_findable} with both halves findable alone, "
        f"{concatenation_present} whose space-stripped form is in the engine's text, "
        f"mean query length {sum(len(q) for _, q in missed) / len(missed):.1f}\n"
        f"  shortest half length -> count: {dict(sorted(shortest_half.items()))}\n"
        f"  page -> miss count: {dict(sorted(pages.items()))}"
    )


def _report(devtool_bin, pdf, half, size, missed):
    """A failure message of counts and ratios only. Never a query."""
    found = size - len(missed)
    return (
        f"{pdf.name} gate {half}: {found}/{size} = {found / size:.4f}\n"
        f"  {len(missed)} misses: {_miss_shape(devtool_bin, pdf, missed)}\n"
        f"  bank derived from {poppler.version()}"
    )


def _grade(devtool_bin, pdf, half, bank_of):
    """Run the whole document's bank. Returns (bank size, [(page, query)]).

    Pages whose bank is empty contribute nothing rather than skipping the
    file: an image-only page in an otherwise text-bearing document must not
    take the rest of the document out of the gate.
    """
    _require_gradable(pdf, half)
    size, missed = 0, []
    for page in range(devtool.info(devtool_bin, pdf)["pageCount"]):
        bank = bank_of(pdf, page)
        if not bank:
            continue
        size += len(bank)
        missed += [(page, query) for query in _misses(devtool_bin, pdf, page, bank)]
    if not size:
        pytest.skip(f"{pdf.name} produced no gate {half} queries")
    return size, missed


@pytest.mark.poppler
def test_gate_f_single_word_parity(devtool_bin, pdf_file):
    """Every word the oracle reads must be findable through search.

    The floor is 1.0 and it means what it says: a single unfindable word is
    a hole in the search index, not a rounding error. It is the one rate in
    this file that is not a tolerance, and it holds on every file in both
    corpora today, so any miss at all is new.
    """
    size, missed = _grade(devtool_bin, pdf_file, GATE_F_SINGLE, single_word_bank)
    rate = (size - len(missed)) / size
    assert rate >= GATE_F["single_word_hit_rate_min"], _report(
        devtool_bin, pdf_file, GATE_F_SINGLE, size, missed
    )


@pytest.mark.poppler
def test_gate_f_multi_word_parity(devtool_bin, pdf_file):
    """Adjacent oracle words must stay adjacent in the engine's index.

    This is the gate that fails when a word gap is lost, when a line-end
    dash is not elided, or when two table rows are clustered into one visual
    line. It is the strongest single signal in the harness that extraction
    and search agree with each other about the document.
    """
    minimum = GATE_F["multi_word_hit_rate_min"]
    size, missed = _grade(devtool_bin, pdf_file, GATE_F_MULTI, multi_word_bank)
    rate = (size - len(missed)) / size
    if rate < minimum and pdf_file.name in KNOWN_PAIR_SEGMENTATION_GAP:
        # Conditional, so the day the disagreement is resolved this flips to
        # a real pass rather than to an XPASS.
        pytest.xfail(f"{pdf_file.name} disagrees with poppler about single-character words")
    if rate < minimum and pdf_file.name in KNOWN_LINE_CLUSTER_GAP:
        pytest.xfail(f"{pdf_file.name} merges table rows into one visual line")
    assert rate >= minimum, _report(devtool_bin, pdf_file, GATE_F_MULTI, size, missed)


# ---------------------------------------------------------------------------
# Public pins.
#
# Every literal below is either the repository owner's own name or a public
# brand, so none of it is personal data derived from the local corpus. Do
# not add a query taken from those documents; the runtime bank above exists
# precisely so that no such query ever needs to be written down.
# ---------------------------------------------------------------------------


def _local_pdf(name):
    path = REPO_ROOT / name
    if not path.exists():
        pytest.skip(f"{name} absent from the repository root")
    return path


@pytest.mark.local_corpus
@pytest.mark.parametrize(
    ("name", "page", "query", "expected"),
    [
        # Two occurrences, not one and not three: an exact count pins the
        # match loop against both dropping a hit and double-reporting one.
        ("Buddy.pdf", 0, "Fabio Fontana", 2),
        # The inverse pin, and the most important one here. It is what stops
        # a future "strip all whitespace before matching" shortcut from
        # making the engine report text that is not on the page.
        ("Buddy.pdf", 0, "FabioFontana", 0),
    ],
)
def test_pin_exact_match_count(devtool_bin, name, page, query, expected):
    pdf = _local_pdf(name)
    matches = devtool.search(devtool_bin, pdf, page, query)
    assert len(matches) == expected


@pytest.mark.local_corpus
@pytest.mark.parametrize(
    ("name", "page", "query"),
    [
        # A two-word phrase inside a table cell.
        ("Buddy.pdf", 2, "synthetic phrase"),
        # A two-word phrase whose halves come from different fonts.
        ("marzo.pdf", 0, "synthetic phrase"),
        # A phrase split across a line by a space-separated line-end dash.
        # Green because the search index elides that dash.
        ("ING.pdf", 4, "synthetic phrase"),
    ],
)
def test_pin_phrase_is_findable(devtool_bin, name, page, query):
    pdf = _local_pdf(name)
    matches = devtool.search(devtool_bin, pdf, page, query)
    assert len(matches) >= 1


@pytest.mark.local_corpus
def test_pin_phrase_split_by_table_row_clustering(devtool_bin):
    """A public brand the engine cannot find because two table rows merge.

    Poppler reads the two words adjacent; the engine's normalized text puts
    them 26 characters apart with an amount and two dates spliced between,
    because the two table rows are clustered into one visual line and then
    sorted along the row axis.

    Kept as a pin rather than deleted so the follow-up has an executable
    definition of done, and conditional so that fixing table-row clustering
    turns it into a real pass instead of an XPASS.
    """
    pdf = _local_pdf("Buddy.pdf")
    matches = devtool.search(devtool_bin, pdf, 1, "synthetic phrase")
    if not matches and pdf.name in KNOWN_LINE_CLUSTER_GAP:
        pytest.xfail("two table rows merge into one visual line, tracked as a separate follow-up")
    assert len(matches) >= 1
