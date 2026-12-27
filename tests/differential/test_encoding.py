"""Gate E: no replacement characters. Needs no oracle."""

import devtool
import metrics
import pytest

# Files with a known encoding-map hole, kept as a named registry next to the
# ones in test_extract_spacing.py so the clearing sweep finds every list.
# Empty since the CFF built-in encoding of Type1C fonts became readable. The
# registry stays so a future hole has somewhere to be recorded. Note the
# limits of the mechanism: the xfail below is imperative and conditional,
# so an entry whose file starts decoding cleanly simply passes; nothing
# fails on a stale entry. Pruning stale entries is the clearing sweep's
# job, not the gate's.
KNOWN_ENCODING_HOLE: set[str] = set()

# Fixtures whose bytes have no decodable source *by construction*, where
# U+FFFD is the intended output rather than a defect. The gate inverts on
# these rather than xfailing, so the file still carries a hard assertion: if
# one of them ever decodes, the fixture has stopped reproducing what it was
# built to reproduce and must be restated, not quietly re-graded.
# `tab-in-text.pdf` names a glyph that no list knows, inside a word.
DELIBERATELY_UNDECODABLE = {"cff-truncated-program.pdf", "tab-in-text.pdf"}


def test_gate_e_no_replacement_characters(devtool_bin, pdf_page):
    pdf, page = pdf_page
    text = devtool.extract(devtool_bin, pdf, page)["text"]
    count = metrics.fffd_count(text)
    if pdf.name in DELIBERATELY_UNDECODABLE:
        assert count > 0, (
            f"{pdf.name} page {page} decoded cleanly, but it exists to prove "
            "that a code with no readable source degrades to U+FFFD"
        )
        return
    if count and pdf.name in KNOWN_ENCODING_HOLE:
        pytest.xfail(f"{pdf.name} has an encoding-map hole, tracked separately from spacing")
    assert count == 0, f"{count} replacement characters in {pdf.name} page {page}"
