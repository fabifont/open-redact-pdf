"""Gate D: what an apply changes outside its targets. See damage.py.

With ORP_REFERENCE_DEVTOOL set to another build, a plan that one applies and
this one refuses is a finding as well.
"""

import os
import sys
from pathlib import Path

import conftest
import damage
import pytest

FIXTURES = conftest.REPO_ROOT / "tests" / "fixtures"

# The files of known-redaction-failures.toml whose words poppler places
# otherwise than they are drawn. Their words and pictures say nothing here.
MISPLACED = {
    "cff-truncated-program.pdf": "the font program is cut short on purpose",
    "deep-font.pdf": "poppler takes the height of a word from the descriptor",
    "diagonal-text.pdf": "poppler cuts slanted text into upright boxes",
    "slanted-lines.pdf": "poppler cuts slanted text into upright boxes",
    "tounicode-empty-entry.pdf": "Ghostscript replaces a font that is not embedded",
    "tounicode-layouts.pdf": "a font that is not embedded is replaced by another",
    "type0-embedded-cmap.pdf": "Ghostscript replaces a font that is not embedded",
    "type0-indirect-widths.pdf": "Ghostscript replaces a font that is not embedded",
    "zero-advance.pdf": "a glyph without a width is selected half an em to each side",
}


def pytest_generate_tests(metafunc):
    if "pdf_file" in metafunc.fixturenames:
        corpus = conftest.corpus_files(metafunc.config)
        metafunc.parametrize("pdf_file", corpus, ids=[pdf.name for pdf in corpus])


def _reference():
    given = os.environ.get("ORP_REFERENCE_DEVTOOL")
    return Path(given).resolve() if given else None


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_gate_d_nothing_else_changed(devtool_bin, pdf_file):
    result = damage.grade_file(devtool_bin, pdf_file, _reference())
    if result is None:
        pytest.skip(f"{pdf_file.name} cannot be read by the engine or an oracle")
    applied, _, findings = result
    if pdf_file.name in MISPLACED:
        excused = (damage.PICTURE, damage.WORD)
        findings = [found for found in findings if found[0] not in excused]
    assert not findings, "\n".join(f"{pdf_file.name}: {': '.join(found)}" for found in findings)
    if not applied:
        pytest.skip(f"{pdf_file.name}: every plan is refused")


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_an_engine_that_damages_something_fails(devtool_bin, tmp_path):
    """One that empties the resources a stamp borrows, one that moves a word,
    and one that refuses what the reference applies."""

    def engine(name, change):
        script = tmp_path / name
        script.write_text(
            f"#!{sys.executable}\n"
            "import json, subprocess, sys\n"
            "args = sys.argv[1:]\n"
            f"done = subprocess.run([{str(devtool_bin)!r}, *args])\n"
            "if args[0] == 'apply' and not done.returncode:\n"
            "    out = args[4]\n"
            "    qdf = ['qpdf', '--qdf', '--object-streams=disable', out, '-']\n"
            "    data = subprocess.run(qdf, capture_output=True).stdout\n"
            f"    data = data.replace(*{change!r})\n"
            "    data = subprocess.run(['fix-qdf'], input=data, capture_output=True).stdout\n"
            "    open(out, 'wb').write(data)\n"
            "sys.exit(done.returncode)\n"
        )
        script.chmod(0o755)
        return script

    def kinds(binary, name, reference=None):
        _, _, findings = damage.grade_file(binary, FIXTURES / name, reference)
        return {found[0] for found in findings}

    paint = "borrowed-paint.pdf"
    both = damage.Document(devtool_bin, FIXTURES / paint)
    sizes = [[page[:2] for page in pages] for pages in (both.pictures, both.pictures_gs)]
    # They round the size of a page in different ways.
    assert len(sizes[0]) == len(sizes[1]) == 2, "both renderers draw it"
    assert all(abs(p - q) <= 1 for a, b in zip(*sizes) for p, q in zip(a, b))
    assert kinds(devtool_bin, paint) == set()
    assert kinds(engine("empties", (b"/Pattern <<", b"/Pattexn <<")), paint) == {damage.PICTURE}
    moves = engine("moves", (b"200 Td", b"200.2 Td"))
    assert damage.WORD in kinds(moves, "replacement-text.pdf")
    refuses = tmp_path / "refuses"
    refuses.write_text(
        f"#!{sys.executable}\n"
        "import subprocess, sys\n"
        "if sys.argv[1] == 'apply':\n"
        "    print('{\"error\": {\"kind\": \"engine\", \"message\": \"no\"}}')\n"
        "    sys.exit(1)\n"
        f"sys.exit(subprocess.run([{str(devtool_bin)!r}, *sys.argv[1:]]).returncode)\n"
    )
    refuses.chmod(0o755)
    assert kinds(refuses, paint, devtool_bin) == {damage.REFUSED}
