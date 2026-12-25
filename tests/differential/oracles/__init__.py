"""Dev-time-only oracles. See tests/differential/README.md for licensing.

PyMuPDF (AGPL), poppler (GPL), Ghostscript (AGPL) and qpdf (Apache-2.0) are
never linked into and never shipped with the engine; they exist only to
grade it in a developer checkout.
"""

import shutil

try:
    import pymupdf as _mu
except ImportError:
    try:
        import fitz as _mu
    except ImportError:
        _mu = None

HAVE_PYMUPDF = _mu is not None
HAVE_PDFTOTEXT = shutil.which("pdftotext") is not None
HAVE_GHOSTSCRIPT = shutil.which("gs") is not None
HAVE_QPDF = shutil.which("qpdf") is not None


class OracleError(RuntimeError):
    """An oracle cannot read a file. The message never quotes its output,
    which may hold text of the document."""
