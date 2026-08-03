"""Self-tests for the metric helpers. No PDFs, no oracles, pure functions."""

import metrics


def test_tokenize_splits_on_whitespace():
    assert metrics.tokenize("ciao  mondo\nbuongiorno") == ["ciao", "mondo", "buongiorno"]


def test_mean_len_of_known_tokens():
    assert metrics.mean_len(["abcd", "ef"]) == 3.0


def test_mean_len_of_empty_is_zero():
    assert metrics.mean_len([]) == 0.0


def test_glued_rate_counts_long_tokens():
    toks = ["short", "x" * 16, "y" * 20, "ok"]
    assert metrics.glued_rate(toks) == 0.5


def test_jaccard_and_recall():
    orp = ["a", "b", "c"]
    oracle = ["b", "c", "d"]
    assert metrics.jaccard(orp, oracle) == 0.5
    assert abs(metrics.recall(orp, oracle) - (2 / 3)) < 1e-9


def test_nonspace_ratio_ignores_whitespace_differences():
    assert metrics.nonspace_ratio("ab cd", "abcd") == 1.0


def test_fffd_count():
    # Escaped rather than literal: a bare U+FFFD in source is the one
    # character an encoding mishap would silently rewrite.
    assert metrics.fffd_count("Z\ufffdrich \ufffd") == 2


def test_normalize_applies_nfkc():
    # U+FB01 LATIN SMALL LIGATURE FI normalizes to "fi".
    assert metrics.normalize("ﬁne") == "fine"


def test_fold_query_collapses_whitespace_and_lowercases():
    assert metrics.fold_query("  Ciao\n\tMONDO  ") == "ciao mondo"


def test_fold_query_does_not_apply_nfkc():
    # The engine keeps the ligature codepoint, so the fold must too:
    # folding it away here would hide gate F's one oracle divergence
    # instead of grading it.
    assert metrics.fold_query("ﬁne") == "ﬁne"


def test_fold_query_lowercases_rather_than_casefolds():
    # str.casefold maps U+00DF to "ss"; Rust's char::to_lowercase does not,
    # so neither may this.
    assert metrics.fold_query("Straße") == "straße"
