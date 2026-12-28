"""Extraction gates against the poppler oracle.

Every gate here is a plain assertion. The four local-corpus producers that
used to xfail (Buddy, ING, marzo, sanitized-4) express their word gaps
positionally rather than with space glyphs, and they failed for as long as
extraction reported the raw content-stream string; they pass for real now
that it reports visual reading order, so a regression is a plain failure
and not a return to xfail.

No gate in the harness xfails any more: test_encoding.py's last one covered
sanitized-4's encoding-map hole, which is closed.
"""

import tomllib
from pathlib import Path

import devtool
import metrics
import pytest
from oracles import poppler

THRESHOLDS = tomllib.loads((Path(__file__).parent / "thresholds.toml").read_text())

GATE_A, GATE_C, GATE_D, GATE_G = "A", "C", "D", "G"

_OCG = (
    "poppler applies optional-content visibility, ORP extracts hidden text "
    "by design so it stays redactable"
)
_DENSE = "poppler merges sub-point rows and loses repeated tokens"
_SMP = "poppler drops the U+20000 surrogate pair this fixture exists to cover"
_DIAGONAL = "poppler shreds 45-degree text into two-character fragments"
_TRUNCATED = (
    "the /FontFile3 program is deliberately truncated, so poppler substitutes "
    "a font and reads three of the six codes through it while ORP keeps all "
    "six and marks the four with no decodable source as U+FFFD"
)
_TRACKED = (
    "poppler splits a letter-spaced word into its letters, at any spacing for "
    "one glyph per show operator; ORP keeps the word"
)
_NO_ROOM = (
    "poppler leaves out a space glyph that shows no gap (AVA TAR); ORP keeps "
    "it and search tries both"
)
_BREAK = (
    "poppler joins the lines at every hyphen, also Jean-Pierre and 079-555; "
    "ORP extracts the page as printed and joins only in search"
)
_NO_CHARACTER = (
    "poppler drops a tab and a code without a character, so the words around "
    "the tab run together; ORP keeps both"
)

# Gate pairs poppler cannot grade, keyed by fixture and then by gate so that
# no gate is silenced anywhere without a measured out-of-band value behind
# it. Measured on page 0 of each fixture, and re-measured after extraction
# moved to visual reading order: every value below is unchanged by that
# move, and a sweep of the whole fixture corpus finds no other page out of
# band on any gate, so no entry has become unnecessary.
#
#   fixture               gate A   gate C recall/jaccard   gate D   gate G
#   ocg-base-state-off    1.0455   1.0000 / 0.5000         2.0909   2.0000
#   ocg-hidden-content    1.0455   1.0000 / 0.5000         2.0909   2.0000
#   layers-*              one hidden word of six letters on most pages, and
#                         two on pages 0 and 5 of layers-divided: gate A is 1.2
#                         and 1.5 there, gate D 1.46 or 1.92
#   sub-pt-dense-layout   1.0889   1.0000 / 1.0000         1.4000   1.2857
#   type0-utf16-h         2.0000   0.0000 / 0.0000         2.0000   1.0000
#   ultra-dense-layout    0.9722   1.0000 / 1.0000         1.0938   1.1250
#   diagonal-text         4.0000   0.0000 / 0.0000         1.0000   0.2500
#   cff-truncated-program 6.0000   0.0000 / 0.0000         2.0000   0.3333
#   letter-spacing        1.4375   0.4286 / 0.3214         1.0000   0.6957
#   kerned-letter-sp.     2.0000   0.3182 / 0.2500         1.0000   0.5000
#   letter-sp.-rotate-*   1.4000   0.5714 / 0.5000         1.0000   0.7143
#   word-space-in-tc      0.9000   0.8889 / 0.7273         1.0000   1.1111
#   zero-advance          2.8333   0.2000 / 0.1875         1.0000   0.3529
#   line-end-hyphens      0.7525   0.5714 / 0.3077         1.0750   1.4286
#   tab-in-text           0.8364   0.5000 / 0.2857         1.0455   1.2500
#
# The combinations that are in band are deliberately not exempt: gate A on
# the ocg and dense fixtures, gate C on the two dense layouts, gate G on
# type0-utf16-h, and gate D on diagonal-text, the letter-spacing
# pages, word-space-in-tc (gate A too) and zero-advance. A perfect gate C on
# the dense layouts is the strongest regression signal the committed corpus
# has for visual ordering.
#
# Every out-of-band value on the first five sits above its band, never
# below: poppler's output drops content that is really on the page, so it
# can only make ORP look richer than the oracle, never poorer. Gate D
# therefore keeps its lower bound on those pages and relaxes only its
# upper bound.
#
# diagonal-text goes the other way, as the letter-spaced pages do, and
# needs saying out loud: poppler does not drop the diagonal line, it shreds it into
# eight fragments (six two-character and two one-character), so gate G
# lands at 0.2500, *below* its band, because ORP emits the two real
# tokens and the oracle emits eight false ones. What keeps that from
# hiding a real defect is gate D, which is in band at exactly 1.0000 and
# stays graded: every non-space character poppler sees, ORP sees, so
# nothing is lost or invented. Only the gates that compare token *shape*
# are silenced. slanted-lines, three lines at the same angle, is the same
# case; tests/integration/redact_page_space.rs pins its lines.
#
# cff-truncated-program is the only fixture here that is deliberately
# malformed, and it diverges in both directions at once: poppler substitutes
# a font for the broken program and reads three of the six codes through it
# across two lines, so gate D lands at 2.0000 above its band while gate G
# lands at 0.3333 below it. It is graded on gate B and on gate E, which
# asserts the *presence* of the replacement characters through
# DELIBERATELY_UNDECODABLE in test_encoding.py, so nothing about this page
# goes unchecked.
#
# All of them carry Rust integration coverage too: type0-utf16-h is pinned by
# an assert_eq! on the whole extracted string, diagonal-text by an
# assert_eq! on the search match text, cff-truncated-program by an
# assert_eq! on the whole extracted string, the ocg and dense fixtures by
# contains assertions on the lines that matter, and the letter-spacing
# pages, word-space-in-tc,
# line-end-hyphens and tab-in-text by what search finds and removes in
# tests/integration/redact_search.rs.
ORACLE_DIVERGENT = {
    "cff-truncated-program.pdf": {
        GATE_A: _TRUNCATED,
        GATE_C: _TRUNCATED,
        GATE_D: _TRUNCATED,
        GATE_G: _TRUNCATED,
    },
    "diagonal-text.pdf": {GATE_A: _DIAGONAL, GATE_C: _DIAGONAL, GATE_G: _DIAGONAL},
    "slanted-lines.pdf": {GATE_A: _DIAGONAL, GATE_C: _DIAGONAL, GATE_G: _DIAGONAL},
    "letter-spacing.pdf": {GATE_A: _TRACKED, GATE_C: _TRACKED, GATE_G: _TRACKED},
    "kerned-letter-spacing.pdf": {GATE_A: _TRACKED, GATE_C: _TRACKED, GATE_G: _TRACKED},
    "letter-spacing-rotate-90.pdf": {GATE_A: _TRACKED, GATE_C: _TRACKED, GATE_G: _TRACKED},
    "letter-spacing-rotate-270.pdf": {GATE_A: _TRACKED, GATE_C: _TRACKED, GATE_G: _TRACKED},
    "word-space-in-tc.pdf": {GATE_C: _NO_ROOM, GATE_G: _NO_ROOM},
    "line-end-hyphens.pdf": {
        GATE_A: _BREAK,
        GATE_C: _BREAK,
        GATE_D: _BREAK,
        GATE_G: _BREAK,
    },
    "layers-divided.pdf": {GATE_A: _OCG, GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "layers-drawn.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "layers-listed.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "layers-membership.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "layers-state.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "ocg-base-state-off.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "ocg-hidden-content.pdf": {GATE_C: _OCG, GATE_D: _OCG, GATE_G: _OCG},
    "sub-pt-dense-layout.pdf": {GATE_D: _DENSE, GATE_G: _DENSE},
    "tab-in-text.pdf": {
        GATE_A: _NO_CHARACTER,
        GATE_C: _NO_CHARACTER,
        GATE_D: _NO_CHARACTER,
        GATE_G: _NO_CHARACTER,
    },
    "type0-utf16-h.pdf": {GATE_A: _SMP, GATE_C: _SMP, GATE_D: _SMP},
    "ultra-dense-layout.pdf": {GATE_D: _DENSE, GATE_G: _DENSE},
    "zero-advance.pdf": {GATE_A: _TRACKED, GATE_C: _TRACKED, GATE_G: _TRACKED},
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
    assert got_recall >= bounds["recall_min"], f"recall {got_recall:.4f}"
    assert got_jaccard >= bounds["jaccard_min"], f"jaccard {got_jaccard:.4f}"


@pytest.mark.poppler
def test_gate_d_nonspace_parity(devtool_bin, pdf_page):
    """Already green today. It distinguishes correct word breaks from a
    decoding change, so it must never move.

    The band is two-sided because nonspace_ratio is unbounded above: an
    extractor emitting every glyph twice would score 2.0. Never relax it to
    a lower bound only.

    This gate never skips for oracle divergence. On the oracle-divergent
    pages the upper bound is dropped and the lower bound is still
    enforced, because that lower bound is the character-loss alarm and it
    is the one property here that cannot be faked. It does still skip on a
    page the oracle reads as empty, which is the shared guard every gate
    here carries. Skipping the whole test on the divergent pages would
    leave losing the hidden OCG block or the surrogate pair completely
    unguarded.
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
    assert bounds["token_count_ratio_min"] <= ratio <= bounds["token_count_ratio_max"], (
        f"token count ratio {ratio:.3f}"
    )
