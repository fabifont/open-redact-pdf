"""Extraction gates against the poppler oracle.

Files listed in KNOWN_BAD fail today because extract_text returns the raw
content-stream string with no inferred word breaks. They xfail only while
the metric is genuinely out of bounds, so the SP3 fix flips them to real
passes rather than to XPASS, and a regression after that fix lands is a
plain failure rather than a return to xfail.

A partial fix that leaves a file out of bounds still reports xfail, which
is green. Whoever lands the fix must therefore check that the xfail count
reaches zero, not merely that the suite is green.
"""

import tomllib
from pathlib import Path

import devtool
import metrics
import pytest
from oracles import poppler

THRESHOLDS = tomllib.loads((Path(__file__).parent / "thresholds.toml").read_text())

# Producers whose word gaps are positional rather than explicit space
# glyphs. The first three lose every gap. sanitized-4 loses only some, but
# on its worst page 27 of the 29 oracle tokens it misses are still present
# as substrings of the extracted text, which is the same defect: the
# characters arrive, the word breaks do not. Its remaining handful of
# genuinely absent tokens per page is the encoding hole that gate E covers.
KNOWN_BAD = {"Buddy.pdf", "ING.pdf", "marzo.pdf", "sanitized-4.pdf"}

GATE_A, GATE_C, GATE_D, GATE_G = "A", "C", "D", "G"

_OCG = (
    "poppler applies optional-content visibility, ORP extracts hidden text "
    "by design so it stays redactable"
)
_DENSE = "poppler merges sub-point rows and loses repeated tokens"
_SMP = "poppler drops the U+20000 surrogate pair this fixture exists to cover"
_DIAGONAL = "poppler shreds 45-degree text into two-character fragments"

# Gate pairs poppler cannot grade, keyed by fixture and then by gate so that
# no gate is silenced anywhere without a measured out-of-band value behind
# it. Measured on page 0 of each fixture:
#
#   fixture               gate A   gate C recall/jaccard   gate D   gate G
#   ocg-base-state-off    1.0455   1.0000 / 0.5000         2.0909   2.0000
#   ocg-hidden-content    1.0455   1.0000 / 0.5000         2.0909   2.0000
#   sub-pt-dense-layout   1.0889   1.0000 / 1.0000         1.4000   1.2857
#   type0-utf16-h         2.0000   0.0000 / 0.0000         2.0000   1.0000
#   ultra-dense-layout    0.9722   1.0000 / 1.0000         1.0938   1.1250
#   diagonal-text         4.0000   0.0000 / 0.0000         1.0000   0.2500
#
# Eight of those twenty-four combinations are in band and are deliberately
# not exempt: gate A on all but type0-utf16-h and diagonal-text, gate C on
# the two dense layouts, gate G on type0-utf16-h, and gate D on
# diagonal-text. A perfect gate C on the dense layouts is the strongest
# regression signal the committed corpus has for visual ordering.
#
# Every out-of-band value on the first five sits above its band, never
# below: poppler's output drops content that is really on the page, so it
# can only make ORP look richer than the oracle, never poorer. Gate D
# therefore keeps its lower bound on those pages and relaxes only its
# upper bound.
#
# diagonal-text is the one exception to that direction and needs saying
# out loud: poppler does not drop the diagonal line, it shreds it into
# eight two-character fragments, so gate G lands at 0.2500, *below* its
# band, because ORP emits the two real tokens and the oracle emits eight
# false ones. What keeps that from hiding a real defect is gate D, which
# is in band at exactly 1.0000 and stays graded: every non-space character
# poppler sees, ORP sees, so nothing is lost or invented. Only the gates
# that compare token *shape* are silenced.
#
# All six carry Rust integration coverage too: type0-utf16-h is pinned by
# an assert_eq! on the whole extracted string, diagonal-text by an
# assert_eq! on the search match text, the other four by contains
# assertions on the lines that matter.
ORACLE_DIVERGENT = {
    "diagonal-text.pdf": {GATE_A: _DIAGONAL, GATE_C: _DIAGONAL, GATE_G: _DIAGONAL},
    "ocg-base-state-off.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "ocg-hidden-content.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "sub-pt-dense-layout.pdf": {GATE_D: _DENSE, GATE_G: _DENSE},
    "type0-utf16-h.pdf": {GATE_A: _SMP, GATE_C: _SMP, GATE_D: _SMP},
    "ultra-dense-layout.pdf": {GATE_D: _DENSE, GATE_G: _DENSE},
}


def _texts(devtool_bin, pdf_page):
    pdf, page = pdf_page
    orp = devtool.extract(devtool_bin, pdf, page)["text"]
    oracle = poppler.page_text(pdf, page)
    return orp, oracle


def _divergence(pdf, gate):
    return ORACLE_DIVERGENT.get(pdf.name, {}).get(gate)


def _require_gradable(pdf, gate):
    reason = _divergence(pdf, gate)
    if reason is not None:
        pytest.skip(f"{pdf.name} gate {gate}: {reason}")


def _maybe_xfail(pdf, gate):
    if pdf.name in KNOWN_BAD:
        pytest.xfail(f"{pdf.name} fails {gate} until the SP3 spacing fix lands")


@pytest.mark.poppler
def test_gate_a_mean_token_length(devtool_bin, pdf_page):
    pdf, _ = pdf_page
    _require_gradable(pdf, GATE_A)
    orp, oracle = _texts(devtool_bin, pdf_page)
    oracle_tokens = metrics.tokenize(oracle)
    if not oracle_tokens:
        pytest.skip("oracle produced no tokens for this page")
    ratio = metrics.mean_len(metrics.tokenize(orp)) / metrics.mean_len(oracle_tokens)
    bounds = THRESHOLDS["gate_a"]
    if not bounds["mean_ratio_min"] <= ratio <= bounds["mean_ratio_max"]:
        _maybe_xfail(pdf, "gate A")
    assert bounds["mean_ratio_min"] <= ratio <= bounds["mean_ratio_max"], f"mean ratio {ratio:.3f}"


def test_gate_b_glued_token_rate(devtool_bin, pdf_page):
    """Needs no oracle, so it carries no oracle marker and still runs on a
    machine without pdftotext.

    It is close to vacuous on the committed fixtures, whose longest token is
    a handful of characters against a 15 character threshold. The real
    corpus is what exercises it.
    """
    pdf, page = pdf_page
    orp = devtool.extract(devtool_bin, pdf, page)["text"]
    rate = metrics.glued_rate(metrics.tokenize(orp))
    if rate > THRESHOLDS["gate_b"]["glued_rate_max"]:
        _maybe_xfail(pdf, "gate B")
    assert rate <= THRESHOLDS["gate_b"]["glued_rate_max"], f"glued rate {rate:.4f}"


@pytest.mark.poppler
def test_gate_c_token_recall(devtool_bin, pdf_page):
    pdf, _ = pdf_page
    _require_gradable(pdf, GATE_C)
    orp, oracle = _texts(devtool_bin, pdf_page)
    orp_tokens, oracle_tokens = metrics.tokenize(orp), metrics.tokenize(oracle)
    if not oracle_tokens:
        pytest.skip("oracle produced no tokens for this page")
    got_recall = metrics.recall(orp_tokens, oracle_tokens)
    got_jaccard = metrics.jaccard(orp_tokens, oracle_tokens)
    bounds = THRESHOLDS["gate_c"]
    if got_recall < bounds["recall_min"] or got_jaccard < bounds["jaccard_min"]:
        _maybe_xfail(pdf, "gate C")
    assert got_recall >= bounds["recall_min"], f"recall {got_recall:.4f}"
    assert got_jaccard >= bounds["jaccard_min"], f"jaccard {got_jaccard:.4f}"


@pytest.mark.poppler
def test_gate_d_nonspace_parity(devtool_bin, pdf_page):
    """Already green today. It distinguishes correct word breaks from a
    decoding change, so it must never move.

    The band is two-sided because nonspace_ratio is unbounded above: an
    extractor emitting every glyph twice would score 2.0. Never relax it to
    a lower bound only.

    This gate never skips. On the oracle-divergent pages the upper bound is
    dropped and the lower bound is still enforced, because that lower bound
    is the character-loss alarm and it is the one property here that cannot
    be faked. Skipping the whole test on those pages would leave losing the
    hidden OCG block or the surrogate pair completely unguarded.
    """
    pdf, _ = pdf_page
    orp, oracle = _texts(devtool_bin, pdf_page)
    if not metrics.tokenize(oracle):
        pytest.skip("oracle produced no tokens for this page")
    ratio = metrics.nonspace_ratio(orp, oracle)
    bounds = THRESHOLDS["gate_d"]
    assert ratio >= bounds["nonspace_ratio_min"], (
        f"non-space character parity fell to {ratio:.4f}, extraction is losing characters"
    )
    if _divergence(pdf, GATE_D) is not None:
        return
    assert ratio <= bounds["nonspace_ratio_max"], (
        f"non-space character parity rose to {ratio:.4f}"
    )


@pytest.mark.poppler
def test_gate_g_token_count_ratio(devtool_bin, pdf_page):
    """Guards against over-splitting: gates A-C all improve monotonically as
    the threshold drops, so this is the only thing stopping a tuning pass
    from shattering real words."""
    pdf, _ = pdf_page
    _require_gradable(pdf, GATE_G)
    orp, oracle = _texts(devtool_bin, pdf_page)
    oracle_tokens = metrics.tokenize(oracle)
    if not oracle_tokens:
        pytest.skip("oracle produced no tokens for this page")
    ratio = len(metrics.tokenize(orp)) / len(oracle_tokens)
    bounds = THRESHOLDS["gate_g"]
    if not bounds["token_count_ratio_min"] <= ratio <= bounds["token_count_ratio_max"]:
        _maybe_xfail(pdf, "gate G")
    assert bounds["token_count_ratio_min"] <= ratio <= bounds["token_count_ratio_max"], (
        f"token count ratio {ratio:.3f}"
    )
