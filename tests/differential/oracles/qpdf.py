"""qpdf oracle: every string of a file, wherever it is stored.

A text extractor reads what a page shows. A redacted word can also survive
where no extractor looks: in the content stream an old Form left behind, in
an /ActualText, in a removed annotation that was only unlinked. This module
lists all of them, sorted into three channels:

- `shown`: operands of the text-showing operators, in any content stream;
- `property`: strings in dictionaries, in objects and in content streams;
- `navigation`: outline titles, destination names, page labels and /Info,
  which describe the document rather than a page.

The bytes are read as characters without the font's encoding, so a word in
a two-byte or re-encoded font is not spelled here and only the extractors
can speak for it.
"""

import base64
import functools
import json
import re
import subprocess

from . import OracleError

SHOWN, PROPERTY, NAVIGATION = "shown", "property", "navigation"

# A kern this far to the right is how producers write a space inside a TJ
# array; joining across it would invent words.
_KERN_SPACE = -180

_TOKEN = re.compile(
    rb"%[^\r\n]*"
    rb"|(?P<image>\bID\s.*?\sEI\b)"
    rb"|(?P<open><<)|(?P<close>>>)"
    rb"|<(?P<hex>[0-9A-Fa-f\s]*)>"
    rb"|(?P<literal>\()"
    rb"|(?P<array>\[)|(?P<end>\])"
    rb"|(?P<name>/[^\s()<>\[\]{}/%]*)"
    rb"|(?P<number>[+-]?(?:\d+\.?\d*|\.\d+))",
    re.DOTALL,
)
_ESCAPES = {b"n": b"\n", b"r": b"\r", b"t": b"\t", b"b": b"\b", b"f": b"\f"}
_LITERAL_PART = re.compile(rb"\\([0-7]{1,3}|\r\n|.)|([()])|[^\\()]+", re.DOTALL)


def _literal(data, start):
    """The literal string whose `(` ends at `start`: (bytes, end offset)."""
    out, depth, position = bytearray(), 1, start
    while position < len(data):
        part = _LITERAL_PART.match(data, position)
        if part is None:
            break
        position = part.end()
        escape, bracket = part[1], part[2]
        if escape is not None:
            if escape[:1] in b"01234567":
                out.append(int(escape, 8) & 0xFF)
            elif escape not in (b"\n", b"\r", b"\r\n"):
                out += _ESCAPES.get(escape, escape)
        elif bracket is not None:
            depth += 1 if bracket == b"(" else -1
            if depth == 0:
                return bytes(out), position
            out += bracket
        else:
            out += part[0]
    return bytes(out), position


def _hex(digits):
    digits = b"".join(digits.split())
    return bytes.fromhex((digits + b"0" * (len(digits) % 2)).decode("ascii"))


def text_of(raw):
    """The characters of a string object, by its byte order mark."""
    if raw.startswith(b"\xfe\xff"):
        return raw[2:].decode("utf-16-be", errors="replace")
    if raw.startswith(b"\xef\xbb\xbf"):
        return raw[3:].decode("utf-8", errors="replace")
    return raw.decode("latin-1")


@functools.lru_cache(maxsize=512)
def content_strings(data):
    """(channel, text) for each string of one decoded content stream.

    Cached on the bytes: between two redactions of one document nearly
    every stream is the same.
    """
    found, depth, array, position = [], 0, None, 0
    while True:
        token = _TOKEN.search(data, position)
        if token is None:
            return tuple(found)
        position = token.end()
        raw = None
        if token["literal"]:
            raw, position = _literal(data, position)
        elif token["hex"] is not None:
            raw = _hex(token["hex"])
        elif token["open"]:
            depth += 1
        elif token["close"]:
            depth = max(depth - 1, 0)
        elif token["array"] and depth == 0:
            array = []
        elif token["end"] and depth == 0 and array is not None:
            found.append((SHOWN, "".join(array)))
            array = None
        elif token["number"] and array is not None and float(token["number"]) < _KERN_SPACE:
            array.append(" ")
        if raw is None:
            continue
        if depth:
            found.append((PROPERTY, text_of(raw)))
        elif array is not None:
            array.append(text_of(raw))
        else:
            found.append((SHOWN, text_of(raw)))


def _json_string(value):
    """The text of a qpdf JSON string, or None for a name or reference."""
    if value.startswith("u:"):
        return value[2:]
    if value.startswith("b:"):
        return text_of(bytes.fromhex(value[2:]))
    return None


def _dictionary_strings(value, navigation):
    if isinstance(value, dict):
        # An outline item is the one dictionary with a /Title and a parent.
        outline = "/Title" in value and "/Parent" in value
        for key, child in value.items():
            if key in ("/ID", "/Registry", "/Ordering", "/CharSet", "/Panose"):
                continue
            nested = navigation or key in ("/Names", "/PageLabels", "/Limits", "/Dests", "/Dest")
            yield from _dictionary_strings(child, nested or (outline and key == "/Title"))
    elif isinstance(value, list):
        for child in value:
            yield from _dictionary_strings(child, navigation)
    elif isinstance(value, str):
        text = _json_string(value)
        if text is not None:
            yield (NAVIGATION if navigation else PROPERTY), text


def _is_content(dictionary, data):
    """Whether a stream can hold text-showing operators."""
    if dictionary.get("/Type") in ("/XRef", "/ObjStm", "/Metadata", "/EmbeddedFile", "/CMap"):
        return False
    if dictionary.get("/Subtype") in ("/Image", "/Type1C", "/CIDFontType0C", "/OpenType"):
        return False
    return "/Length1" not in dictionary and b"begincmap" not in data


def strings(pdf_path):
    """Every (channel, text) of the file, unreferenced objects included."""
    result = subprocess.run(
        [
            "qpdf",
            "--json=2",
            "--json-key=qpdf",
            "--json-stream-data=inline",
            "--decode-level=generalized",
            str(pdf_path),
            "-",
        ],
        capture_output=True,
    )
    # 3 is "succeeded with warnings".
    if result.returncode not in (0, 3):
        raise OracleError(f"qpdf exited {result.returncode}")
    objects = json.loads(result.stdout)["qpdf"][1]
    info = objects.get("trailer", {}).get("value", {}).get("/Info")
    found = []
    for name, entry in objects.items():
        navigation = info is not None and name == f"obj:{info}"
        if "stream" not in entry:
            found += _dictionary_strings(entry.get("value"), navigation)
            continue
        dictionary = entry["stream"]["dict"]
        found += _dictionary_strings(dictionary, navigation)
        data = base64.b64decode(entry["stream"].get("data", ""))
        if _is_content(dictionary, data):
            found += content_strings(data)
    return found


def occurrences(found, word):
    """How often `word` occurs, by channel."""
    counts = {SHOWN: 0, PROPERTY: 0, NAVIGATION: 0}
    for channel, text in found:
        counts[channel] += text.count(word)
    return counts
