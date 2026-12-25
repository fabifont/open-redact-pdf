// Fixtures: what replaces a removed glyph in the content stream.
//
// Pages are 400 x 300 and the font is Helvetica with its own /Widths. The
// words are, in 1/1000 em:
//
//   Dock 2278, space 278, Harbor 3056, Nine 2056, Lane 2224

const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const ref = (id) => ({ ref: [id, 0] });

const helvetica = {
  id: 3,
  value: {
    Type: "/Font",
    Subtype: "/Type1",
    BaseFont: "/Helvetica",
    Encoding: "/WinAnsiEncoding",
    FirstChar: 32,
    LastChar: 126,
    Widths: HELVETICA,
  },
};

function form(id, data, BBox = [0, 0, 400, 300]) {
  return {
    id,
    stream: {
      dict: {
        Type: "/XObject",
        Subtype: "/Form",
        BBox,
        Resources: { Font: { F1: ref(3) } },
      },
      data,
    },
  };
}

export default function ({ writeFixture }) {
  // One page per content stream. Object 3 is the font, /F1, and `xobjects`
  // maps a page index to the Forms that page names.
  const pages = (name, contents, { xobjects = {}, objects = [] } = {}) =>
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2) } },
        {
          id: 2,
          value: {
            Type: "/Pages",
            Kids: contents.map((_, index) => ref(100 + 2 * index)),
            Count: contents.length,
          },
        },
        helvetica,
        ...objects,
        ...contents.flatMap((data, index) => [
          {
            id: 100 + 2 * index,
            value: {
              Type: "/Page",
              Parent: ref(2),
              MediaBox: [0, 0, 400, 300],
              Contents: ref(101 + 2 * index),
              Resources: {
                Font: { F1: ref(3) },
                ...(xobjects[index] && { XObject: xobjects[index] }),
              },
            },
          },
          { id: 101 + 2 * index, stream: { dict: {}, data } },
        ]),
      ],
      trailer: { Root: ref(1) },
    });

  // "Dock Harbor Nine" and then " Lane" in an operator of its own, one line
  // per setting of the text state. redact_text_rewrite.rs has the same list
  // and works each position out from it.
  const shown = "(Dock Harbor Nine) Tj\n( Lane) Tj\n";
  const settings = [
    // size, Tc, Tw, Tz, Ts
    [20, 0, 0, 100, 0],
    [20, 2, 0, 100, 0],
    [20, 0, 9, 100, 0],
    [20, 1.5, 7, 60, 0],
    [16, -0.7, -1.3, 130, 5],
    [0.5, 0.03, 0.21, 100, 0.1],
    [200, 11, 33, 85, -20],
  ];
  pages("spacing-settings.pdf", [
    settings
      .map(([size, tc, tw, tz, ts], row) => {
        // The matrix makes every line 20 pt high, or 16.
        const scale = size === 0.5 ? 40 : size === 200 ? 0.1 : 1;
        return `BT\n/F1 ${size} Tf\n${tc} Tc\n${tw} Tw\n${tz} Tz\n${ts} Ts\n${scale} 0 0 ${scale} 40 ${260 - 36 * row} Tm\n${shown}ET\n`;
      })
      .join(""),
  ]);

  // The word is spread over the elements of an array that has numbers of
  // its own: 100 before the word, -40 and 60 inside, -200 after.
  pages("spacing-array.pdf", [
    "BT\n/F1 20 Tf\n1 Tc\n4 Tw\n40 200 Td\n[(Dock ) 100 (Har) -40 (b) 60 (or) -200 ( Nine)] TJ\n( Lane) Tj\nET\n",
  ]);

  // ' and ", which move to the next line and show text. The text after them
  // goes on from where they end, with the spacing " sets.
  //   y 200: ' with leading 40 and 1 Tc
  //   y 160: " with 6 Tw and 2 Tc
  //   y 120: ' again, with the spacing of the line above
  // The Form has " on y 60.
  pages(
    "quote-operators.pdf",
    [
      "BT\n/F1 20 Tf\n40 TL\n1 Tc\n40 240 Td\n(Dock Harbor Nine) '\n( Lane) Tj\n6 2 (Dock Harbor Nine) \"\n( Lane) Tj\n(Dock Harbor Nine) '\n[( ) -100 (Lane)] TJ\nET\n/Quote Do\n",
    ],
    {
      xobjects: { 0: { Quote: ref(10) } },
      objects: [
        form(
          10,
          "BT\n/F1 20 Tf\n40 TL\n40 100 Td\n3 1 (Dock Harbor Nine) \"\n( Lane) Tj\nET\n",
        ),
      ],
    },
  );
}
