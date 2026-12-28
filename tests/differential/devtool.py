"""Subprocess wrapper around the orp-devtool JSON CLI.

The tool prints exactly one JSON document to stdout. On success it exits
zero and the document is the result. On a failure it anticipated it exits
non-zero and the document is {"error": {"kind", "message"}}, where kind is
one of ERROR_KINDS; kind is the only field a caller may branch on, since
message is human-facing prose that may embed a path or an engine string. For
kind "engine" there is a "details" too, which this wrapper does not read: its
strings may embed the same.

A panic or a broken pipe also exits non-zero but leaves stdout unparseable,
so that case is raised as DevtoolCrash rather than mistaken for a missing
error body.
"""

import json
import os
import resource
import subprocess
import tempfile

# The bounded set of kinds the tool assigns at the error site.
ERROR_KINDS = frozenset({"usage", "io", "plan_json", "engine"})

# Cap on how much captured output is quoted back in an exception, so a
# crash on a large page stays readable.
_QUOTE_LIMIT = 500

# Address space one engine process may map, in megabytes; 0 lifts the limit.
# A PDF can name an object number in the billions, and an engine that sizes a
# table by it takes all memory and swap of the machine before anything fails
# (0.11.0 does: 21 GB per process, several at once, until the kernel killed
# whatever it found). With a ceiling the allocation fails at once and the
# harness reports a crash.
_MEMORY_LIMIT_MB = int(os.environ.get("ORP_DEVTOOL_MEMORY_MB", "2048"))


def _clip(text):
    if len(text) <= _QUOTE_LIMIT:
        return text
    return f"{text[:_QUOTE_LIMIT]}... ({len(text)} chars)"


class DevtoolError(RuntimeError):
    """A failure the tool reported as a structured error body."""

    def __init__(self, kind, message, returncode):
        super().__init__(f"orp-devtool failed with kind {kind!r}: {message}")
        self.kind = kind
        self.message = message
        self.returncode = returncode


def _query_of(args):
    """The value passed to --query, or None."""
    args = list(args)
    for index, arg in enumerate(args[:-1]):
        if arg == "--query":
            return args[index + 1]
    return None


def redact(args):
    """Replace the value after --query with its length.

    A failure on a local-corpus page would otherwise print the query, and
    gate F derives its queries from documents whose text must never be
    written down. The length is enough to identify which query failed while
    debugging.
    """
    safe, redact_next = [], False
    for arg in args:
        if redact_next:
            safe.append(f"<query, {len(arg)} chars>")
            redact_next = False
            continue
        safe.append(arg)
        redact_next = arg == "--query"
    return safe


def scrub(text, query):
    """Remove a query echoed back inside captured output."""
    if not query:
        return text
    return text.replace(query, f"<query, {len(query)} chars>")


class DevtoolCrash(RuntimeError):
    """The tool did not produce a usable JSON document on stdout."""

    def __init__(self, args, returncode, stdout, stderr):
        query = _query_of(args)
        stdout, stderr = scrub(stdout, query), scrub(stderr, query)
        super().__init__(
            f"orp-devtool {redact(args)} exited {returncode} without parseable JSON; "
            f"stdout={_clip(stdout)!r} stderr={_clip(stderr)!r}"
        )
        self.args_used = redact(args)
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr


class DevtoolNotStarted(RuntimeError):
    """The tool was never run, which says nothing about the engine."""


def _limit_memory():
    """Runs in the child before the engine starts; whatever the engine
    starts in turn inherits the limit."""
    if _MEMORY_LIMIT_MB <= 0:
        return
    limit = _MEMORY_LIMIT_MB * 1024 * 1024
    try:
        resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
    except (ValueError, OSError):
        # A platform that cannot lower it, or a caller already below it.
        pass


def _run(binary, args):
    try:
        completed = subprocess.run(
            [str(binary), *args], capture_output=True, preexec_fn=_limit_memory
        )
    except OSError as error:
        # Without `from None` a traceback would lead to the frames that hold
        # the query.
        raise DevtoolNotStarted(f"orp-devtool: {type(error).__name__}") from None
    stdout = completed.stdout.decode("utf-8", errors="replace")
    stderr = completed.stderr.decode("utf-8", errors="replace")
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as error:
        raise DevtoolCrash(args, completed.returncode, stdout, stderr) from error
    if completed.returncode != 0:
        body = payload.get("error") if isinstance(payload, dict) else None
        if isinstance(body, dict) and body.get("kind") in ERROR_KINDS:
            # The message is human-facing prose that may quote the query
            # back, so it goes through the same scrub as a crash dump.
            message = scrub(body.get("message", ""), _query_of(args))
            raise DevtoolError(body["kind"], message, completed.returncode)
        raise DevtoolCrash(args, completed.returncode, stdout, stderr)
    return payload


def info(binary, pdf_path):
    """Document summary. Keys are camelCase, so page count is pageCount."""
    return _run(binary, ["info", str(pdf_path)])


def extract(binary, pdf_path, page_index):
    """One page of extracted text. Keys are snake_case: page_index, text, items."""
    return _run(binary, ["extract", "--page", str(page_index), str(pdf_path)])


def search(binary, pdf_path, page_index, query):
    """Matches for one query on one page, as a list."""
    return _run(binary, ["search", "--page", str(page_index), "--query", query, str(pdf_path)])


def apply(binary, pdf_path, plan, out_path):
    """Apply a plan given as a dict and write the result to out_path.

    Returns the engine's report. The plan goes through a file that is
    deleted before this returns: its coordinates say where the words of a
    confidential page are.
    """
    with tempfile.NamedTemporaryFile("w", suffix=".json") as handle:
        json.dump(plan, handle)
        handle.flush()
        return _run(binary, ["apply", "--plan", handle.name, "--out", str(out_path), str(pdf_path)])


def extract_all(binary, pdf_path):
    """Every page of extracted text, as a list."""
    return _run(binary, ["extract", "--page", "all", str(pdf_path)])
