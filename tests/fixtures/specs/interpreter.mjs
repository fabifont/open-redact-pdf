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

const COURIER = Array(95).fill(600);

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

// A TJ array that moves the pen by `pitch` thousandths after each character.
const spaced = (text, pitch) => `[${[...text].map((c) => `(${c}) ${-pitch}`).join(" ")}] TJ`;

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

  // Upright text from a negative size in a half-turned matrix and from a
  // negative scaling in a mirrored one, then upside-down text from a
  // negative size alone, which runs to the left from x = 300.
  // Meadow 3779, Quartz 3001.
  page(
    "negative-text-scale.pdf",
    `BT
/F1 -20 Tf
-1 0 0 -1 40 240 Tm
(Dock Harbor Nine) Tj
/F1 20 Tf
-100 Tz
-1 0 0 1 40 180 Tm
(Dock Meadow Nine) Tj
100 Tz
/F1 -20 Tf
1 0 0 1 300 60 Tm
(Dock Quartz Nine) Tj
ET
`,
  );

  // Glyphs that do not move the pen, placed 12 pt apart by TJ numbers. In
  // the first line -12 Tc cancels the 12 pt advance of Courier, in the
  // second every width of the font is 0.
  page(
    "zero-advance.pdf",
    `BT
/F2 20 Tf
-12 Tc
40 240 Td
${spaced("Dock Harbor Nine", 600)}
0 Tc
/F3 20 Tf
0 -60 Td
${spaced("Dock Meadow Nine", 600)}
ET
`,
    {
      fonts: { F2: ref(6), F3: ref(7) },
      objects: [
        font(6, "/Courier", COURIER),
        font(7, "/Courier", Array(95).fill(0)),
      ],
    },
  );

  // Text of size 0: nothing is drawn, and poppler still extracts it.
  page(
    "zero-size-text.pdf",
    "BT\n/F1 20 Tf\n40 200 Td\n(Dock Nine) Tj\n/F1 0 Tf\n100 -100 Td\n(Hidden) Tj\nET\n",
  );

  // A composite font whose /ToUnicode maps the code of "b" to an empty
  // string. Codes are the ASCII ones in two bytes, widths are Helvetica's.
  page(
    "tounicode-empty-entry.pdf",
    `BT\n/F1 20 Tf\n40 200 Td\n<${Buffer.from("Dock Harbor Nine", "utf16le").swap16().toString("hex")}> Tj\nET\n`,
    {
      fonts: { F1: ref(6) },
      objects: [
        {
          id: 6,
          value: {
            Type: "/Font",
            Subtype: "/Type0",
            BaseFont: "/Helvetica",
            Encoding: "/Identity-H",
            DescendantFonts: [ref(8)],
            ToUnicode: ref(7),
          },
        },
        {
          id: 7,
          stream: {
            dict: {},
            data: `/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
1 beginbfrange
<0020> <007E> <0020>
endbfrange
1 beginbfchar
<0062> <>
endbfchar
endcmap
end
end
`,
          },
        },
        {
          id: 8,
          value: {
            Type: "/Font",
            Subtype: "/CIDFontType2",
            BaseFont: "/Helvetica",
            CIDSystemInfo: { Registry: "Adobe", Ordering: "Identity", Supplement: 0 },
            W: [32, HELVETICA],
          },
        },
      ],
    },
  );

  // The first Q has no q. Renderers ignore it, so the half scale stays and
  // the line is where the usual one is.
  page(
    "unmatched-q.pdf",
    "0.5 0 0 0.5 0 0 cm\nQ\nBT\n/F1 40 Tf\n80 400 Td\n(Dock Harbor Nine) Tj\nET\n",
  );

  // Forms that do not balance q and Q. /Closes has two Q too many, /Opens
  // leaves a q open after moving, /Inside starts with a Q and then shows
  // text, 20 pt to the right of the usual place.
  page(
    "form-unbalanced-q.pdf",
    `q
1 0 0 1 20 0 cm
q
/Closes Do
Q
BT
/F1 20 Tf
20 220 Td
(Dock Harbor Nine) Tj
ET
Q
q
1 0 0 1 20 0 cm
/Opens Do
Q
BT
/F1 20 Tf
40 140 Td
(Dock Meadow Nine) Tj
ET
q
1 0 0 1 20 0 cm
/Inside Do
Q
`,
    {
      resources: { XObject: { Closes: ref(10), Opens: ref(11), Inside: ref(12) } },
      objects: [
        form(10, "Q\nQ\n"),
        form(11, "q\n1 0 0 1 70 0 cm\nq\n"),
        form(12, "Q\nBT\n/F1 20 Tf\n40 60 Td\n(Dock Quartz Nine) Tj\nET\n", {
          Resources: { Font: { F1: ref(5) } },
        }),
      ],
    },
  );

  // The page's /F1 is Helvetica, the Forms' /F1 is Courier with a pitch of
  // 12 pt. /Inherits shows text with the font the page selected; /Selects
  // selects its own /F1; /Hides has an entry /G without a font, so the
  // page's /G, which selects Courier, is out of reach.
  page(
    "form-font-scope.pdf",
    "BT\n/F1 20 Tf\nET\n/Inherits Do\n/Selects Do\n/Hides Do\n",
    {
      resources: {
        ExtGState: { G: { Type: "/ExtGState", Font: [ref(6), 20] } },
        XObject: { Inherits: ref(10), Selects: ref(11), Hides: ref(12) },
      },
      objects: [
        font(6, "/Courier", COURIER),
        form(10, "BT\n40 220 Td\n(Dock Harbor Nine) Tj\nET\n", {
          Resources: { Font: { F1: ref(6) } },
        }),
        form(11, "BT\n/F1 20 Tf\n40 140 Td\n(Dock Meadow Nine) Tj\nET\n", {
          Resources: { Font: { F1: ref(6) } },
        }),
        form(12, "BT\n/G gs\n40 60 Td\n(Dock Quartz Nine) Tj\nET\n", {
          Resources: { ExtGState: { G: { Type: "/ExtGState", CA: 1 } } },
        }),
      ],
    },
  );

  // A Type3 font that is selected twice and never shows anything.
  page(
    "type3-unused.pdf",
    "BT\n/T3 20 Tf\n() Tj\n/G gs\n/F1 20 Tf\n40 200 Td\n(Dock Harbor Nine) Tj\nET\n",
    {
      fonts: { T3: ref(6) },
      resources: { ExtGState: { G: { Type: "/ExtGState", Font: [ref(6), 20] } } },
      objects: [
        {
          id: 6,
          value: {
            Type: "/Font",
            Subtype: "/Type3",
            FontBBox: [0, 0, 700, 700],
            FontMatrix: [0.001, 0, 0, 0.001, 0, 0],
            CharProcs: { square: ref(7) },
            Encoding: { Type: "/Encoding", Differences: [97, "/square"] },
            FirstChar: 97,
            LastChar: 97,
            Widths: [700],
          },
        },
        { id: 7, stream: { dict: {}, data: "700 0 0 0 700 700 d1\n0 0 700 700 re f\n" } },
      ],
    },
  );

  // /Outer has resources of its own without /Inner, which only the page
  // names. poppler and Ghostscript draw the text, pdf.js does not.
  page("form-xobject-of-the-page.pdf", "/Outer Do\n", {
    resources: { XObject: { Outer: ref(10), Inner: ref(11) } },
    objects: [
      form(10, "/Inner Do\n", { Resources: { Font: { F1: ref(5) } } }),
      form(11, "BT\n/F1 20 Tf\n40 200 Td\n(Dock Harbor Nine) Tj\nET\n", {
        Resources: { Font: { F1: ref(5) } },
      }),
    ],
  });

  // Ink outside the usual band: an underscore, tails, capital tops. The
  // rows are 20 pt apart, no more than the font size.
  // ____ 2224, gyp 1612, HEB 2056.
  page(
    "ink-outside-the-band.pdf",
    `BT
/F1 20 Tf
40 240 Td
(Dock ____ Nine) Tj
0 -20 Td
(Dock gyp Nine) Tj
0 -20 Td
(Dock HEB Nine) Tj
ET
`,
  );

  // The font of the "Z" is described like a TeX extension font, whose
  // integrals hang 2.2 em below the baseline.
  page(
    "deep-font.pdf",
    "BT\n/F1 20 Tf\n40 240 Td\n(Dock ) Tj\n/F2 20 Tf\n(Z) Tj\n/F1 20 Tf\n( Nine) Tj\nET\n",
    {
      fonts: { F2: ref(6) },
      objects: [
        font(6, "/Extension", Array(95).fill(556), { FontDescriptor: ref(7) }),
        {
          id: 7,
          value: {
            Type: "/FontDescriptor",
            FontName: "/Extension",
            Flags: 4,
            FontBBox: [-24, -2960, 1454, 772],
            Ascent: 40,
            Descent: -600,
            ItalicAngle: 0,
            StemV: 47,
          },
        },
      ],
    },
  );

  // A text font whose descriptor is that of a large CJK font: a few glyphs
  // reach far out of the line and set /FontBBox. Rows are 1.4 em apart.
  page(
    "text-font-large-bbox.pdf",
    `BT
/F2 20 Tf
40 240 Td
(Dock gypsy Nine) Tj
0 -28 Td
(Dock Harbor Nine) Tj
0 -28 Td
(Dock HEB Nine) Tj
ET
`,
    {
      fonts: { F2: ref(6) },
      objects: [
        font(6, "/ManyGlyphs", HELVETICA, { FontDescriptor: ref(7) }),
        {
          id: 7,
          value: {
            Type: "/FontDescriptor",
            FontName: "/ManyGlyphs",
            Flags: 32,
            FontBBox: [-1002, -1048, 2928, 1808],
            Ascent: 1160,
            Descent: -288,
            ItalicAngle: 0,
            StemV: 80,
          },
        },
      ],
    },
  );
}
