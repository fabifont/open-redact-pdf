// Fixtures: text that is kept beside the glyphs of a page.
//
// Every page is 400 x 300 with one font, Helvetica with its AFM widths. A
// line is "Pay <name>" at 20 pt from x = 40, so a name starts at 80.02
// (P 667, a 556, y 500, space 278). Name widths in 1/1000 em:
//
//   Nora 2167, Otto 1890, Ivan 1890, Vera 2112, Emil 1944
//
// The names are invented.
//
// - replacement-text.pdf: /ActualText, /Alt and /E of marked content, from
//   y = 240 down: inline, through /Properties (two names, one of them with a
//   reference in the list), around a Form, a filled
//   square and an image.
// - structure-text.pdf: the same entries in the structure tree. Nora and
//   Otto are marks of the page, Ivan is the mark of a Form that an /MCR
//   names by /Stm, and Vera belongs to an element only the parent tree
//   knows.
// - navigation-text.pdf: an outline, named destinations in both places and
//   page labels that say "Nora", on two pages, with a link by name.
// - attached-files.pdf: a name tree of files beside one of destinations. The
//   second file is also that of an annotation on page 2.
// - page-extras.pdf: a thumbnail, private data, a highlight that copies the
//   name it covers, its pop-up and a reply.
// - pattern-text.pdf: a rectangle painted with a pattern whose cell shows a
//   name, one painted with a pattern that shows none, and a line of text.
// - smask-text.pdf: a rectangle, a line of ordinary text at y = 100, and in
//   /G0 a soft mask that shows a line of text at y = 200. The page selects
//   /G1; the test changes that to /G0. Poppler reads the text of a mask as
//   text of the page, so with /G0 the extraction gates would compare the
//   engine with words that are not painted.
// - undrawn-resources.pdf: "Pay Nora", with copies of it in a Form, a pattern
//   and a soft mask that the resources name /Old and nothing draws.
// - shared-descriptions.pdf: two pages with one resource dictionary. /M0 is
//   the name behind the initials at y = 240 and /M1 describes the drawing at
//   y = 160, both of page 1 only; /M2 describes the one at y = 80 on both.
// - pictures-in-paint.pdf: 60 x 40 areas. At y = 240 a photo (x = 40) and a
//   signature (x = 140) in the only tile of a pattern, and at (240, 200) two by
//   two tiles of a photo. At y = 140 a photo and a signature in a soft mask.
// - pictures-behind-masks.pdf: 60 x 40 areas at y = 140, painted through a soft
//   mask that has its picture one step further away: as the only tile of a
//   pattern (x = 40), in a mask of its own (x = 140), and in a pattern that a
//   line of the mask is drawn with (x = 240).
// - inherited-resources.pdf: names that content without resources of its own
//   finds in those of the page. The page draws none of them. At y = 60 the
//   appearance of a stamp draws a photo, that of a second one is painted with
//   a pattern, and a soft mask draws a photo; on the second page a glyph of a
//   Type3 font does.
// - undrawn-in-forms.pdf: "Pay Nora", and a Form beside it that is drawn. Its
//   resources have a copy of the name in a Form nobody draws. Those of the page
//   have two more, as the pattern /P0 and the graphics state /G0. The Form
//   uses a /P0 and a /G0 of its own.

// Helvetica AFM advances of codes 32 to 126.
const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const ref = (id) => ({ ref: [id, 0] });
const FONTS = { F1: ref(5) };

const helvetica = {
  id: 5,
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

// "Pay " at x = 40, then the name where it ends, in a text object of its own.
const pay = (y) => `BT /F1 20 Tf 40 ${y} Td (Pay) Tj ET\n`;
const name = (y, who) => `BT /F1 20 Tf 80.02 ${y} Td (${who}) Tj ET\n`;

const form = (id, data, dict = {}) => ({
  id,
  stream: {
    dict: {
      Type: "/XObject",
      Subtype: "/Form",
      BBox: [0, 0, 400, 300],
      Resources: { Font: FONTS },
      ...dict,
    },
    data,
  },
});

export default function ({ writeFixture }) {
  // Object 1 is the catalog, 2 the page tree, 3 and 4 the page and its
  // content, 5 the font. A second page is 6 and 7.
  const write = (file, pages, { catalog = {}, objects = [] } = {}) => {
    const ids = [3, 6].slice(0, pages.length);
    const all = [
      { id: 1, value: { Type: "/Catalog", Pages: ref(2), ...catalog } },
      { id: 2, value: { Type: "/Pages", Count: ids.length, Kids: ids.map(ref) } },
      ...pages.flatMap(({ content, resources = {}, page = {} }, index) => [
        {
          id: ids[index],
          value: {
            Type: "/Page",
            Parent: ref(2),
            MediaBox: [0, 0, 400, 300],
            Contents: ref(ids[index] + 1),
            Resources: { Font: FONTS, ...resources },
            ...page,
          },
        },
        { id: ids[index] + 1, stream: { dict: {}, data: content } },
      ]),
      helvetica,
      ...objects,
    ];
    writeFixture(file, { objects: all.sort((a, b) => a.id - b.id), trailer: { Root: ref(1) } });
  };

  write(
    "replacement-text.pdf",
    [
      {
        content: [
          pay(240),
          `/Span << /ActualText (Nora) /Alt (Nora) /E (Nora) /Lang (en) >> BDC\n${name(240, "Nora")}EMC\n`,
          pay(200),
          `/Span << /ActualText (Otto) >> BDC\n${name(200, "Otto")}EMC\n`,
          pay(160),
          `/Span /P0 BDC\n${name(160, "Ivan")}EMC\n`,
          pay(120),
          `/Figure << /Alt (Vera) >> BDC\n/Span /P1 BDC\n/X1 Do\nEMC\nEMC\n`,
          pay(80),
          name(80, "Emil"),
          "/Figure << /Alt (A square) >> BDC\n200 80 20 20 re f\nEMC\n",
          "/Figure << /Alt (A photo) >> BDC\nq 40 0 0 40 300 80 cm /Im1 Do Q\nEMC\n",
        ].join(""),
        resources: {
          Properties: { P0: ref(10), P1: { ActualText: "Vera", Metadata: ref(11) }, P2: { Lang: "en" } },
          XObject: { X1: ref(12), Im1: ref(13) },
        },
      },
    ],
    {
      objects: [
        { id: 10, value: { ActualText: "Ivan", Lang: "en" } },
        { id: 11, value: { Note: "an object of the property list" } },
        form(12, name(120, "Vera")),
        {
          id: 13,
          stream: {
            dict: {
              Type: "/XObject",
              Subtype: "/Image",
              Width: 4,
              Height: 4,
              BitsPerComponent: 8,
              ColorSpace: "/DeviceGray",
            },
            data: "@@@@pppp@@@@pppp",
          },
        },
      ],
    },
  );

  const element = (id, parent, kids, extra) => ({
    id,
    value: { Type: "/StructElem", S: "/Span", P: ref(parent), K: kids, ...extra },
  });
  const inPage = { Pg: ref(3) };
  write(
    "structure-text.pdf",
    [
      {
        content: [
          pay(240),
          `/Span << /MCID 0 >> BDC\n${name(240, "Nora")}EMC\n`,
          pay(200),
          `/Span << /MCID 1 >> BDC\n${name(200, "Otto")}EMC\n`,
          pay(160),
          "/X1 Do\n",
          pay(120),
          `/Span << /MCID 2 >> BDC\n${name(120, "Vera")}EMC\n`,
        ].join(""),
        resources: { XObject: { X1: ref(12) } },
        page: { StructParents: 0 },
      },
    ],
    {
      catalog: { MarkInfo: { Marked: { raw: "true" } }, StructTreeRoot: ref(20) },
      objects: [
        form(12, `/Span << /MCID 0 >> BDC\n${name(160, "Ivan")}EMC\n`, { StructParents: 1 }),
        {
          id: 20,
          value: {
            Type: "/StructTreeRoot",
            K: [ref(21), ref(22), ref(23)],
            ParentTree: {
              Nums: [0, [ref(24), ref(25), ref(27)], 1, [ref(26)]],
            },
          },
        },
        element(21, 20, [ref(24)], { S: "/Sect", Alt: "First part", T: "To Nora" }),
        element(22, 20, [ref(25)], { S: "/Sect", Alt: "Second part", T: "To Otto" }),
        element(23, 20, [ref(26)], { S: "/Sect" }),
        element(24, 21, 0, { ...inPage, ActualText: "Nora", E: "Nora", T: "Recipient" }),
        element(25, 22, [{ Type: "/MCR", Pg: ref(3), MCID: 1 }], { ActualText: "Otto" }),
        element(26, 23, { Type: "/MCR", Pg: ref(3), Stm: ref(12), MCID: 0 }, { Alt: "Ivan" }),
        element(27, 23, 2, { ...inPage, Alt: "Vera" }),
      ],
    },
  );

  const xyz = (page, top) => [ref(page), "/XYZ", 0, top, null];
  write(
    "navigation-text.pdf",
    [
      { content: pay(240) + name(240, "Nora"), page: { Annots: [ref(30), ref(31)] } },
      { content: pay(240) + name(240, "Otto") },
    ],
    {
      catalog: {
        PageMode: "/UseOutlines",
        Outlines: ref(20),
        Names: ref(23),
        Dests: { "Letter.Otto": xyz(6, 300) },
        PageLabels: { Nums: [0, { S: "/D", P: "Nora-" }] },
        OpenAction: { S: "/GoTo", D: "sec.Nora" },
      },
      objects: [
        { id: 20, value: { Type: "/Outlines", First: ref(21), Last: ref(22), Count: 2 } },
        { id: 21, value: { Title: "Letter to Nora", Parent: ref(20), Next: ref(22), Dest: "sec.Nora" } },
        { id: 22, value: { Title: "Annex", Parent: ref(20), Prev: ref(21), A: { S: "/GoTo", D: "/Letter.Otto" } } },
        { id: 23, value: { Dests: { Kids: [ref(24)] } } },
        { id: 24, value: { Limits: ["sec.Nora", "sec.Nora"], Names: ["sec.Nora", ref(25)] } },
        { id: 25, value: { D: xyz(3, 260) } },
        {
          id: 30,
          value: { Type: "/Annot", Subtype: "/Link", Rect: [40, 20, 100, 40], Border: [0, 0, 0], Dest: "sec.Nora" },
        },
        {
          id: 31,
          value: {
            Type: "/Annot",
            Subtype: "/Link",
            Rect: [140, 20, 200, 40],
            Border: [0, 0, 0],
            A: { S: "/GoTo", D: "/Letter.Otto" },
          },
        },
      ],
    },
  );

  const attached = (id, stream, file) => ({
    id,
    value: { Type: "/Filespec", F: file, UF: file, EF: { F: ref(stream) } },
  });
  write(
    "attached-files.pdf",
    [
      { content: pay(240) + name(240, "Nora"), page: { AF: ref(27) } },
      {
        content: pay(240) + name(240, "Otto"),
        page: { Annots: [ref(30)] },
      },
    ],
    {
      catalog: {
        AF: [ref(21)],
        Names: {
          Dests: { Names: ["start", xyz(3, 300)] },
          EmbeddedFiles: ref(20),
        },
      },
      objects: [
        { id: 20, value: { Names: ["one.txt", ref(21), "two.txt", ref(23)] } },
        attached(21, 22, "one.txt"),
        { id: 22, stream: { dict: { Type: "/EmbeddedFile" }, data: "first attached file\n" } },
        attached(23, 24, "two.txt"),
        { id: 24, stream: { dict: { Type: "/EmbeddedFile" }, data: "second attached file\n" } },
        attached(25, 26, "three.txt"),
        { id: 26, stream: { dict: { Type: "/EmbeddedFile" }, data: "third attached file\n" } },
        { id: 27, value: [ref(25)] },
        {
          id: 30,
          value: { Type: "/Annot", Subtype: "/FileAttachment", Rect: [300, 20, 320, 40], FS: ref(23) },
        },
      ],
    },
  );

  const annotation = (id, subtype, rect, extra) => ({
    id,
    value: { Type: "/Annot", Subtype: subtype, Rect: rect, F: 2, ...extra },
  });
  write(
    "page-extras.pdf",
    [
      {
        content: pay(240) + name(240, "Nora") + pay(200) + name(200, "Otto"),
        page: {
          Thumb: ref(20),
          PieceInfo: { Demo: { LastModified: "D:20240101000000Z", Private: ref(21) } },
          Annots: [ref(30), ref(31), ref(32), ref(33)],
        },
      },
    ],
    {
      objects: [
        {
          id: 20,
          stream: {
            dict: { Type: "/XObject", Subtype: "/Image", Width: 1, Height: 1, BitsPerComponent: 8, ColorSpace: "/DeviceGray" },
            data: "0",
          },
        },
        { id: 21, value: { Source: "Pay Nora" } },
        annotation(30, "/Highlight", [80, 236, 123, 256], {
          QuadPoints: [80, 256, 123, 256, 80, 236, 123, 236],
          Contents: "Nora",
          RC: "<p>Nora</p>",
          Popup: ref(31),
        }),
        annotation(31, "/Popup", [300, 200, 390, 290], { Parent: ref(30) }),
        annotation(32, "/Text", [300, 20, 320, 40], { Contents: "Agreed", IRT: ref(30) }),
        annotation(33, "/Highlight", [80, 196, 118, 216], {
          QuadPoints: [80, 216, 118, 216, 80, 196, 118, 196],
          Contents: "Otto",
        }),
      ],
    },
  );

  const cell = (id, data, resources = { Font: FONTS, XObject: { X1: ref(12) } }) => ({
    id,
    stream: {
      dict: {
        Type: "/Pattern",
        PatternType: 1,
        PaintType: 1,
        TilingType: 1,
        BBox: [0, 0, 60, 20],
        XStep: 60,
        YStep: 20,
        Resources: resources,
      },
      data,
    },
  });
  write(
    "pattern-text.pdf",
    [
      {
        content: [
          pay(240) + name(240, "Nora"),
          "/Pattern cs /P1 scn 40 140 120 60 re f\n",
          "/P2 scn 200 140 120 60 re f\n",
        ].join(""),
        resources: { Pattern: { P1: ref(10), P2: ref(11) } },
      },
    ],
    {
      objects: [
        cell(10, "/X1 Do\n"),
        cell(11, "0.8 g 0 0 30 10 re f\n"),
        form(12, "BT /F1 12 Tf 5 5 Td (Ivan) Tj ET\n", { BBox: [0, 0, 60, 20] }),
      ],
    },
  );

  write(
    "smask-text.pdf",
    [
      {
        content: `${pay(100)}${name(100, "Otto")}q /G1 gs 0 g 0 150 400 100 re f Q\n`,
        resources: {
          ExtGState: {
            G0: { Type: "/ExtGState", SMask: { Type: "/Mask", S: "/Luminosity", G: ref(10) } },
            G1: { Type: "/ExtGState", CA: 1 },
          },
        },
      },
    ],
    {
      objects: [
        form(10, `1 g\n${pay(200)}${name(200, "Nora")}`, {
          Group: { S: "/Transparency", CS: "/DeviceGray" },
        }),
      ],
    },
  );

  write(
    "undrawn-resources.pdf",
    [
      {
        content: `${pay(240)}${name(240, "Nora")}/X1 Do\n`,
        resources: {
          XObject: { X1: ref(10), Old: ref(11) },
          Pattern: { Old: ref(12) },
          ExtGState: { Old: { SMask: { Type: "/Mask", S: "/Luminosity", G: ref(13) } } },
        },
      },
    ],
    {
      objects: [
        form(10, `${pay(200)}${name(200, "Otto")}`),
        form(11, `${pay(240)}${name(240, "Nora")}`),
        cell(12, "BT /F1 12 Tf 5 5 Td (Nora) Tj ET\n", { Font: FONTS }),
        form(13, name(240, "Nora"), { Group: { S: "/Transparency", CS: "/DeviceGray" } }),
      ],
    },
  );

  const signature = (x, y) =>
    `2 w ${x} ${y} m ${x + 12} ${y + 30} l ${x + 24} ${y} l ${x + 40} ${y + 34} l S\n`;

  write(
    "shared-descriptions.pdf",
    [
      {
        content: [
          `/Span /M0 BDC\n${name(240, "N.Q.")}EMC\n`,
          `/Figure /M1 BDC\n${signature(80, 160)}EMC\n`,
          `/Figure /M2 BDC\n${signature(80, 80)}EMC\n`,
          name(40, "Emil"),
        ].join(""),
        page: { Resources: ref(20) },
      },
      {
        content: `/Figure /M2 BDC\n${signature(80, 80)}EMC\n${name(40, "Vera")}`,
        page: { Resources: ref(20) },
      },
    ],
    {
      objects: [
        { id: 10, value: { E: "Nora Quill" } },
        { id: 11, value: { Alt: "Signature of Otto Quill" } },
        { id: 12, value: { Alt: "Signature of Ivan Quill" } },
        {
          id: 20,
          value: { Font: FONTS, Properties: { M0: ref(10), M1: ref(11), M2: ref(12) } },
        },
      ],
    },
  );

  const photo = {
    id: 15,
    stream: {
      dict: {
        Type: "/XObject",
        Subtype: "/Image",
        Width: 4,
        Height: 4,
        BitsPerComponent: 8,
        ColorSpace: "/DeviceGray",
      },
      data: "@Pp@pP@@@@Pppp@P",
    },
  };
  const tile = (id, matrix, data) => ({
    id,
    stream: {
      dict: {
        Type: "/Pattern",
        PatternType: 1,
        PaintType: 1,
        TilingType: 1,
        BBox: [0, 0, 60, 40],
        XStep: 60,
        YStep: 40,
        Matrix: matrix,
        Resources: { XObject: { Im1: ref(15) } },
      },
      data,
    },
  });
  const drawnPhoto = "q 60 0 0 40 0 0 cm /Im1 Do Q\n";

  write(
    "pictures-in-paint.pdf",
    [
      {
        content: [
          "/Pattern cs /P1 scn 40 240 60 40 re f\n",
          "/P2 scn 140 240 60 40 re f\n",
          "/P3 scn 240 200 120 80 re f\n",
          "q /G1 gs 0 g 40 140 60 40 re f Q\n",
          "q /G2 gs 0 g 140 140 60 40 re f Q\n",
          `0 g ${pay(40)}`,
        ].join(""),
        resources: {
          Pattern: { P1: ref(10), P2: ref(11), P3: ref(12) },
          ExtGState: {
            G1: { SMask: { Type: "/Mask", S: "/Luminosity", G: ref(13) } },
            G2: { SMask: { Type: "/Mask", S: "/Luminosity", G: ref(14) } },
          },
        },
      },
    ],
    {
      objects: [
        tile(10, [1, 0, 0, 1, 40, 240], drawnPhoto),
        tile(11, [1, 0, 0, 1, 140, 240], signature(8, 3)),
        tile(12, [1, 0, 0, 1, 240, 200], drawnPhoto),
        form(13, "q 60 0 0 40 40 140 cm /Im1 Do Q\n", {
          Group: { S: "/Transparency", CS: "/DeviceGray" },
          Resources: { XObject: { Im1: ref(15) } },
        }),
        form(14, `1 G ${signature(148, 143)}`, {
          Group: { S: "/Transparency", CS: "/DeviceGray" },
        }),
        photo,
      ],
    },
  );

  const through = (id) => ({ SMask: { Type: "/Mask", S: "/Luminosity", G: ref(id) } });
  const group = (id, data, resources) =>
    form(id, data, {
      Group: { S: "/Transparency", CS: "/DeviceGray" },
      Resources: resources,
    });

  write(
    "pictures-behind-masks.pdf",
    [
      {
        content: [
          "q /G1 gs 0 g 40 140 60 40 re f Q\n",
          "q /G2 gs 0 g 140 140 60 40 re f Q\n",
          "q /G3 gs 0 g 240 140 60 40 re f Q\n",
          pay(40),
        ].join(""),
        resources: { ExtGState: { G1: through(10), G2: through(11), G3: through(12) } },
      },
    ],
    {
      objects: [
        group(10, "/Pattern cs /P1 scn 40 140 60 40 re f\n", { Pattern: { P1: ref(16) } }),
        group(11, "/G4 gs 1 g 140 140 60 40 re f\n", { ExtGState: { G4: through(13) } }),
        group(12, "/Pattern CS /P1 SCN 40 w 240 160 m 300 160 l S\n", {
          Pattern: { P1: ref(17) },
        }),
        group(13, "q 60 0 0 40 140 140 cm /Im1 Do Q\n", { XObject: { Im1: ref(15) } }),
        photo,
        tile(16, [1, 0, 0, 1, 40, 140], drawnPhoto),
        tile(17, [1, 0, 0, 1, 240, 140], drawnPhoto),
      ],
    },
  );

  // Without /Resources.
  const bare = (id, data, dict = {}) => {
    const object = form(id, data, dict);
    delete object.stream.dict.Resources;
    return object;
  };
  const inherited = {
    Font: { ...FONTS, T3: ref(18) },
    XObject: { Im1: ref(15) },
    Pattern: { P1: ref(16) },
    ExtGState: { G1: through(12) },
  };
  const drawnAt = (x) => `q 60 0 0 40 ${x} 60 cm /Im1 Do Q\n`;
  write(
    "inherited-resources.pdf",
    [
      {
        content: `${pay(240)}${name(240, "Nora")}q /G1 gs 0 g 240 60 60 40 re f Q\n`,
        page: { Resources: ref(20), Annots: [ref(13), ref(14)] },
      },
      {
        content: "BT /T3 40 Tf 40 60 Td (a) Tj ET\n",
        page: { Resources: ref(20) },
      },
    ],
    {
      objects: [
        bare(10, "q 60 0 0 40 0 0 cm /Im1 Do Q\n", { BBox: [0, 0, 60, 40] }),
        bare(11, "/Pattern cs /P1 scn 0 0 60 40 re f\n", { BBox: [0, 0, 60, 40] }),
        bare(12, drawnAt(240), { Group: { S: "/Transparency", CS: "/DeviceGray" } }),
        ...[13, 14].map((id, index) => ({
          id,
          value: {
            Type: "/Annot",
            Subtype: "/Stamp",
            Rect: [40 + 100 * index, 60, 100 + 100 * index, 100],
            F: 4,
            AP: { N: ref(10 + index) },
          },
        })),
        photo,
        tile(16, [1, 0, 0, 1, 0, 0], "0.5 g 0 0 30 40 re f\n"),
        { id: 17, stream: { dict: {}, data: "1000 0 d0 q 900 0 0 900 0 0 cm /Im1 Do Q\n" } },
        {
          id: 18,
          value: {
            Type: "/Font",
            Subtype: "/Type3",
            FontBBox: [0, 0, 1000, 1000],
            FontMatrix: [0.001, 0, 0, 0.001, 0, 0],
            CharProcs: { a: ref(17) },
            Encoding: { Type: "/Encoding", Differences: [97, "/a"] },
            FirstChar: 97,
            LastChar: 97,
            Widths: [1000],
          },
        },
        { id: 20, value: inherited },
      ],
    },
  );

  write(
    "undrawn-in-forms.pdf",
    [
      {
        content: `${pay(240)}${name(240, "Nora")}/X1 Do\n`,
        resources: {
          XObject: { X1: ref(10) },
          Pattern: { P0: ref(12) },
          ExtGState: { G0: through(13) },
        },
      },
    ],
    {
      objects: [
        form(10, "/G0 gs /Pattern cs /P0 scn 40 60 120 40 re f\n", {
          Resources: {
            XObject: { Old: ref(11) },
            Pattern: { P0: ref(14) },
            ExtGState: { G0: { CA: 1 } },
          },
        }),
        form(11, `${pay(240)}${name(240, "Nora")}`),
        cell(12, "BT /F1 12 Tf 5 5 Td (Nora) Tj ET\n", { Font: FONTS }),
        form(13, name(240, "Nora"), { Group: { S: "/Transparency", CS: "/DeviceGray" } }),
        cell(14, "0.8 g 0 0 30 10 re f\n", {}),
      ],
    },
  );
}
