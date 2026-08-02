"""Gate E: no replacement characters. Needs no oracle."""

import devtool
import metrics
import pytest


def test_gate_e_no_replacement_characters(devtool_bin, pdf_page):
    pdf, page = pdf_page
    text = devtool.extract(devtool_bin, pdf, page)["text"]
    count = metrics.fffd_count(text)
    if count and pdf.name == "sanitized-4.pdf":
        pytest.xfail("sanitized-4.pdf has an encoding-map hole, tracked separately from spacing")
    assert count == 0, f"{count} replacement characters in {pdf.name} page {page}"
