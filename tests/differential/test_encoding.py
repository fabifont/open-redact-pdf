"""Gate E: no replacement characters. Needs no oracle."""

import devtool
import metrics
import pytest

# Files with a known encoding-map hole, kept as a named registry next to the
# ones in test_extract_spacing.py so the clearing sweep finds every list.
KNOWN_ENCODING_HOLE = {"sanitized-4.pdf"}


def test_gate_e_no_replacement_characters(devtool_bin, pdf_page):
    pdf, page = pdf_page
    text = devtool.extract(devtool_bin, pdf, page)["text"]
    count = metrics.fffd_count(text)
    if count and pdf.name in KNOWN_ENCODING_HOLE:
        pytest.xfail(f"{pdf.name} has an encoding-map hole, tracked separately from spacing")
    assert count == 0, f"{count} replacement characters in {pdf.name} page {page}"
