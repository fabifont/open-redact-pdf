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
VARIANTS = (TIGHT, LOOSE, PAIR, SEARCH, UNREAD)

# What can go wrong. Every value counts targets, except the two that count
# words, which is what "lost" and "moved" are about.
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

GONE = (TEXT, TEXT_GS, BYTES, NAVIGATION, REFUSED)
CLEAN = (INK_LEFT, INK_NEW, EDGE, MARK, GRAPHICS)
KEPT = (LOST, MOVED, UNREADABLE)
FOUND = (SEARCH_NONE, SEARCH_OFF, FRAME)

# A crash counts like an error. Letting it through would print what the tool
# wrote so far, which can be the text of the page.
ENGINE_FAILED = (devtool.DevtoolError, devtool.DevtoolCrash)

PIXELS = ghostscript.PIXELS_PER_POINT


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


def _placed(lines, scale):
    """Poppler's lines as PlacedWord, in points of the displayed page."""
    placed = []
    for line in lines:
        boxes = [
            Box(w.x_min * scale, w.y_min * scale, w.x_max * scale, w.y_max * scale) for w in line
        ]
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

    def __init__(self, pdf, index, displayed):
        width, height, lines = displayed
        self.pdf = pdf
        self.index = index
        self.image = ghostscript.render(pdf, index)
        self.width = self.image.width / PIXELS
        self.height = self.image.height / PIXELS
        # Poppler ignores /UserUnit and prints the size before /Rotate.
        # The rendered area over poppler's gives the unit for both.
        area = (self.width * self.height) / max(width * height, 1e-9)
        self.scale = area**0.5 if abs(area - 1) > 0.02 else 1.0
        self.lines = _placed(lines, self.scale)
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

    def own_ink(self, word):
        """The ink in the word's box that no other word's box also holds."""
        if isinstance(word, UnreadSign):
            return word.ink
        points = raster.inside(self.ink, word.box.pixels())
        for other in self.words:
            if other is not word and points and other.box.shared(word.box) > 0:
                points -= raster.inside(points, other.box.pixels())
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
        return inner if inner and "".join(p.text for p in inner) == whole.text else None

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
        self.pages = [
            Page(self.pdf, index, displayed)
            for index, displayed in enumerate(poppler.displayed_words(self.pdf))
        ]
        # qpdf repairs less than the renderers do. Where it cannot read the
        # original there is nothing to compare the bytes with, so BYTES is
        # not graded and `strings` says so.
        try:
            self.strings = qpdf.strings(self.pdf)
        except OracleError:
            self.strings = None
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

    @functools.cached_property
    def sizes(self):
        """The engine's page sizes, or None where it cannot open the file."""
        try:
            pages = devtool.info(self.binary, self.pdf)["pages"]
        except ENGINE_FAILED:
            return None
        return [(page["width"], page["height"]) for page in pages]

    def wrong_frames(self):
        """Pages whose size the engine and the renderer disagree about."""
        if self.sizes is None:
            return Counter()
        return Counter(
            page.index
            for page, (width, height) in zip(self.pages, self.sizes)
            if max(abs(page.width - width), abs(page.height - height)) > 1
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


def _spelled(document, words, after):
    """(in a stream or string, in the navigation) after the redaction.

    The word may legally occur elsewhere, and poppler's reading of the
    original says how often. It has survived if no occurrence went away and
    more are left than can be explained like that.
    """
    left = navigation = False
    for word in words:
        if len(word) < LIMITS["min_spelled_length"]:
            continue
        others = sum(other.text.count(word) for page in document.pages for other in page.words) - 1
        now = qpdf.occurrences(after, word)
        navigation |= now[qpdf.NAVIGATION] > 0
        if document.strings is None:
            continue
        was = qpdf.occurrences(document.strings, word)
        for channel in (qpdf.SHOWN, qpdf.PROPERTY):
            left |= now[channel] >= was[channel] > 0 and now[channel] > others
    return left, navigation


def _ink(page, box, words, saved):
    """The failures that show in the picture, for erase mode."""
    threshold = LIMITS["grey_difference"]
    image = ghostscript.render(saved, page.index)
    if image.size != page.image.size:
        return {GRAPHICS}
    margin = box.grown(LIMITS["ink_margin"]).pixels()
    word_ink = set().union(*(page.own_ink(word) for word in words))
    changed = raster.differing(image, page.image, threshold)
    outside = changed - raster.inside(changed, margin)
    x0, y0, x1, y1 = box.pixels()
    inner = (x0 + 1, y0 + 1, x1 - 1, y1 - 1)
    had_edge = raster.spread(page.textless, inner) > threshold
    # The picture wanted is the original with the word's own ink gone, and
    # nearly every redaction gives exactly that. Only the others need the
    # second render that tells text from graphics.
    if not outside and not had_edge and word_ink <= changed:
        return set()
    textless = ghostscript.render(saved, page.index, text=False)
    ink = raster.differing(image, textless, threshold)
    # The edge of a letter grows by a pixel when what is behind it changes.
    fresh = ink - raster.dilated(page.ink)
    found = set()
    if len(ink & word_ink) > LIMITS["ink_pixels"]:
        found.add(INK_LEFT)
    if len(fresh - raster.inside(fresh, margin)) > LIMITS["ink_pixels"]:
        found.add(INK_NEW)
    if had_edge and raster.spread(textless, inner) > threshold:
        found.add(EDGE)
    graphics = raster.differing(textless, page.textless, threshold)
    if len(graphics - raster.inside(graphics, margin)) > LIMITS["ink_pixels"]:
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


def grade_target(document, variant, target):
    """Apply one target. Returns a Counter of failures, or None if there is
    nothing to draw."""
    page, line, position = target
    words = [line[position]]
    result = Counter()
    # Consent to what these files would otherwise be refused for, so that
    # the redaction itself gets graded.
    consent = {"allowInvalidatingSignatures": True, "sanitizeHiddenOcgs": True}
    plan = {"mode": "erase", **consent}
    quads = None
    if variant in (TIGHT, UNREAD):
        box = page.tight_box(words[0])
        plan["targets"] = [page.rect(box)]
    elif variant == LOOSE:
        box = words[0].box.grown(LIMITS["loose_margin"])
        box = Box(max(box.x0, 0), max(box.y0, 0), min(box.x1, page.width), min(box.y1, page.height))
        plan["targets"] = [page.rect(box)]
    elif variant == PAIR:
        if position + 1 >= len(line) or not page.shows(line[position + 1]):
            return None
        words.append(line[position + 1])
        box = page.tight_box(words[0]).union(page.tight_box(words[1]))
        plan["targets"] = [page.rect(box)]
    else:
        if not _is_searchable(words[0], position + 1 == len(line)):
            return None
        match, agrees = document.search_quads(page, words[0])
        if match is None:
            return Counter({SEARCH_NONE: 1})
        if not agrees:
            result[SEARCH_OFF] = 1
        quads, box = match
        # The one variant that also asks for the document-level text to go
        # and for the black box, so both are measured without more runs.
        plan = {
            "mode": "redact",
            **consent,
            "stripMetadata": True,
            "stripNavigation": True,
            "targets": [{"kind": "quadGroup", "pageIndex": page.index, "quads": quads}],
        }

    handle, name = tempfile.mkstemp(suffix=".pdf", prefix="orp-redaction-")
    os.close(handle)
    saved = Path(name)
    try:
        try:
            devtool.apply(document.binary, document.pdf, plan, saved)
        except ENGINE_FAILED:
            result[REFUSED] = 1
            return result
        try:
            result.update(_grade_saved(document, page, words, box, quads, saved))
        except OracleError:
            result[UNREADABLE] = 1
    finally:
        saved.unlink(missing_ok=True)
    return result


def _grade_saved(document, page, words, box, quads, saved):
    result = Counter()
    after = [
        [word for line in _placed(lines, before.scale) for word in line]
        for before, (_, _, lines) in zip(document.pages, poppler.displayed_words(saved))
    ]
    text = "".join(word.text for word in words)
    for before, now in zip(document.pages, after):
        others = before.words
        if before is page:
            # A word that is itself under the target is not a neighbour:
            # a second copy for a bold effect, a layer below, a line printed
            # over this one.
            others = [
                word for word in before.words if word not in words and word.core.shared(box) == 0
            ]
        lost, moved, rest = compare_words(others, now, LIMITS["moved_tolerance"])
        result[LOST] += len(lost)
        result[MOVED] += moved
        if before is not page:
            continue
        # What is left of a half-removed neighbour is that neighbour's.
        survivor = any(
            word.box.shared(box) > 0.5
            and not any(word.box.shared(other.box) > 0.5 for other in lost)
            for word in rest
        )
        if survivor or _still_read(text, page.letters, _letters_of(now)):
            result[TEXT] = 1
    if len(after) != len(document.pages):
        result[UNREADABLE] = 1

    if _still_read(text, page.gs_letters, _letters(ghostscript.page_text(saved, page.index))):
        result[TEXT_GS] = 1
    left, navigation = _spelled(document, [word.text for word in words], qpdf.strings(saved))
    result[BYTES] = int(left)
    if quads is None:
        result.update(_ink(page, box, words, saved))
    else:
        result[NAVIGATION] = int(navigation)
        result[MARK] = int(not _marked(page, quads, saved))
    if document.readable:
        try:
            devtool.extract_all(document.binary, saved)
        except ENGINE_FAILED:
            result[UNREADABLE] = 1
    return result


class Grade:
    """Counts of one variant over one document. Holds no text."""

    def __init__(self, bytes_graded=True):
        self.targets = 0
        self.bytes_graded = bytes_graded
        self.counts = Counter()
        self.pages = {}

    def add(self, page_index, found):
        self.targets += 1
        for name, count in found.items():
            if count:
                self.counts[name] += count
                self.pages.setdefault(name, Counter())[page_index] += count

    def beyond_limits(self, variant):
        """The counts that are out of bounds, by name."""
        out = {}
        for name, count in sorted(self.counts.items()):
            allowed = 0
            if variant == LOOSE and name == LOST:
                allowed = LIMITS["loose_lost_per_target_max"] * self.targets
            if count > allowed:
                out[name] = count
        return out

    def describe(self, names):
        shown = [name for name in names if self.counts[name]]
        return "; ".join(
            f"{name} {self.counts[name]} (pages {dict(sorted(self.pages[name].items()))})"
            for name in shown
        )


def jobs():
    return int(os.environ.get("ORP_DIFF_JOBS", 0)) or max(2, min(8, os.cpu_count() or 2))


def grade(document, variant):
    result = Grade(bytes_graded=document.strings is not None)
    targets = document.unread if variant == UNREAD else document.words
    # Threads, because all the time goes into child processes.
    with ThreadPoolExecutor(jobs()) as pool:
        found = pool.map(lambda target: grade_target(document, variant, target), targets)
        for (page, _, _), counts in zip(targets, found):
            if counts is not None:
                result.add(page.index, counts)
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
            document = Document(binary, pdf, options.sample)
        except Exception as error:  # noqa: BLE001 - one bad file must not end the run
            print(f"{pdf.name}: not graded, {type(error).__name__}")
            failed = True
            continue
        if document.strings is None:
            print(f"# {pdf.name}: qpdf cannot read it, so its bytes are not graded")
        entry = []
        for variant in options.variant or VARIANTS:
            result = grade(document, variant)
            beyond = result.beyond_limits(variant)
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
