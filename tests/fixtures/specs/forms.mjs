// Fixtures: Form XObjects, images, annotations and shared objects.
//
// Every page is 400 x 300 and shows text in Helvetica with its own /Widths,
// so the tests can work each position out by hand. The usual line is
// "Dock Harbor Nine" at 20 pt from x = 40:
//
//   Dock 2278, space 278, Harbor 3056, space 278, Nine 2056 (1/1000 em)
//   Dock 40..85.56, Harbor 91.12..152.24, Nine 157.8..198.92

// Helvetica AFM advances of codes 32 to 126.
const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const ref = (id) => ({ ref: [id, 0] });

const FONT = { F1: ref(5) };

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

const line = (text, x, y) => `BT /F1 20 Tf ${x} ${y} Td (${text}) Tj ET\n`;

const stream = (id, data, dict = {}) => ({ id, stream: { dict, data } });

const form = (id, data, dict = {}) =>
  stream(id, data, {
    Type: "/XObject",
    Subtype: "/Form",
    BBox: [0, 0, 400, 300],
    Resources: { Font: FONT },
    ...dict,
  });

// An 8 x 8 grey image whose samples are all `sample`.
const image = (id, sample, dict = {}) =>
  stream(id, sample.repeat(64), {
    Type: "/XObject",
    Subtype: "/Image",
    Width: 8,
    Height: 8,
    ColorSpace: "/DeviceGray",
    BitsPerComponent: 8,
    ...dict,
  });

export default function ({ writeFixture }) {
  // One page for each entry of `pages`, which holds the page's content and
  // what its dictionary has besides the usual entries. Page n is object
  // 3 + 100 n and its content 4 + 100 n.
  const document = (name, pages, objects = [], { catalog = {}, tree = {} } = {}) =>
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: ref(2), ...catalog } },
        {
          id: 2,
          value: {
            Type: "/Pages",
            Kids: pages.map((_, index) => ref(3 + 100 * index)),
            Count: pages.length,
            ...tree,
          },
        },
        ...pages.flatMap(({ content, ...entries }, index) => [
          {
            id: 3 + 100 * index,
            value: {
              Type: "/Page",
              Parent: ref(2),
              MediaBox: [0, 0, 400, 300],
              ...(content === undefined ? {} : { Contents: ref(4 + 100 * index) }),
              ...entries,
            },
          },
          ...(content === undefined ? [] : [stream(4 + 100 * index, content)]),
        ]),
        helvetica,
        ...objects,
      ],
      trailer: { Root: ref(1) },
    });

  // A Form with a line of text and a grey bar under it, drawn at its own
  // place and 100 pt lower.
  document(
    "form-twice.pdf",
    [
      {
        content: "/Fm1 Do\nq 1 0 0 1 0 -100 cm /Fm1 Do Q\n",
        Resources: { XObject: { Fm1: ref(10) } },
      },
    ],
    [form(10, `0.8 g 230 240 60 10 re f 0 g\n${line("Dock Harbor Nine", 40, 240)}`)],
  );

  // The box of the Form is in the lower left corner. "Harbor" is outside it:
  // no viewer paints the word, and text extraction finds it all the same.
  document(
    "form-text-outside-bbox.pdf",
    [
      {
        content: `/Fm1 Do\n${line("Meadow", 40, 60)}`,
        Resources: { Font: FONT, XObject: { Fm1: ref(10) } },
      },
    ],
    [form(10, `${line("Dock", 10, 10)}${line("Harbor", 91.12, 240)}`, { BBox: [0, 0, 80, 40] })],
  );

  // The outer Form has no /Resources and draws the inner one by the page's
  // name for it.
  document(
    "form-without-resources.pdf",
    [
      {
        content: "/Outer Do\n",
        Resources: { Font: FONT, XObject: { Outer: ref(10), Inner: ref(11) } },
      },
    ],
    [
      stream(10, `${line("Dock", 40, 240)}/Inner Do\n`, {
        Type: "/XObject",
        Subtype: "/Form",
        BBox: [0, 0, 400, 300],
      }),
      form(11, line("Harbor Nine", 91.12, 240)),
    ],
  );

  // Twelve Forms one inside the other, the text in the last.
  document(
    "form-nested-deep.pdf",
    [{ content: "/Fm1 Do\n", Resources: { XObject: { Fm1: ref(10) } } }],
    Array.from({ length: 12 }, (_, depth) =>
      depth === 11
        ? form(21, line("Dock Harbor Nine", 40, 240))
        : form(10 + depth, "/Fm1 Do\n", { Resources: { XObject: { Fm1: ref(11 + depth) } } }),
    ),
  );

  // Both pages have the same /Resources object. Only the first draws the
  // Form, only the second the image.
  document(
    "form-in-shared-resources.pdf",
    [
      { content: "/Fm1 Do\n", Resources: ref(12) },
      { content: `q 80 0 0 80 40 40 cm /Im1 Do Q\n${line("Meadow", 40, 240)}`, Resources: ref(12) },
    ],
    [
      form(10, line("Dock Harbor Nine", 40, 240)),
      image(11, "@"),
      { id: 12, value: { Font: FONT, XObject: { Fm1: ref(10), Im1: ref(11) } } },
    ],
  );

  // A logo at (40, 40) and (240, 40) on the first page and at (40, 40) on
  // the second, 80 pt square each time.
  const logoAt = (x) => `q 80 0 0 80 ${x} 40 cm /Im1 Do Q\n`;
  const logo = { Font: FONT, XObject: { Im1: ref(10) } };
  document(
    "shared-logo.pdf",
    [
      { content: `${logoAt(40)}${logoAt(240)}${line("Dock Harbor Nine", 40, 240)}`, Resources: logo },
      { content: `${logoAt(40)}${line("Meadow", 40, 240)}`, Resources: logo },
    ],
    [image(10, "@")],
  );

  // An image with a soft mask, whose samples spell the shape.
  document(
    "image-smask.pdf",
    [
      {
        content: `q 80 0 0 80 40 40 cm /Im1 Do Q\n${line("Dock", 40, 240)}`,
        Resources: { Font: FONT, XObject: { Im1: ref(10) } },
      },
    ],
    [image(10, "@", { SMask: ref(11) }), image(11, "Q")],
  );

  // Two pages with one content stream, behind one /Contents array, and one
  // note, behind one /Annots array.
  document(
    "shared-contents.pdf",
    [
      { Contents: ref(11), Annots: ref(12), Resources: { Font: FONT } },
      { Contents: ref(11), Annots: ref(12), Resources: { Font: FONT } },
    ],
    [
      stream(10, line("Dock Harbor Nine", 40, 240)),
      { id: 11, value: [ref(10)] },
      { id: 12, value: [ref(13)] },
      {
        id: 13,
        value: {
          Type: "/Annot",
          Subtype: "/Square",
          Rect: [40, 100, 120, 120],
          Contents: "Quartz",
        },
      },
    ],
  );

  // /X1 is drawn and /X2 is not, and neither object exists. /X3 is a name
  // the resources do not have.
  document("dangling-xobject.pdf", [
    {
      content: `${line("Dock Harbor Nine", 40, 240)}/X1 Do /X3 Do\n`,
      Resources: { Font: FONT, XObject: { X1: ref(90), X2: ref(91) } },
    },
  ]);

  // Numbers and names behind references: /BBox and /Matrix of a Form that
  // is moved to (40, 200), the size of an image, /Rect and /Subtype of an
  // annotation over "Meadow".
  document(
    "indirect-geometry.pdf",
    [
      {
        content: `/Fm1 Do\nq 80 0 0 80 240 40 cm /Im1 Do Q\n${line("Meadow", 40, 60)}`,
        Resources: { Font: FONT, XObject: { Fm1: ref(10), Im1: ref(11) } },
        Annots: [ref(12)],
      },
    ],
    [
      form(10, line("Dock Harbor Nine", 0, 40), {
        BBox: [0, 0, ref(20), ref(21)],
        Matrix: [1, 0, 0, 1, ref(22), 200],
      }),
      image(11, "@", { Width: ref(23), Height: ref(23) }),
      {
        id: 12,
        value: {
          Type: "/Annot",
          Subtype: ref(24),
          Rect: [ref(22), 100, 120, ref(25)],
          Contents: "Quartz",
        },
      },
      { id: 20, value: 200 },
      { id: 21, value: 60 },
      { id: 22, value: 40 },
      { id: 23, value: 8 },
      { id: 24, value: "/Square" },
      { id: 25, value: 120 },
    ],
  );

  // A structure element whose content is in a Form.
  document(
    "struct-mcr-stm.pdf",
    [{ content: "/Fm1 Do\n", Resources: { XObject: { Fm1: ref(10) } } }],
    [
      form(10, `/P <</MCID 0>> BDC\n${line("Dock Harbor Nine", 40, 240)}EMC\n`),
      { id: 50, value: { Type: "/StructTreeRoot", K: ref(51) } },
      {
        id: 51,
        value: {
          Type: "/StructElem",
          S: "/P",
          P: ref(50),
          K: { Type: "/MCR", Pg: ref(3), Stm: ref(10), MCID: 0 },
        },
      },
    ],
    { catalog: { StructTreeRoot: ref(50) } },
  );

  // Object 30 is a content stream of an older revision that nothing names
  // any more.
  document(
    "unreachable-object.pdf",
    [{ content: line("Dock Harbor Nine", 40, 240), Resources: { Font: FONT } }],
    [stream(30, line("Dock Harbor Nine Lantern", 40, 240))],
  );
}
