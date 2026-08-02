"""Dev-time-only oracles. See tests/differential/README.md for licensing.

PyMuPDF (AGPL) and poppler (GPL) are never linked into and never shipped
with the engine; they exist only to grade it in a developer checkout.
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
