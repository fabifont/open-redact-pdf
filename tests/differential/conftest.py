"""Corpus discovery, devtool build, and oracle gating.

The four real PDFs in the repo root are gitignored because they contain
personal data. They are opt-in via --corpus and skipped when absent; no
text derived from them may be committed.
"""

import os
import subprocess
import sys
import warnings
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent))

import devtool  # noqa: E402
from oracles import HAVE_PDFTOTEXT, HAVE_PYMUPDF  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
LOCAL_CORPUS = ["Buddy.pdf", "ING.pdf", "marzo.pdf", "sanitized-4.pdf"]

# Marker name, availability flag, and the reason shown when it is missing.
ORACLES = (
    ("poppler", HAVE_PDFTOTEXT, "pdftotext not installed"),
    ("pymupdf", HAVE_PYMUPDF, "PyMuPDF not installed"),
)


def pytest_addoption(parser):
    parser.addoption("--corpus", default="fixtures", choices=["fixtures", "local", "all"])
    parser.addoption("--strict-oracles", action="store_true", default=False)


def _devtool_path():
    """Where the binary is, without building it. Used during collection."""
    override = os.environ.get("ORP_DEVTOOL")
    if override:
        return Path(override)
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    root = Path(target_dir) if target_dir else REPO_ROOT / "target"
    return root / "release" / "orp-devtool"


@pytest.fixture(scope="session")
def devtool_bin():
    """The devtool binary, built once per session unless ORP_DEVTOOL points at one."""
    if not os.environ.get("ORP_DEVTOOL"):
        subprocess.run(
            ["cargo", "build", "--release", "-p", "orp-devtool"],
            cwd=REPO_ROOT,
            check=True,
        )
    return _devtool_path()


def _corpus_files(config):
    choice = config.getoption("--corpus")
    files = []
    if choice in ("fixtures", "all"):
        files += sorted((REPO_ROOT / "tests" / "fixtures").glob("*.pdf"))
    if choice in ("local", "all"):
        files += [REPO_ROOT / name for name in LOCAL_CORPUS if (REPO_ROOT / name).exists()]
    return files


def pytest_generate_tests(metafunc):
    """Expand pdf_page into one (Path, page_index) parameter per corpus page.

    Page counts come from the already built binary, since collection runs
    before the devtool_bin fixture can build one.
    """
    if "pdf_page" not in metafunc.fixturenames:
        return
    binary = _devtool_path()
    corpus = _corpus_files(metafunc.config)
    params, ids = [], []
    for pdf in corpus:
        try:
            page_count = devtool.info(binary, pdf)["pageCount"]
        except Exception as error:
            # Dropping a file silently would shrink the suite without
            # turning it red, so say so. A missing binary drops all of them.
            warnings.warn(
                f"no parameters for {pdf.name}: {type(error).__name__}",
                stacklevel=1,
            )
            continue
        for page in range(page_count):
            params.append((pdf, page))
            ids.append(f"{pdf.name}::p{page}")
    if corpus and not params:
        # Every file failed, which in practice means the binary is missing or
        # unrunnable. Empty parametrization makes every gate vanish and the
        # run exit zero, so refuse to collect instead of reporting green.
        raise pytest.UsageError(
            f"no devtool output for any of the {len(corpus)} corpus files; "
            f"tried {binary}. Build it with "
            "`cargo build --release -p orp-devtool` or point ORP_DEVTOOL at "
            "an existing binary."
        )
    metafunc.parametrize("pdf_page", params, ids=ids)


def pytest_collection_modifyitems(config, items):
    """Skip items whose oracle is absent, unless the run asked to be strict."""
    if config.getoption("--strict-oracles"):
        return
    for item in items:
        for marker, available, reason in ORACLES:
            if marker in item.keywords and not available:
                item.add_marker(pytest.mark.skip(reason=reason))


def pytest_runtest_setup(item):
    """Under --strict-oracles a missing oracle fails instead of skipping.

    The failure is raised here because pytest has no "must fail" marker:
    xfail(run=False, strict=True) reports XFAIL and still exits zero, which
    is the silent green the flag exists to prevent.
    """
    if not item.config.getoption("--strict-oracles"):
        return
    for marker, available, reason in ORACLES:
        if marker in item.keywords and not available:
            pytest.fail(f"{reason} and --strict-oracles was passed", pytrace=False)
