"""Subprocess wrapper around the orp-devtool JSON CLI.

The tool prints exactly one JSON document to stdout. On success it exits
zero and the document is the result. On a failure it anticipated it exits
non-zero and the document is {"error": {"kind", "message"}}, where kind is
one of ERROR_KINDS; kind is the only field a caller may branch on, since
message is human-facing prose that may embed a path or an engine string.

A panic or a broken pipe also exits non-zero but leaves stdout unparseable,
so that case is raised as DevtoolCrash rather than mistaken for a missing
error body.
"""

import json
import subprocess

# The bounded set of kinds the tool assigns at the error site.
ERROR_KINDS = frozenset({"usage", "io", "plan_json", "engine"})

# Cap on how much captured output is quoted back in an exception, so a
# crash on a large page stays readable.
_QUOTE_LIMIT = 500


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


class DevtoolCrash(RuntimeError):
    """The tool did not produce a usable JSON document on stdout."""

    def __init__(self, args, returncode, stdout, stderr):
        super().__init__(
            f"orp-devtool {args} exited {returncode} without parseable JSON; "
            f"stdout={_clip(stdout)!r} stderr={_clip(stderr)!r}"
        )
        self.args_used = list(args)
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr


def _run(binary, args):
    completed = subprocess.run([str(binary), *args], capture_output=True)
    stdout = completed.stdout.decode("utf-8", errors="replace")
    stderr = completed.stderr.decode("utf-8", errors="replace")
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as error:
        raise DevtoolCrash(args, completed.returncode, stdout, stderr) from error
    if completed.returncode != 0:
        body = payload.get("error") if isinstance(payload, dict) else None
        if isinstance(body, dict) and body.get("kind") in ERROR_KINDS:
            raise DevtoolError(body["kind"], body.get("message", ""), completed.returncode)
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
