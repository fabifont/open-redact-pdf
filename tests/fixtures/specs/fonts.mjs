// Fixtures: fonts, their widths and their encodings.
//
// Every line is drawn at 24pt from x 72, the first at y 700 and each next one
// 40pt lower. The names in them are invented. Pages the engine refuses, and
// pages whose text the oracles of tests/differential read otherwise on
// purpose, are built in tests/integration/redact_fonts.rs instead.
//
// - fonts-unused.pdf: a Type3 font, an embedded and an unknown font without
//   /Widths, none of them used. The text is in an MMType1 font whose /Widths
//   hold a null for a code that is not shown.

// Helvetica, 32 to 126, from the AFM file.
const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667, 611, 778,
  722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278,
  278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
  556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const helveticaWidths = (first, last) => ({
  FirstChar: first,
  LastChar: last,
  Widths: HELVETICA.slice(first - 32, last - 31),
});

const font = (baseFont, extra = {}) => ({
  Type: "/Font",
  Subtype: "/Type1",
  BaseFont: baseFont,
  Encoding: "/WinAnsiEncoding",
  ...extra,
});

const descriptor = (name, extra = {}) => ({
  Type: "/FontDescriptor",
  FontName: name,
  Flags: 32,
  FontBBox: [-166, -225, 1000, 931],
  ItalicAngle: 0,
  Ascent: 718,
  Descent: -207,
  CapHeight: 718,
  StemV: 88,
  ...extra,
});

export default function ({ writeFixture, basePageObjects, pdfString }) {
  // `lines` of a page: [font resource name, shown string in PDF syntax, operators before it].
  const lineContent = (lines) =>
    "BT\n" +
    lines
      .map(([name, shown, before = ""], i) => `/${name} 24 Tf\n${before}1 0 0 1 72 ${700 - 40 * i} Tm\n${shown} Tj\n`)
      .join("") +
    "ET\n";

  // Pages take 3, 4, 5, …; their contents 13, 14, …; everything else from 20.
  const write = (name, pages, objects) =>
    writeFixture(name, {
      objects: [
        { id: 1, value: { Type: "/Catalog", Pages: { ref: [2, 0] } } },
        { id: 2, value: { Type: "/Pages", Count: pages.length, Kids: pages.map((_, i) => ({ ref: [3 + i, 0] })) } },
        ...pages.map(({ resources }, i) => basePageObjects({ pageId: 3 + i, pagesId: 2, contentId: 13 + i, resources })),
        ...pages.map(({ content }, i) => ({ id: 13 + i, stream: { dict: {}, data: content } })),
        ...objects.sort((a, b) => a.id - b.id),
      ],
      trailer: { Root: { ref: [1, 0] } },
    });
  const fontsOf = (count, firstId = 20) =>
    Object.fromEntries(Array.from({ length: count }, (_, i) => [`F${i + 1}`, { ref: [firstId + i, 0] }]));

  const oneNull = helveticaWidths(32, 126);
  oneNull.Widths["Z".charCodeAt(0) - 32] = null;
  write(
    "fonts-unused.pdf",
    [{ resources: { Font: fontsOf(4) }, content: lineContent([["F1", "(Will pay Nora in May)"]]) }],
    [
      { id: 20, value: { ...font("/DemoMM_400_600_", oneNull), Subtype: "/MMType1" } },
      {
        id: 21,
        value: {
          Type: "/Font",
          Subtype: "/Type3",
          FontBBox: [0, 0, 750, 750],
          FontMatrix: [0.001, 0, 0, 0.001, 0, 0],
          CharProcs: { square: { ref: [30, 0] } },
          Encoding: { Type: "/Encoding", Differences: [97, "/square"] },
          FirstChar: 97,
          LastChar: 97,
          Widths: [1000],
          Resources: {},
        },
      },
      { id: 22, value: font("/ABCDEF+DemoSans", { FontDescriptor: { ref: [31, 0] } }) },
      { id: 23, value: font("/DemoSans") },
      { id: 30, stream: { dict: {}, data: "1000 0 0 0 750 750 d1\n0 0 750 750 re\nf\n" } },
      { id: 31, value: descriptor("/ABCDEF+DemoSans", { FontFile3: { ref: [32, 0] } }) },
      { id: 32, stream: { dict: { Subtype: "/Type1C" }, data: "not a font program\n" } },
    ],
  );
}
