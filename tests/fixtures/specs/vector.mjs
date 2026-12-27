// Fixtures: paths, fills, strokes and clips under a target.
//
// Every page is 400 x 300 and shows Helvetica at 12 points with explicit
// widths. Unless a comment says otherwise the word to redact is "Rossi",
// which is 0.722 + 0.556 + 2 * 0.5 + 0.222 = 2.5 em, so 30 points, wide.
const HELVETICA_WIDTHS = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const ref = (id) => ({ ref: [id, 0] });
const text = (x, y, words) => `BT /F1 12 Tf ${x} ${y} Td (${words}) Tj ET`;

// The letters L, O and D as outlines, 30 points high from the baseline up.
// O and D have a counter that runs the other way round.
const letters = (x, y) => {
  const at = (...points) => points.map((n, i) => n + (i % 2 ? y : x)).join(" ");
  return [
    `${at(0, 0)} m ${at(16, 0)} l ${at(16, 4)} l ${at(4, 4)} l ${at(4, 30)} l ${at(0, 30)} l h`,
    `${at(33, 0)} m ${at(41, 0, 46, 7, 46, 15)} c ${at(46, 23, 41, 30, 33, 30)} c`,
    `${at(25, 30, 20, 23, 20, 15)} c ${at(20, 7, 25, 0, 33, 0)} c h`,
    `${at(33, 4)} m ${at(27, 4, 24, 9, 24, 15)} c ${at(24, 21, 27, 26, 33, 26)} c`,
    `${at(39, 26, 42, 21, 42, 15)} c ${at(42, 9, 39, 4, 33, 4)} c h`,
    `${at(50, 0)} m ${at(68, 0, 72, 8, 72, 15)} c ${at(72, 22, 68, 30, 50, 30)} c h`,
    `${at(54, 4)} m ${at(54, 26)} l ${at(65, 26, 68, 20, 68, 15)} c ${at(68, 10, 65, 4, 54, 4)} c h`,
  ].join("\n");
};

export default function ({ writeFixture }) {
  function page(name, lines, resources = {}, others = []) {
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2) } },
        { id: 2, value: { Type: "/Pages", Count: 1, Kids: [ref(3)] } },
        {
          id: 3,
          value: {
            Type: "/Page",
            Parent: ref(2),
            MediaBox: [0, 0, 400, 300],
            Resources: { Font: { F1: ref(5) }, ...resources },
            Contents: ref(4),
          },
        },
        { id: 4, stream: { dict: {}, data: `${lines.join("\n")}\n` } },
        {
          id: 5,
          value: {
            Type: "/Font",
            Subtype: "/Type1",
            BaseFont: "/Helvetica",
            Encoding: "/WinAnsiEncoding",
            FirstChar: 32,
            LastChar: 126,
            Widths: HELVETICA_WIDTHS,
          },
        },
        ...others,
      ],
      trailer: { Root: ref(1) },
    });
  }

  // Three cells of a table header in one fill, with white text: without the
  // background of its cell a word cannot be seen.
  page("vector-header-cells.pdf", [
    "0.1 0.2 0.4 rg",
    "30 200 100 24 re 130 200 100 24 re 230 200 140 24 re f",
    `1 g ${text(40, 207, "Mario")} ${text(140, 207, "Rossi")} ${text(240, 207, "Friend")}`,
    `0 g ${text(40, 180, "Paid in March")}`,
  ]);

  // The rules of a table in one stroke, and its frame.
  page("vector-table-grid.pdf", [
    "0.5 w 40 90 m 360 90 l 40 110 m 360 110 l 40 130 m 360 130 l 200 90 m 200 130 l S",
    "2 w 36 86 328 48 re S",
    `${text(60, 96, "Rossi")} ${text(210, 96, "Milan")} ${text(60, 116, "Lodi")}`,
  ]);

  // A panel with round corners behind white text.
  page("vector-rounded-panel.pdf", [
    "0.4 0.1 0.1 rg",
    "42 180 m 358 180 l 364.627 180 370 185.373 370 192 c",
    "370 228 l 370 234.627 364.627 240 358 240 c",
    "42 240 l 35.373 240 30 234.627 30 228 c",
    "30 192 l 30 185.373 35.373 180 42 180 c h f",
    `1 g ${text(50, 206, "Mario")} ${text(100, 206, "Rossi")} ${text(150, 206, "balance")}`,
  ]);

  // An opaque cover that begins 4 points into the word to redact and hides
  // the one after it.
  page("vector-opaque-cover.pdf", [
    `${text(60, 96, "Rossi")} ${text(120, 96, "Hidden")} ${text(60, 60, "Paid in March")}`,
    "0.2 g 86 88 110 24 re f",
  ]);

  // Lines whose width comes from the matrix and from /LW: 20 points around
  // y 114, and 12 points around y 214.
  page(
    "vector-scaled-stroke.pdf",
    [
      `${text(40, 100, "Holder Mario Rossi and friends")} ${text(40, 200, "Order Rossi today")}`,
      "0.7 G q 20 0 0 20 0 0 cm 1 w 2 5.7 m 15 5.7 l S Q",
      "q /Wide gs 40 214 m 300 214 l S Q",
    ],
    { ExtGState: { Wide: { Type: "/ExtGState", LW: 12 } } },
  );

  // Dashes that have to stay in step on both sides of a cut. They begin and
  // end between pixels, where rounding cannot move them by a whole one.
  page("vector-dashed-rule.pdf", [
    `${text(60, 96, "Rossi")} ${text(160, 96, "Milan")}`,
    "[7 3] 2 d 1 w 40.3 100 m 360 100 l S",
  ]);

  // The word LOD drawn as one path, then as the outline of a clip that a
  // rectangle shows through, and a line of text that stays.
  page("vector-outlined-text.pdf", [
    `0.2 0.2 0.6 rg ${letters(60, 200)} f`,
    `q ${letters(60, 120)} W n 0.6 0.2 0.2 rg 50 110 100 50 re f Q`,
    `0 g ${text(60, 60, "Paid in March")}`,
  ]);

  // Lines of width 0, the thinnest a device can draw (ISO 32000-1 8.4.3.2),
  // through the word. The matrix moves them to where sums are rounded.
  page("vector-hairline.pdf", [
    text(60, 146, "Rossi"),
    "q 1 0 0 1 200.3 150.7 cm 0 w",
    "-170 -5.2 m 120 4.16 l -170 -2.13 m 120 -2.13 l S Q",
    text(60, 60, "Paid in March"),
  ]);

  // LOD as holes in a panel with round corners, all in one path.
  page("vector-knocked-out.pdf", [
    "0.2 0.2 0.6 rg",
    "50 190 m 340 190 l 345.523 190 350 194.477 350 200 c",
    "350 230 l 350 235.523 345.523 240 340 240 c",
    "50 240 l 44.477 240 40 235.523 40 230 c",
    "40 200 l 40 194.477 44.477 190 50 190 c h",
    `${letters(60, 200)} f*`,
    `0 g ${text(60, 60, "Paid in March")}`,
  ]);

  // A column of names on a background drawn as one line 200 points wide.
  page("vector-thick-line.pdf", [
    "0.9 G 200 w 40 150 m 360 150 l S",
    ...Array.from({ length: 13 }, (_, row) => text(60, 60 + 14 * row, "Rossi")),
    text(200, 60, "Paid in March"),
  ]);

  // A Form, and one inside it, stroke lines whose width of 20 points only the
  // page sets. A Form starts with the graphics state at its `Do`.
  const form = (id, data, resources = {}) => ({
    id,
    stream: {
      dict: {
        Type: "/XObject",
        Subtype: "/Form",
        BBox: [0, 0, 400, 300],
        Resources: resources,
      },
      data,
    },
  });
  page(
    "vector-form-line-width.pdf",
    ["0.7 G 20 w /Fm Do", text(60, 106, "Rossi"), text(200, 206, "Milan")],
    { XObject: { Fm: ref(6) } },
    [
      form(6, "50 100 m 350 100 l S /In Do", { XObject: { In: ref(7) } }),
      form(7, "50 200 m 350 200 l S"),
    ],
  );
}
