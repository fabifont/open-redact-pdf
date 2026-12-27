// Fixtures: page boxes, rotation, user units and target geometry.
//
// Every page is drawn in the same 400 x 300 user space, so a test works a
// position out once and maps it through the page entries under test:
//
//   text   "Pay Mario Rossi 4711 today", Helvetica 14, baseline (40, 200);
//          "Rossi" advances from x 106.906 to x 141.906
//   text   "Other line stays here", Helvetica 12, baseline (30, 40)
//   image  2 x 2 gray samples (10, 60 over 110, 160) on x 200-240, y 100-140
//   path   a filled square on x 300-320, y 100-120
//   note   a /Square annotation (its /Contents is not drawn) on x 300-380, y 220-240
const HELVETICA_WIDTHS = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const PAGE_CONTENT = [
  "BT /F1 14 Tf 40 200 Td (Pay Mario Rossi 4711 today) Tj ET",
  "BT /F1 12 Tf 30 40 Td (Other line stays here) Tj ET",
  "q 40 0 0 40 200 100 cm /Im Do Q",
  "300 100 20 20 re f",
  "",
].join("\n");

const NOTE = {
  Type: "/Annot",
  Subtype: "/Square",
  Rect: [300, 220, 380, 240],
  Contents: "Counter note",
};

const ref = (id) => ({ ref: [id, 0] });

export default function ({ writeFixture }) {
  function page(name, { page = {}, pages = {}, contents = [PAGE_CONTENT], extra = [] } = {}) {
    const contentRefs = contents.map((_, index) => ref(20 + index));
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2) } },
        { id: 2, value: { Type: "/Pages", Count: 1, Kids: [ref(3)], ...pages } },
        {
          id: 3,
          value: {
            Type: "/Page",
            Parent: ref(2),
            MediaBox: [0, 0, 400, 300],
            Resources: { Font: { F1: ref(5) }, XObject: { Im: ref(6) } },
            Contents: contentRefs.length === 1 ? contentRefs[0] : contentRefs,
            Annots: [ref(7)],
            ...page,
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
            Widths: HELVETICA_WIDTHS,
          },
        },
        {
          id: 6,
          stream: {
            dict: {
              Type: "/XObject",
              Subtype: "/Image",
              Width: 2,
              Height: 2,
              BitsPerComponent: 8,
              ColorSpace: "/DeviceGray",
            },
            data: String.fromCharCode(10, 60, 110, 160),
          },
        },
        { id: 7, value: NOTE },
        ...extra,
        ...contents.map((data, index) => ({ id: 20 + index, stream: { dict: {}, data } })),
      ],
      trailer: { Root: ref(1) },
    });
  }

  const CropBox = [20, 30, 380, 260];

  page("page-rotate-90.pdf", { page: { Rotate: 90 } });
  page("page-rotate-180.pdf", { page: { Rotate: 180 } });
  page("page-rotate-270.pdf", { page: { Rotate: 270 } });
  page("page-rotate-inherited.pdf", { pages: { Rotate: -90 } });
  page("page-rotate-crop.pdf", { page: { Rotate: 90, CropBox } });
  page("crop-inherited.pdf", { pages: { CropBox } });
  page("crop-larger-than-media.pdf", { page: { CropBox: [-50, -40, 450, 340] } });
  page("crop-partly-outside-media.pdf", { page: { CropBox: [20, 100, 600, 500] } });
  // Nothing of the crop box is on the page: pdf.js displays the media box.
  page("crop-disjoint.pdf", { page: { CropBox: [500, 400, 600, 500] } });
  page("user-unit.pdf", { page: { UserUnit: 2 } });
  page("user-unit-third.pdf", { page: { UserUnit: 3 } });
  page("user-unit-stroke.pdf", {
    page: { UserUnit: 2 },
    contents: [`${PAGE_CONTENT}20 w 50 250 m 350 250 l S\n`],
  });
  page("user-unit-rotate-crop.pdf", { page: { UserUnit: 2, Rotate: 90, CropBox } });

  // A second "Rossi" lies below the crop box, followed by text no target
  // names.
  page("text-outside-crop.pdf", {
    page: { CropBox },
    contents: [`${PAGE_CONTENT}BT /F1 12 Tf 30 10 Td (Rossi hidden margin) Tj ET\n`],
  });

  page("annots-indirect.pdf", {
    page: { Annots: ref(8) },
    extra: [{ id: 8, value: [ref(7)] }],
  });
  page("annots-direct.pdf", {
    page: { Annots: [null, { ...NOTE, Rect: [30, 270, 110, 290], Contents: "Second note" }, ref(7)] },
  });
  // Object 9 is null and there is no object 10.
  page("annots-empty-entries.pdf", {
    page: { Annots: ref(8) },
    extra: [
      { id: 8, value: [ref(9), ref(10), null, 5, ref(7)] },
      { id: 9, value: null },
    ],
  });
  page("contents-indirect-array.pdf", {
    page: { Contents: ref(9) },
    contents: PAGE_CONTENT.trimEnd().split("\n").map((line) => `${line}\n`),
    extra: [{ id: 9, value: [ref(20), ref(21), ref(22), ref(23)] }],
  });

  // Three lines 18 pt apart on a baseline of 45 degrees through (150, 40).
  // Upright boxes around their glyphs overlap; the glyphs do not.
  page("slanted-lines.pdf", {
    contents: [
      [
        "q 0.70710678 0.70710678 -0.70710678 0.70710678 150 40 cm",
        "BT /F1 14 Tf (Pay Mario Rossi 4711 today) Tj",
        "0 18 Td (UPPER LINE WITH TEXT) Tj",
        "0 -36 Td (LOWER LINE WITH TEXT) Tj ET Q",
        "",
      ].join("\n"),
    ],
  });

  // Lines of 10 pt text 11 pt apart, tight enough for a box with a small
  // margin to graze both neighbours.
  page("tight-leading.pdf", {
    contents: [
      [
        "BT /F1 10 Tf 40 211 Td (Ann Verdi 3805 sent) Tj",
        "0 -11 Td (Pay Mario Rossi 4711 today) Tj",
        "0 -11 Td (Lou Bianchi 9264 due) Tj ET",
        "",
      ].join("\n"),
    ],
  });

  // Signs whose ink is a sliver of the line's height, on rows 11 pt apart,
  // on a turned and on a slanted line. Nothing else in the file is spelled with them.
  //   "_"  baseline (40, 200), between two rows
  //   ","  baseline (300, 60), running up the page
  //   "*"  baseline (60, 60), slanted by 0.3
  page("small-signs.pdf", {
    contents: [
      [
        "BT /F1 10 Tf 40 211 Td (Quay pages Ajax) Tj ET",
        "BT /F1 10 Tf 40 200 Td (Ada_Nolan 4711 due) Tj ET",
        "BT /F1 10 Tf 40 189 Td (LOWER ROW BELOW) Tj ET",
        "BT /F1 10 Tf 0 1 -1 0 300 60 Tm (Zoe,Kant) Tj ET",
        "BT /F1 10 Tf 1 0 0.3 1 60 60 Tm (Kim*Lund) Tj ET",
        "",
      ].join("\n"),
    ],
  });

  // Every sign of ASCII that is no letter or digit, 20 pt, alone in a cell:
  // eight to a row from (30, 60), 45 pt apart, rows 60 pt apart.
  const SIGNS = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";
  page("all-signs.pdf", {
    contents: [
      `${[...SIGNS]
        .map((sign, index) => {
          const [x, y] = [30 + 45 * (index % 8), 60 + 60 * Math.floor(index / 8)];
          const code = sign.charCodeAt(0).toString(16);
          return `BT /F1 20 Tf ${x} ${y} Td <${code}> Tj ET`;
        })
        .join("\n")}\n`,
    ],
  });

  // Glyphs whose /ToUnicode names another character than they show, 20 pt,
  // alone in a cell: eight to a row from (30, 60), 45 pt apart, rows 60 pt
  // apart. First raised letters and digits called by their plain ones, as
  // fonts with superscript forms do, then signs that are called "a".
  //   ordfeminine ordmasculine onesuperior twosuperior threesuperior
  //   underscore comma quotesinglbase quotesingle quoteright grave acute
  //   dieresis cedilla
  const RENAMED = [
    ["aa", "a"], ["ba", "o"], ["b9", "1"], ["b2", "2"], ["b3", "3"],
    ...["5f", "2c", "82", "27", "92", "60", "b4", "a8", "b8"].map((code) => [code, "a"]),
  ];
  page("renamed-glyphs.pdf", {
    page: { Resources: { Font: { F1: ref(8) } } },
    contents: [
      `${RENAMED.map(([code], index) => {
        const [x, y] = [30 + 45 * (index % 8), 60 + 60 * Math.floor(index / 8)];
        return `BT /F1 20 Tf ${x} ${y} Td <${code}> Tj ET`;
      }).join("\n")}\n`,
    ],
    extra: [
      {
        id: 8,
        value: {
          Type: "/Font",
          Subtype: "/Type1",
          BaseFont: "/Helvetica",
          Encoding: "/WinAnsiEncoding",
          ToUnicode: ref(9),
        },
      },
      {
        id: 9,
        stream: {
          dict: {},
          data: [
            "begincmap",
            "1 begincodespacerange",
            "<00> <FF>",
            "endcodespacerange",
            `${RENAMED.length} beginbfchar`,
            ...RENAMED.map(([code, text]) => `<${code}> <00${text.charCodeAt(0).toString(16)}>`),
            "endbfchar",
            "endcmap",
            "",
          ].join("\n"),
        },
      },
    ],
  });
}
