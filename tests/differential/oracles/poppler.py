"""pdftotext oracle. Invoked as a subprocess, never linked."""

import functools
import subprocess
import xml.etree.ElementTree as ElementTree


def page_text(pdf_path, page_index):
    """Return pdftotext's text for one zero-based page index."""
    page = page_index + 1
    result = subprocess.run(
        ["pdftotext", "-enc", "UTF-8", "-f", str(page), "-l", str(page), str(pdf_path), "-"],
        capture_output=True,
        check=True,
    )
    return result.stdout.decode("utf-8", errors="replace")


class Word:
    """One `<word>` box from `-bbox-layout`, in PDF points from the top left."""

    __slots__ = ("text", "x_min", "y_min", "x_max", "y_max")

    def __init__(self, text, x_min, y_min, x_max, y_max):
        self.text = text
        self.x_min = x_min
        self.y_min = y_min
        self.x_max = x_max
        self.y_max = y_max

    @property
    def height(self):
        return self.y_max - self.y_min

    def __repr__(self):
        # Never interpolate the text. These objects carry local-corpus
        # content, and pytest's assertion rewriting prints repr on failure.
        return f"Word(len={len(self.text)}, height={self.height:.2f})"


def _local_name(element):
    return element.tag.rpartition("}")[2]


@functools.lru_cache(maxsize=None)
def _page_words_cached(pdf_path, page_index):
    page = page_index + 1
    result = subprocess.run(
        ["pdftotext", "-bbox-layout", "-f", str(page), "-l", str(page), str(pdf_path), "-"],
        capture_output=True,
        check=True,
    )
    root = ElementTree.fromstring(result.stdout)
    lines = []
    for element in root.iter():
        if _local_name(element) != "line":
            continue
        words = tuple(
            Word(
                child.text or "",
                float(child.get("xMin")),
                float(child.get("yMin")),
                float(child.get("xMax")),
                float(child.get("yMax")),
            )
            for child in element
            if _local_name(child) == "word"
        )
        if words:
            lines.append(words)
    return tuple(lines)


def page_words(pdf_path, page_index):
    """Word boxes for one zero-based page, grouped into poppler's lines.

    Returns a tuple of lines, each a tuple of `Word`. Cached because gate F
    grades single-word and multi-word parity in two separate test functions
    over the same page, and would otherwise spawn poppler twice per page.
    """
    return _page_words_cached(str(pdf_path), page_index)


@functools.lru_cache(maxsize=1)
def version():
    """The pdftotext version string, for failure messages.

    Gate F's query bank is a function of the oracle, so a poppler upgrade
    can move the numbers on someone else's machine. Naming the poppler that
    produced a failing bank costs one subprocess per session.
    """
    result = subprocess.run(["pdftotext", "-v"], capture_output=True)
    lines = result.stderr.decode("utf-8", errors="replace").splitlines()
    if not lines:
        lines = result.stdout.decode("utf-8", errors="replace").splitlines()
    return lines[0].strip() if lines else "unknown"
