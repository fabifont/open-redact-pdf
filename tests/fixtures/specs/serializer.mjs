// Fixtures: names and strings as the writer spells them.
//
// - escaped-names.pdf: names that need a #xx escape (ISO 32000-1 7.3.5), as
//   resource keys, as dictionary keys nobody resolves and as values. Every
//   key below is written verbatim, so it is spelled as in the file. All text
//   is 24 pt with 600-unit advances, 14.4 pt per character.
//   - Page 1 reads "Secret Alpha" at (72, 600), font "F 1", and
//     "Form Delta" at (72, 500) through the Form "X/#1".
//   - Page 2 reads "Quiet Beta" at (72, 600) and "Loud Gamma" at (72, 560).
//     Its two font names differ in one byte that is not valid UTF-8, and the
//     fonts differ, so a reader that folds such bytes together loses one.
//   - /RoleMap has the shape LibreOffice writes ("Text body"), plus a key for
//     each kind of byte that needs an escape.
// - sparse-object-numbers.pdf: "Secret Alpha" at (72, 600), and the content
//   stream is object 3,000,000. A cross-reference table with a row for every
//   number takes 60 MB. Below 3,355,443, where Ghostscript stops reading.
// - linearized.pdf: "Secret Alpha" at (72, 600) in a file with a linearization
//   dictionary and a hint stream (Annex F). /L is the length before an update
//   that never happened to this file, so readers ignore the hints, which are
//   placeholder text; /H is the true place of the stream.
import fs from "node:fs";
import path from "node:path";

const widths = Array(95).fill(600);

function font(id, baseFont) {
  return {
    id,
    value: {
      Type: "/Font",
      Subtype: "/Type1",
      BaseFont: baseFont,
      Encoding: "/WinAnsiEncoding",
      FirstChar: 32,
      LastChar: 126,
      Widths: widths,
    },
  };
}

export default function ({ writeFixture, basePageObjects }) {
  writeFixture("escaped-names.pdf", {
    objects: [
      {
        id: 1,
        value: {
          Type: "/Catalog",
          Pages: { ref: [2, 0] },
          StructTreeRoot: { ref: [10, 0] },
        },
      },
      { id: 2, value: { Type: "/Pages", Count: 2, Kids: [{ ref: [3, 0] }, { ref: [4, 0] }] } },
      basePageObjects({
        pageId: 3,
        pagesId: 2,
        contentId: 5,
        resources: {
          Font: { "F#201": { ref: [7, 0] } },
          XObject: { "X#2F#231": { ref: [9, 0] } },
        },
      }),
      basePageObjects({
        pageId: 4,
        pagesId: 2,
        contentId: 6,
        resources: { Font: { "T#E8": { ref: [7, 0] }, "T#E9": { ref: [8, 0] } } },
      }),
      {
        id: 5,
        stream: {
          dict: {},
          data: "BT\n/F#201 24 Tf\n72 600 Td\n(Secret Alpha) Tj\nET\nq\n/X#2F#231 Do\nQ\n",
        },
      },
      {
        id: 6,
        stream: {
          dict: {},
          data: "BT\n/T#E8 24 Tf\n72 600 Td\n(Quiet Beta) Tj\n/T#E9 24 Tf\n0 -40 Td\n(Loud Gamma) Tj\nET\n",
        },
      },
      font(7, "/Helvetica"),
      font(8, "/Courier"),
      {
        id: 9,
        stream: {
          dict: {
            Type: "/XObject",
            Subtype: "/Form",
            BBox: [0, 0, 612, 792],
            Resources: { Font: { "F#28x#29": { ref: [7, 0] } } },
          },
          data: "BT\n/F#28x#29 24 Tf\n72 500 Td\n(Form Delta) Tj\nET\n",
        },
      },
      {
        id: 10,
        value: {
          Type: "/StructTreeRoot",
          RoleMap: {
            "Text#20body": "/P",
            "Heading#231": "/H1",
            "a#2Fb": "/Span",
            "tab#09": "/Span",
            "100#25": "/Span",
            "caf#C3#A9": "/Span",
            "caf#E9": "/Span",
            "caf#E8": "/Text#20body",
          },
        },
      },
    ],
    trailer: { Root: { ref: [1, 0] } },
  });

  const catalog = { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } };
  const pages = { id: 2, value: { Type: "/Pages", Count: 1, Kids: [{ ref: [3, 0] }] } };
  const page = (contentId) =>
    basePageObjects({ pageId: 3, pagesId: 2, contentId, resources: { Font: { F1: { ref: [5, 0] } } } });
  const text = "BT\n/F1 24 Tf\n72 600 Td\n(Secret Alpha) Tj\nET\n";

  writeSparse("sparse-object-numbers.pdf", [
    [1, "<< /Type /Catalog /Pages 2 0 R >>"],
    [2, "<< /Type /Pages /Count 1 /Kids [3 0 R] >>"],
    [
      3,
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 3000000 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    ],
    [
      5,
      `<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 126 /Widths [${widths.join(" ")}] >>`,
    ],
    [3000000, `<< /Length ${text.length} >>\nstream\n${text}endstream`],
  ]);

  // The hint stream follows the 15 bytes of the header and object 7.
  const parameters = (offset) =>
    `<< /Linearized 1 /L 90000 /H [ ${String(offset).padStart(5, "0")} 00100 ] /O 3 /E 01500 /N 1 /T 89000 >>`;
  const hintOffset = 15 + `7 0 obj\n${parameters(0)}\nendobj\n`.length;
  writeFixture("linearized.pdf", {
    objects: [
      { id: 7, value: { raw: parameters(hintOffset) } },
      { id: 8, stream: { dict: { S: 20 }, data: "placeholder hint tables\n" } },
      catalog,
      pages,
      page(4),
      { id: 4, stream: { dict: {}, data: text } },
      font(5, "/Helvetica"),
    ],
    trailer: { Root: { ref: [1, 0] } },
  });
}

// A file with one cross-reference subsection for each object, which the shared
// builder cannot write.
function writeSparse(name, objects) {
  let body = "%PDF-1.4\n%\xFF\xFF\xFF\xFF\n";
  let rows = "0 1\n0000000000 65535 f \n";
  for (const [id, value] of objects) {
    rows += `${id} 1\n${String(body.length).padStart(10, "0")} 00000 n \n`;
    body += `${id} 0 obj\n${value}\nendobj\n`;
  }
  const start = body.length;
  const size = Math.max(...objects.map(([id]) => id)) + 1;
  body += `xref\n${rows}trailer\n<< /Size ${size} /Root 1 0 R >>\nstartxref\n${start}\n%%EOF\n`;
  fs.writeFileSync(path.resolve("tests/fixtures", name), body, "binary");
}
