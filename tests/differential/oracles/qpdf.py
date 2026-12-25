"""qpdf oracle: the strings of a file, and what each page is made of.

A text extractor reads what a page shows. A redacted word can also survive
where no extractor looks: in the content stream an old Form left behind, in
an /ActualText, in a removed annotation that was only unlinked. This module
lists them, sorted into three channels:

- `shown`: what the text-showing operators of one content stream show, all
  run together without white space, because some producers show a word one
  letter at a time;
- `property`: strings in dictionaries, in objects and in content streams;
- `navigation`: outline titles, destination names, page labels, /Info and
  XMP metadata, which describe the document rather than a page.

Not read: embedded files, font programs, images, dates and default
appearances. An object that the cross-reference table does not list is not
read either, but `File.has_unlisted_objects` tells that there is one.

The bytes are read as characters without the font's encoding, so a word in
a two-byte or re-encoded font is not spelled here and only the extractors
can speak for it.
"""

import base64
import functools
import hashlib
import json
import re
import subprocess

from . import OracleError

SHOWN, PROPERTY, NAVIGATION = "shown", "property", "navigation"

_TOKEN = re.compile(
    rb"%[^\r\n]*"
    rb"|(?P<image>\bID\s.*?\sEI\b)"
    rb"|(?P<open><<)|(?P<close>>>)"
    rb"|<(?P<hex>[0-9A-Fa-f\s]*)>"
    rb"|(?P<literal>\()"
    rb"|(?P<name>/[^\s()<>\[\]{}/%]*)",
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
    """(channel, text) for one decoded content stream: each string of a
    dictionary, and everything it shows as one text.

    Cached on the bytes: between two redactions of one document nearly
    every stream is the same.
    """
    found, shown, depth, position = [], [], 0, 0
    while True:
        token = _TOKEN.search(data, position)
        if token is None:
            return (*found, (SHOWN, "".join("".join(shown).split())))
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
        if raw is None:
            continue
        if depth:
            found.append((PROPERTY, text_of(raw)))
        else:
            shown.append(text_of(raw))


# Strings that a program reads, not a person.
_NOT_TEXT = frozenset(
    "/ID /Registry /Ordering /CharSet /Panose /DA /M /CreationDate /ModDate /Lang".split()
)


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
            if key in _NOT_TEXT:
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


_REFERENCE = re.compile(r"\d+ \d+ R")
_OBJECT_HEADER = re.compile(rb"\b\d+ \d+ obj\b")

# Keys that lead away from a page, or that say how a stream is packed.
_NOT_PAINTED = frozenset(
    "/Parent /P /StructParent /StructParents /Dest /A /AA /B /Metadata /PieceInfo"
    " /LastModified /Length /Filter /DecodeParms".split()
)
_INHERITED = ("/Resources", "/MediaBox", "/CropBox", "/Rotate")


class File:
    """One file as qpdf resolves it. Its repr shows nothing of it."""

    def __init__(self, pdf_path):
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
        self._path = pdf_path
        self._objects = json.loads(result.stdout)["qpdf"][1]
        self._trailer = self._objects.get("trailer", {}).get("value", {})
        self._digests = {}

    @functools.cached_property
    def strings(self):
        """Every (channel, text) of the file, unreferenced objects included."""
        info = self._trailer.get("/Info")
        found = []
        for name, entry in self._objects.items():
            navigation = info is not None and name == f"obj:{info}"
            if "stream" not in entry:
                found += _dictionary_strings(entry.get("value"), navigation)
                continue
            dictionary = entry["stream"]["dict"]
            found += _dictionary_strings(dictionary, navigation)
            data = base64.b64decode(entry["stream"].get("data", ""))
            if dictionary.get("/Type") == "/Metadata":
                found.append((NAVIGATION, data.decode("utf-8", errors="replace")))
            elif _is_content(dictionary, data):
                found += content_strings(data)
        return found

    @functools.cached_property
    def has_unlisted_objects(self):
        """Whether the bytes hold an object that qpdf does not list: an
        earlier revision, or a leftover after the end of the file."""
        with open(self._path, "rb") as handle:
            headers = len(_OBJECT_HEADER.findall(handle.read()))
        listed = [entry for name, entry in self._objects.items() if name != "trailer"]
        if headers <= len(listed):
            return False
        # An attached PDF brings headers of its own.
        inside = sum(
            len(_OBJECT_HEADER.findall(base64.b64decode(entry["stream"].get("data", ""))))
            for entry in listed
            if "stream" in entry
        )
        return headers - inside > len(listed)

    def _resolved(self, value):
        for _ in range(8):
            if not (isinstance(value, str) and _REFERENCE.fullmatch(value)):
                break
            value = self._objects.get(f"obj:{value}", {}).get("value")
        return value

    @functools.cached_property
    def _pages(self):
        """Each page's dictionary with the inherited keys filled in."""
        pages = []

        def walk(node, inherited, seen):
            if isinstance(node, str):
                if node in seen:
                    return
                seen = {*seen, node}
            node = self._resolved(node)
            if not isinstance(node, dict):
                return
            node = {**inherited, **node}
            if "/Kids" in node:
                kept = {key: node[key] for key in _INHERITED if key in node}
                for child in self._resolved(node["/Kids"]) or []:
                    walk(child, kept, seen)
            else:
                pages.append(node)

        catalog = self._resolved(self._trailer.get("/Root"))
        if isinstance(catalog, dict):
            walk(catalog.get("/Pages"), {}, frozenset())
        return pages

    def _write(self, value, out):
        """Append to `out` a form of `value` that ignores object numbers."""
        if isinstance(value, dict):
            out.append("<")
            for key in sorted(value.keys() - _NOT_PAINTED):
                out.append(key)
                self._write(value[key], out)
            out.append(">")
        elif isinstance(value, list):
            out.append("[")
            for child in value:
                self._write(child, out)
            out.append("]")
        elif isinstance(value, str) and _REFERENCE.fullmatch(value):
            out.append(self._digest(value))
        elif isinstance(value, (int, float)) and not isinstance(value, bool):
            out.append(repr(round(float(value), 4)))
        else:
            out.append(repr(value))

    def _digest(self, reference):
        if reference not in self._digests:
            self._digests[reference] = "loop"
            entry = self._objects.get(f"obj:{reference}", {})
            out = []
            if "stream" in entry:
                self._write(entry["stream"]["dict"], out)
                out.append(entry["stream"].get("data", ""))
            else:
                self._write(entry.get("value"), out)
            self._digests[reference] = _hash(out)
        return self._digests[reference]

    def page_digest(self, index):
        """A hash of all that is painted on a page: two files that agree on
        it show the same page. None where the page cannot be found."""
        if index >= len(self._pages):
            return None
        catalog = self._resolved(self._trailer.get("/Root"))
        out = []
        self._write(self._pages[index], out)
        # Says which layers are visible.
        self._write(catalog.get("/OCProperties"), out)
        return _hash(out)

    def page_boxes(self, index):
        """(media box, crop box, rotation, user unit), or None if a value
        is missing or malformed."""
        if index >= len(self._pages):
            return None
        page = self._pages[index]

        def box(key):
            values = [self._resolved(value) for value in self._resolved(page[key])]
            x0, y0, x1, y1 = map(float, values)
            return min(x0, x1), min(y0, y1), max(x0, x1), max(y0, y1)

        try:
            media = box("/MediaBox")
            crop = box("/CropBox") if self._resolved(page.get("/CropBox")) else media
            rotation = int(self._resolved(page.get("/Rotate")) or 0) % 360
            unit = float(self._resolved(page.get("/UserUnit")) or 1)
        except (KeyError, TypeError, ValueError):
            return None
        return (media, crop, rotation, unit) if rotation % 90 == 0 and unit > 0 else None


def _hash(parts):
    return hashlib.sha256("\0".join(parts).encode("utf-8", errors="replace")).hexdigest()


def occurrences(found, word):
    """How often `word` occurs, by channel."""
    counts = {SHOWN: 0, PROPERTY: 0, NAVIGATION: 0}
    for channel, text in found:
        counts[channel] += text.count(word)
    return counts
