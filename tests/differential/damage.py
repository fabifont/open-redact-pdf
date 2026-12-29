"""Gate D: redact something and ask other programs what else changed.

Gate R (redaction.py) asks whether a targeted word is gone. This asks the
opposite: every mode and every option that strips something is applied to
words that the engine's own search finds, to whole spots of paint that is no
text, and to a few boxes anywhere, and

- `picture`: poppler draws a page differently outside the targets, and for one
  plan of each kind of target Ghostscript does too;
- `word`: a word that no target touches is gone or is somewhere else;
- `structure`: `qpdf --check` has something to say that it did not say before;
- `refused`: a reference build applies the plan and this one refuses it.

Where a path was cut, a change has to be seen by both renderers: poppler draws
what is left of a thin rule lighter than the whole one.

An image is masked by whole pixels of its own, and those can reach far beyond the
target, so where one was masked a spot that became black is no finding.

What the engine says itself went as a whole, such as a panel of which little
was left, is no finding: the report names the page. An annotation that a target
touches goes too, with all its area. Strip mode closes the gap in the line of
the target, so there the rows of the target are not compared.

Run it by hand on any files, with any builds:

    python3 tests/differential/damage.py --devtool PATH [--reference PATH] FILE_OR_DIR...

It prints counts, page numbers and the engine's messages without what they
quote. No word of a document is printed or written, and every redacted file is
deleted when it has been read.
"""

import argparse
import contextlib
import functools
import os
import random
import re
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).parent))

import devtool
import raster
from oracles import OracleError, poppler, qpdf
from redaction import ENGINE_FAILED, Box, PlacedWord, compare_words

PICTURE, WORD, STRUCTURE, REFUSED = "picture", "word", "structure", "refused"

# Pages beyond these are neither targeted nor drawn.
MAX_PAGES = 30
DPI = 50
# A page with more painted pixels than these is not searched for spots.
MAX_SPOT = 40_000
PIXELS = DPI / 72
# How far a colour may be from those around it, and how many pixels may be
# further: the edge of a shape that was cut can be rounded to the next one.
LEVEL = 48
MAX_PIXELS = 3
# Ghostscript sets each letter on whole pixels, so one that is a hundredth of a
# point further can be drawn a pixel further. Its place is checked by `word`.
MAX_PIXELS_GS = 20
# As in the gates for the engine itself, in points.
TOLERANCE = 0.05

MODES = ("redact", "erase", "strip")
OPTIONS = (
    {},
    {"stripMetadata": True},
    {"stripAttachments": True},
    {"stripNavigation": True},
    {"sanitizeHiddenOcgs": True},
    {"unsupportedImageFallback": "remove"},
)
# What the report says of something that went beside the targets.
TOLD = (
    "went whole",
    "removed entirely",
    "is not shown any more",
    "more is masked than",
)
_WORD = re.compile(r"[^\W_]{4,}")
_PPM = re.compile(rb"P6\s+(?:#[^\n]*\n\s*)*(\d+)\s+(\d+)\s+255\s")


def _pictures(pdf, device):
    """The first pages in colour, as (width, height, bytes)."""
    if device == "poppler":
        command = ["pdftoppm", "-cropbox", "-r", str(DPI), "-l", str(MAX_PAGES), str(pdf)]
    else:
        command = [
            *("gs", "-q", "-dNOPAUSE", "-dBATCH", "-dSAFER", "-dUseCropBox"),
            *(f"-dLastPage={MAX_PAGES}", "-sDEVICE=ppmraw", f"-r{DPI}", "-dTextAlphaBits=4"),
            *("-dGraphicsAlphaBits=4", "-sstdout=%stderr", "-sOutputFile=%stdout", str(pdf)),
        ]
    result = subprocess.run(command, capture_output=True)
    data, at, pages = result.stdout, 0, []
    while match := _PPM.match(data, at):
        width, height = int(match[1]), int(match[2])
        end = match.end() + 3 * width * height
        pages.append((width, height, data[match.end() : end]))
        at = end
    if result.returncode or not pages:
        raise OracleError(f"{device} drew nothing")
    return pages


def _is_near(image, x, y, colour):
    """Whether a colour is between those around a pixel. Text that is placed a
    hundredth of a point further is smoothed in another way."""
    width, height, data = image
    for channel in range(3):
        around = [
            data[3 * (row * width + column) + channel]
            for row in range(max(y - 1, 0), min(y + 2, height))
            for column in range(max(x - 1, 0), min(x + 2, width))
        ]
        if not min(around) - LEVEL <= colour[channel] <= max(around) + LEVEL:
            return False
    return True


def _changed(before, after, areas, is_masked):
    """How many pixels outside `areas` differ. With `is_masked`, those that are
    black now do not count."""
    if before == after:
        return 0
    (width, height, old), (_, _, new) = before, after
    if before[:2] != after[:2]:
        return width * height
    count, stride = 0, 3 * width
    for y in range(height):
        a, b = old[y * stride : (y + 1) * stride], new[y * stride : (y + 1) * stride]
        if a == b:
            continue
        near = [(area.x0 - 2, area.x1 + 2) for area in areas if area.y0 - 2 <= y <= area.y1 + 2]
        for x in range(width):
            p, q = a[3 * x : 3 * x + 3], b[3 * x : 3 * x + 3]
            if p == q or any(left <= x <= right for left, right in near):
                continue
            if is_masked and max(q) < 8:
                continue
            count += not (_is_near(before, x, y, q) and _is_near(after, x, y, p))
    return count


def _check(pdf):
    """The exit code of `qpdf --check` and the kinds of things it says."""
    result = subprocess.run(["qpdf", "--check", str(pdf)], capture_output=True)
    text = (result.stdout + result.stderr).decode("utf-8", errors="replace")
    lines = {re.sub(r"\d+", "#", line.replace(str(pdf), "")) for line in text.splitlines()}
    said = {line for line in lines if "WARNING" in line or "ERROR" in line.upper()}
    return result.returncode, {line for line in said if "No syntax or stream" not in line}


def _overlaps(one, other):
    return min(one.x1, other.x1) >= max(one.x0, other.x0) and min(one.y1, other.y1) >= max(
        one.y0, other.y0
    )


class Document:
    def __init__(self, binary, pdf):
        self.binary, self.pdf = binary, Path(pdf)
        self.sizes = [
            (page["width"], page["height"]) for page in devtool.info(binary, pdf)["pages"]
        ][:MAX_PAGES]
        self.pictures = _pictures(pdf, "poppler")
        self.words = self._words(pdf)
        self.check = _check(pdf)

    @functools.cached_property
    def pictures_gs(self):
        """None when Ghostscript cannot draw the original."""
        try:
            return _pictures(self.pdf, "gs")
        except OracleError:
            return None

    @functools.cached_property
    def _annotations(self):
        """By page, the boxes of the annotations in pixels, and whether each is
        an attached file: those go from a page with a target wherever they are."""
        try:
            file = qpdf.File(self.pdf)
        except OracleError:
            return {}
        found = {}
        for index, page in enumerate(file._pages[:MAX_PAGES]):
            boxes = file.page_boxes(index)
            for entry in file._resolved(page.get("/Annots")) or []:
                entry = file._resolved(entry)
                rect = entry.get("/Rect") if isinstance(entry, dict) else None
                with contextlib.suppress(TypeError, ValueError):
                    corners = [float(file._resolved(n)) for n in file._resolved(rect) or []]
                    if boxes and len(corners) == 4:
                        area = _shown(corners, boxes)
                        is_file = file._resolved(entry.get("/Subtype")) == "/FileAttachment"
                        found.setdefault(index, []).append((area, is_file))
        return found

    @staticmethod
    def _words(pdf):
        return [
            [
                PlacedWord(word.text, Box(word.x_min, word.y_min, word.x_max, word.y_max), True)
                for line in lines
                for word in line
            ]
            for _, _, lines in poppler.displayed_words(pdf)[:MAX_PAGES]
        ]

    def plans(self, rng):
        """Each mode with each option on words, and boxes anywhere."""
        words = []
        pages = list(range(len(self.sizes)))
        for page in rng.sample(pages, min(4, len(pages))):
            try:
                text = devtool.extract(self.binary, self.pdf, page)["text"]
            except ENGINE_FAILED:
                continue
            found = sorted(set(_WORD.findall(text)))
            words += [(page, word) for word in rng.sample(found, min(6, len(found)))]
        rng.shuffle(words)
        aims = []
        for page, word in words:
            with contextlib.suppress(*ENGINE_FAILED):
                matches = devtool.search(self.binary, self.pdf, page, word)
                if matches:
                    quads = [quad["points"] for quad in rng.choice(matches)["quads"]]
                    aims.append({"kind": "quadGroup", "pageIndex": page, "quads": quads})
        configs = [{"mode": mode, **option} for option in OPTIONS for mode in MODES]
        if aims:
            for index, config in enumerate(configs):
                yield {"targets": [aims[index % len(aims)]], **config}
        # Whole pictures, patterns and drawings, as a reader sees them.
        for page, box in self._spots(rng, pages):
            width, height = self.sizes[page]
            scale = self.pictures[page][0] / width
            aim = {
                **{"kind": "rect", "pageIndex": page, "x": box[0] / scale},
                **{"y": height - box[3] / scale, "width": (box[2] - box[0]) / scale},
                **{"height": (box[3] - box[1]) / scale},
            }
            yield {"targets": [aim], "mode": "redact", "unsupportedImageFallback": "remove"}
        for config in (configs[0], configs[1], configs[6]):
            page = rng.choice(pages)
            width, height = self.sizes[page]
            aim = {
                **{"kind": "rect", "pageIndex": page},
                **{"x": rng.random() * 0.8 * width, "y": rng.random() * 0.9 * height},
                **{"width": 5 + rng.random() * 0.3 * width, "height": 5 + 0.1 * height},
            }
            yield {"targets": [aim], **config}

    def _spots(self, rng, pages, count=8):
        """The bounds of connected paint outside the words, as (page, box)."""
        found = []
        for page in rng.sample(pages, min(3, len(pages))):
            width, height, data = self.pictures[page]
            words = [_grown_by_height(word.box) for word in self.words[page]]
            dark = [at for at in range(0, len(data), 3) if min(data[at : at + 3]) < 250]
            if len(dark) > MAX_SPOT:
                continue
            points = {(at // 3 % width, at // 3 // width) for at in dark}
            for box in words:
                points -= {
                    (x, y)
                    for x in range(int(box.x0), int(box.x1) + 1)
                    for y in range(int(box.y0), int(box.y1) + 1)
                }
            while points and len(found) < count:
                group = raster.components(points, [rng.choice(sorted(points))])[0]
                points -= group
                x0, y0, x1, y1 = raster.bounds(group)
                found.append((page, (x0 - 1, y0 - 1, x1 + 1, y1 + 1)))
        return found

    def areas(self, plan):
        """By page, the parts of the picture that may change."""
        found = {}
        for target in plan["targets"]:
            page = target["pageIndex"]
            width, height = self.sizes[page]
            shown_width, shown_height, _ = self.pictures[page]
            scale = shown_width / width
            if abs(shown_height - height * scale) > 2 or not _is_whole(self.pdf, page):
                # Shown in a frame that is not the engine's, so nothing says
                # where the target is.
                found[page] = [Box(0, 0, shown_width, shown_height)]
                continue
            if target["kind"] == "rect":
                x, y = target["x"], target["y"]
                quads = [[(x, y), (x + target["width"], y + target["height"])]]
            else:
                quads = [[(point["x"], point["y"]) for point in quad] for quad in target["quads"]]
            for points in quads:
                xs = [x * scale for x, _ in points]
                ys = [(height - y) * scale for _, y in points]
                box = Box(min(xs), min(ys), max(xs), max(ys))
                found.setdefault(page, []).append(box)
                if plan["mode"] == "strip":
                    found[page].append(Box(0, box.y0, shown_width, box.y1))
                    found[page].append(Box(box.x0, 0, box.x1, shown_height))
        for page, boxes in found.items():
            touched = [
                area
                for area, is_file in self._annotations.get(page, [])
                if is_file
                or any(_overlaps(area, box) for box in boxes)
            ]
            boxes += touched
            # A glyph goes whole when a target touches it, with the ink that
            # is outside of the target.
            reach = [_grown_by_height(word.box) for word in self.words[page]]
            boxes += [box for box in reach if any(_overlaps(box, other) for other in list(boxes))]
        return found


@functools.lru_cache(maxsize=64)
def _is_whole(pdf, page):
    """Whether the crop box of a page lies within its media box. Elsewhere the
    renderers show more of it than there is."""
    try:
        boxes = qpdf.File(pdf).page_boxes(page)
    except OracleError:
        return True
    if boxes is None:
        return True
    media, crop, _, _ = boxes
    return all(a <= b for a, b in zip(media[:2], crop[:2])) and all(
        a >= b for a, b in zip(media[2:], crop[2:])
    )


def _scaled(box, scale):
    return Box(*(edge * scale for edge in (box.x0, box.y0, box.x1, box.y1)))


def _grown_by_height(box):
    """The box of a word in pixels, with room for accents and tails."""
    size = min(box.width, box.height) * 0.3
    return _scaled(box.grown(size), PIXELS)


def _shown(corners, boxes):
    """A rectangle of the page's own space in pixels of the shown page."""
    _, (left, lower, right, upper), rotation, _ = boxes
    points = []
    for x, y in ((corners[0], corners[1]), (corners[2], corners[3])):
        x, y, width, height = x - left, y - lower, right - left, upper - lower
        points.append(
            {
                0: (x, height - y),
                90: (y, x),
                180: (width - x, y),
                270: (height - y, width - x),
            }[rotation]
        )
    xs, ys = [x * PIXELS for x, _ in points], [y * PIXELS for _, y in points]
    return Box(min(xs), min(ys), max(xs), max(ys))


def grade(document, plan, asks_ghostscript, reference=None):
    """The findings of one plan, as (kind, what)."""
    with tempfile.TemporaryDirectory() as directory:
        saved = Path(directory) / "saved.pdf"
        try:
            report = devtool.apply(document.binary, document.pdf, plan, saved)
        except ENGINE_FAILED as error:
            message = getattr(error, "message", None) or type(error).__name__
            message = re.sub(r"/\S+|\d+(\.\d+)?", "#", str(message))[:160]
            if isinstance(error, devtool.DevtoolCrash):
                return [(REFUSED, f"crashed: {type(error).__name__}")]
            if reference is not None:
                with contextlib.suppress(*ENGINE_FAILED):
                    devtool.apply(reference, document.pdf, plan, saved)
                    return [(REFUSED, message)]
            return None
        found = []
        areas = document.areas(plan)
        is_told = any(said in text for text in report["warnings"] for said in TOLD)
        cuts_paths = report["path_paints_removed"] > 0
        devices = [("poppler", document.pictures)]
        if (asks_ghostscript or cuts_paths) and document.pictures_gs:
            devices.append(("gs", document.pictures_gs))
        for device, before in devices:
            try:
                after = _pictures(saved, device)
            except OracleError:
                found.append((PICTURE, f"{device} draws nothing"))
                continue
            if len(before) != len(after):
                found.append((PICTURE, f"{device} draws {len(after)} pages, not {len(before)}"))
            for page, (old, new) in enumerate(zip(before, after)):
                is_masked = page in areas and report["image_draws_masked"] > 0
                # Ghostscript draws a page with a /UserUnit larger.
                scale = old[0] / document.pictures[page][0]
                near = [_scaled(area, scale) for area in areas.get(page, [])]
                count = _changed(old, new, near, is_masked)
                most = MAX_PIXELS if device == "poppler" else MAX_PIXELS_GS
                if count > most and not (is_told and page in areas):
                    found.append((PICTURE, f"{device}, page {page}: {count} pixels"))
        # Poppler fits a whole rectangle to the pixels and smooths one that was
        # cut, so a thin rule looks lighter all along. That has to be seen by
        # Ghostscript as well.
        if cuts_paths and len(devices) == 2:
            seen = [text.split(":")[0].split(", ")[1:] for _, text in found if "gs" in text]
            found = [
                (what, text)
                for what, text in found
                if not text.startswith("poppler, ") or text.split(":")[0].split(", ")[1:] in seen
            ]
        for page, (old, new) in enumerate(zip(document.words, document._words(saved))):
            boxes = [_scaled(box, 1 / PIXELS) for box in areas.get(page, [])]
            kept = [word for word in old if not any(_overlaps(word.box, box) for box in boxes)]
            lost, moved, _ = compare_words(kept, new, TOLERANCE)
            if lost or moved:
                found.append((WORD, f"page {page}: {len(lost)} lost, {moved} moved"))
        code, said = _check(saved)
        if code > document.check[0] or (code and said - document.check[1]):
            found.append((STRUCTURE, f"qpdf --check exits {code}, not {document.check[0]}"))
        return found


def describe(plan):
    options = [key for key in plan if key not in ("targets", "mode")]
    kind = {"quadGroup": "word", "rect": "box"}[plan["targets"][0]["kind"]]
    return " ".join([kind, plan["mode"], *options])


def grade_file(binary, pdf, reference=None):
    """(plans applied, plans refused, findings) of one file, or None when an
    oracle or the engine cannot read it."""
    try:
        document = Document(binary, pdf)
    except (*ENGINE_FAILED, OracleError):
        return None
    applied, refused, findings = 0, 0, []
    kinds = set()
    for plan in document.plans(random.Random(Path(pdf).name)):
        kind = plan["targets"][0]["kind"]
        found = grade(document, plan, kind not in kinds, reference)
        kinds.add(kind)
        refused += found is None or any(what == REFUSED for what, _ in found)
        applied += found is not None
        findings += [(what, describe(plan), text) for what, text in found or []]
    return applied, refused, findings


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--devtool", required=True, type=lambda path: Path(path).resolve())
    parser.add_argument("--reference", type=lambda path: Path(path).resolve())
    parser.add_argument("paths", nargs="+", type=Path)
    options = parser.parse_args()
    files = []
    for path in options.paths:
        files += sorted(path.rglob("*.pdf")) if path.is_dir() else [path]
    totals = Counter()
    jobs = int(os.environ.get("ORP_DIFF_JOBS", "3"))
    with ThreadPoolExecutor(jobs) as pool:
        graded = pool.map(lambda pdf: grade_file(options.devtool, pdf, options.reference), files)
        for pdf, result in zip(files, graded):
            if result is None:
                totals["unreadable files"] += 1
                continue
            applied, refused, findings = result
            totals["files graded"] += 1
            totals["plans applied"] += applied
            totals["plans refused"] += refused
            for what, plan, text in findings:
                totals[what] += 1
                print(f"{what}: {pdf.name}: {plan}: {text}", flush=True)
    print(dict(totals))
    return bool(sum(totals[what] for what in (PICTURE, WORD, STRUCTURE, REFUSED)))


if __name__ == "__main__":
    sys.exit(main())
