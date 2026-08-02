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

# Pages poppler cannot grade, because poppler's own output drops content
# that is really on the page. Every divergence here runs one way, with ORP
# retaining more characters than the oracle, so none of them can mask
# extraction loss. The Rust integration tests already assert exact expected
# text for all five fixtures.
ORACLE_DIVERGENT = {
    "ocg-base-state-off.pdf": (
        "poppler applies optional-content visibility, ORP extracts hidden "
        "text by design so it stays redactable"
    ),
    "ocg-hidden-content.pdf": (
        "poppler applies optional-content visibility, ORP extracts hidden "
        "text by design so it stays redactable"
    ),
    "sub-pt-dense-layout.pdf": "poppler merges sub-point rows and loses repeated tokens",
    "type0-utf16-h.pdf": "poppler drops the U+20000 surrogate pair this fixture exists to cover",
    "ultra-dense-layout.pdf": "poppler merges sub-point rows and loses repeated tokens",
}


def _texts(devtool_bin, pdf_page):
    pdf, page = pdf_page
    orp = devtool.extract(devtool_bin, pdf, page)["text"]
    oracle = poppler.page_text(pdf, page)
    return orp, oracle


def _require_gradable(pdf):
    reason = ORACLE_DIVERGENT.get(pdf.name)
    if reason is not None:
        pytest.skip(f"{pdf.name}: {reason}")


def _maybe_xfail(pdf, gate):
    if pdf.name in KNOWN_BAD:
        pytest.xfail(f"{pdf.name} fails {gate} until the SP3 spacing fix lands")


@pytest.mark.poppler
def test_gate_a_mean_token_length(devtool_bin, pdf_page):
    pdf, _ = pdf_page
    _require_gradable(pdf)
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
    """Needs no oracle, so it carries no oracle marker and keeps running on
    the oracle-divergent pages and on machines without pdftotext."""
    pdf, page = pdf_page
    orp = devtool.extract(devtool_bin, pdf, page)["text"]
    rate = metrics.glued_rate(metrics.tokenize(orp))
    if rate > THRESHOLDS["gate_b"]["glued_rate_max"]:
        _maybe_xfail(pdf, "gate B")
    assert rate <= THRESHOLDS["gate_b"]["glued_rate_max"], f"glued rate {rate:.4f}"


@pytest.mark.poppler
def test_gate_c_token_recall(devtool_bin, pdf_page):
    pdf, _ = pdf_page
    _require_gradable(pdf)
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
    """
    pdf, _ = pdf_page
    _require_gradable(pdf)
    orp, oracle = _texts(devtool_bin, pdf_page)
    if not metrics.tokenize(oracle):
        pytest.skip("oracle produced no tokens for this page")
    ratio = metrics.nonspace_ratio(orp, oracle)
    bounds = THRESHOLDS["gate_d"]
    assert bounds["nonspace_ratio_min"] <= ratio <= bounds["nonspace_ratio_max"], (
        f"non-space character parity moved to {ratio:.4f}"
    )


@pytest.mark.poppler
def test_gate_g_token_count_ratio(devtool_bin, pdf_page):
    """Guards against over-splitting: gates A-C all improve monotonically as
    the threshold drops, so this is the only thing stopping a tuning pass
    from shattering real words."""
    pdf, _ = pdf_page
    _require_gradable(pdf)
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
