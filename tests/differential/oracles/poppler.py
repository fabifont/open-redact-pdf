"""pdftotext oracle. Invoked as a subprocess, never linked."""

import subprocess


def page_text(pdf_path, page_index):
    """Return pdftotext's text for one zero-based page index."""
    page = page_index + 1
    result = subprocess.run(
        ["pdftotext", "-enc", "UTF-8", "-f", str(page), "-l", str(page), str(pdf_path), "-"],
        capture_output=True,
        check=True,
    )
    return result.stdout.decode("utf-8", errors="replace")
