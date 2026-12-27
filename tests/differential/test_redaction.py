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
words (`pair`), the engine's own search quads (`search`), any sign drawn as
text that poppler reads no word for (`unread`), and all occurrences of a word
that is shown more than once (`every`). The first two are drawn again with the
recommended `minGlyphOverlap` (`tight_sparing`, `loose_sparing`).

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
import traceback
import warnings
from collections import Counter

import conftest
import devtool
import pytest
import raster
import redaction
from oracles import OracleError, qpdf
from redaction import (
    EVERY,
    LIMITS,
    LOOSE,
    LOOSE_SPARING,
    SEARCH,
    TIGHT,
    UNREAD,
    VARIANTS,
    Box,
    PlacedWord,
)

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
    return redaction.open_document(binary, pdf, sample)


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
    # Sparing neighbours cures nothing else, so the entry for the same box
    # without the option holds for the box with it.
    listed = known.get(variant) or known.get(redaction.SPARING.get(variant), {})
    beyond = grade.beyond_limits()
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
# engines that are broken on purpose have to fail, on files the real one
# handles correctly.
# ---------------------------------------------------------------------------

# Plain WinAnsi text with its own /Widths, which every oracle reads alike.
CONTROL = FIXTURES / "hyphen-join.pdf"
CONTROL_WORDS = 4


def _broken_engine(tmp_path, binary, edit="", after=None):
    """An engine that behaves like `binary` except for `apply`.

    `edit` runs before it. `after` runs on the saved file, which it finds in
    `data` with the streams decoded and one object after the other.
    """
    if after is not None:
        edit += (
            f"    done = subprocess.run([{str(binary)!r}, *args])\n"
            "    if done.returncode: sys.exit(done.returncode)\n"
            "    qdf = ['qpdf', '--qdf', '--object-streams=disable', out, '-']\n"
            "    data = subprocess.run(qdf, capture_output=True).stdout\n"
            f"    {after}\n"
            "    data = subprocess.run(['fix-qdf'], input=data, capture_output=True).stdout\n"
            "    open(out, 'wb').write(data)\n"
            "    sys.exit(0)\n"
        )
    script = tmp_path / "engine"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json, re, shutil, subprocess, sys\n"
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


# Two pages that share a logo. Courier, so that a letter is 8.4 points wide
# at 14 points for every program. The structure tree repeats a name that page
# 1 shows twice.
_FONT = (
    "<</Type/Font/Subtype/Type1/BaseFont/Courier/Encoding/WinAnsiEncoding"
    f"/FirstChar 32/LastChar 126/Widths[{'600 ' * 95}]>>"
)
_PAGE = (
    "<</Type/Page/Parent 2 0 R/MediaBox[0 0 400 300]/StructParents 0/Contents {} 0 R"
    "/Resources<</Font<</F1 5 0 R>>/XObject<</{} 8 0 R>>>>>>"
)
_TWO_PAGES = {
    1: "<</Type/Catalog/Pages 2 0 R/MarkInfo<</Marked true>>/StructTreeRoot 9 0 R>>",
    2: "<</Type/Pages/Count 2/Kids[3 0 R 4 0 R]>>",
    3: _PAGE.format(6, "Im1"),
    4: _PAGE.format(7, "Im2").replace("/StructParents 0", ""),
    5: _FONT,
    6: (
        "",
        "/Span<</MCID 0>>BDC BT /F1 14 Tf 40 200 Td (Bianchi) Tj ET EMC "
        "BT /F1 14 Tf 40 150 Td (paid by Bianchi today) Tj ET "
        "q 60 0 0 40 300 240 cm /Im1 Do Q",
    ),
    7: ("", "BT /F1 14 Tf 40 200 Td (second page) Tj ET q 60 0 0 40 300 240 cm /Im2 Do Q"),
    8: (
        "/Type/XObject/Subtype/Image/Width 2/Height 2/BitsPerComponent 8/ColorSpace/DeviceGray",
        "((((",
    ),
    9: "<</Type/StructTreeRoot/K 10 0 R/ParentTree<</Nums[0[10 0 R]]>>>>",
    10: "<</Type/StructElem/S/Span/P 9 0 R/Pg 3 0 R/K 0/ActualText(Bianchi)>>",
}


def _write_pdf(path, objects):
    out, offsets = b"%PDF-1.7\n", {}
    for number, value in sorted(objects.items()):
        offsets[number] = len(out)
        if isinstance(value, tuple):
            dictionary, data = value
            value = f"<<{dictionary}/Length {len(data)}>>stream\n{data}\nendstream"
        out += f"{number} 0 obj\n{value}\nendobj\n".encode()
    xref, size = len(out), max(objects) + 1
    out += f"xref\n0 {size}\n0000000000 65535 f \n".encode()
    for number in range(1, size):
        out += f"{offsets[number]:010d} 00000 n \n".encode()
    out += f"trailer<</Size {size}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n".encode()
    path.write_bytes(out)
    return path


# What an engine has to do for _TWO_PAGES. The control adds it, because a
# version that forgets the structure tree must not decide what these say.
_CLEAR = "data = re.sub(rb'/ActualText \\(.*?\\)', b'', data)"


def _grade_two_pages(tmp_path, binary, variant, after="", edit=""):
    engine = _broken_engine(tmp_path, binary, edit, f"{_CLEAR}; {after}")
    document = redaction.open_document(engine, _write_pdf(tmp_path / "two.pdf", _TWO_PAGES))
    return redaction.grade(document, variant)


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
@pytest.mark.parametrize("variant", VARIANTS)
def test_control_two_pages_pass(devtool_bin, tmp_path, variant):
    grade = _grade_two_pages(tmp_path, devtool_bin, variant)
    assert grade.targets == {UNREAD: 0, EVERY: 1, redaction.PAIR: 4}.get(variant, 7)
    assert not +grade.counts, grade.describe(list(grade.counts))


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_name_left_in_actual_text_fails(devtool_bin, tmp_path):
    """The name also stands elsewhere on the page, which excuses nothing."""
    leak = "data = data.replace(b'/S /Span', b'/ActualText (Bianchi) /S /Span')"
    tight = _grade_two_pages(tmp_path, devtool_bin, TIGHT, leak)
    assert tight.beyond_limits() == {redaction.BYTES: 2}
    every = _grade_two_pages(tmp_path, devtool_bin, EVERY, leak)
    assert every.beyond_limits() == {redaction.BYTES: 1}
    # One occurrence at a time cannot tell whose the string is, and says so.
    search = _grade_two_pages(tmp_path, devtool_bin, SEARCH, leak)
    assert search.counts == {redaction.UNSURE: 2}


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_oversized_black_box_fails(devtool_bin, tmp_path):
    """Extractors still read the words under it."""
    paint = "data = data.replace(b'/Im1 Do', b'/Im1 Do Q q 0 g 0 0 400 180 re f')"
    search = _grade_two_pages(tmp_path, devtool_bin, SEARCH, paint)
    # A target on page 2 sees it too, on a page that has to stay as it was.
    assert search.counts[redaction.GRAPHICS] == search.targets
    assert search.pages[redaction.GRAPHICS] == {0: search.targets}


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_logo_lost_on_another_page_fails(devtool_bin, tmp_path):
    drop = "data = data.replace(b'/Im2 Do', b'')"
    tight = _grade_two_pages(tmp_path, devtool_bin, TIGHT, drop)
    assert tight.beyond_limits() == {redaction.GRAPHICS: tight.targets}
    assert tight.pages[redaction.GRAPHICS] == {1: tight.targets}


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_displaced_neighbour_fails(devtool_bin, tmp_path):
    """Half a point, on the page that has no target."""
    shift = "data = data.replace(b'40 200 Td (second page)', b'40.5 200 Td (second page)')"
    tight = _grade_two_pages(tmp_path, devtool_bin, TIGHT, shift)
    # The five targets of page 1 each move the two words of page 2.
    assert tight.pages[redaction.MOVED] == {1: 10}


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_loose_box_that_eats_a_neighbour_fails(devtool_bin, tmp_path):
    """The next word starts 8.4 points on, and the box already has 2."""
    widen = (
        "    data = json.load(open(plan))\n"
        "    for target in data['targets']: target['width'] += 13\n"
        "    json.dump(data, open(plan, 'w'))\n"
    )
    loose = _grade_two_pages(tmp_path, devtool_bin, LOOSE, edit=widen)
    # Four of the seven words have a neighbour on their right.
    assert loose.beyond_limits()[redaction.LOST] == 4


def test_only_a_measured_document_may_lose_words():
    grade = redaction.Grade(may_lose=2)
    grade.add(Counter({(redaction.LOST, 0): 2}))
    assert not grade.beyond_limits()
    grade.add(Counter({(redaction.LOST, 1): 1}))
    assert grade.beyond_limits() == {redaction.LOST: 3}
    for variant, documents in LIMITS["lost_max"].items():
        assert variant in VARIANTS
        for name in documents:
            assert (FIXTURES / name).exists() or name in conftest.LOCAL_CORPUS, name


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_control_engine_that_ignores_the_overlap_fails(devtool_bin, tmp_path):
    """On rows 11 points apart, as if `minGlyphOverlap` were not given."""
    forget = (
        "    data = json.load(open(plan))\n"
        "    data.pop('minGlyphOverlap', None)\n"
        "    json.dump(data, open(plan, 'w'))\n"
    )
    pdf = FIXTURES / "tight-leading.pdf"
    engine = _broken_engine(tmp_path, devtool_bin, forget)
    broken = redaction.grade(redaction.open_document(engine, pdf), LOOSE_SPARING)
    assert broken.beyond_limits() == {redaction.LOST: LIMITS["lost_max"][LOOSE][pdf.name]}
    right = redaction.grade(redaction.open_document(devtool_bin, pdf), LOOSE_SPARING)
    assert not right.beyond_limits()


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_a_crop_box_partly_outside_the_media_box(tmp_path):
    """Poppler places the words on the media box, a viewer shows the part
    that both boxes share. The first word is 40 to 98.8 by about 197 to 210
    in user space; the shared part is 20 to 400 by 100 to 300."""
    # The edge of the word along its line, in points of the displayed page.
    expected = {0: ("x0", 20), 90: ("y0", 20), 180: ("x1", 360), 270: ("y1", 360)}
    for rotation, (edge, value) in expected.items():
        page = _PAGE.format(6, "Im1").replace(
            "/MediaBox[0 0 400 300]",
            f"/MediaBox[0 0 400 300]/CropBox[20 100 600 500]/UserUnit 2/Rotate {rotation}",
        )
        pdf = _write_pdf(tmp_path / f"crop{rotation}.pdf", {**_TWO_PAGES, 3: page})
        page = redaction.open_document(_json_echo(tmp_path), pdf).pages[0]
        name = [word for word in page.words if len(word.text) == len("Bianchi")]
        edges = [getattr(word.box, edge) for word in name]
        assert min(abs(found - 2 * value) for found in edges) < 0.1, rotation
        # Each word lies on its ink, which is Ghostscript's.
        assert all(len(page.own_ink(word)) > 100 for word in name)


@pytest.mark.poppler
@pytest.mark.ghostscript
@pytest.mark.qpdf
def test_a_page_the_oracles_show_differently_has_no_frame_verdict(tmp_path):
    """Ghostscript shows a crop box outside the media box, others ignore it."""
    page = _PAGE.format(7, "Im2").replace("/MediaBox", "/CropBox[500 400 600 500]/MediaBox")
    objects = {**_TWO_PAGES, 4: page, 7: ("", "")}
    pdf = _write_pdf(tmp_path / "disjoint.pdf", objects)
    document = redaction.open_document(_json_echo(tmp_path), pdf)
    for size in ((400, 300), (100, 100)):
        document.sizes = [(400, 300), size]
        assert not document.wrong_frames()
    # The other page is still graded.
    document.sizes = [(300, 400), (400, 300)]
    assert document.wrong_frames() == {0: 1}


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


def test_frames():
    def frame(*arguments):
        found = redaction.frame_of(*arguments)
        return found.scale, found.dx, found.dy

    media, crop = (0, 0, 400, 300), (20, 100, 600, 500)
    # The shared part is 20..400 by 100..300.
    assert frame((400, 300), (380, 200), (media, crop, 0, 1)) == (1, 20, 0)
    assert frame((400, 300), (200, 380), (media, crop, 90, 1)) == (1, 100, 20)
    assert frame((400, 300), (380, 200), (media, crop, 180, 1)) == (1, 0, 100)
    assert frame((400, 300), (200, 380), (media, crop, 270, 1)) == (1, 0, 0)
    assert frame((400, 300), (760, 400), (media, crop, 0, 2)) == (2, 20, 0)
    # A shared part of the same shape as the media box is not a /UserUnit.
    assert frame((400, 300), (200, 150), (media, (200, 150, 900, 900), 0, 1)) == (1, 200, 0)
    # Poppler follows a crop box inside the media box.
    assert frame((100, 50), (50, 100), (media, (10, 10, 110, 60), 90, 1)) == (1, 0, 0)
    # Without the boxes only a unit can explain a difference.
    assert frame((400, 300), (600, 800), None) == (2, 0, 0)
    for boxes in (None, (media, media, 0, 1)):
        with pytest.raises(OracleError):
            frame((400, 300), (380, 200), boxes)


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


def test_a_wide_word_may_move_no_further_than_a_short_one():
    before, after = [_word("alpha" * 8, 0)], [_word("alpha" * 8, 0.5)]
    assert redaction.compare_words(before, after, 0.3) == ([], 1, [])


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
        rb"BI /W 1 ID (junk EI (o) Tj 9 0 Td (n) Tj 9 0 Td (e by) Tj"
    )
    assert qpdf.content_strings(data) == (
        (qpdf.PROPERTY, "Alpha"),
        (qpdf.SHOWN, "Al(p))haBetaxGammaoneby"),
    )


def test_a_box_covers_every_pixel_it_touches():
    assert Box(1.3, 2.0, 3.1, 4.0).pixels() == (2, 4, 7, 8)


def test_a_shared_row_of_pixels_belongs_to_neither_word():
    upper, lower = _word("alpha", 0), _word("beta", 0)
    # They touch at y = 10.2, inside the pixel row 20.
    upper.box.y1 = lower.box.y0 = 10.2
    lower.box.y1 = 20
    page = object.__new__(redaction.Page)
    page.words = [upper, lower]
    page.ink = {(3, 10), (3, 20), (3, 30)}
    assert page.own_ink(upper) == {(3, 10)}
    assert page.own_ink(lower) == {(3, 30)}


def test_ink_just_above_the_next_line_belongs_to_it():
    upper, lower = _word("alpha", 0), _word("beta", 0)
    # The lower box starts in pixel row 21, and a renderer draws its letters
    # up to one pixel higher, in the last row of the upper box.
    upper.box.y1, lower.box.y0, lower.box.y1 = 10.2, 10.6, 20
    page = object.__new__(redaction.Page)
    page.words = [upper, lower]
    page.ink = {(3, 10), (3, 20), (3, 30)}
    assert page.own_ink(upper) == {(3, 10), (3, 20)}
    assert page.own_ink(upper, gap=1) == {(3, 10)}


def test_connected_ink_is_one_sign():
    ink = {(0, 0), (1, 1), (5, 5), (6, 5)}
    assert raster.components(ink, [(0, 0), (1, 1)]) == [{(0, 0), (1, 1)}]


def test_an_edge_is_a_spread_of_grey():
    image = raster.parse_pgm(b"P5\n# made by hand\n3 2\n255\n" + bytes([9, 9, 200, 9, 9, 9]))
    assert raster.spread(image, (0, 0, 2, 2)) == 0
    assert raster.spread(image, (0, 0, 3, 2)) == 191


def test_a_message_never_shows_a_word():
    grade = redaction.Grade()
    grade.add(Counter({(redaction.TEXT, 2): 1}))
    assert grade.describe(redaction.GONE) == "text 1 (pages {2: 1})"
    assert "alpha" not in repr(_word("alpha", 0))


def _raised(action):
    try:
        action()
    except Exception as error:  # noqa: BLE001 - the test is about any of them
        return "".join(traceback.format_exception(error))
    raise AssertionError("nothing was raised")


def test_an_exception_never_shows_a_word(pytestconfig):
    # Built, not written out: Python quotes the source line of each frame.
    word = "".join(["al", "pha"])
    # A tool that cannot be started, as on a machine out of processes.
    shown = _raised(lambda: devtool.search("/no/such/tool", "a.pdf", 0, word))
    assert "DevtoolNotStarted" in shown and "FileNotFoundError" in shown
    assert word not in shown

    def fail():
        with redaction._wordless("a.pdf"):
            {}[word]

    shown = _raised(fail)
    assert "a.pdf: KeyError at test_redaction.py:" in shown
    assert word not in shown
    # Pytest's default style prints the arguments of the last frame.
    assert pytestconfig.option.tbstyle in ("short", "native", "line", "no")
    assert not pytestconfig.option.showlocals
    # It brings the default style back, whatever --tb says.
    assert not pytestconfig.option.fulltrace


@pytest.mark.qpdf
def test_an_object_outside_the_cross_reference_table_is_noticed(tmp_path):
    pdf = _write_pdf(tmp_path / "two.pdf", _TWO_PAGES)
    assert not qpdf.File(pdf).has_unlisted_objects
    pdf.write_bytes(pdf.read_bytes() + b"%6 0 obj (Bianchi) endobj\n%%EOF\n")
    assert qpdf.File(pdf).has_unlisted_objects


@pytest.mark.qpdf
def test_a_page_digest_follows_what_is_painted(tmp_path):
    def digests(objects):
        file = qpdf.File(_write_pdf(tmp_path / "two.pdf", objects))
        return [file.page_digest(0), file.page_digest(1), file.page_digest(2)]

    before = digests(_TWO_PAGES)
    assert before[2] is None
    # Another number for the logo and a changed page 1 leave page 2 as it was.
    moved = {**_TWO_PAGES, 11: _TWO_PAGES[8], 6: ("", "q Q")}
    moved[4] = moved[4].replace("8 0 R", "11 0 R")
    after = digests(moved)
    assert after[0] != before[0] and after[1] == before[1]
    # The shared logo is part of both.
    dark = {**_TWO_PAGES, 8: (_TWO_PAGES[8][0], "!!!!")}
    assert all(new != old for new, old in zip(digests(dark)[:2], before))


@pytest.mark.qpdf
def test_xmp_is_navigation(tmp_path):
    catalog = _TWO_PAGES[1].replace("/Pages", "/Metadata 11 0 R/Pages")
    xmp = ("/Type/Metadata/Subtype/XML", "<x>Rossi</x>")
    pdf = _write_pdf(tmp_path / "two.pdf", {**_TWO_PAGES, 1: catalog, 11: xmp})
    assert qpdf.occurrences(qpdf.File(pdf).strings, "Rossi") == {
        qpdf.SHOWN: 0,
        qpdf.PROPERTY: 0,
        qpdf.NAVIGATION: 1,
    }


def test_devtool_apply_deletes_its_plan(tmp_path, monkeypatch):
    monkeypatch.setattr(devtool.tempfile, "tempdir", str(tmp_path))
    devtool.apply(_json_echo(tmp_path), "in.pdf", {}, "out.pdf")
    assert [path.name for path in tmp_path.iterdir()] == ["echo"]


def _json_echo(tmp_path):
    script = tmp_path / "echo"
    script.write_text(f"#!{sys.executable}\nprint('{{}}')\n")
    script.chmod(0o755)
    return script
