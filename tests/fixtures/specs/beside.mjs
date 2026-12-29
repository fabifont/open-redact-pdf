// Fixtures: what no target touches and an apply must leave as it is.
//
// Every page is 400 x 300 with Helvetica as /F1. "Pay Nora" is at 20 pt from
// x = 40 at y = 240, so the name starts at 80.02 and is 43.34 wide (the AFM
// advances of other_text.mjs). The names are invented.
//
// - layers-named-like-text.pdf: a layer with the name "Nora", which a square of
//   the page and one of a Form belong to.
// - borrowed-paint.pdf: two pages with one resource dictionary. At y = 160 each
//   draws a photo of 60 x 40 as the one tile of a pattern (x = 60), through a
//   soft mask (x = 180) and as an image (x = 300). On page 1 three stamps at
//   y = 20, without resources of their own, draw the same by the names of the
//   page, and at (60, 80) a soft mask does that has none either.
// - borrowed-by-glyphs.pdf: a photo at (300, 160), and a stamp at (60, 20) that
//   draws it as a letter: its Type3 font is written directly in its resources,
//   and the glyph procedure finds the photo in those of the page.
// - strip-everything.pdf: metadata, an outline, named destinations and an
//   attached file, each also named by the property lists and the graphics state
//   in the resources that both pages inherit.
// - marks-in-forms.pdf: a Form nobody aims at, with marks that say "Nora" as a
//   replacement text and under a key of their own, and a mark of the page that
//   says it two levels deep.

const ref = (id) => ({ ref: [id, 0] });

const FONT = {
  id: 5,
  value: {
    Type: "/Font",
    Subtype: "/Type1",
    BaseFont: "/Helvetica",
    Encoding: "/WinAnsiEncoding",
  },
};
const FONTS = { F1: ref(5) };
const LINE =
  "0 g BT /F1 20 Tf 40 240 Td (Pay) Tj ET\nBT /F1 20 Tf 80.02 240 Td (Nora) Tj ET\n";

const stream = (id, dict, data) => ({ id, stream: { dict, data } });
const form = (id, data, dict = {}) =>
  stream(id, { Type: "/XObject", Subtype: "/Form", BBox: [0, 0, 400, 300], ...dict }, data);
const photo = (id) =>
  stream(
    id,
    {
      Type: "/XObject",
      Subtype: "/Image",
      Width: 4,
      Height: 4,
      BitsPerComponent: 8,
      ColorSpace: "/DeviceGray",
    },
    "@Pp@pP@@@@Pppp@P",
  );
const cell = (id, data, resources) =>
  stream(
    id,
    {
      Type: "/Pattern",
      PatternType: 1,
      PaintType: 1,
      TilingType: 1,
      BBox: [0, 0, 60, 40],
      XStep: 60,
      YStep: 40,
      Resources: resources,
    },
    data,
  );
const stamp = (id, x, appearance) => ({
  id,
  value: {
    Type: "/Annot",
    Subtype: "/Stamp",
    Rect: [x, 20, x + 60, 60],
    F: 4,
    AP: { N: ref(appearance) },
  },
});

export default function ({ writeFixture }) {
  // Object 1 is the catalog, 2 the page tree, 3 and 4 the page and its content,
  // 5 the font. A second page is 6 and 7.
  const write = (file, pages, { catalog = {}, tree = {}, objects = [], trailer = {} } = {}) => {
    const ids = [3, 6].slice(0, pages.length);
    const all = [
      { id: 1, value: { Type: "/Catalog", Pages: ref(2), ...catalog } },
      { id: 2, value: { Type: "/Pages", Count: ids.length, Kids: ids.map(ref), ...tree } },
      ...pages.flatMap(({ content, page = {} }, index) => [
        {
          id: ids[index],
          value: {
            Type: "/Page",
            Parent: ref(2),
            MediaBox: [0, 0, 400, 300],
            Contents: ref(ids[index] + 1),
            ...page,
          },
        },
        stream(ids[index] + 1, {}, content),
      ]),
      FONT,
      ...objects,
    ];
    writeFixture(file, {
      objects: all.sort((a, b) => a.id - b.id),
      trailer: { Root: ref(1), ...trailer },
    });
  };

  write(
    "layers-named-like-text.pdf",
    [
      {
        content: `${LINE}/OC /L0 BDC\n0.5 g 200 160 40 40 re f\nEMC\n/X1 Do\n`,
        page: {
          Resources: {
            Font: FONTS,
            Properties: { L0: ref(10) },
            XObject: { X1: ref(11) },
          },
        },
      },
    ],
    {
      catalog: {
        OCProperties: { OCGs: [ref(10)], D: { Order: [ref(10)], ON: [ref(10)] } },
      },
      objects: [
        { id: 10, value: { Type: "/OCG", Name: "Nora" } },
        form(11, "/OC /L0 BDC\n0.5 g 300 160 40 40 re f\nEMC\n", {
          Resources: { Properties: { L0: ref(10) } },
        }),
      ],
    },
  );

  const drawPhoto = (x, y) => `q 60 0 0 40 ${x} ${y} cm /Im1 Do Q\n`;
  const tiled = (x, y) => `/Pattern cs /P1 scn ${x} ${y} 60 40 re f\n`;
  const masked = "q /G1 gs 0 g 180 160 60 40 re f Q\n";
  const all = `${LINE}${tiled(60, 160)}0 g ${masked}${drawPhoto(300, 160)}`;
  const through = (id) => ({ SMask: { Type: "/Mask", S: "/Luminosity", G: ref(id) } });
  const group = { Group: { S: "/Transparency", CS: "/DeviceGray" } };
  const shared = {
    Font: FONTS,
    Pattern: { P1: ref(11) },
    ExtGState: { G1: through(13), G2: through(12) },
    XObject: { Im1: ref(10) },
  };
  write(
    "borrowed-paint.pdf",
    [
      {
        content: `${all}q /G2 gs 0 g 60 80 60 40 re f Q\n`,
        page: { Resources: ref(20), Annots: [ref(17), ref(18), ref(19)] },
      },
      { content: all, page: { Resources: ref(20) } },
    ],
    {
      objects: [
        photo(10),
        cell(11, drawPhoto(0, 0), { XObject: { Im1: ref(10) } }),
        form(12, tiled(60, 80), group),
        form(13, drawPhoto(180, 160), {
          ...group,
          Resources: { XObject: { Im1: ref(10) } },
        }),
        form(14, tiled(0, 0), { BBox: [0, 0, 60, 40] }),
        form(15, masked, { BBox: [180, 160, 240, 200] }),
        form(16, drawPhoto(0, 0), { BBox: [0, 0, 60, 40] }),
        stamp(17, 60, 14),
        stamp(18, 180, 15),
        stamp(19, 300, 16),
        { id: 20, value: shared },
      ],
    },
  );

  write(
    "borrowed-by-glyphs.pdf",
    [
      {
        content: `${LINE}${drawPhoto(300, 160)}`,
        page: {
          Resources: { Font: FONTS, XObject: { Im1: ref(10) } },
          Annots: [ref(13)],
        },
      },
    ],
    {
      objects: [
        photo(10),
        form(11, "BT /T3 40 Tf 0 0 Td ( ) Tj ET\n", {
          BBox: [0, 0, 60, 40],
          Resources: {
            Font: {
              T3: {
                Type: "/Font",
                Subtype: "/Type3",
                FontBBox: [0, 0, 1500, 1000],
                FontMatrix: [0.001, 0, 0, 0.001, 0, 0],
                CharProcs: { space: ref(12) },
                Encoding: { Differences: [32, "/space"] },
                FirstChar: 32,
                LastChar: 32,
                Widths: [1500],
              },
            },
          },
        }),
        stream(12, {}, "1500 0 d0 q 1500 0 0 1000 0 0 cm /Im1 Do Q"),
        stamp(13, 60, 11),
      ],
    },
  );

  const attached = { Type: "/Filespec", F: "notes.txt", UF: "notes.txt", EF: { F: ref(13) } };
  write(
    "strip-everything.pdf",
    [
      {
        content: `/G0 gs /Span /MC0 BDC\n${LINE}EMC\n/Span /MC1 BDC\n0.5 g 200 160 40 40 re f\nEMC\n`,
        page: {
          Annots: [
            { Type: "/Annot", Subtype: "/Link", Rect: [200, 160, 240, 200], Border: [0, 0, 0], Dest: "second" },
          ],
        },
      },
      { content: `/G0 gs /Span /MC2 BDC\n0.5 g 60 60 40 40 re f\nEMC\n` },
    ],
    {
      catalog: {
        Metadata: ref(10),
        Outlines: ref(14),
        Names: {
          Dests: { Names: ["second", [ref(6), "/Fit"]] },
          EmbeddedFiles: { Names: ["notes.txt", ref(12)] },
        },
      },
      tree: {
        Resources: {
          Font: FONTS,
          Properties: {
            MC0: { Metadata: ref(11) },
            MC1: { AF: [ref(12)] },
            MC2: { Dest: "second" },
          },
          ExtGState: { G0: { CA: 1, Metadata: ref(11) } },
        },
      },
      trailer: { Info: ref(16) },
      objects: [
        stream(10, { Type: "/Metadata", Subtype: "/XML" }, "<x:xmpmeta/>"),
        stream(11, { Type: "/Metadata", Subtype: "/XML" }, "<x:xmpmeta>a part</x:xmpmeta>"),
        { id: 12, value: attached },
        stream(13, { Type: "/EmbeddedFile" }, "Some notes."),
        { id: 14, value: { Type: "/Outlines", First: ref(15), Last: ref(15), Count: 1 } },
        { id: 15, value: { Title: "Second", Parent: ref(14), Dest: "second" } },
        { id: 16, value: { Title: "A letter" } },
      ],
    },
  );

  write(
    "marks-in-forms.pdf",
    [
      {
        content: `${LINE}/X1 Do\n/Span << /Lang (en) /X << /Y [(Nora)] >> >> BDC\n0.5 g 300 60 40 40 re f\nEMC\n`,
        page: { Resources: { Font: FONTS, XObject: { X1: ref(10) } } },
      },
    ],
    {
      objects: [
        form(
          10,
          "/Artifact << /Type /Pagination /Subtype /Header /Contents (Nora) >> BDC\n" +
            "0.5 g 40 280 320 2 re f\nEMC\n" +
            "/Span << /ActualText (Nora) >> BDC\n200 60 40 40 re f\nEMC\n",
          { Resources: {} },
        ),
      ],
    },
  );
}
