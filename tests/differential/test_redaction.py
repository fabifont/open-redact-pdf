"""Gate R: redact every word and ask other programs whether it is gone.

redaction.py does the work and explains the measurements; this file turns
its counts into four questions per document and kind of target:

1. the word is gone for poppler, for Ghostscript and in the decoded bytes;
2. erasing it left no ink of it, put no new ink elsewhere and changed no
   graphics outside the box, and redact mode painted its box on the target;
3. every other word of the document kept its text and its place, and the
   engine can read what it wrote;
4. the engine's own search box agreed with the oracle beforehand.

Targets are the word (`tight`), the word plus 2 pt (`loose`), two adjacent
words (`pair`), the engine's own search quads (`search`), and any sign drawn
as text that poppler reads no word for (`unread`).

A failure this suite knows about is listed in known-redaction-failures.toml
with its cause and its measured count. The listed test xfails only while it
is out of bounds, so a fix turns it into a real pass; a count above the
listed one fails. The failure messages carry counts and page numbers, never
a word, because the local corpus is confidential.
"""

import functools
import re
import sys
import tomllib
import warnings
from collections import Counter

import conftest
import devtool
import pytest
import raster
import redaction
from oracles import qpdf
from redaction import LIMITS, SEARCH, TIGHT, UNREAD, VARIANTS, Box, PlacedWord

KNOWN = tomllib.loads(redaction.KNOWN_FAILURES.read_text())

FIXTURES = conftest.REPO_ROOT / "tests" / "fixtures"


def pytest_generate_tests(metafunc):
    if "pdf_file" in metafunc.fixturenames:
        corpus = conftest.corpus_files(metafunc.config)
        metafunc.parametrize("pdf_file", corpus, ids=[pdf.name for pdf in corpus])


# One document at a time: it holds the rendered pages. The tests run file by
# file within each kind of target, and the grades are small enough to keep.
@functools.lru_cache(maxsize=1)
def _document(binary, pdf, sample):
    return redaction.Document(binary, pdf, sample)


@functools.lru_cache(maxsize=None)
def _grades(binary, pdf, sample):
    document = _document(binary, pdf, sample)
    return {variant: redaction.grade(document, variant) for variant in VARIANTS}


def _check(binary, pdf, variant, names):
    sample = None if pdf.parent == FIXTURES else LIMITS["words_per_local_document"]
    grade = _grades(binary, pdf, sample)[variant]
    if not grade.targets:
        pytest.skip(f"{pdf.name} has no {variant} target")
    known = KNOWN.get(pdf.name, {})
    listed = known.get(variant, {})
    beyond = grade.beyond_limits(variant)
    out = [name for name in names if name in beyond]
    worse = [name for name in out if beyond[name] > listed.get(name, 0)]
    message = f"{pdf.name} {variant}, {grade.targets} targets: {grade.describe(out)}"
    assert not worse, f"{message}\n  listed in known-redaction-failures.toml: {listed or 'none'}"
    if redaction.BYTES in names and not grade.bytes_graded:
        warnings.warn(f"{pdf.name}: qpdf cannot read it, so its bytes are not graded", stacklevel=2)
    if out:
        pytest.xfail(f"{known['cause']}: {message}")


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
@pytest.mark.parametrize("variant", VARIANTS)
def test_gate_r_word_is_gone(devtool_bin, pdf_file, variant):
    _check(devtool_bin, pdf_file, variant, redaction.GONE)


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
@pytest.mark.parametrize("variant", VARIANTS)
def test_gate_r_picture_is_clean(devtool_bin, pdf_file, variant):
    _check(devtool_bin, pdf_file, variant, redaction.CLEAN)


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
@pytest.mark.parametrize("variant", VARIANTS)
def test_gate_r_neighbours_are_kept(devtool_bin, pdf_file, variant):
    _check(devtool_bin, pdf_file, variant, redaction.KEPT)


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_gate_r_search_box_agrees(devtool_bin, pdf_file):
    _check(devtool_bin, pdf_file, SEARCH, redaction.FOUND)


def test_known_failures_are_well_formed():
    """An entry without a cause, or for a misspelled count, excuses nothing."""
    counts = {*redaction.GONE, *redaction.CLEAN, *redaction.KEPT, *redaction.FOUND}
    for name, entry in KNOWN.items():
        entry = dict(entry)
        cause = entry.pop("cause")
        assert re.match(r"RC\d|oracle: |design: ", cause), f"{name}: {cause!r}"
        assert (FIXTURES / name).exists() or name in conftest.LOCAL_CORPUS, name
        assert set(entry) <= set(VARIANTS), name
        for limits in entry.values():
            assert set(limits) <= counts, name


# ---------------------------------------------------------------------------
# Controls. A harness that lets a broken engine pass is worse than none, so
# two engines that are broken on purpose have to fail, on a file the real one
# handles correctly.
# ---------------------------------------------------------------------------

# Plain WinAnsi text with its own /Widths, which every oracle reads alike.
CONTROL = FIXTURES / "hyphen-join.pdf"
CONTROL_WORDS = 4


def _broken_engine(tmp_path, binary, edit):
    """An engine that behaves like `binary` except for `apply`."""
    script = tmp_path / "engine"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json, shutil, subprocess, sys\n"
        "args = sys.argv[1:]\n"
        "if args[0] == 'apply':\n"
        "    plan, out, pdf = args[2], args[4], args[5]\n"
        f"{edit}"
        f"sys.exit(subprocess.run([{str(binary)!r}, *args]).returncode)\n"
    )
    script.chmod(0o755)
    return script


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_correct_engine_passes(devtool_bin):
    document = redaction.Document(devtool_bin, CONTROL, CONTROL_WORDS)
    for variant in VARIANTS:
        grade = redaction.grade(document, variant)
        assert grade.targets or variant == UNREAD
        assert not +grade.counts, f"{variant}: {dict(grade.counts)}"


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_engine_that_removes_nothing_fails(devtool_bin, tmp_path):
    engine = _broken_engine(
        tmp_path,
        devtool_bin,
        "    shutil.copy(pdf, out)\n    print('{}')\n    sys.exit(0)\n",
    )
    document = redaction.Document(engine, CONTROL, CONTROL_WORDS)
    tight = redaction.grade(document, TIGHT)
    for name in (redaction.TEXT, redaction.TEXT_GS, redaction.BYTES, redaction.INK_LEFT):
        assert tight.counts[name] == tight.targets, name
    assert not tight.counts[redaction.LOST] and not tight.counts[redaction.MOVED]
    search = redaction.grade(document, SEARCH)
    assert search.counts[redaction.MARK] == search.targets


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_engine_that_removes_everything_fails(devtool_bin, tmp_path):
    engine = _broken_engine(
        tmp_path,
        devtool_bin,
        "    data = json.load(open(plan))\n"
        "    data['targets'] = [dict(kind='rect', pageIndex=0, x=1, y=1, width=610, height=790)]\n"
        "    json.dump(data, open(plan, 'w'))\n",
    )
    document = redaction.Document(engine, CONTROL, CONTROL_WORDS)
    tight = redaction.grade(document, TIGHT)
    others = len(document.pages[0].words) - 1
    assert tight.counts[redaction.LOST] == tight.targets * others
    assert not tight.counts[redaction.TEXT]


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_no_redacted_file_is_left_behind(devtool_bin, tmp_path, monkeypatch):
    monkeypatch.setattr(redaction.tempfile, "tempdir", str(tmp_path))
    redaction.grade(redaction.Document(devtool_bin, CONTROL, CONTROL_WORDS), TIGHT)
    assert not list(tmp_path.iterdir())


# ---------------------------------------------------------------------------
# The comparisons themselves. No PDFs and no oracles.
# ---------------------------------------------------------------------------


def _word(text, x, y=0.0):
    return PlacedWord(text, Box(x, y, x + 6 * len(text), y + 10), True)


def test_unchanged_words_are_kept():
    before = [_word("alpha", 0), _word("beta", 40)]
    assert redaction.compare_words(before, list(before), 0.3) == ([], 0, [])


def test_a_shifted_word_has_moved_and_a_cut_one_is_lost():
    before = [_word("alpha", 0), _word("beta", 40)]
    lost, moved, rest = redaction.compare_words(before, [_word("alpha", 1), _word("bet", 40)], 0.3)
    assert [word.text for word in lost] == ["beta"]
    assert moved == 1
    assert [word.text for word in rest] == ["bet"]


def test_a_word_cut_differently_by_the_oracle_is_kept():
    whole, parts = [_word("alphabeta", 0)], [_word("alpha", 0), _word("beta", 30)]
    assert redaction.compare_words(whole, parts, 0.3) == ([], 0, [])
    assert redaction.compare_words(parts, whole, 0.3) == ([], 0, [])


def test_a_surviving_letter_is_seen_without_its_position():
    before = Counter("alphabeta")
    assert not redaction._still_read("beta", before, Counter("alpha"))
    assert redaction._still_read("beta", before, Counter("alphab"))
    # An extractor that never read the letter cannot say it is gone.
    assert not redaction._still_read("betaz", before, Counter("alpha"))


def test_strings_of_a_content_stream_by_channel():
    data = (
        rb"BT /F1 12 Tf % (not this)" + b"\n"
        rb"/Span <</ActualText (Al\160ha)>> BDC (Al(p)\)ha) Tj EMC "
        rb"[(Be)-20(ta)-600(x)] TJ <47616D6D61> ' ET "
        rb"BI /W 1 ID (junk EI (end) Tj"
    )
    assert qpdf.content_strings(data) == (
        (qpdf.PROPERTY, "Alpha"),
        (qpdf.SHOWN, "Al(p))ha"),
        (qpdf.SHOWN, "Beta x"),
        (qpdf.SHOWN, "Gamma"),
        (qpdf.SHOWN, "end"),
    )


def test_a_box_covers_every_pixel_it_touches():
    assert Box(1.3, 2.0, 3.1, 4.0).pixels() == (2, 4, 7, 8)


def test_connected_ink_is_one_sign():
    ink = {(0, 0), (1, 1), (5, 5), (6, 5)}
    assert raster.components(ink, [(0, 0), (1, 1)]) == [{(0, 0), (1, 1)}]


def test_an_edge_is_a_spread_of_grey():
    image = raster.parse_pgm(b"P5\n# made by hand\n3 2\n255\n" + bytes([9, 9, 200, 9, 9, 9]))
    assert raster.spread(image, (0, 0, 2, 2)) == 0
    assert raster.spread(image, (0, 0, 3, 2)) == 191


def test_a_message_never_shows_a_word():
    grade = redaction.Grade()
    grade.add(2, Counter({redaction.TEXT: 1}))
    assert grade.describe(redaction.GONE) == "text 1 (pages {2: 1})"
    assert "alpha" not in repr(_word("alpha", 0))


def test_devtool_apply_deletes_its_plan(tmp_path, monkeypatch):
    monkeypatch.setattr(devtool.tempfile, "tempdir", str(tmp_path))
    devtool.apply(_json_echo(tmp_path), "in.pdf", {}, "out.pdf")
    assert [path.name for path in tmp_path.iterdir()] == ["echo"]


def _json_echo(tmp_path):
    script = tmp_path / "echo"
    script.write_text(f"#!{sys.executable}\nprint('{{}}')\n")
    script.chmod(0o755)
    return script
