// Fixtures: graphics state, text state and glyph placement.
//
// Every page here is 400 x 300 and every font writes its own /Widths, so the
// tests can work each position out by hand. The usual line is
// "Dock Harbor Nine" at 20 pt from x = 40, in Helvetica:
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

function font(id, baseFont, widths, extra = {}) {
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
      ...extra,
    },
  };
}

const helvetica = font(5, "/Helvetica", HELVETICA);

function form(id, data, dict = {}) {
  return {
    id,
    stream: {
      dict: { Type: "/XObject", Subtype: "/Form", BBox: [0, 0, 400, 300], ...dict },
      data,
    },
  };
}

export default function ({ writeFixture }) {
  // One page showing `content`, with Helvetica as /F1 in object 5.
  const page = (name, content, { fonts = {}, resources = {}, objects = [] } = {}) =>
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
            Resources: { Font: { F1: ref(5), ...fonts }, ...resources },
          },
        },
        { id: 4, stream: { dict: {}, data: content } },
        helvetica,
        ...objects,
      ],
      trailer: { Root: ref(1) },
    });

  // Character spacing after every glyph, word spacing after each space.
  page(
    "text-spacing.pdf",
    "BT\n/F1 20 Tf\n2 Tc 10 Tw\n40 200 Td\n(Dock Harbor Nine) Tj\n( Lane) Tj\nET\n",
  );

  // A Form placed twice, 100 pt apart, with another Form nested in it.
  page(
    "form-invocations.pdf",
    "/Outer Do\nq\n1 0 0 1 0 -100 cm\n/Outer Do\nQ\nBT\n/F1 20 Tf\n40 40 Td\n(Nine) Tj\nET\n",
    {
      resources: { XObject: { Outer: ref(10) } },
      objects: [
        form(10, "BT\n/F1 20 Tf\n40 240 Td\n(Dock) Tj\nET\nq\n/Inner Do\nQ\n", {
          Resources: { Font: { F1: ref(5) }, XObject: { Inner: ref(11) } },
        }),
        form(11, "BT\n/F1 20 Tf\n91.12 240 Td\n(Harbor) Tj\nET\n", {
          Resources: { Font: { F1: ref(5) } },
        }),
      ],
    },
  );
}
