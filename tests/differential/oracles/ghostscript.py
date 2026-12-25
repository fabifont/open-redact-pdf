"""Ghostscript oracle. Invoked as a subprocess, never linked.

It answers two questions poppler's word list cannot. `page_text` is a
second, independent text extractor. `render` is the page as a reader sees
it, and with `text=False` the same page with every text operator left out,
so the difference of the two is the ink of the text and nothing else.
"""

import subprocess

import raster

from . import OracleError

# Two device pixels per point keeps the point-to-pixel arithmetic exact.
PIXELS_PER_POINT = 2

_COMMON = ["gs", "-q", "-dNOPAUSE", "-dBATCH", "-dSAFER"]


def _run(pdf_path, page_index, arguments):
    page = page_index + 1
    result = subprocess.run(
        [*_COMMON, f"-dFirstPage={page}", f"-dLastPage={page}", *arguments, str(pdf_path)],
        capture_output=True,
    )
    if result.returncode != 0:
        # Neither stream is quoted: Ghostscript echoes operands, and those
        # are the text of the document.
        raise OracleError(f"gs exited {result.returncode} on page {page_index}")
    return result.stdout


def page_text(pdf_path, page_index):
    """The text `txtwrite` reads on one zero-based page."""
    output = _run(pdf_path, page_index, ["-sDEVICE=txtwrite", "-sOutputFile=-"])
    return output.decode("utf-8", errors="replace")


def render(pdf_path, page_index, text=True):
    """One zero-based page in grey, cropped and rotated as displayed."""
    arguments = [
        "-dUseCropBox",
        "-sDEVICE=pgmraw",
        f"-r{72 * PIXELS_PER_POINT}",
        "-dTextAlphaBits=4",
        "-dGraphicsAlphaBits=4",
        # Page output goes through %stdout, warnings go to stderr: a
        # warning printed into the image would corrupt it.
        "-sstdout=%stderr",
        "-sOutputFile=%stdout",
    ]
    if not text:
        arguments.append("-dFILTERTEXT")
    try:
        return raster.parse_pgm(_run(pdf_path, page_index, arguments))
    except ValueError as error:
        # Ghostscript reports success for a page it could not draw.
        raise OracleError(f"gs drew nothing for page {page_index}") from error
