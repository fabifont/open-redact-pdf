"""Redact one word at a time and measure what happened with other programs.

For every word poppler reads, a target is drawn over it, the plan is applied
by orp-devtool, and the saved file is read back by poppler, Ghostscript and
qpdf. Nothing in the verdict comes from the engine's own extraction, because
a wrong glyph position is wrong before and after and agrees with itself.

Run it by hand on any file, with any build of the tool:

    python3 tests/differential/redaction.py --devtool PATH FILE_OR_DIR...

With --toml it prints the counts as entries of known-redaction-failures.toml.
It prints counts only. Words are held in memory, never printed or written,
and every redacted file is deleted as soon as it has been read.
"""

import argparse
import contextlib
import functools
import math
import os
import random
import signal
import sys
import tempfile
import tomllib
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).parent))

import devtool
import metrics
import raster
from oracles import OracleError, ghostscript, poppler, qpdf

KNOWN_FAILURES = Path(__file__).parent / "known-redaction-failures.toml"
LIMITS = tomllib.loads((Path(__file__).parent / "thresholds.toml").read_text())["redaction"]

# What is drawn over a word. Each is one plan with one target.
TIGHT, LOOSE, PAIR, SEARCH = "tight", "loose", "pair", "search"
# A sign that is drawn as text and that poppler does not read, so there is no
# word for it: an empty ToUnicode entry, a maths sign below its line.
UNREAD = "unread"
# Every occurrence of a word that the document shows more than once, in one
# plan. Nothing of it may be left then, so no other occurrence can excuse a
# string that still spells it.
EVERY = "every"
# The first two again, with the `minGlyphOverlap` the documentation recommends:
# the word still has to go, and fewer of its neighbours may.
TIGHT_SPARING, LOOSE_SPARING = "tight_sparing", "loose_sparing"
SPARING = {TIGHT_SPARING: TIGHT, LOOSE_SPARING: LOOSE}
VARIANTS = (TIGHT, LOOSE, PAIR, SEARCH, UNREAD, EVERY, TIGHT_SPARING, LOOSE_SPARING)

# What can go wrong. Every value counts targets, except LOST and MOVED, which
# count words, and the picture of other pages, which counts pages.
TEXT = "text"  # poppler still reads a letter of the word
TEXT_GS = "text_gs"  # Ghostscript still reads a letter of the word
BYTES = "bytes"  # the word is still spelled in a content stream or string
NAVIGATION = "navigation"  # ... or in an outline, destination or label
INK_LEFT = "ink_left"  # text ink is left where the word was
INK_NEW = "ink_new"  # text ink appeared where there was none
EDGE = "edge"  # a line or edge that is not text is still under the target
MARK = "mark"  # the box of redact mode is not where the target is
LOST = "lost"  # another word is gone or incomplete (words)
MOVED = "moved"  # another word is somewhere else (words)
GRAPHICS = "graphics"  # something that is not text changed outside the box
UNREADABLE = "unreadable"  # the engine or an oracle cannot read the output
REFUSED = "refused"  # apply returned an error or crashed
SEARCH_NONE = "search_none"  # search does not find the word
SEARCH_OFF = "search_off"  # search finds it, but not where it is shown
FRAME = "frame"  # the engine's page size is not the displayed one (pages)
# Not a failure: a string outside the text still spells the word, and it may
# belong to another occurrence of it. EVERY settles whose it is.
UNSURE = "unsure"

GONE = (TEXT, TEXT_GS, BYTES, NAVIGATION, REFUSED)
CLEAN = (INK_LEFT, INK_NEW, EDGE, MARK, GRAPHICS)
KEPT = (LOST, MOVED, UNREADABLE)
FOUND = (SEARCH_NONE, SEARCH_OFF, FRAME)

# A crash counts like an error. Letting it through would print what the tool
# wrote so far, which can be the text of the page.
ENGINE_FAILED = (devtool.DevtoolError, devtool.DevtoolCrash)

PIXELS = ghostscript.PIXELS_PER_POINT


class GradingError(RuntimeError):
    """The harness failed, not the engine. Names a type and a place in this
    code, never a value."""

    def __init__(self, where, error):
        frame = error.__traceback__
        while frame.tb_next is not None:
            frame = frame.tb_next
        place = f"{Path(frame.tb_frame.f_code.co_filename).name}:{frame.tb_lineno}"
        super().__init__(f"{where}: {type(error).__name__} at {place}")


@contextlib.contextmanager
def _wordless(where):
    """Turn any exception into a GradingError. The message of a KeyError, or
    the arguments in a traceback, could be a word."""
    try:
        yield
    except GradingError:
        raise
    except Exception as error:  # noqa: BLE001 - whatever it is, it may quote a word
        failure = GradingError(where, error)
    else:
        return
    raise failure from None


def _overlap(a0, a1, b0, b1):
    return max(0.0, min(a1, b1) - max(a0, b0))


class Box:
    """A box on the displayed page: points from its top left corner."""

    __slots__ = ("x0", "y0", "x1", "y1")

    def __init__(self, x0, y0, x1, y1):
        self.x0, self.y0, self.x1, self.y1 = x0, y0, x1, y1

    @property
    def width(self):
        return self.x1 - self.x0

    @property
    def height(self):
        return self.y1 - self.y0

    def grown(self, dx, dy=None):
        dy = dx if dy is None else dy
        return Box(self.x0 - dx, self.y0 - dy, self.x1 + dx, self.y1 + dy)

    def union(self, other):
        return Box(
            min(self.x0, other.x0),
            min(self.y0, other.y0),
            max(self.x1, other.x1),
            max(self.y1, other.y1),
        )

    def shared(self, other):
        """The part of this box's area that lies under another box."""
        area = _overlap(self.x0, self.x1, other.x0, other.x1) * _overlap(
            self.y0, self.y1, other.y0, other.y1
        )
        return area / max(self.width * self.height, 1e-9)

    def pixels(self):
        """Every pixel the box touches, as (x0, y0, x1, y1)."""
        return (
            math.floor(self.x0 * PIXELS),
            math.floor(self.y0 * PIXELS),
            math.ceil(self.x1 * PIXELS),
            math.ceil(self.y1 * PIXELS),
        )

    def distance(self, other):
        """The largest difference between two edges."""
        return max(
            abs(self.x0 - other.x0),
            abs(self.y0 - other.y0),
            abs(self.x1 - other.x1),
            abs(self.y1 - other.y1),
        )


class PlacedWord:
    """A word and its box. Its repr never shows the text."""

    __slots__ = ("text", "box", "level")

    def __init__(self, text, box, level):
        self.text = text
        self.box = box
        # Whether it runs across the displayed page rather than along it.
        self.level = level

    @property
    def core(self):
        """The box without the outer fifths of the font's height, which hold
        no ink but a few tips and tails."""
        if self.level:
            return self.box.grown(0, -self.box.height * 0.2)
        return self.box.grown(-self.box.width * 0.2, 0)

    @property
    def surroundings(self):
        """The box with room for the accents of a capital."""
        if self.level:
            return self.box.grown(0, self.box.height * 0.3)
        return self.box.grown(self.box.width * 0.3, 0)

    def __repr__(self):
        return f"PlacedWord(len={len(self.text)})"


class UnreadSign(PlacedWord):
    """Ink of the text layer without a word."""

    __slots__ = ("ink",)

    def __init__(self, box, ink):
        super().__init__("", box, True)
        self.ink = ink


def _letters(text):
    return Counter(character for character in metrics.normalize(text) if not character.isspace())


def _letters_of(words):
    total = Counter()
    for word in words:
        total += _letters(word.text)
    return total


def _core(text):
    """The word without the punctuation around it, as a dictionary value
    would spell it."""
    start, end = 0, len(text)
    while start < end and not text[start].isalnum():
        start += 1
    while end > start and not text[end - 1].isalnum():
        end -= 1
    return text[start:end]


class Frame:
    """From poppler's coordinates to points of the displayed page."""

    __slots__ = ("scale", "dx", "dy")

    def __init__(self, scale=1.0, dx=0.0, dy=0.0):
        self.scale, self.dx, self.dy = scale, dx, dy

    def box(self, word):
        return Box(
            (word.x_min - self.dx) * self.scale,
            (word.y_min - self.dy) * self.scale,
            (word.x_max - self.dx) * self.scale,
            (word.y_max - self.dy) * self.scale,
        )


def _same_size(left, right, tolerance=1.0):
    return max(abs(a - b) for a, b in zip(left, right)) <= tolerance


def _shown_part(boxes):
    """(the part of the page that is shown, its displayed size in points)."""
    media, crop, rotation, unit = boxes
    shown = (
        max(media[0], crop[0]),
        max(media[1], crop[1]),
        min(media[2], crop[2]),
        min(media[3], crop[3]),
    )
    if shown[0] >= shown[2] or shown[1] >= shown[3]:
        shown = media
    size = (shown[2] - shown[0]) * unit, (shown[3] - shown[1]) * unit
    return shown, size[::-1] if rotation in (90, 270) else size


def frame_of(poppler_size, shown_size, boxes):
    """How poppler's word boxes lie on the page that is displayed.

    Poppler prints the size before /Rotate and ignores /UserUnit. It also
    ignores a crop box that is not inside the media box, and then places the
    words on the whole media box, while a viewer shows the part both share.
    `boxes` is what the file says (qpdf.File.page_boxes), or None if qpdf
    cannot read it.
    """
    if boxes is None:
        for w, h in (poppler_size, poppler_size[::-1]):
            unit = shown_size[0] / max(w, 1e-9)
            if _same_size((w * unit, h * unit), shown_size):
                return Frame(unit if abs(unit - 1) > 0.01 else 1.0)
        raise OracleError("poppler and Ghostscript disagree about the page's size")
    media, _, rotation, unit = boxes
    shown, displayed = _shown_part(boxes)
    if not _same_size(displayed, shown_size):
        raise OracleError("Ghostscript shows another part of the page than the file says")
    if _same_size(poppler_size, (shown[2] - shown[0], shown[3] - shown[1])):
        return Frame(unit)
    if not _same_size(poppler_size, (media[2] - media[0], media[3] - media[1])):
        raise OracleError("poppler shows another part of the page than the file says")
    left, bottom = shown[0] - media[0], shown[1] - media[1]
    right, top = media[2] - shown[2], media[3] - shown[3]
    dx, dy = {0: (left, top), 90: (bottom, left), 180: (right, bottom), 270: (top, right)}[rotation]
    return Frame(unit, dx, dy)


def _placed(lines, frame):
    """Poppler's lines as PlacedWord, in points of the displayed page."""
    placed = []
    for line in lines:
        boxes = [frame.box(word) for word in line]
        # A short word can be taller than wide, so it follows its line.
        whole = functools.reduce(Box.union, boxes)
        flat = whole.width >= whole.height or sum(len(w.text) for w in line) < 3
        placed.append(
            [
                PlacedWord(w.text, box, box.width >= box.height if len(w.text) > 2 else flat)
                for w, box in zip(line, boxes)
            ]
        )
    return placed


class Page:
    """One page of the original, as the oracles see it."""

    def __init__(self, pdf, index, displayed, boxes):
        width, height, lines = displayed
        self.pdf = pdf
        self.index = index
        self.image = ghostscript.render(pdf, index)
        self.width = self.image.width / PIXELS
        self.height = self.image.height / PIXELS
        # Without a word there is nothing to place, so programs that disagree
        # about an odd crop box only leave the page's size undecided.
        shown = self.width, self.height
        self.size_is_certain = boxes is None or _same_size(_shown_part(boxes)[1], shown)
        self.frame = frame_of((width, height), shown, boxes) if lines else Frame()
        self.lines = _placed(lines, self.frame)
        self.words = [word for line in self.lines for word in line]
        self.letters = _letters_of(self.words)

    @functools.cached_property
    def textless(self):
        return ghostscript.render(self.pdf, self.index, text=False)

    @functools.cached_property
    def ink(self):
        """Pixels the text changes."""
        return raster.differing(self.image, self.textless, LIMITS["grey_difference"])

    @functools.cached_property
    def ink_and_edges(self):
        """The same and one pixel around it: the edge of a letter grows when
        what is behind it changes."""
        return raster.dilated(self.ink)

    @functools.cached_property
    def gs_letters(self):
        return _letters(ghostscript.page_text(self.pdf, self.index))

    @functools.cached_property
    def unread(self):
        """Each sign of the text layer that lies outside every word's box.

        A sign that only sticks out of a box belongs to that word: its ink
        is connected to ink inside. So does an accent just above a box.
        """
        read = set()
        for word in self.words:
            read |= raster.inside(self.ink, word.box.pixels())
        signs = []
        for points in raster.components(self.ink, sorted(self.ink - read)):
            if points & read or len(points) <= LIMITS["ink_pixels"]:
                continue
            box = Box(*(value / PIXELS for value in raster.bounds(points)))
            if not any(box.shared(word.surroundings) > 0.99 for word in self.words):
                signs.append(UnreadSign(box, points))
        return signs

    def shows(self, word):
        """Whether the middle of a word lies on the displayed page."""
        x, y = (word.box.x0 + word.box.x1) / 2, (word.box.y0 + word.box.y1) / 2
        return 0 <= x <= self.width and 0 <= y <= self.height

    def own_ink(self, word, gap=0):
        """The ink in the word's box that no other word's box also holds,
        nor the `gap` pixels around that box.

        Boxes that only touch still share a row of pixels, and the ink in it
        can be the other word's.
        """
        if isinstance(word, UnreadSign):
            return word.ink
        x0, y0, x1, y1 = word.box.pixels()
        points = raster.inside(self.ink, (x0, y0, x1, y1))
        for other in self.words:
            a0, b0, a1, b1 = other.box.pixels()
            a0, b0, a1, b1 = a0 - gap, b0 - gap, a1 + gap, b1 + gap
            if other is not word and a0 < x1 and x0 < a1 and b0 < y1 and y0 < b1:
                points -= raster.inside(points, (a0, b0, a1, b1))
        return points

    def tight_box(self, word):
        """The word from end to end, and no higher than its ink.

        The ends come from the oracle's box: a clip can hide part of a
        word that every extractor still reads. The height comes from the
        ink, because the oracle's box is a font's full ascent and descent
        and reaches into the next line where lines are set tightly. A word
        that shows no ink gets the middle half.
        """
        inset = LIMITS["tight_inset"]
        if word.level:
            box = word.box.grown(-min(inset, word.box.width / 4), -word.box.height / 4)
        else:
            box = word.box.grown(-word.box.width / 4, -min(inset, word.box.height / 4))
        found = raster.bounds(self.own_ink(word))
        if found is not None:
            ink = Box(*(value / PIXELS for value in found))
            if word.level:
                box.y0, box.y1 = max(ink.y0, word.box.y0), min(ink.y1, word.box.y1)
            else:
                box.x0, box.x1 = max(ink.x0, word.box.x0), min(ink.x1, word.box.x1)
        return box

    def rect(self, box):
        return {
            "kind": "rect",
            "pageIndex": self.index,
            "x": box.x0,
            "y": self.height - box.y1,
            "width": box.width,
            "height": box.height,
        }

    def quad_box(self, points):
        xs = [point["x"] for point in points]
        ys = [self.height - point["y"] for point in points]
        return Box(min(xs), min(ys), max(xs), max(ys))


def compare_words(before, after, tolerance):
    """What became of the words that no target covered.

    Returns (lost, moved, unexplained words of `after`). A word whose text
    and box are unchanged is fine, and so is one poppler now cuts
    differently, as long as the pieces cover the same place with the same
    letters.
    """
    free = {}
    for word in after:
        free.setdefault(word.text, []).append(word)
    missing = []
    for word in before:
        same = free.get(word.text, [])
        near = min(same, key=lambda other: other.box.distance(word.box), default=None)
        if near is not None and near.box.distance(word.box) <= tolerance:
            same.remove(near)
        else:
            missing.append(word)

    def tiles(whole, parts):
        within = whole.box.grown(tolerance)
        inner = sorted(
            (part for part in parts if part.box.shared(within) > 0.99),
            key=lambda part: (part.box.x0, part.box.y0),
        )
        if not inner or "".join(part.text for part in inner) != whole.text:
            return None
        # Together they have to end where the word ends, or a wide word could
        # move by a hundredth of its width.
        ends = functools.reduce(Box.union, (part.box for part in inner))
        return inner if ends.distance(whole.box) <= tolerance else None

    def unused():
        return [word for words in free.values() for word in words]

    for word in list(missing):
        parts = tiles(word, unused())
        if parts:
            missing.remove(word)
            for part in parts:
                free[part.text].remove(part)
    for word in unused():
        parts = tiles(word, missing)
        if parts:
            free[word.text].remove(word)
            missing = [other for other in missing if all(other is not part for part in parts)]

    moved = 0
    lost = []
    for word in missing:
        same = free.get(word.text, [])
        if same:
            same.remove(min(same, key=lambda other: other.box.distance(word.box)))
            moved += 1
        else:
            lost.append(word)
    return lost, moved, unused()


class Document:
    """One PDF and everything the oracles say about it before redaction."""

    def __init__(self, binary, pdf, sample=None):
        self.binary = binary
        self.pdf = Path(pdf)
        # qpdf repairs less than the renderers do. Where it cannot read the
        # original there is nothing to compare the bytes with, so BYTES is
        # not graded and `strings` says so.
        try:
            file = qpdf.File(self.pdf)
        except OracleError:
            file = None
        self.strings = file and file.strings
        self.pages = [
            Page(self.pdf, index, displayed, file and file.page_boxes(index))
            for index, displayed in enumerate(poppler.displayed_words(self.pdf))
        ]
        # What is known about the picture of a page, by its content.
        self._pictures = {}
        if file:
            for page in self.pages:
                self._pictures[page.index, file.page_digest(page.index)] = None
        self.sample = sample
        self.words = self._sampled(
            (page, line, position)
            for page in self.pages
            for line in page.lines
            for position, word in enumerate(line)
            if page.shows(word)
        )
        try:
            devtool.extract_all(binary, self.pdf)
            self.readable = True
        except ENGINE_FAILED:
            self.readable = False

    def _sampled(self, targets):
        targets = list(targets)
        if self.sample is None or len(targets) <= self.sample:
            return targets
        # A fixed seed: the same ones every run, without storing them.
        return random.Random(0).sample(targets, self.sample)

    @functools.cached_property
    def unread(self):
        return self._sampled((page, [sign], 0) for page in self.pages for sign in page.unread)

    def holders(self, core):
        """Every shown word that contains `core`, as (page, word)."""
        return [
            (page, word)
            for page in self.pages
            for word in page.words
            if core in word.text and page.shows(word)
        ]

    @functools.cached_property
    def repeated(self):
        """What to look for of each word that is shown more than once."""
        cores = dict.fromkeys(_core(line[position].text) for _, line, position in self.words)
        return [
            core
            for core in cores
            if len(core) >= LIMITS["min_spelled_length"] and len(self.holders(core)) > 1
        ]

    def picture_of_another_page(self, page, saved, digest):
        """The failure that shows on a page without a target, or None.

        Such a page has to look as before. It is only rendered when what it
        is made of has changed, and once for each such change.
        """
        key = page.index, digest
        if digest is None or key not in self._pictures:
            self._pictures[key] = _change_of(page, saved)
        return self._pictures[key]

    @functools.cached_property
    def sizes(self):
        """The engine's page sizes, or None where it cannot open the file."""
        try:
            pages = devtool.info(self.binary, self.pdf)["pages"]
        except ENGINE_FAILED:
            return None
        return [(page["width"], page["height"]) for page in pages]

    def wrong_frames(self):
        """Pages whose size the engine and the renderer disagree about. A page
        is left out where the renderer does not show what the file says."""
        if self.sizes is None:
            return Counter()
        return Counter(
            page.index
            for page, (width, height) in zip(self.pages, self.sizes)
            if page.size_is_certain and not _same_size((page.width, page.height), (width, height))
        )

    def search_quads(self, page, word):
        """The engine's own match for a word: ((quads, box) or None, agrees).

        Of several matches the one that lies closest to the word counts. The
        engine's band is lower than the oracle's box, so only the edges
        along the line have to agree.
        """
        query = metrics.fold_query(word.text)
        if not query:
            return None, False
        try:
            matches = devtool.search(self.binary, self.pdf, page.index, query)
        except ENGINE_FAILED:
            return None, False
        best = None
        for match in matches:
            quads = [quad["points"] for quad in match["quads"]]
            if not quads:
                continue
            box = functools.reduce(Box.union, (page.quad_box(points) for points in quads))
            distance = box.distance(word.box)
            if best is None or distance < best[0]:
                best = distance, quads, box
        if best is None:
            return None, False
        _, quads, box = best
        near = LIMITS["search_tolerance"]
        across = _overlap(box.y0, box.y1, word.box.y0, word.box.y1) / max(
            min(box.height, word.box.height), 1e-9
        )
        along = _overlap(box.x0, box.x1, word.box.x0, word.box.x1) / max(
            min(box.width, word.box.width), 1e-9
        )
        level = across > 0.5 and max(abs(box.x0 - word.box.x0), abs(box.x1 - word.box.x1)) <= near
        upright = along > 0.5 and max(abs(box.y0 - word.box.y0), abs(box.y1 - word.box.y1)) <= near
        return (quads, box), level or upright


def _still_read(word, before, after):
    """Letters of the word that the extractor counts no fewer of.

    Letters the extractor never read are left out: it cannot say that they
    are gone. This needs no position, so it also sees a word that is still
    in an /ActualText, wherever the extractor puts that.
    """
    return bool((_letters(word) & before) - (before - after))


def _spelled(document, targeted, after):
    """How the saved file still spells the words of `targeted`: a set of
    BYTES, NAVIGATION and UNSURE.

    A word may legally occur elsewhere. What the text operators show has
    survived if no occurrence went away and more are left than poppler reads
    elsewhere. A string outside the text belongs to one occurrence, and
    nothing here says to which, so where another word could own it the
    answer is UNSURE.
    """
    found = set()
    for word in targeted:
        core = _core(word.text)
        if len(core) < LIMITS["min_spelled_length"]:
            continue
        now = qpdf.occurrences(after, core)
        if now[qpdf.NAVIGATION]:
            found.add(NAVIGATION)
        if document.strings is None:
            continue
        others = sum(
            other.text.count(core)
            for page in document.pages
            for other in page.words
            if all(other is not mine for mine in targeted)
        )
        was = qpdf.occurrences(document.strings, core)
        if now[qpdf.SHOWN] >= was[qpdf.SHOWN] > 0 and now[qpdf.SHOWN] > others:
            found.add(BYTES)
        if now[qpdf.PROPERTY] >= was[qpdf.PROPERTY] > 0:
            found.add(BYTES if now[qpdf.PROPERTY] > others else UNSURE)
    return found


def _spelled_anywhere(document, core, targeted, after):
    """The same after every occurrence was a target: nothing excuses what
    is left, except text that poppler does not show."""
    found = set()
    now = qpdf.occurrences(after, core)
    if now[qpdf.NAVIGATION]:
        found.add(NAVIGATION)
    if document.strings is None:
        return found
    was = qpdf.occurrences(document.strings, core)
    hidden = was[qpdf.SHOWN] - sum(word.text.count(core) for word in targeted)
    if now[qpdf.SHOWN] > max(hidden, 0) or 0 < was[qpdf.PROPERTY] and now[qpdf.PROPERTY]:
        found.add(BYTES)
    return found


def _change_of(page, saved):
    """GRAPHICS, INK_NEW or None: how a page without a target changed."""
    threshold = LIMITS["grey_difference"]
    image = ghostscript.render(saved, page.index)
    if image.size != page.image.size:
        return GRAPHICS
    if len(raster.differing(image, page.image, threshold)) <= LIMITS["ink_pixels"]:
        return None
    textless = ghostscript.render(saved, page.index, text=False)
    if len(raster.differing(textless, page.textless, threshold)) > LIMITS["ink_pixels"]:
        return GRAPHICS
    return INK_NEW


def _outside(points, boxes):
    for box in boxes:
        points = points - raster.inside(points, box)
    return points


def _ink(page, boxes, words, saved, painted):
    """The failures that show in the picture of a page with a target.

    In redact mode (`painted`) the box itself hides what is under it, so
    only what lies outside is looked at.
    """
    threshold = LIMITS["grey_difference"]
    image = ghostscript.render(saved, page.index)
    if image.size != page.image.size:
        return {GRAPHICS}
    margins = [box.grown(LIMITS["ink_margin"]).pixels() for box in boxes]
    # A renderer fills every pixel a letter touches, so the next line's
    # letters can reach one pixel out of their box and into this one.
    word_ink = set().union(*(page.own_ink(word, gap=1) for word in words))
    if painted:
        word_ink = _outside(word_ink, margins)
    changed = raster.differing(image, page.image, threshold)
    edges = []
    if not painted:
        for x0, y0, x1, y1 in (box.pixels() for box in boxes):
            inner = (x0 + 1, y0 + 1, x1 - 1, y1 - 1)
            if raster.spread(page.textless, inner) > threshold:
                edges.append(inner)
    # The picture wanted is the original with the word's own ink gone, and
    # nearly every redaction gives exactly that. Only the others need the
    # second render that tells text from graphics.
    if not _outside(changed, margins) and not edges and word_ink <= changed:
        return set()
    textless = ghostscript.render(saved, page.index, text=False)
    ink = raster.differing(image, textless, threshold)
    fresh = ink - page.ink_and_edges
    found = set()
    if len(ink & word_ink) > LIMITS["ink_pixels"]:
        found.add(INK_LEFT)
    if len(_outside(fresh, margins)) > LIMITS["ink_pixels"]:
        found.add(INK_NEW)
    if any(raster.spread(textless, inner) > threshold for inner in edges):
        found.add(EDGE)
    graphics = raster.differing(textless, page.textless, threshold)
    if len(_outside(graphics, margins)) > LIMITS["ink_pixels"]:
        found.add(GRAPHICS)
    return found


def _is_upright(points):
    return len({round(p["x"], 2) for p in points}) == 2 == len({round(p["y"], 2) for p in points})


def _marked(page, quads, saved):
    """Whether redact mode painted its box over each upright target quad."""
    image = ghostscript.render(saved, page.index)
    if image.size != page.image.size:
        return False
    for points in quads:
        x0, y0, x1, y1 = page.quad_box(points).pixels()
        # The outer pixels are only partly covered.
        inner = (x0 + 1, y0 + 1, x1 - 1, y1 - 1)
        if not _is_upright(points) or inner[0] >= inner[2] or inner[1] >= inner[3]:
            continue
        if raster.dark_share(image, inner, 64) < LIMITS["mark_share_min"]:
            return False
    return True


def _is_searchable(word, ends_line):
    """Whether search promises to find a word as the oracle writes it.

    Punctuation alone matches anywhere, and the engine drops the dash that
    breaks a word at the end of a line.
    """
    text = metrics.normalize(word.text)
    if not any(character.isalnum() for character in text):
        return False
    return not (ends_line and text.endswith(("-", "\u2010", "\u00ad")))


class Aim:
    """One plan and what it is meant to remove."""

    __slots__ = ("plan", "covered", "quads", "core")

    def __init__(self, targets, covered, quads=None, core=None):
        # Consent to what these files would otherwise be refused for, so
        # that the redaction itself gets graded.
        self.plan = {
            "mode": "erase",
            "allowInvalidatingSignatures": True,
            "sanitizeHiddenOcgs": True,
            "targets": targets,
        }
        # By page index: (words, boxes).
        self.covered = covered
        self.quads = quads
        self.core = core
        if quads is not None:
            # The one variant that also asks for the document-level text to
            # go and for the black box, so both are measured without more
            # runs.
            self.plan |= {"mode": "redact", "stripMetadata": True, "stripNavigation": True}


def _aim(document, variant, target):
    """(Aim or None, failures of search). There is no Aim if there is
    nothing to draw or search found nothing."""
    if variant in SPARING:
        aim, result = _aim(document, SPARING[variant], target)
        aim.plan["minGlyphOverlap"] = LIMITS["recommended_overlap"]
        return aim, result
    result = Counter()
    if variant == EVERY:
        covered = {}
        for page, word in document.holders(target):
            words, boxes = covered.setdefault(page.index, ([], []))
            words.append(word)
            boxes.append(page.tight_box(word))
        rects = [
            document.pages[index].rect(box)
            for index, (_, boxes) in covered.items()
            for box in boxes
        ]
        return Aim(rects, covered, core=target), result
    page, line, position = target
    words = [line[position]]
    if variant in (TIGHT, UNREAD):
        box = page.tight_box(words[0])
    elif variant == LOOSE:
        box = words[0].box.grown(LIMITS["loose_margin"])
        box = Box(max(box.x0, 0), max(box.y0, 0), min(box.x1, page.width), min(box.y1, page.height))
    elif variant == PAIR:
        if position + 1 >= len(line) or not page.shows(line[position + 1]):
            return None, result
        words.append(line[position + 1])
        box = page.tight_box(words[0]).union(page.tight_box(words[1]))
    else:
        if not _is_searchable(words[0], position + 1 == len(line)):
            return None, result
        match, agrees = document.search_quads(page, words[0])
        if match is None:
            result[SEARCH_NONE, page.index] = 1
            return None, result
        if not agrees:
            result[SEARCH_OFF, page.index] = 1
        quads = match[0]
        boxes = [page.quad_box(points) for points in quads]
        targets = [{"kind": "quadGroup", "pageIndex": page.index, "quads": quads}]
        return Aim(targets, {page.index: (words, boxes)}, quads), result
    return Aim([page.rect(box)], {page.index: (words, [box])}), result


def grade_target(document, variant, target):
    """Apply one target. Returns a Counter of failures by (name, page), or
    None if there is nothing to draw."""
    aim, result = _aim(document, variant, target)
    if aim is None:
        return result or None
    first = min(aim.covered)
    handle, name = tempfile.mkstemp(suffix=".pdf", prefix="orp-redaction-")
    os.close(handle)
    saved = Path(name)
    try:
        try:
            devtool.apply(document.binary, document.pdf, aim.plan, saved)
        except ENGINE_FAILED:
            result[REFUSED, first] = 1
            return result
        try:
            result.update(_grade_saved(document, aim, first, saved))
        except OracleError:
            result[UNREADABLE, first] = 1
    finally:
        saved.unlink(missing_ok=True)
    return result


def _grade_saved(document, aim, first, saved):
    result = Counter()
    file = qpdf.File(saved)
    after = [
        [word for line in _placed(lines, before.frame) for word in line]
        for before, (_, _, lines) in zip(document.pages, poppler.displayed_words(saved))
    ]
    if len(after) != len(document.pages):
        result[UNREADABLE, first] = 1
    for page, now in zip(document.pages, after):
        words, boxes = aim.covered.get(page.index, ((), ()))
        # A word that is itself under the target is not a neighbour: a
        # second copy for a bold effect, a layer below, a line printed over
        # this one.
        others = [
            word
            for word in page.words
            if all(word is not mine for mine in words)
            and all(word.core.shared(box) == 0 for box in boxes)
        ]
        lost, moved, rest = compare_words(others, now, LIMITS["moved_tolerance"])
        result[LOST, page.index] += len(lost)
        result[MOVED, page.index] += moved
        if not words:
            change = document.picture_of_another_page(page, saved, file.page_digest(page.index))
            if change:
                result[change, page.index] = 1
            continue
        # What is left of a half-removed neighbour is that neighbour's.
        survivor = any(
            any(word.box.shared(box) > 0.5 for box in boxes)
            and not any(word.box.shared(other.box) > 0.5 for other in lost)
            for word in rest
        )
        text = "".join(word.text for word in words)
        if survivor or _still_read(text, page.letters, _letters_of(now)):
            result[TEXT, page.index] = 1
        if _still_read(text, page.gs_letters, _letters(ghostscript.page_text(saved, page.index))):
            result[TEXT_GS, page.index] = 1
        for name in _ink(page, boxes, words, saved, aim.quads is not None):
            result[name, page.index] = 1
        if aim.quads is not None and not _marked(page, aim.quads, saved):
            result[MARK, page.index] = 1

    targeted = [word for words, _ in aim.covered.values() for word in words]
    if aim.core is None:
        spelled = _spelled(document, targeted, file.strings)
    else:
        spelled = _spelled_anywhere(document, aim.core, targeted, file.strings)
    if aim.quads is None:
        spelled.discard(NAVIGATION)
    if file.has_unlisted_objects:
        spelled.add(BYTES)
    for name in spelled:
        result[name, first] = 1
    if document.readable:
        try:
            devtool.extract_all(document.binary, saved)
        except ENGINE_FAILED:
            result[UNREADABLE, first] = 1
    return result


def _settle(targets, found):
    """Turn UNSURE into BYTES where no occurrence of the word was better.

    A string that spells the word belongs to one of them. If it is still
    there whichever of them is redacted, it outlived its own.
    """
    alike = {}
    for (page, line, position), counts in zip(targets, found):
        alike.setdefault(_core(line[position].text), []).append((page.index, counts))
    for group in alike.values():
        if all(counts is not None and counts[UNSURE, index] for index, counts in group):
            for index, counts in group:
                del counts[UNSURE, index]
                counts[BYTES, index] = 1


class Grade:
    """Counts of one variant over one document. Holds no text."""

    def __init__(self, bytes_graded=True, may_lose=0):
        self.targets = 0
        self.may_lose = may_lose
        self.bytes_graded = bytes_graded
        self.counts = Counter()
        self.pages = {}

    def add(self, found):
        self.targets += 1
        for (name, page_index), count in found.items():
            if count:
                self.counts[name] += count
                self.pages.setdefault(name, Counter())[page_index] += count

    def beyond_limits(self):
        """The counts that are out of bounds, by name."""
        return {
            name: count
            for name, count in sorted(self.counts.items())
            if name != UNSURE and count > (self.may_lose if name == LOST else 0)
        }

    def describe(self, names):
        shown = [name for name in names if self.counts[name]]
        return "; ".join(
            f"{name} {self.counts[name]} (pages {dict(sorted(self.pages[name].items()))})"
            for name in shown
        )


def jobs():
    return int(os.environ.get("ORP_DIFF_JOBS", 0)) or max(2, min(8, os.cpu_count() or 2))


def open_document(binary, pdf, sample=None):
    with _wordless(Path(pdf).name):
        return Document(binary, pdf, sample)


def grade(document, variant):
    with _wordless(f"{document.pdf.name} {variant}"):
        return _grade(document, variant)


def _grade(document, variant):
    may_lose = LIMITS["lost_max"].get(variant, {}).get(document.pdf.name, 0)
    result = Grade(document.strings is not None, may_lose)
    targets = {UNREAD: "unread", EVERY: "repeated"}.get(variant, "words")
    targets = getattr(document, targets)
    # Threads, because all the time goes into child processes.
    with ThreadPoolExecutor(jobs()) as pool:
        found = list(pool.map(lambda target: grade_target(document, variant, target), targets))
    # Only here every occurrence is known to have had its turn.
    if variant in (TIGHT, LOOSE) and len(targets) == sum(
        page.shows(word) for page in document.pages for word in page.words
    ):
        _settle(targets, found)
    for counts in found:
        if counts is not None:
            result.add(counts)
    if variant == SEARCH:
        for index, count in document.wrong_frames().items():
            result.counts[FRAME] += count
            result.pages.setdefault(FRAME, Counter())[index] += count
    return result


def _files(paths):
    for path in map(Path, paths):
        yield from sorted(path.rglob("*.pdf")) if path.is_dir() else [path]


def _pairs(counts):
    return ", ".join(f"{name} = {count}" for name, count in sorted(counts.items()) if count)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", maxsplit=1)[0])
    parser.add_argument("--devtool", required=True, help="the orp-devtool binary to grade")
    parser.add_argument("--variant", action="append", choices=VARIANTS, help="default: all")
    parser.add_argument("--sample", type=int, help="at most this many words per file")
    parser.add_argument(
        "--toml", action="store_true", help="print entries for known-redaction-failures.toml"
    )
    parser.add_argument("paths", nargs="+", metavar="FILE_OR_DIR")
    options = parser.parse_args()
    # Python ends at once on SIGTERM, without the `finally` that deletes the
    # redacted copy.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    # A bare file name would be looked up on PATH.
    binary = Path(options.devtool).resolve()
    known = tomllib.loads(KNOWN_FAILURES.read_text())
    failed = False
    for pdf in _files(options.paths):
        try:
            document = open_document(binary, pdf, options.sample)
        except GradingError as error:
            print(f"not graded: {error}")
            failed = True
            continue
        if document.strings is None:
            print(f"# {pdf.name}: qpdf cannot read it, so its bytes are not graded")
        entry = []
        for variant in options.variant or VARIANTS:
            try:
                result = grade(document, variant)
            except GradingError as error:
                print(f"not graded: {error}")
                failed = True
                continue
            beyond = result.beyond_limits()
            failed |= bool(beyond)
            if options.toml:
                if beyond:
                    entry.append(f"{variant} = {{ {_pairs(beyond)} }}")
            else:
                print(
                    f"{pdf.name} {variant} n={result.targets}: {_pairs(result.counts) or 'clean'}"
                )
        if entry:
            cause = known.get(pdf.name, {}).get("cause", "UNEXPLAINED")
            print(f'["{pdf.name}"]', f'cause = "{cause}"', *entry, "", sep="\n")
        sys.stdout.flush()
    return int(failed)


if __name__ == "__main__":
    with contextlib.suppress(BrokenPipeError):
        sys.exit(main())
