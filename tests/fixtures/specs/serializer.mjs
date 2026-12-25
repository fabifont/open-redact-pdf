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
}
