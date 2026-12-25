import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import zlib from "node:zlib";

const fixturesDir = path.resolve("tests/fixtures");

function pdfString(value) {
  return `(${value.replaceAll("\\", "\\\\").replaceAll("(", "\\(").replaceAll(")", "\\)")})`;
}

// Encode `text` (interpreted as Latin-1 bytes) with the RunLengthDecode
// filter (PDF § 7.4.5). This is a "plain" encoder — it emits only literal
// runs of at most 128 bytes followed by the 128 EOD marker, which keeps
// the fixture easy to reason about while still exercising the filter's
// literal-run path end-to-end.
function encodeRunLength(text) {
  const bytes = Buffer.from(text, "binary");
  let out = "";
  let offset = 0;
  while (offset < bytes.length) {
    const run = Math.min(128, bytes.length - offset);
    out += String.fromCharCode(run - 1);
    for (let i = 0; i < run; i += 1) out += String.fromCharCode(bytes[offset + i]);
    offset += run;
  }
  out += String.fromCharCode(128); // EOD
  return out;
}

// Encode `text` (interpreted as Latin-1 bytes) with the TIFF-compatible LZW
// variant used by PDF streams: 9–12-bit codes, 256 = CLEAR, 257 = EOD,
// default /EarlyChange = 1 (width bumps one code earlier). The Rust decoder
// in crates/pdf_objects/src/stream.rs mirrors this encoder's width logic.
function encodeLzw(text) {
  const dict = new Map();
  for (let byte = 0; byte < 256; byte += 1) {
    dict.set(String.fromCharCode(byte), byte);
  }
  let nextCode = 258;
  let codeWidth = 9;
  const bits = [];
  const emit = (code, width) => {
    for (let i = width - 1; i >= 0; i -= 1) {
      bits.push((code >> i) & 1);
    }
  };
  emit(256, 9);
  let buffer = "";
  for (const ch of text) {
    const extended = buffer + ch;
    if (dict.has(extended)) {
      buffer = extended;
      continue;
    }
    emit(dict.get(buffer), codeWidth);
    dict.set(extended, nextCode);
    nextCode += 1;
    if (nextCode >= (1 << codeWidth) - 1 && codeWidth < 12) {
      codeWidth += 1;
    }
    buffer = ch;
  }
  if (buffer.length > 0) {
    emit(dict.get(buffer), codeWidth);
  }
  emit(257, codeWidth);
  while (bits.length % 8 !== 0) bits.push(0);
  let binary = "";
  for (let i = 0; i < bits.length; i += 8) {
    let byte = 0;
    for (let j = 0; j < 8; j += 1) byte = (byte << 1) | bits[i + j];
    binary += String.fromCharCode(byte);
  }
  return binary;
}

function serializeValue(value) {
  if (value === null) return "null";
  if (typeof value === "number") return Number.isInteger(value) ? String(value) : String(value);
  if (typeof value === "string") return value.startsWith("/") ? value : pdfString(value);
  if (value && value.ref) return `${value.ref[0]} ${value.ref[1]} R`;
  // Escape hatch for tokens this serializer has no shape for, above all the
  // hex string a signature's /Contents has to be: the text is written out
  // verbatim, so the caller owns its syntax. Same caveat as `ref`: a
  // dictionary needing a literal `/raw` key cannot be spelled through here.
  if (value && value.raw) return value.raw;
  if (Array.isArray(value)) return `[${value.map(serializeValue).join(" ")}]`;
  if (value && value.stream) {
    throw new Error("stream objects must be serialized at the object level");
  }
  if (value && typeof value === "object") {
    return `<< ${Object.entries(value)
      .map(([key, entry]) => `/${key} ${serializeValue(entry)}`)
      .join(" ")} >>`;
  }
  throw new Error(`unsupported value: ${value}`);
}

function buildPdf({ objects, trailer }) {
  let body = "%PDF-1.4\n%\xFF\xFF\xFF\xFF\n";
  const offsets = new Map();
  for (const object of objects) {
    offsets.set(object.id, body.length);
    body += `${object.id} 0 obj\n`;
    if (object.stream) {
      const dict = { ...object.stream.dict, Length: Buffer.byteLength(object.stream.data, "binary") };
      body += `${serializeValue(dict)}\nstream\n${object.stream.data}`;
      if (!object.stream.data.endsWith("\n")) body += "\n";
      body += "endstream\nendobj\n";
    } else {
      body += `${serializeValue(object.value)}\nendobj\n`;
    }
  }
  const startxref = body.length;
  const maxId = Math.max(...objects.map((object) => object.id));
  body += `xref\n0 ${maxId + 1}\n`;
  body += "0000000000 65535 f \n";
  for (let id = 1; id <= maxId; id += 1) {
    const offset = offsets.get(id) ?? 0;
    const flag = offsets.has(id) ? "n" : "f";
    body += `${String(offset).padStart(10, "0")} 00000 ${flag} \n`;
  }
  body += "trailer\n";
  body += `${serializeValue({ Size: maxId + 1, ...trailer })}\n`;
  body += `startxref\n${startxref}\n%%EOF\n`;
  return body;
}

function writeFixture(name, spec) {
  fs.writeFileSync(path.join(fixturesDir, name), buildPdf(spec), "binary");
}

function basePageObjects({ pageId, pagesId, contentId, extraPage = {}, resources, mediaBox = [0, 0, 612, 792] }) {
  return {
    id: pageId,
    value: {
      Type: "/Page",
      Parent: { ref: [pagesId, 0] },
      MediaBox: mediaBox,
      Resources: resources,
      Contents: { ref: [contentId, 0] },
      ...extraPage,
    },
  };
}

const fontObject = {
  id: 5,
  value: {
    Type: "/Font",
    Subtype: "/Type1",
    BaseFont: "/Helvetica",
    Encoding: "/WinAnsiEncoding",
  },
};

// The same with every width given as 600/1000 em, for the pages whose subject
// is where glyphs land relative to each other: one advance per glyph keeps
// the gaps they are built from readable.
const evenFontObject = {
  id: 5,
  value: {
    ...fontObject.value,
    FirstChar: 32,
    LastChar: 126,
    Widths: Array.from({ length: 95 }, () => 600),
  },
};

// Font set only via gs operator (ExtGState Font entry), no Tf in the content stream
writeFixture("extgstate-font.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        ExtGState: { GS1: { ref: [6, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "/GS1 gs\nBT\n72 700 Td\n(ExtGState Secret) Tj\n0 -32 Td\n(Normal Line) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/ExtGState",
        Font: [{ ref: [5, 0] }, 24],
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Content stream with inline image (BI/ID/EI) and dictionary operand (BDC with <<...>>)
writeFixture("inline-image.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "/Span <</MCID 0>> BDC\n" +
          "BT\n/F1 20 Tf\n72 700 Td\n(Inline Image Secret) Tj\nET\n" +
          "EMC\n" +
          "BI\n/W 2 /H 2 /CS /G /BPC 8\nID \xFF\xFF\xFF\xFF\nEI\n" +
          "BT\n/F1 20 Tf\n72 660 Td\n(After Image) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("simple-text.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 700 Td\n(Secret Alpha) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// StandardEncoding fixture: Helvetica simple font with `/Encoding
// /StandardEncoding`. Adobe Standard Encoding maps 0x27 to `quoteright`
// (U+2019) and 0x60 to `quoteleft` (U+2018) rather than the ASCII
// apostrophe and grave accent. This fixture encodes "Don't" + grave + "e"
// so that a correct StandardEncoding path yields "Don\u{2019}t\u{2018}e".
writeFixture("standard-encoding.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [6, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // Hex bytes: 446F6E = "Don", 27 = quoteright, 74 = "t",
        // 60 = quoteleft, 65 = "e".
        data: "BT\n/F1 24 Tf\n72 700 Td\n<446F6E27746065> Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/StandardEncoding",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// MacRomanEncoding fixture: Helvetica simple font with `/Encoding
// /MacRomanEncoding`. The content stream uses a PDF hex string to
// embed bytes that only make sense under Mac Roman — e.g. 0xD2/0xD3
// decode to U+201C / U+201D (curly double quotes) under Mac Roman
// but to the Private Use Area under WinAnsi.
writeFixture("mac-roman-encoding.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [6, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // Hex string bytes: 48656C6C6F20 = "Hello ", D2 = U+201C,
        // 576F726C64 = "World", D3 = U+201D.
        data: "BT\n/F1 24 Tf\n72 700 Td\n<48656C6C6F20D2576F726C64D3> Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/MacRomanEncoding",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Pathologically dense layout: 8pt font with rows only 1pt apart. Sits
// right at the boundary of the absolute 1pt y-tolerance cap; regression
// guard against future tolerance tweaks that would collapse such rows.
writeFixture("ultra-dense-layout.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 8 Tf\n" +
          "72 700 Td (Row Alpha 1000) Tj\n" +
          "0 -1 Td (Row Beta 2000) Tj\n" +
          "0 -1 Td (Row Gamma 3000) Tj\n" +
          "ET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Dense layout: small font, very tight leading between rows so adjacent
// baselines sit ~2pt apart. Exercises the visual-line grouping heuristic
// under conditions where a naive y-tolerance could merge rows.
writeFixture("dense-layout.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // Each line is placed at explicit absolute coordinates using Td,
        // 2 pt apart. Helvetica 6pt keeps glyph bounding boxes small enough
        // that without the absolute y-tolerance cap the rows would merge.
        data:
          "BT\n/F1 6 Tf\n" +
          "72 700 Td (Account A 1111) Tj\n" +
          "0 -2 Td (Account B 2222) Tj\n" +
          "0 -2 Td (Account C 3333) Tj\n" +
          "0 -2 Td (Account D 4444) Tj\n" +
          "ET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Sub-1pt dense layout: 6pt Helvetica with rows only 0.5pt apart in y.
// Exercises the proportional `height_ref * 0.10` y-tolerance — under the
// previous `min(line_height * 0.3, 1.0)` formula the 1.0pt absolute cap
// merged all three rows into a single visual line.
writeFixture("sub-pt-dense-layout.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 6 Tf\n" +
          "72 700 Td (Row A 111) Tj\n" +
          "0 -0.5 Td (Row B 222) Tj\n" +
          "0 -0.5 Td (Row C 333) Tj\n" +
          "ET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Content stream that uses a BX/EX compatibility section to wrap an
// unrecognized operator (`sh`). Without BX/EX support the engine would
// refuse to redact the page; with it, the unknown op is passed through
// and the surrounding recognized operators are still rewritten normally.
writeFixture("bx-ex-compat.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 700 Td\n(Redact compat sample) Tj\n0 -32 Td\n(Keep alpha) Tj\nET\nBX\n/Pattern1 sh\nEX\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Content stream compressed with the RunLengthDecode filter. Exercises
// the parser/decoder path for `/Filter /RunLengthDecode` end-to-end.
const runLengthContentStream =
  "BT\n/F1 24 Tf\n72 700 Td\n(Redact RLE sample) Tj\n0 -32 Td\n(Keep alpha) Tj\nET\n";
writeFixture("run-length-content.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: { Filter: "/RunLengthDecode" },
        data: encodeRunLength(runLengthContentStream),
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Content stream compressed with the LZW filter. Exercises the
// parser/decoder path for `/Filter /LZWDecode` and the default
// `/EarlyChange 1` setting end-to-end.
const lzwContentStream =
  "BT\n/F1 24 Tf\n72 700 Td\n(Redact LZW sample) Tj\n0 -32 Td\n(Keep alpha) Tj\nET\n";
writeFixture("lzw-content.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: { Filter: "/LZWDecode" },
        data: encodeLzw(lzwContentStream),
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("multi-page.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    {
      id: 2,
      value: { Type: "/Pages", Count: 2, Kids: [{ ref: [3, 0] }, { ref: [6, 0] }] },
    },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 20 Tf\n72 700 Td\n(Page One Secret) Tj\nET\n",
      },
    },
    fontObject,
    basePageObjects({
      pageId: 6,
      pagesId: 2,
      contentId: 7,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 7,
      stream: {
        dict: {},
        data: "BT\n/F1 20 Tf\n72 700 Td\n(Page Two Public) Tj\nET\n",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("rotated-text.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 18 Tf\n0 1 -1 0 200 200 Tm\n(Rotated Secret) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// A text matrix rotated by `degrees` counter-clockwise about (x, y).
// Entries are rounded to five decimals, which is what real producers
// write and is also the worst case for the engine: the mantissas are
// awkward, so no two glyphs on the line land on coordinates that compare
// exactly equal. PDF numbers have no exponent form, so plain decimals
// are also the only legal spelling.
function rotationTm(degrees, x, y) {
  const radians = (degrees * Math.PI) / 180;
  const round = (value) => Number(value.toFixed(5));
  const cos = round(Math.cos(radians));
  const sin = round(Math.sin(radians));
  return `${cos} ${sin} ${-sin} ${cos} ${x} ${y} Tm`;
}

// Text at an angle that is not a multiple of 90 degrees: the slight tilt
// a producer emits for an angled stamp or a signature block. The glyph
// geometry does not land on exact matrix entries, so line grouping cannot
// lean on coordinates comparing exactly equal. Kept separate from the
// full diagonal below because poppler grades this one fine.
writeFixture("angled-text.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: `BT\n/F1 18 Tf\n${rotationTm(0.35, 72, 400)}\n(Angled Secret) Tj\nET\n`,
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// A full diagonal. Its own fixture because pdftotext shreds 45-degree text
// into two-character fragments, so the differential gates that compare
// token shape against poppler cannot grade this page.
writeFixture("diagonal-text.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: `BT\n/F1 18 Tf\n${rotationTm(45, 100, 200)}\n(Diagonal Secret) Tj\nET\n`,
      },
    },
    evenFontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("type0-search.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 700 Td\n<000100020003000400050006000700080009000A> Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type0",
        BaseFont: "/DemoCIDFont",
        Encoding: "/Identity-H",
        DescendantFonts: [{ ref: [6, 0] }],
        ToUnicode: { ref: [7, 0] },
      },
    },
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/CIDFontType2",
        BaseFont: "/DemoCIDFont",
        CIDSystemInfo: {
          Registry: "Adobe",
          Ordering: "Identity",
          Supplement: 0,
        },
        DW: 600,
        W: [1, [600, 600, 600, 600, 600, 600, 600, 600, 600, 600]],
      },
    },
    {
      id: 7,
      stream: {
        dict: {},
        data:
          "/CIDInit /ProcSet findresource begin\n" +
          "12 dict begin\n" +
          "begincmap\n" +
          "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n" +
          "/CMapName /Adobe-Identity-UCS def\n" +
          "/CMapType 2 def\n" +
          "1 begincodespacerange\n" +
          "<0000> <FFFF>\n" +
          "endcodespacerange\n" +
          "10 beginbfchar\n" +
          "<0001> <0053>\n" +
          "<0002> <0065>\n" +
          "<0003> <0063>\n" +
          "<0004> <0072>\n" +
          "<0005> <0065>\n" +
          "<0006> <0074>\n" +
          "<0007> <0020>\n" +
          "<0008> <0043>\n" +
          "<0009> <0049>\n" +
          "<000A> <0044>\n" +
          "endbfchar\n" +
          "endcmap\n" +
          "CMapName currentdict /CMap defineresource pop\n" +
          "end\n" +
          "end\n",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Composite font using Adobe's predefined UCS-2 BE CMap (UniGB-UCS2-H).
// The CMap's character codes ARE Unicode BMP scalars, so no ToUnicode
// stream is required: the engine decodes bytes directly to Unicode.
// Content stream renders "中文" as <4E2D6587>. DW=1000 is the standard
// full-em width for CJK glyphs; W is omitted so every glyph falls back
// to default_width.
writeFixture("type0-ucs2-h.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 700 Td\n<4E2D6587> Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type0",
        BaseFont: "/DemoCJKFont",
        Encoding: "/UniGB-UCS2-H",
        DescendantFonts: [{ ref: [6, 0] }],
      },
    },
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/CIDFontType2",
        BaseFont: "/DemoCJKFont",
        CIDSystemInfo: {
          Registry: "Adobe",
          Ordering: "GB1",
          Supplement: 5,
        },
        DW: 1000,
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Composite font using Adobe's predefined UTF-16 BE CMap (UniJIS-UTF16-H).
// Exercises the surrogate-pair decode path: the four bytes <D840DC00>
// encode U+20000 (𠀀, an SMP CJK ideograph), followed by <4E2D> for "中"
// in the BMP. No ToUnicode entry; the SMP scalar is composed from the
// raw UTF-16 surrogate pair.
writeFixture("type0-utf16-h.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 700 Td\n<D840DC004E2D> Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type0",
        BaseFont: "/DemoCJKFont",
        Encoding: "/UniJIS-UTF16-H",
        DescendantFonts: [{ ref: [6, 0] }],
      },
    },
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/CIDFontType2",
        BaseFont: "/DemoCJKFont",
        CIDSystemInfo: {
          Registry: "Adobe",
          Ordering: "Japan1",
          Supplement: 6,
        },
        DW: 1000,
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Non-zero word spacing (Tw) on two lines that decode to the same text
// through different code widths. PDF 32000-1 § 9.3.3 applies Tw to the
// single-byte character code 32 only, so the simple Helvetica line must
// pick up the extra 20 units on its space while the Identity-H line,
// whose space is the two-byte code <0020>, must not. Both fonts advance
// 600/1000 em per glyph (/Widths of the one, /DW of the other), which makes the two
// lines geometrically identical apart from the word spacing.
writeFixture("word-spacing-tw.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] }, F2: { ref: [6, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          // Simple font: the space is the single-byte code 32, so Tw applies.
          "BT\n/F1 12 Tf\n20 Tw\n72 700 Td\n(A B) Tj\nET\n" +
          // Identity-H: <0043 0020 0044> is "C D", but its space is a
          // two-byte code, so Tw must not apply.
          "BT\n/F2 12 Tf\n20 Tw\n72 660 Td\n<004300200044> Tj\nET\n",
      },
    },
    evenFontObject,
    {
      id: 6,
      value: {
        Type: "/Font",
        Subtype: "/Type0",
        BaseFont: "/DemoCIDFont",
        Encoding: "/Identity-H",
        DescendantFonts: [{ ref: [7, 0] }],
        ToUnicode: { ref: [8, 0] },
      },
    },
    {
      id: 7,
      value: {
        Type: "/Font",
        Subtype: "/CIDFontType2",
        BaseFont: "/DemoCIDFont",
        CIDSystemInfo: {
          Registry: "Adobe",
          Ordering: "Identity",
          Supplement: 0,
        },
        DW: 600,
      },
    },
    {
      id: 8,
      stream: {
        dict: {},
        data:
          "/CIDInit /ProcSet findresource begin\n" +
          "12 dict begin\n" +
          "begincmap\n" +
          "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n" +
          "/CMapName /Adobe-Identity-UCS def\n" +
          "/CMapType 2 def\n" +
          "1 begincodespacerange\n" +
          "<0000> <FFFF>\n" +
          "endcodespacerange\n" +
          "3 beginbfchar\n" +
          "<0043> <0043>\n" +
          "<0020> <0020>\n" +
          "<0044> <0044>\n" +
          "endbfchar\n" +
          "endcmap\n" +
          "CMapName currentdict /CMap defineresource pop\n" +
          "end\n" +
          "end\n",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Word gaps expressed purely by position, the way a layout engine that
// places every word itself emits them: no space glyph appears anywhere in
// the content stream. The font's /Widths advance 7.2pt per glyph at 12pt, so
// "Mario" occupies 72..108 and the Td that follows puts "Rossi" at 112
// for a 4pt gap. The second line is the control: "Pa" ends at 86.4 and
// "olo" starts at 86.9, a 0.5pt gap that sits below the word-break
// threshold (9.6pt glyph height * 0.12 = 1.152pt) and must stay one token.
//
// Each line is anchored with Tm rather than an absolute Td on purpose. A
// Td with a non-zero ty raises the content-order line-break flag, and that
// break would supply a token boundary the extractor has not actually
// inferred, hiding the very defect this fixture exists to reproduce. Only
// the intra-line word jumps use Td, which is what the producers do.
writeFixture("positional-word-gaps.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 12 Tf\n" +
          "1 0 0 1 72 700 Tm\n(Mario) Tj\n40 0 Td\n(Rossi) Tj\n" +
          "1 0 0 1 72 660 Tm\n(Pa) Tj\n14.9 0 Td\n(olo) Tj\nET\n",
      },
    },
    evenFontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// The same defect expressed through TJ array adjustments instead of Td:
// the only thing separating "Mario" from "Rossi" is a -900 kern, which at
// 12pt moves the pen 10.8pt to the right. The second line carries a -20
// kern inside a single word, worth 0.24pt, which is what stops a fix from
// treating every TJ adjustment as a word break. Lines are anchored with Tm
// for the same reason as positional-word-gaps.pdf.
writeFixture("tj-kerned-words.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 12 Tf\n" +
          "1 0 0 1 72 700 Tm\n[(Mario) -900 (Rossi)] TJ\n" +
          "1 0 0 1 72 660 Tm\n[(Ro) -20 (ssi)] TJ\nET\n",
      },
    },
    evenFontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Item byte ranges widen when visual reading order moves other glyphs
// between an item's own first and last character, and nothing in the
// committed corpus made that happen: every item's range was exactly its
// own text, so a regression that redefined the range as
// `byte_start + text.len()` would have gone unnoticed. This page forces
// the widening two ways.
//
// A character spacing larger than the 7.2pt advance itself blows each
// show operator's glyphs far enough apart that a second operator's
// glyphs fit between them. Note that Tc alone cannot open a gap inside
// one operator: a glyph's bbox width is its full advance, character
// spacing included, so consecutive glyphs of the same operator always
// touch. Splicing a second operator through the first is what puts a
// foreign glyph, and the positional word break that follows it, inside
// the first item's range.
//
// Line one interleaves two operators symmetrically under 4 Tc: K M at 72
// and L N at 77 land as K L M N, so each item's range covers three
// characters instead of two and the two ranges overlap without either
// containing the other.
//
// Line two splices a single tight glyph into a wider 12 Tc pair: P T and
// R land as P R T, and because R ends 4pt before T starts (above the
// 1.152pt word-break threshold for 12pt text) a synthetic space falls
// inside the P T item's range too.
//
// The two spacings differ because both lines are also graded against the
// pdftotext oracle, and poppler measures a glyph's extent from its real
// ink width rather than from the advance. Sweeping the interleave over
// 2 to 8 Tc against 2 to 10pt offsets, the two engines agree on this
// page up to 6 Tc and diverge above it, poppler reading the spread pair
// as two words where this engine reads one. 4 Tc with a 5pt offset sits
// in the interior of the agreeing region rather than on its edge. The
// splice line needs the wider 12 Tc to leave room for a word break and
// agrees there anyway. The font carries an explicit 600/1000 width for
// every code for the same reason: leaving the widths implicit would have
// the two engines place the glyphs differently and turn the differential
// gates into a comparison of two layouts.
writeFixture("tc-spread-items.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 12 Tf\n" +
          // Plain anchor line so the page's token statistics are not
          // decided entirely by the two adversarial lines.
          "0 Tc\n1 0 0 1 72 700 Tm\n(SPREAD ITEMS) Tj\n" +
          // Symmetric interleave: K@72 M@83.2 and L@77 N@88.2.
          "4 Tc\n1 0 0 1 72 660 Tm\n(KM) Tj\n" +
          "1 0 0 1 77 660 Tm\n(LN) Tj\n" +
          // Splice plus word break: P@72 T@91.2 with R@80 between them.
          "12 Tc\n1 0 0 1 72 620 Tm\n(PT) Tj\n" +
          "0 Tc\n1 0 0 1 80 620 Tm\n(R) Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
        FirstChar: 32,
        LastChar: 126,
        Widths: Array.from({ length: 95 }, () => 600),
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Vector path that uses the v and y Bezier curve operators (single-control
// shorthand for c). The path traces a filled curved shape directly under the
// text, so that a redaction target on the text forces the engine to
// neutralize both the text and the underlying curve fill.
writeFixture("vector-vy-curves.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "0 0 1 rg\n" +
          // Curved shape: m → v (curve through current point) → y (curve to endpoint)
          "80 690 m\n" +
          "240 760 80 760 v\n" +
          "240 700 240 690 y\n" +
          "h f\n" +
          "BT\n/F1 20 Tf\n100 710 Td\n(Curve Secret) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("vector-heavy.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "0 0 1 rg\n100 600 120 40 re\nf\nBT\n/F1 20 Tf\n72 700 Td\n(Vector Secret) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("image-xobject.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        Font: { F1: { ref: [5, 0] } },
        XObject: { Im1: { ref: [6, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "q\n100 0 0 100 72 600 cm\n/Im1 Do\nQ\nBT\n/F1 20 Tf\n72 700 Td\n(Image Secret) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      stream: {
        dict: {
          Type: "/XObject",
          Subtype: "/Image",
          Width: 1,
          Height: 1,
          ColorSpace: "/DeviceGray",
          BitsPerComponent: 8,
        },
        data: "\xFF",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("annotations.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
      extraPage: { Annots: [{ ref: [6, 0] }] },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 20 Tf\n72 700 Td\n(Annotated Secret) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/Annot",
        Subtype: "/Link",
        Rect: [70, 695, 250, 720],
        Border: [0, 0, 0],
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// --- Incremental update fixture ---
// Builds a two-revision PDF: the original has "Original Secret", then an
// incremental update replaces the content stream with "Updated Secret".
function buildIncrementalPdf() {
  // --- Revision 1: original document ---
  const rev1Spec = {
    objects: [
      { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
      { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
      basePageObjects({
        pageId: 3,
        pagesId: 2,
        contentId: 4,
        resources: { Font: { F1: { ref: [5, 0] } } },
      }),
      {
        id: 4,
        stream: {
          dict: {},
          data: "BT\n/F1 24 Tf\n72 700 Td\n(Original Secret) Tj\nET\n",
        },
      },
      fontObject,
    ],
    trailer: { Root: { ref: [1, 0] } },
  };
  let body = buildPdf(rev1Spec);
  // Remove trailing %%EOF newline for clean append
  if (body.endsWith("\n")) body = body.slice(0, -1);

  // Find the startxref offset of revision 1
  const startxrefMarker = "startxref\n";
  const startxrefPos = body.lastIndexOf(startxrefMarker);
  const afterMarker = startxrefPos + startxrefMarker.length;
  const eofPos = body.indexOf("\n", afterMarker);
  const rev1Xref = body.slice(afterMarker, eofPos);

  // --- Revision 2: incremental update replacing object 4 ---
  const updatedStreamData = "BT\n/F1 24 Tf\n72 700 Td\n(Updated Secret) Tj\nET\n";
  const updatedStreamLength = Buffer.byteLength(updatedStreamData, "binary");

  let rev2Body = "\n";
  const rev2Offset = body.length + 1; // offset of object 4 in the appended body
  rev2Body += `4 0 obj\n<< /Length ${updatedStreamLength} >>\nstream\n${updatedStreamData}endstream\nendobj\n`;

  const rev2XrefOffset = body.length + rev2Body.length;
  rev2Body += "xref\n";
  rev2Body += "0 1\n";
  rev2Body += "0000000000 65535 f \n";
  rev2Body += "4 1\n";
  rev2Body += `${String(rev2Offset).padStart(10, "0")} 00000 n \n`;
  rev2Body += "trailer\n";
  rev2Body += `${serializeValue({ Size: 6, Root: { ref: [1, 0] }, Prev: Number(rev1Xref) })}\n`;
  rev2Body += `startxref\n${rev2XrefOffset}\n%%EOF\n`;

  return body + rev2Body;
}

fs.writeFileSync(path.join(fixturesDir, "incremental-update.pdf"), buildIncrementalPdf(), "binary");

// Simple-font /Encoding dictionary with /BaseEncoding /WinAnsiEncoding and a
// /Differences array that overrides a handful of bytes with glyph names that
// must be resolved through the Adobe Glyph List. Byte 0x40 (normally '@' in
// WinAnsi) is overridden to /AE → Æ, and byte 0x7B (normally '{') to
// /fi → ﬁ (ligature).
writeFixture("encoding-differences.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // Bytes:  0x40 0x20 0x7B 0x20 "nice"
        data: "BT\n/F1 24 Tf\n72 700 Td\n(@ { nice) Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: { ref: [6, 0] },
      },
    },
    {
      id: 6,
      value: {
        Type: "/Encoding",
        BaseEncoding: "/WinAnsiEncoding",
        Differences: [64, "/AE", 123, "/fi"],
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Document with Optional Content Groups where one layer is off by default.
// Redaction must refuse this file because hidden-layer content cannot be
// safely targeted through the visible glyph list.
writeFixture("ocg-hidden-layer.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        OCProperties: {
          OCGs: [{ ref: [7, 0] }],
          D: {
            Order: [{ ref: [7, 0] }],
            OFF: [{ ref: [7, 0] }],
          },
        },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 20 Tf\n72 700 Td\n(Visible Line) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 7,
      value: {
        Type: "/OCG",
        Name: "Hidden Layer",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Document with an Optional Content Group that is off by default AND the
// content stream actually carries a `BDC /OC /Hidden ... EMC` block
// referencing it. The /OFF array entry marks the layer as hidden, so the
// default rejection path refuses this file. With `sanitize_hidden_ocgs: true`
// set on the plan, the sanitization pass strips the hidden block before the
// rest of redaction runs, leaving the visible line intact.
writeFixture("ocg-hidden-content.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        OCProperties: {
          OCGs: [{ ref: [7, 0] }],
          D: {
            Order: [{ ref: [7, 0] }],
            OFF: [{ ref: [7, 0] }],
          },
        },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        Font: { F1: { ref: [5, 0] } },
        Properties: { Hidden: { ref: [7, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 20 Tf\n72 700 Td\n(Visible Line) Tj\nET\n" +
          "/OC /Hidden BDC\n" +
          "BT\n/F1 20 Tf\n72 670 Td\n(Hidden Secret) Tj\nET\n" +
          "EMC\n",
      },
    },
    fontObject,
    {
      id: 7,
      value: {
        Type: "/OCG",
        Name: "Hidden Layer",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Same fixture shape as ocg-hidden-content.pdf but the default
// configuration uses `/BaseState /OFF`, which hides every OCG unless
// it is explicitly listed under `/ON`. Tests that the sanitization
// pass recognises the BaseState form and still strips hidden content.
writeFixture("ocg-base-state-off.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        OCProperties: {
          OCGs: [{ ref: [7, 0] }],
          D: {
            Order: [{ ref: [7, 0] }],
            BaseState: "/OFF",
          },
        },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        Font: { F1: { ref: [5, 0] } },
        Properties: { Hidden: { ref: [7, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 20 Tf\n72 700 Td\n(Visible Line) Tj\nET\n" +
          "/OC /Hidden BDC\n" +
          "BT\n/F1 20 Tf\n72 670 Td\n(Hidden Secret) Tj\nET\n" +
          "EMC\n",
      },
    },
    fontObject,
    {
      id: 7,
      value: {
        Type: "/OCG",
        Name: "Hidden Layer",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Form XObject fixture. Page text is split between the page content stream
// ("Page Outer") and a referenced Form XObject ("Form Inner Secret"). The
// Form has its own Matrix (translating the inner text by +100 in y) and its
// own Font resource (F2) to prove that Form-local resources are used while
// still inheriting any unmentioned names from the parent.
writeFixture("form-xobject-text.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        Font: { F1: { ref: [5, 0] } },
        XObject: { Fm1: { ref: [6, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 18 Tf\n72 750 Td\n(Page Outer) Tj\nET\n" +
          "q\n1 0 0 1 72 400 cm\n/Fm1 Do\nQ\n",
      },
    },
    fontObject,
    {
      id: 6,
      stream: {
        dict: {
          Type: "/XObject",
          Subtype: "/Form",
          FormType: 1,
          BBox: [0, 0, 400, 200],
          Matrix: [1, 0, 0, 1, 0, 100],
          Resources: { Font: { F2: { ref: [7, 0] } } },
        },
        data: "BT\n/F2 14 Tf\n0 0 Td\n(Form Inner Secret) Tj\nET\n",
      },
    },
    {
      id: 7,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Nested Form XObject: the page does Do /FmOuter which itself does Do
// /FmInner. The inner Form carries the targeted text "Nested Secret".
// Tests that the copy-on-write redactor recurses through the outer Form
// into the inner one, rewrites the inner content, and repoints the
// outer Form's own Resources.XObject at the redacted inner copy.
writeFixture("form-xobject-nested.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: {
        Font: { F1: { ref: [5, 0] } },
        XObject: { FmOuter: { ref: [6, 0] } },
      },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 18 Tf\n72 750 Td\n(Page Outer) Tj\nET\n" + "q\n1 0 0 1 0 0 cm\n/FmOuter Do\nQ\n",
      },
    },
    fontObject,
    {
      id: 6,
      stream: {
        dict: {
          Type: "/XObject",
          Subtype: "/Form",
          FormType: 1,
          BBox: [0, 0, 612, 792],
          Matrix: [1, 0, 0, 1, 0, 0],
          Resources: {
            Font: { F2: { ref: [7, 0] } },
            XObject: { FmInner: { ref: [8, 0] } },
          },
        },
        data: "BT\n/F2 12 Tf\n72 600 Td\n(Middle Layer) Tj\nET\n" + "q\n1 0 0 1 0 0 cm\n/FmInner Do\nQ\n",
      },
    },
    {
      id: 7,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
      },
    },
    {
      id: 8,
      stream: {
        dict: {
          Type: "/XObject",
          Subtype: "/Form",
          FormType: 1,
          BBox: [0, 0, 612, 792],
          Matrix: [1, 0, 0, 1, 0, 0],
          Resources: { Font: { F3: { ref: [9, 0] } } },
        },
        data: "BT\n/F3 14 Tf\n72 500 Td\n(Nested Secret) Tj\nET\n",
      },
    },
    {
      id: 9,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Single-byte Type1 font declaring /Encoding /WinAnsiEncoding so that
// bytes like 0xC9, 0xE0, 0xB0, 0x92, 0x80 decode to É, à, °, ’, € instead
// of replacement characters. The content stream shows a string built
// directly from those WinAnsi byte values.
writeFixture("winansi-font.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // (Caff\xC9 50\xB0 \x80 l\x92anno) — WinAnsi encoding of "Caffé 50° € l’anno"
        data: "BT\n/F1 24 Tf\n72 700 Td\n(Caff\xC9 50\xB0 \x80 l\x92anno) Tj\nET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// --- PDF 1.5 xref stream + object stream fixture ---
// Builds a PDF where Catalog, Pages, Page, and Font dictionaries live inside
// an object stream (ObjStm). The content stream cannot be stored inside an
// ObjStm (streams inside ObjStm are disallowed by the spec), so it stays as a
// regular uncompressed indirect object. The cross-reference is emitted as an
// xref stream with `W [1 3 1]`.
function buildXrefObjectStreamPdf() {
  // Indirect object ids:
  //   1: content stream (uncompressed)
  //   2: ObjStm (uncompressed; Flate-compressed body)
  //   3: Catalog (compressed, ObjStm index 0)
  //   4: Pages   (compressed, ObjStm index 1)
  //   5: Page    (compressed, ObjStm index 2)
  //   6: Font    (compressed, ObjStm index 3)
  //   7: XRef stream (uncompressed)

  const catalogBody = "<< /Type /Catalog /Pages 4 0 R >>";
  const pagesBody = "<< /Type /Pages /Count 1 /Kids [5 0 R] >>";
  const pageBody =
    "<< /Type /Page /Parent 4 0 R /MediaBox [0 0 612 792] " +
    "/Resources << /Font << /F1 6 0 R >> >> /Contents 1 0 R >>";
  const fontBody = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

  const members = [
    { id: 3, body: catalogBody },
    { id: 4, body: pagesBody },
    { id: 5, body: pageBody },
    { id: 6, body: fontBody },
  ];

  // Build ObjStm header: pairs of "obj_num rel_offset" separated by spaces.
  let header = "";
  let runningOffset = 0;
  const relOffsets = [];
  for (const member of members) {
    relOffsets.push(runningOffset);
    header += `${member.id} ${runningOffset} `;
    runningOffset += Buffer.byteLength(member.body, "binary");
  }
  const firstOffset = Buffer.byteLength(header, "binary");
  const decompressed = Buffer.concat([
    Buffer.from(header, "binary"),
    Buffer.from(members.map((m) => m.body).join(""), "binary"),
  ]);
  const compressedObjStm = zlib.deflateSync(decompressed);

  // Content stream (uncompressed for simplicity).
  const contentData =
    "BT\n/F1 24 Tf\n72 700 Td\n(OBJSTM Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n";

  let body = "%PDF-1.5\n%\xFF\xFF\xFF\xFF\n";

  const obj1Offset = Buffer.byteLength(body, "binary");
  body +=
    `1 0 obj\n<< /Length ${Buffer.byteLength(contentData, "binary")} >>\nstream\n${contentData}endstream\nendobj\n`;

  const obj2Offset = Buffer.byteLength(body, "binary");
  const objstmDict =
    `<< /Type /ObjStm /N ${members.length} /First ${firstOffset} ` +
    `/Filter /FlateDecode /Length ${compressedObjStm.length} >>`;
  body += `2 0 obj\n${objstmDict}\nstream\n`;
  const preStreamBuf = Buffer.from(body, "binary");
  const afterStreamBuf = Buffer.from("\nendstream\nendobj\n", "binary");

  // Build xref stream body with W = [1 3 1]:
  //   type(1) | field2(3) | field3(1)
  // Entries for objects 0..7:
  //   0: free (type 0, next free = 0, gen 0xFFFF truncated to 0xFF)
  //   1: uncompressed → (1, obj1Offset, 0)
  //   2: uncompressed → (1, obj2Offset, 0)
  //   3..6: compressed in stream 2 at indices 0..3 → (2, 2, index)
  //   7: uncompressed → (1, obj7Offset, 0)
  const row = (t, a, b) => Buffer.from([t, (a >> 16) & 0xff, (a >> 8) & 0xff, a & 0xff, b & 0xff]);

  // We don't know obj7Offset until we've assembled everything up to it.
  // Compose in order: preamble + ObjStm body bytes + afterStream bytes, then obj7.
  const uptoAfterObjStm = Buffer.concat([
    preStreamBuf,
    compressedObjStm,
    afterStreamBuf,
  ]);
  const obj7Offset = uptoAfterObjStm.length;

  const xrefEntries = Buffer.concat([
    row(0, 0, 0),
    row(1, obj1Offset, 0),
    row(1, obj2Offset, 0),
    row(2, 2, 0),
    row(2, 2, 1),
    row(2, 2, 2),
    row(2, 2, 3),
    row(1, obj7Offset, 0),
  ]);

  const xrefStreamDict =
    `<< /Type /XRef /Size 8 /W [1 3 1] /Root 3 0 R /Length ${xrefEntries.length} >>`;
  const obj7 = Buffer.concat([
    Buffer.from(`7 0 obj\n${xrefStreamDict}\nstream\n`, "binary"),
    xrefEntries,
    Buffer.from("\nendstream\nendobj\n", "binary"),
  ]);

  const trailer = Buffer.from(`startxref\n${obj7Offset}\n%%EOF\n`, "binary");

  return Buffer.concat([uptoAfterObjStm, obj7, trailer]);
}

fs.writeFileSync(
  path.join(fixturesDir, "xref-object-stream.pdf"),
  buildXrefObjectStreamPdf(),
);

// xref-stream form WITHOUT object streams: every indirect object stays
// uncompressed but the cross-reference is encoded as a `/Type /XRef`
// stream rather than a classic xref table. Used by the writer round-trip
// test to confirm that input shape is mirrored on save even when no
// ObjStm packing is involved.
function buildXrefStreamNoObjstmPdf() {
  // Indirect object ids:
  //   1: Catalog
  //   2: Pages
  //   3: Page
  //   4: content stream
  //   5: Font
  //   6: XRef stream

  const catalogBody = "<< /Type /Catalog /Pages 2 0 R >>";
  const pagesBody = "<< /Type /Pages /Count 1 /Kids [3 0 R] >>";
  const pageBody =
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] " +
    "/Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>";
  const contentData =
    "BT\n/F1 24 Tf\n72 700 Td\n(Plain XRef Stream) Tj\nET\n";
  const fontBody = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

  let body = "%PDF-1.5\n%\xFF\xFF\xFF\xFF\n";

  const obj1Offset = Buffer.byteLength(body, "binary");
  body += `1 0 obj\n${catalogBody}\nendobj\n`;
  const obj2Offset = Buffer.byteLength(body, "binary");
  body += `2 0 obj\n${pagesBody}\nendobj\n`;
  const obj3Offset = Buffer.byteLength(body, "binary");
  body += `3 0 obj\n${pageBody}\nendobj\n`;
  const obj4Offset = Buffer.byteLength(body, "binary");
  body +=
    `4 0 obj\n<< /Length ${Buffer.byteLength(contentData, "binary")} >>\nstream\n${contentData}endstream\nendobj\n`;
  const obj5Offset = Buffer.byteLength(body, "binary");
  body += `5 0 obj\n${fontBody}\nendobj\n`;

  // Build xref stream entries with W = [1 3 1].
  // Object 0 is the head of the free list; objects 1..5 are uncompressed.
  const row = (t, a, b) =>
    Buffer.from([t, (a >> 16) & 0xff, (a >> 8) & 0xff, a & 0xff, b & 0xff]);
  const entries = Buffer.concat([
    row(0, 0, 0),
    row(1, obj1Offset, 0),
    row(1, obj2Offset, 0),
    row(1, obj3Offset, 0),
    row(1, obj4Offset, 0),
    row(1, obj5Offset, 0),
    row(1, 0, 0), // placeholder, replaced after we know obj6Offset
  ]);

  const obj6Offset = Buffer.byteLength(body, "binary");
  // Patch the entry for object 6 (the xref stream itself) with its own
  // offset now that we know it. Per ISO 32000-1, the xref stream's own
  // entry uses Type 1 with the stream's offset.
  const last = row(1, obj6Offset, 0);
  last.copy(entries, 6 * 5);

  const xrefStreamDict =
    `<< /Type /XRef /Size 7 /W [1 3 1] /Root 1 0 R /Length ${entries.length} >>`;
  const xrefStreamObj = Buffer.concat([
    Buffer.from(`6 0 obj\n${xrefStreamDict}\nstream\n`, "binary"),
    entries,
    Buffer.from("\nendstream\nendobj\n", "binary"),
  ]);

  const trailer = Buffer.from(`startxref\n${obj6Offset}\n%%EOF\n`, "binary");

  return Buffer.concat([Buffer.from(body, "binary"), xrefStreamObj, trailer]);
}

fs.writeFileSync(
  path.join(fixturesDir, "xref-stream-no-objstm.pdf"),
  buildXrefStreamNoObjstmPdf(),
);

// Nested cm operators: outer cm scales content space (like many real-world PDFs),
// inner cm inside q/Q scales back up. Tests correct CTM pre-multiplication order.
writeFixture("nested-cm.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      // Page is 612x792 but content space is 2x larger (1224x1584)
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        // Outer cm scales from 2x content space to page space (0.5 factor)
        // Inner cm inside q/Q scales back up by 2x
        // Net effect on text: coordinates stay within page bounds
        data:
          "0.5 0 0 0.5 0 0 cm\n" +
          "q\n" +
          "2 0 0 2 0 0 cm\n" +
          "BT\n/F1 24 Tf\n72 700 Td\n(Nested CM Secret) Tj\nET\n" +
          "Q\n" +
          "BT\n/F1 48 Tf\n144 1300 Td\n(Outer Text) Tj\nET\n",
      },
    },
    fontObject,
  ],
  trailer: { Root: { ref: [1, 0] } },
});

writeFixture("metadata-attachments.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] }, Names: { ref: [7, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 20 Tf\n72 700 Td\n(Metadata Secret) Tj\nET\n",
      },
    },
    fontObject,
    { id: 6, value: { Producer: "Fixture Generator", Title: "Metadata Fixture" } },
    {
      id: 7,
      value: {
        EmbeddedFiles: { ref: [8, 0] },
      },
    },
    {
      id: 8,
      value: {
        Names: ["note.txt", { ref: [9, 0] }],
      },
    },
    {
      id: 9,
      value: {
        Type: "/Filespec",
        F: "note.txt",
        EF: { F: { ref: [10, 0] } },
      },
    },
    {
      id: 10,
      stream: {
        dict: { Type: "/EmbeddedFile" },
        data: "top secret attachment\n",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] }, Info: { ref: [6, 0] } },
});

// Flowing prose whose line breaks carry every shape the search index has
// to join, plus the one shape it must leave alone. Reading down the page:
// `Over-` / `flow` is a word-internal hyphen split across a line break;
// `Cantabile -` / `Andante` is a dash that ends a line after a space, the
// shape a printed heading uses, where the dash is elided but the word
// break survives; `alpha - beta` is the same spaced dash in the middle of
// a line, which must never be elided; `so<AD>ft` hides a soft hyphen
// (U+00AD, byte 0xAD under WinAnsi) inside a word; and `Redac<AD>` /
// `tion` puts that soft hyphen at the end of a line.
//
// The surrounding paragraph is not filler. Extraction stays faithful to
// the printed page, so the joins live in the search index alone and ORP's
// extracted text keeps the three marks poppler drops during its own
// layout analysis. Enough graded text around them keeps every differential
// gate in band on this page (measured: A 0.982, C recall 0.969 / jaccard
// 0.922, D 1.005, G 1.023) instead of buying an oracle exemption.
//
// Every code is 600/1000 em wide, including the space and the soft
// hyphen, so this engine and pdftotext place the glyphs identically and
// grade one layout rather than two. Lines sit 30pt apart at 12pt, far
// wider than any line grouper tolerance.
writeFixture("hyphen-join.pdf", {
  objects: [
    { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data:
          "BT\n/F1 12 Tf\n" +
          [
            "This page exercises the joining rules of the search index Over-",
            "flow is one word split by a hyphen at the end of a printed line,",
            "and extraction keeps every character that the page really shows.",
            "A second pattern puts a spaced dash where a clause ends, as in",
            "the printed heading of a concert programme Cantabile -",
            "Andante mosso, whose second half opens the following row.",
            "The third case is a mid line pair alpha - beta which must never",
            "be glued together, because no break follows its dash.",
            "A so\xADft hyphen hides inside a word without any visible mark,",
            "yet it still divides two halves that belong to a single token.",
            "The last case splits Redac\xAD",
            "tion where such an invisible mark sits at the very end of a row.",
          ]
            .map((line, row) => `1 0 0 1 72 ${700 - row * 30} Tm\n(${line}) Tj\n`)
            .join("") +
          "ET\n",
      },
    },
    {
      id: 5,
      value: {
        Type: "/Font",
        Subtype: "/Type1",
        BaseFont: "/Helvetica",
        Encoding: "/WinAnsiEncoding",
        FirstChar: 32,
        LastChar: 173,
        Widths: Array.from({ length: 142 }, () => 600),
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// A CFF INDEX (CFF spec § 5): count, offSize, count+1 one-based offsets, data.
// Two-byte offsets are used unconditionally; every item here is far below
// 64 KiB, and a fixed width keeps the structure easy to read in a hex dump.
function cffIndex(items) {
  if (items.length === 0) return Buffer.from([0, 0]);
  const offSize = 2;
  const head = Buffer.alloc(3 + (items.length + 1) * offSize);
  head.writeUInt16BE(items.length, 0);
  head.writeUInt8(offSize, 2);
  let offset = 1;
  head.writeUInt16BE(offset, 3);
  items.forEach((item, index) => {
    offset += item.length;
    head.writeUInt16BE(offset, 3 + (index + 1) * offSize);
  });
  return Buffer.concat([head, ...items]);
}

// A DICT integer operand written in the fixed 5-byte 32-bit form (b0 = 29).
// The compact forms would be shorter, but a fixed width means back-patching
// the real offsets cannot change the DICT's length and shift them again.
function cffDictInt(value) {
  const out = Buffer.alloc(5);
  out.writeUInt8(29, 0);
  out.writeInt32BE(value, 1);
  return out;
}

function cffCard16(value) {
  const out = Buffer.alloc(2);
  out.writeUInt16BE(value, 0);
  return out;
}

// A minimal bare CFF: seven glyphs (.notdef plus six real ones), a format 0
// charset naming them through standard SIDs, and a format 0 built-in
// Encoding that assigns the six codes below. No outline is drawn — every
// charstring is a bare `endchar` — because the encoding table is the only
// thing under test.
function buildBuiltinEncodingCff({ truncate = false } = {}) {
  // Standard SIDs: A, B, agrave, adieresis, eacute, udieresis.
  const charsetSids = [34, 35, 203, 202, 207, 224];
  const codes = [0x41, 0x42, 0xe0, 0xe4, 0xe9, 0xfc];

  const charset = Buffer.concat([Buffer.from([0]), ...charsetSids.map(cffCard16)]);
  const encoding = Buffer.concat([Buffer.from([0, codes.length]), Buffer.from(codes)]);
  // Glyph 0 is .notdef; codes map to glyphs 1..6 in charset order.
  const charStrings = cffIndex(
    Array.from({ length: charsetSids.length + 1 }, () => Buffer.from([14])),
  );
  const privateDict = Buffer.concat([
    cffDictInt(500),
    Buffer.from([20]), // defaultWidthX
    cffDictInt(0),
    Buffer.from([21]), // nominalWidthX
  ]);

  const header = Buffer.from([1, 0, 4, 2]); // major, minor, hdrSize, offSize
  const nameIndex = cffIndex([Buffer.from("ORPBuiltinEnc", "ascii")]);
  const stringIndex = cffIndex([]); // only standard SIDs are used
  const globalSubrIndex = cffIndex([]);

  const topDict = (charsetOff, encodingOff, charStringsOff, privateOff) =>
    Buffer.concat([
      cffDictInt(charsetOff),
      Buffer.from([15]), // charset
      cffDictInt(encodingOff),
      Buffer.from([16]), // Encoding
      cffDictInt(charStringsOff),
      Buffer.from([17]), // CharStrings
      cffDictInt(privateDict.length),
      cffDictInt(privateOff),
      Buffer.from([18]), // Private
    ]);

  const placeholder = cffIndex([topDict(0, 0, 0, 0)]);
  const prefix =
    header.length +
    nameIndex.length +
    placeholder.length +
    stringIndex.length +
    globalSubrIndex.length;
  const charsetOff = prefix;
  const encodingOff = charsetOff + charset.length;
  const charStringsOff = encodingOff + encoding.length;
  const privateOff = charStringsOff + charStrings.length;
  const topDictIndex = cffIndex([topDict(charsetOff, encodingOff, charStringsOff, privateOff)]);
  if (topDictIndex.length !== placeholder.length) {
    throw new Error("top DICT length drifted; offsets would be stale");
  }

  const indexes = Buffer.concat([
    header,
    nameIndex,
    topDictIndex,
    stringIndex,
    globalSubrIndex,
  ]);
  // Truncated: the four top-level INDEXes survive, so the Top DICT still
  // parses and still names its tables, but every offset it publishes now
  // points past the end of the buffer. A reader that trusts those offsets
  // without bounds-checking them reads out of range.
  if (truncate) return indexes;

  return Buffer.concat([indexes, charset, encoding, charStrings, privateDict]);
}

// The three fixtures below share one page, one font dictionary shape and one
// embedded font program, and differ only in what the dictionary says about
// that program. Together they pin the whole gating rule for built-in
// encodings: consulted when the dictionary names no base encoding, ignored
// when it names one, and degrading to U+FFFD rather than to an error when
// the program cannot be read.
function builtinEncodingDocument({ encoding, program }) {
  return {
    objects: [
      { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
      { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
      basePageObjects({
        pageId: 3,
        pagesId: 2,
        contentId: 4,
        resources: { Font: { F1: { ref: [5, 0] } } },
      }),
      {
        id: 4,
        stream: {
          dict: {},
          data: "BT\n/F1 24 Tf\n72 700 Td\n(A\\340\\344\\351\\374B) Tj\nET\n",
        },
      },
      {
        id: 5,
        value: {
          Type: "/Font",
          Subtype: "/Type1",
          BaseFont: "/ORPBuiltinEnc",
          ...(encoding ? { Encoding: encoding } : {}),
          FirstChar: 0,
          LastChar: 255,
          Widths: Array.from({ length: 256 }, () => 500),
          FontDescriptor: { ref: [6, 0] },
        },
      },
      {
        id: 6,
        value: {
          Type: "/FontDescriptor",
          FontName: "/ORPBuiltinEnc",
          Flags: 4, // Symbolic: the font program's own encoding governs
          FontBBox: [0, -200, 600, 800],
          ItalicAngle: 0,
          Ascent: 800,
          Descent: -200,
          CapHeight: 700,
          StemV: 80,
          FontFile3: { ref: [7, 0] },
        },
      },
      {
        id: 7,
        stream: {
          dict: { Subtype: "/Type1C" },
          data: program.toString("binary"),
        },
      },
    ],
    trailer: { Root: { ref: [1, 0] } },
  };
}

// Built-in CFF encoding fixture: a simple Type1 font whose dictionary has
// NO /Encoding entry and no /ToUnicode, so PDF 32000-1 § 9.6.6.2 makes the
// embedded font program's own encoding the base encoding. The program is a
// bare CFF (/FontFile3 with /Subtype /Type1C) whose built-in Encoding maps
// 0xE0/0xE4/0xE9/0xFC to agrave/adieresis/eacute/udieresis, plus two ASCII
// codes as a control. Without reading that table every high byte decodes to
// U+FFFD, which is the shape of the only encoding hole the local corpus had.
writeFixture(
  "cff-builtin-encoding.pdf",
  builtinEncodingDocument({ program: buildBuiltinEncodingCff() }),
);

// Precedence guard for the same program: the dictionary now names
// /MacRomanEncoding, so the built-in encoding must NOT be consulted at all.
// The six codes decode through Mac Roman (0xE0 = U+2021, 0xE4 = U+2030,
// 0xE9 = U+00C8, 0xFC = U+00B8), which is a completely different string from
// the built-in reading. If the built-in layer ever wins over an explicitly
// named base encoding, this fixture is what notices.
writeFixture(
  "cff-explicit-encoding-wins.pdf",
  builtinEncodingDocument({
    encoding: "/MacRomanEncoding",
    program: buildBuiltinEncodingCff(),
  }),
);

// Malformed-program guard: same dictionary as cff-builtin-encoding.pdf, but
// the /FontFile3 stream is cut off after the top-level INDEXes, so every
// table offset in its Top DICT points past the end of the buffer. Extraction
// must degrade to the identity path and its honest U+FFFD marker rather than
// erroring the page or reading out of bounds. The replacement characters in
// this fixture's text are the expected result, not a defect.
writeFixture(
  "cff-truncated-program.pdf",
  builtinEncodingDocument({ program: buildBuiltinEncodingCff({ truncate: true }) }),
);

// --- Signature-shaped fixtures ---
//
// None of the three carries cryptography. In a real document a signature
// dictionary's /Contents holds a PKCS#7 blob and /ByteRange gives the two
// spans of the file it covers; here /Contents is 128 hex digits of a
// repeated AB pattern and /ByteRange is a fixed quadruple that no offset in
// the file backs. That is deliberate and sufficient: the engine reads the
// structure (which fields exist, whether a field carries /V, what the
// catalog's /Perms names) and never the bytes, so a synthetic placeholder
// is an honest stand-in and a real signature would only make the fixtures
// harder to read. Nothing here verifies, and nothing is meant to.
const signaturePlaceholderContents = { raw: `<${"AB".repeat(64)}>` };

function signatureDictionary(extra = {}) {
  return {
    Type: "/Sig",
    Filter: "/Adobe.PPKLite",
    SubFilter: "/adbe.pkcs7.detached",
    ByteRange: [0, 1234, 5678, 910],
    Contents: signaturePlaceholderContents,
    ...extra,
  };
}

// An approval signature in its most common shape: one AcroForm field whose
// widget annotation is merged into the field dictionary itself, /SigFlags 3
// (SignaturesExist | AppendOnly), and a /V pointing at the signature
// dictionary. The page carries ordinary text well below the widget, so a
// redaction test has something to target that the signature does not cover.
// The widget also carries the /AP /N appearance stream a viewer actually
// draws over its /Rect: stripping a signature has to remove the appearance
// too, and without one in the corpus that clause has nothing to bite on.
//
// The appearance draws a stamp outline rather than the signer's name, and
// carries the name as a string in its /PieceInfo instead (PDF 32000-1
// § 14.5, the standard slot for application-private data on a form). That
// is not squeamishness about glyphs: pdftotext renders widget appearance
// streams and this engine extracts page content only, so drawn appearance
// text is text the oracle reads and ORP never will, and five differential
// gates go out of band on this page (measured: gate C recall 0.5000,
// gate G 0.6667, gate F-multi 0.4000). Silencing five gates on the fixture
// later redaction tests target most, to carry a string, is a bad trade.
// The marker's job is to be bytes that live only in object 8, so a strip
// that leaves the appearance behind is caught, and a /PieceInfo string
// does that exactly as well as a Tj would.
writeFixture("signed-approval.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        AcroForm: { Fields: [{ ref: [6, 0] }], SigFlags: 3 },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
      extraPage: { Annots: [{ ref: [6, 0] }] },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 600 Td\n(Signed Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/Annot",
        Subtype: "/Widget",
        FT: "/Sig",
        T: "Signature1",
        V: { ref: [7, 0] },
        Rect: [100, 700, 300, 740],
        P: { ref: [3, 0] },
        F: 4,
        AP: { N: { ref: [8, 0] } },
      },
    },
    {
      id: 7,
      value: signatureDictionary({
        Name: "Test Signer",
        M: "D:20260804120000Z",
        Reason: "Approval",
        Location: "Synthetic Corpus",
      }),
    },
    {
      id: 8,
      stream: {
        dict: {
          Type: "/XObject",
          Subtype: "/Form",
          BBox: [0, 0, 200, 40],
          LastModified: "D:20260804120000Z",
          PieceInfo: {
            ORPFixture: {
              LastModified: "D:20260804120000Z",
              Private: "Signed by Test Signer",
            },
          },
        },
        data: "q\n0.6 w\n4 4 192 32 re\nS\n4 4 m\n196 36 l\nS\nQ\n",
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// A signature field that has never been signed: /FT /Sig with no /V, and
// /SigFlags 1 (SignaturesExist without AppendOnly). Nothing in this file is
// protected, so it is the control against which a refusal keyed on "the
// document has a signature field" reads as too broad.
writeFixture("unsigned-sig-field.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        AcroForm: { Fields: [{ ref: [6, 0] }], SigFlags: 1 },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
      extraPage: { Annots: [{ ref: [6, 0] }] },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 600 Td\n(Unsigned Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: {
        Type: "/Annot",
        Subtype: "/Widget",
        FT: "/Sig",
        T: "Signature1",
        Rect: [100, 700, 300, 740],
        P: { ref: [3, 0] },
        F: 4,
      },
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Usage rights (UR3): the signature hangs off the catalog's /Perms and
// there is no AcroForm and no signature field anywhere. A scan that only
// walks /AcroForm /Fields sees an unsigned document here, which is what
// makes this the third fixture rather than a variant of the first. The
// signature carries the /Reference with /TransformMethod /UR3 that a real
// Reader-enabled document hangs off it, so a classifier that reads the
// transform method rather than the /Perms key has something to read.
writeFixture("usage-rights-ur3.pdf", {
  objects: [
    {
      id: 1,
      value: {
        Type: "/Catalog",
        Pages: { ref: [2, 0] },
        Perms: { UR3: { ref: [6, 0] } },
      },
    },
    { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } },
    basePageObjects({
      pageId: 3,
      pagesId: 2,
      contentId: 4,
      resources: { Font: { F1: { ref: [5, 0] } } },
    }),
    {
      id: 4,
      stream: {
        dict: {},
        data: "BT\n/F1 24 Tf\n72 600 Td\n(Usage Rights Secret) Tj\n0 -32 Td\n(Beta Gamma) Tj\nET\n",
      },
    },
    fontObject,
    {
      id: 6,
      value: signatureDictionary({
        Reference: [
          {
            Type: "/SigRef",
            TransformMethod: "/UR3",
            TransformParams: {
              Type: "/TransformParams",
              V: "/2.2",
              Document: ["/FullSave"],
            },
          },
        ],
        Name: "Test Signer",
        M: "D:20260804120000Z",
        Reason: "Usage Rights",
      }),
    },
  ],
  trailer: { Root: { ref: [1, 0] } },
});

// Everything above predates the per-area specs. New fixtures go into
// tests/fixtures/specs/<area>.mjs, whose default export receives the shared
// builders, so that areas can add fixtures without editing one file.
const specsDir = path.join(fixturesDir, "specs");
for (const file of fs.readdirSync(specsDir).sort()) {
  if (!file.endsWith(".mjs")) continue;
  const spec = await import(pathToFileURL(path.join(specsDir, file)));
  spec.default({ writeFixture, basePageObjects, fontObject, pdfString });
}
