// Fixtures: finding the text a reader sees.
//
// Every page is 400 x 300. The Latin font is Helvetica with its AFM widths
// written out, so a test can work out where a glyph has to be, and with a few
// glyphs that only /Differences reaches.

// Helvetica AFM advances of codes 32 to 126.
const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const width = (character) => HELVETICA[character.charCodeAt(0) - 32];

const ref = (id) => ({ ref: [id, 0] });

// Codes 1 to 8, with their AFM advances.
const EXTRA = [
  ["/fi", 500],
  ["/fl", 500],
  ["/acute", 333],
  ["/dieresis", 333],
  ["/quoteright", 222],
  ["/endash", 556],
  ["/uni00E9", 556],
  ["/dotlessi", 278],
];

const helvetica = {
  id: 5,
  value: {
    Type: "/Font",
    Subtype: "/Type1",
    BaseFont: "/Helvetica",
    Encoding: {
      Type: "/Encoding",
      BaseEncoding: "/WinAnsiEncoding",
      Differences: [1, ...EXTRA.map(([name]) => name), 11, "/nonesuch"],
    },
    FirstChar: 0,
    LastChar: 126,
    Widths: [0, ...EXTRA.map(([, advance]) => advance), ...Array(23).fill(0), ...HELVETICA],
  },
};

export default function ({ writeFixture }) {
  const page = (name, content, fonts = {}, objects = []) =>
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2) } },
        { id: 2, value: { Type: "/Pages", Kids: [ref(3)], Count: 1 } },
        {
          id: 3,
          value: {
            Type: "/Page",
            Parent: ref(2),
            MediaBox: [0, 0, 400, 300],
            Contents: ref(4),
            Resources: { Font: { F1: ref(5), ...fonts } },
          },
        },
        { id: 4, stream: { dict: {}, data: `BT\n${content.join("\n")}\nET\n` } },
        helvetica,
        ...objects,
      ],
      trailer: { Root: ref(1) },
    });

  page("slanted-font-matrix.pdf", [
    "/F1 14 Tf",
    "1 0 0.4 1 40 240 Tm (Pay Nora Quist today) Tj",
    // The words are apart by a gap, which the slant must not hide.
    "1 0 0.4 1 40 200 Tm [(Linus) -278 (Vale)] TJ",
  ]);
}
