"""Gate F: search parity against the poppler oracle, plus the public pins.

Gate F asks one question: of the words poppler reads in a document, how
many can the engine's search actually find? The query bank is derived from
the oracle at runtime and never persisted, so the gate covers the whole
corpus, including the four gitignored local PDFs, without a single page
character ever reaching the repository. See the Privacy section of
README.md before adding any dump or cache of the bank.

The bank has two halves. Single words catch a decoding or index defect: a
word poppler reads and the engine cannot find is a hole in the search
index. Adjacent pairs catch a line-membership defect: two words the oracle
sets tightly together must still be adjacent once the engine has assembled
its visual lines. The pair bank is not restricted to letters, which is what
keeps spaced account numbers and spaced IBANs in it.

Be precise about what the pair half does not cover. Its geometry filter
admits only pairs closer than 0.4 glyph heights, so a lost positional word
gap is outside it by construction and a line-end dash is outside it because
pairs never span two oracle lines. Those live in the Rust integration
suite. On the committed fixtures the pair half is thin for the same reason:
the fixtures built to reproduce word-gap defects contribute no queries at
all. Its real subject is the local corpus.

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
import json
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
#
# Unlike the registries below it, this one skips rather than xfails, and so
# carries no floor. That is only acceptable because the exempted bank is a
# single query: there is no room under it for a regression to hide. Should
# a file ever be exempted here with a bank of more than one query, it needs
# the floor treatment the pair registries get.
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
# Buddy.pdf's own pair rate is 180/180 = 1.0000, so this registry does not
# feed the multi-word gate at all: membership here must never relax a gate
# for a file whose measured rate does not need relaxing (it would silently
# also disable the per-page miss cap). The registry exists solely as the
# switch for the cluster-split pin at the bottom of this file, which is
# where the table-row gap has its executable definition of done.
KNOWN_LINE_CLUSTER_GAP = {"Buddy.pdf"}

# Files where the pair gate is out of band, with the measured value and the
# measured cause. Every miss behind this entry was classified from the
# oracle's own glyph boxes; none of them is the engine gluing two words
# together.
#
# Measured on ING.pdf: 287/300 = 0.9567, thirteen misses in two groups.
#
# Seven are poppler over-splitting one word into two boxes. Both halves sit
# at the same height and the same baseline (identical yMin and yMax), the
# gap between them is 0.91 to 1.82 pt against a per-page median of 2.00 to
# 2.91 pt for pairs that do hit, and the engine has the joined form as a
# single token. The engine is right and the query is fictitious. This group
# includes the one miss whose halves are nine and three characters, at a
# 1.42 pt gap: it is not a lost word gap, which is what an earlier revision
# of this comment claimed.
#
# Six are superscripts. A 5.33 pt glyph sits 3.34 pt above the baseline of
# the 8.00 pt word beside it (a yMax delta; the box tops differ by 0.67 pt),
# poppler keeps them on one line, and the engine splits the raised glyph
# onto its own visual line. That is the documented line-detection limitation
# in docs/internals/13-limitations.md, where a glyph offset by more than 10%
# of the surrounding dominant height leaves the line. sanitized-4.pdf page 0
# misses its two pairs in the same family, though with a milder offset: an
# 18.08 pt box beside an 11.30 pt one, box tops 5.52 pt apart but baselines
# only 1.26 pt apart. It is in band anyway, and it is a different defect
# from Buddy.pdf's merged table rows.
#
# This is NOT the hyphenation gap the research synthesis predicted here. The
# line-end dash elision landed and works: the line-end dash entry among the
# local pins (see local-pins.json) is green because of it. It cannot move
# this number, because pair queries are
# built from words inside a single poppler line and a line-end dash by
# definition sits between two lines. The synthesis reached the hyphen
# diagnosis from a classifier that only asked whether the space-stripped
# pair appears in the engine's text, which is true for a word poppler split
# as well as for a word the engine glued.
#
# Not fixed by any task in this plan. Tracked with the superscript
# line-split follow-up, not with the table-row clustering one.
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
    # Ceiling division: floor gives stride 1 whenever limit < len < 2*limit,
    # which turns the promised even stride into a plain prefix of the page.
    stride = -(-len(unique) // limit)
    return unique[::stride][:limit]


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
    corpus today: unfiltered same-line bigrams score 1461/1500 = 0.9740,
    pair_gap_factor 1.0 scores 1457/1500 = 0.9713, and 0.4 scores
    1484/1500 = 0.9893.

    The filter also decides what this half does *not* grade. A word gap
    wide enough to be a positional layout gap is out of the bank by
    construction: on the three fixtures built to reproduce lost word gaps
    the word gaps measure 0.65, 0.90 and 0.97 of glyph height against a 0.4
    ceiling. None of the three contributes a single query, though the gap
    filter is not the only reason: two tc-spread-items.pdf pairs do pass the
    geometry test at 0.07 and 0.36 and are then dropped by min_pair_len. The
    conclusion is the same either way. Lost word gaps are covered by the
    Rust integration suite, not here.
    """
    queries = []
    for line in poppler.page_words(pdf, page):
        for left, right in zip(line, line[1:]):
            gap = right.x_min - left.x_max
            if not GATE_F["min_pair_gap"] <= gap <= GATE_F["pair_gap_factor"] * max(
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
    """Tightly spaced adjacent oracle words must stay adjacent in the index.

    Scope is exactly the bank: pairs the oracle sets less than 0.4 glyph
    heights apart, inside one oracle line. That catches a raised or
    offset glyph leaving its visual line, and a pair of table cells the
    engine reads in a different order from the oracle. It does not catch a
    lost positional word gap, because a gap that wide never enters the bank,
    and it cannot catch a missing line-end dash elision, because a line-end
    dash sits between two oracle lines and a pair never spans two. Both of
    those are covered by the Rust integration suite.

    The gate has two parts. The ratio is taken over the document, which is
    the unit the floor was measured against. The per-page cap is the
    locality backstop: a long document's ratio can absorb one page that
    collapses, and counting misses per page catches that without turning
    into a second, stricter copy of the ratio.

    A file registered in KNOWN_PAIR_SEGMENTATION_GAP xfails on the document
    ratio before the per-page cap runs, so the cap protects only files
    without that registry entry. ING page 2 already sits at five misses
    against the cap of four, so grading it would flip the xfail to a hard
    failure the moment that page were reached; the registry floor, not the
    cap, is what bounds a regression on a registered file.

    KNOWN_LINE_CLUSTER_GAP deliberately does NOT relax this gate: its one
    member measures 1.0000 here, so an entry could only ever license a
    regression (and would silently disable the per-page cap with it). The
    table-row gap is pinned by the cluster-split pin below instead.
    """
    minimum = GATE_F["multi_word_hit_rate_min"]
    size, missed = _grade(devtool_bin, pdf_file, GATE_F_MULTI, multi_word_bank)
    rate = (size - len(missed)) / size

    # Registered files keep a floor. A registry records a measured value; on
    # its own it would also license every value below that one, so a
    # regression on a registered file would XFAIL exactly like the known gap.
    if pdf_file.name in KNOWN_PAIR_SEGMENTATION_GAP:
        floor = GATE_F["registered_hit_rate_floor"]
        assert rate >= floor, _report(devtool_bin, pdf_file, GATE_F_MULTI, size, missed)
        if rate < minimum:
            # Conditional, so the day the disagreement is resolved this
            # flips to a real pass rather than to an XPASS.
            pytest.xfail(f"{pdf_file.name} splits raised glyphs poppler keeps on the line")

    assert rate >= minimum, _report(devtool_bin, pdf_file, GATE_F_MULTI, size, missed)
    worst_page, worst = Counter(page for page, _ in missed).most_common(1)[0] if missed else (0, 0)
    assert worst <= GATE_F["max_page_misses"], (
        f"{pdf_file.name} gate {GATE_F_MULTI} is in band overall at {rate:.4f} but page "
        f"{worst_page} misses {worst} of its queries\n"
        f"  {_report(devtool_bin, pdf_file, GATE_F_MULTI, size, missed)}"
    )


# ---------------------------------------------------------------------------
# Pins.
#
# The only query literals committed below are the repository owner's own
# name, the one blessed literal. Every query that is derived from a local
# corpus document, even a public brand name or generic English words, lives
# in the gitignored local-pins.json beside this file (schema documented in
# local-pins.example.json and README.md) and is loaded at run time, so no
# corpus-derived text is ever written into the repository. Do not add a
# committed query taken from those documents; the runtime bank above exists
# precisely so that no such query ever needs to be written down.
# ---------------------------------------------------------------------------

LOCAL_PINS_PATH = Path(__file__).parent / "local-pins.json"


def _local_pins(section):
    """Pin rows from the gitignored local-pins file, or a skip placeholder.

    Returning a skip param instead of an empty list keeps the test visible
    in every run: a machine without the pins file sees an explicit skip, not
    a silently missing test id.
    """
    if LOCAL_PINS_PATH.exists():
        rows = json.loads(LOCAL_PINS_PATH.read_text()).get(section, [])
        if rows:
            return [(row["name"], row["page"], row["query"]) for row in rows]
    reason = f"no {section!r} entries in {LOCAL_PINS_PATH.name}"
    return [pytest.param("", 0, "", marks=pytest.mark.skip(reason=reason))]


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
@pytest.mark.parametrize(("name", "page", "query"), _local_pins("findable"))
def test_pin_phrase_is_findable(devtool_bin, name, page, query):
    """Phrases that must stay findable, loaded from the local pins file.

    The local file documents per entry why it is pinned (a table cell, a
    mixed-font phrase, a line-end dash elision); the committed suite only
    asserts that every entry finds at least one match.
    """
    pdf = _local_pdf(name)
    matches = devtool.search(devtool_bin, pdf, page, query)
    assert len(matches) >= 1


@pytest.mark.local_corpus
@pytest.mark.parametrize(("name", "page", "query"), _local_pins("cluster_split"))
def test_pin_phrase_split_by_table_row_clustering(devtool_bin, name, page, query):
    """A phrase the engine cannot find because two table rows merge.

    Poppler reads the two words adjacent; the engine's normalized text puts
    them apart with other cells spliced between, because the two table rows
    are clustered into one visual line and then sorted along the row axis.

    Kept as a pin rather than deleted so the follow-up has an executable
    definition of done, and conditional so that fixing table-row clustering
    turns it into a real pass instead of an XPASS.
    """
    pdf = _local_pdf(name)
    matches = devtool.search(devtool_bin, pdf, page, query)
    if not matches and pdf.name in KNOWN_LINE_CLUSTER_GAP:
        pytest.xfail("two table rows merge into one visual line, tracked as a separate follow-up")
    assert len(matches) >= 1
