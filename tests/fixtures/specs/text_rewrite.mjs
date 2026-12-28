// Fixtures: what replaces a removed glyph in the content stream, and the
// mark painted after content that does not balance what it opens.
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

function form(id, data, BBox = [0, 0, 400, 300], more = {}) {
  return {
    id,
    stream: {
      dict: {
        Type: "/XObject",
        Subtype: "/Form",
        BBox,
        Resources: { Font: { F1: ref(3) } },
        ...more,
      },
      data,
    },
  };
}

export default function ({ writeFixture }) {
  // One page per content stream. Object 3 is the font, /F1. `xobjects` maps a
  // page index to the Forms that page names, `resources` to anything else.
  const pages = (
    name,
    contents,
    { xobjects = {}, resources = {}, catalog = {}, objects = [] } = {},
  ) =>
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2), ...catalog } },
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
                ...resources[index],
              },
            },
          },
          { id: 101 + 2 * index, stream: { dict: {}, data } },
        ]),
      ],
      trailer: { Root: ref(1) },
    });

  // Content that closes more than it opens, or opens more than it closes.
  // Renderers ignore a Q without a q, so on every page "Dock Harbor Nine"
  // is drawn at 20 pt from (40, 200): Harbor 91.12 to 152.24.
  const line = "40 200 Td\n(Dock Harbor Nine) Tj\n";
  pages(
    "unbalanced-content.pdf",
    [
      // 0: a stray Q between the font and the text it is for.
      `BT\n/F1 20 Tf\nET\nQ\nBT\n${line}ET\n`,
      // 1: several, before, between and after, with a scale to lose.
      "Q\n0.5 0 0 0.5 0 0 cm\nQ\nQ\nq\nQ\nQ\nBT\n/F1 40 Tf\n80 400 Td\n(Dock Harbor Nine) Tj\nET\nQ\n",
      // 2: stray Q inside a text object.
      "0.5 0 0 0.5 0 0 cm\nBT\n/F1 40 Tf\nQ\n80 400 Td\n(Dock Harbor) Tj\nQ\n( Nine) Tj\nET\n",
      // 3: a q that stays open after a scale and a colour.
      `q\n0.5 0 0 0.5 0 0 cm\n1 0 0 rg\nBT\n/F1 40 Tf\n80 400 Td\n(Dock Harbor Nine) Tj\nET\n`,
      // 4: one that stays open after a clip that leaves only "Dock".
      `BT\n/F1 20 Tf\n${line}ET\nq\n0 0 60 300 re\nW n\n`,
      // 5: both at once.
      `Q\n0.5 0 0 0.5 0 0 cm\nq\nBT\n/F1 40 Tf\n80 400 Td\n(Dock Harbor Nine) Tj\nET\nQ\nQ\nq\nq\n0 0 60 60 re\nW n\n3 0 0 3 10 10 cm\n`,
      // 6: a text object, marked content and a path that never end.
      `/Span BMC\n0 0 400 300 re\nBT\n/F1 20 Tf\n${line}`,
      // 7: a Form with two Q too many, on a page with an open q.
      `0.5 0 0 0.5 0 0 cm\nq\n2 0 0 2 0 0 cm\n/Closes Do\nQ\nq\n0 0 60 60 re\nW n\n`,
      // 8: a Form that leaves a q open, on a page that does so too.
      `2 0 0 2 0 0 cm\nQ\n0.5 0 0 0.5 0 0 cm\n/Opens Do\nq\n3 0 0 3 10 10 cm\n`,
    ],
    {
      xobjects: { 7: { Closes: ref(10) }, 8: { Opens: ref(11) } },
      objects: [
        form(10, `Q\nBT\n/F1 20 Tf\n${line}ET\nQ\n`, [0, 150, 400, 300]),
        form(11, `BT\n/F1 20 Tf\n${line}ET\nq\n0 0 60 60 re\nW n\n5 0 0 5 0 0 cm\n`),
      ],
    },
  );

  // What a page draws can be unbalanced too, and pdf.js and Ghostscript let
  // it reach the page: a layer that is not closed takes the mark in, which
  // is hidden with it when somebody turns the layer off, and a Q too many
  // undoes a state of the page. The layer, /Layer, is on. One that is off is
  // refused before any of this, see layers.mjs.
  // The text is where it is above, and nothing follows the fault.
  const layer = { Properties: { Layer: ref(21) } };
  const group = { Group: { S: "/Transparency", CS: "/DeviceGray" } };
  const word = `0.5 0 0 0.5 0 0 cm\nBT\n/F1 40 Tf\n80 400 Td\n(Dock Harbor Nine) Tj\nET\n`;
  const opens = "/OC /Layer BDC\n0 0 9 9 re\nf\n";
  const mask = (G) => ({ ExtGState: { Mask: { SMask: { S: "/Luminosity", G } } } });
  const square = "620 40 40 40 re\nf\n";
  pages(
    "unbalanced-drawn-streams.pdf",
    [
      // 0: a Form that leaves the layer open.
      `${word}/Hides Do\n`,
      // 1: a transparency group that does, inside another Form.
      `${word}/Outer Do\n`,
      // 2: the group of a soft mask that does.
      `${word}/Mask gs\n${square}`,
      // 3: a tiling pattern that does.
      `${word}/Pattern cs\n/Tile scn\n${square}`,
      // 4: the group of a soft mask with two Q too many.
      `${word}q\n/Mask gs\n${square}Q\n`,
      // 5: a group that ends the layer of the Form around it, and opens it
      // again so that the number of ends is right.
      `${word}/Layered Do\n`,
    ],
    {
      catalog: { OCProperties: { OCGs: [ref(20)], D: {} } },
      xobjects: {
        0: { Hides: ref(10) },
        1: { Outer: ref(11) },
        5: { Layered: ref(16) },
      },
      resources: {
        2: mask(ref(13)),
        3: { Pattern: { Tile: ref(14) } },
        4: mask(ref(15)),
      },
      objects: [
        form(10, opens, [0, 0, 9, 9], { Resources: layer }),
        form(11, "/Inner Do\n", [0, 0, 9, 9], {
          Resources: { XObject: { Inner: ref(12) } },
        }),
        form(12, opens, [0, 0, 9, 9], { Resources: layer, ...group }),
        form(13, opens, [0, 0, 9, 9], { Resources: layer, ...group }),
        {
          id: 14,
          stream: {
            dict: {
              PatternType: 1,
              PaintType: 1,
              TilingType: 1,
              BBox: [0, 0, 9, 9],
              XStep: 9,
              YStep: 9,
              Resources: layer,
            },
            data: opens,
          },
        },
        form(15, "Q\n1 g\n0 0 800 600 re\nf\nQ\n", [0, 0, 800, 600], group),
        form(16, "/OC /Layer BDC\n/Ends Do\nEMC\n", [0, 0, 9, 9], {
          Resources: { ...layer, XObject: { Ends: ref(17) } },
        }),
        form(17, `EMC\n${opens}`, [0, 0, 9, 9], { Resources: layer, ...group }),
        { id: 20, value: { Type: "/OCG", Name: "(Layer)" } },
        { id: 21, value: { Type: "/OCMD", OCGs: ref(20), P: "/AllOn" } },
      ],
    },
  );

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
