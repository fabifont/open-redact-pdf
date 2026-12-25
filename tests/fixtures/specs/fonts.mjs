// Fixtures: fonts, their widths and their encodings.
//
// Every line is drawn at 24pt from x 72, the first at y 700 and each next one
// 40pt lower. The names in them are invented. Pages the engine refuses, and
// pages whose text the oracles of tests/differential read otherwise on
// purpose, are built in tests/integration/redact_fonts.rs instead.
//
// - std14-no-widths.pdf: one line in each Latin standard font and in three
//   aliases, no /Widths anywhere.
// - std14-encodings.pdf: Helvetica without /Widths under /Differences and
//   under MacRomanEncoding.
// - widths-missing-width.pdf: codes outside /FirstChar../LastChar, below it on
//   the first line and above it on the second, with /MissingWidth.
// - fonts-unused.pdf: a Type3 font, an embedded and an unknown font without
//   /Widths, none of them used. The text is in an MMType1 font whose /Widths
//   hold a null for a code that is not shown.
// - type0-embedded-cmap.pdf: /Encoding streams. Page 1 maps two-byte ASCII
//   codes to CIDs 32 lower, page 2 one-byte codes to the same CIDs under Tw.
// - tounicode-layouts.pdf: one ToUnicode CMap per page, each laid out in
//   another legal way: all on one line, CR line ends, an array split over
//   lines, a ligature written as a range, /ToUnicode given as a name.

const LATIN_FONTS = [
  ["/Helvetica", "Nora"],
  ["/Helvetica-BoldOblique", "Otto"],
  ["/Times-Roman", "Ivan"],
  ["/Times-Bold", "Lena"],
  ["/Times-Italic", "Milo"],
  ["/Times-BoldItalic", "Vera"],
  ["/Courier-Bold", "Hugo"],
  ["/Arial,Bold", "Rita"],
  ["/TimesNewRomanPSMT", "Emil"],
  ["/CourierNew", "Jana"],
];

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

const hex = (text, unit = 1, shift = 0) =>
  `<${[...text].map((c) => (c.charCodeAt(0) + shift).toString(16).toUpperCase().padStart(unit * 2, "0")).join("")}>`;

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

  write(
    "std14-no-widths.pdf",
    [
      {
        resources: { Font: fontsOf(LATIN_FONTS.length) },
        content: lineContent(LATIN_FONTS.map(([, who], i) => [`F${i + 1}`, pdfString(`Will pay ${who} in May`)])),
      },
    ],
    LATIN_FONTS.map(([baseFont], i) => ({ id: 20 + i, value: font(baseFont) })),
  );

  write(
    "std14-encodings.pdf",
    [
      {
        resources: { Font: fontsOf(2) },
        content: lineContent([
          ["F1", "(W@ll p#y Nora @n May)"],
          ["F2", "(\\216\\216 Ivan in May)"],
        ]),
      },
    ],
    [
      {
        id: 20,
        value: font("/Helvetica", {
          Encoding: { Type: "/Encoding", BaseEncoding: "/WinAnsiEncoding", Differences: [35, "/a", 64, "/i"] },
        }),
      },
      { id: 21, value: font("/Helvetica", { Encoding: "/MacRomanEncoding" }) },
    ],
  );

  write(
    "widths-missing-width.pdf",
    [
      {
        resources: { Font: fontsOf(2) },
        content: lineContent([
          ["F1", "(Will pay Nora in May)"],
          ["F2", "(Will pay Otto in May)"],
        ]),
      },
    ],
    [
      {
        id: 20,
        value: font("/Helvetica", { ...helveticaWidths(65, 122), FontDescriptor: { ref: [30, 0] } }),
      },
      {
        id: 21,
        value: font("/Helvetica", { ...helveticaWidths(32, 109), FontDescriptor: { ref: [31, 0] } }),
      },
      { id: 30, value: descriptor("/Helvetica", { MissingWidth: 278 }) },
      { id: 31, value: descriptor("/Helvetica", { MissingWidth: 500 }) },
    ],
  );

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

  // Composite fonts whose CID n is the glyph of ASCII code n + 32.
  const cidSystemInfo = { Registry: "Adobe", Ordering: "Identity", Supplement: 0 };
  const codeMap = (body) => ({
    dict: { Type: "/CMap", CMapName: "/ORP-Demo", CIDSystemInfo: cidSystemInfo, WMode: 0 },
    data: `/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapName /ORP-Demo def\n/CMapType 1 def\n/WMode 0 def\n${body}endcmap\nend\nend\n`,
  });
  const wide = "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n1 begincidrange\n<0020> <007E> 0\nendcidrange\n";
  const narrow = "1 begincodespacerange\n<00> <FF>\nendcodespacerange\n1 begincidrange\n<20> <7E> 0\nendcidrange\n";
  const composite = (encodingId, toUnicodeId) => ({
    Type: "/Font",
    Subtype: "/Type0",
    BaseFont: "/DemoCIDFont",
    Encoding: { ref: [encodingId, 0] },
    DescendantFonts: [{ ref: [30, 0] }],
    ToUnicode: { ref: [toUnicodeId, 0] },
  });
  write(
    "type0-embedded-cmap.pdf",
    [
      [hex("Will pay Nora in May", 2)],
      [hex("Will pay Ivan in May"), "6 Tw\n"],
    ].map(([text, before], i) => ({
      resources: { Font: { F1: { ref: [20 + i, 0] } } },
      content: lineContent([["F1", text, before]]),
    })),
    [
      { id: 20, value: composite(40, 50) },
      { id: 21, value: composite(41, 51) },
      {
        id: 30,
        value: {
          Type: "/Font",
          Subtype: "/CIDFontType2",
          BaseFont: "/DemoCIDFont",
          CIDSystemInfo: cidSystemInfo,
          DW: 1000,
          W: [0, HELVETICA],
        },
      },
      { id: 40, stream: codeMap(wide) },
      { id: 41, stream: codeMap(narrow) },
      { id: 50, stream: { dict: {}, data: "begincmap\n1 beginbfrange\n<0020> <007E> <0020>\nendbfrange\nendcmap\n" } },
      { id: 51, stream: { dict: {}, data: "begincmap\n1 beginbfrange\n<20> <7E> <0020>\nendbfrange\nendcmap\n" } },
    ],
  );

  // The text is drawn with every code one higher than its character, so that
  // only a CMap that was read gives the words back.
  const pairs = Array.from({ length: 91 }, (_, i) => [hex(String.fromCharCode(33 + i)), hex(String.fromCharCode(32 + i), 2)]);
  const layouts = [
    `begincmap 91 beginbfchar ${pairs.flat().join(" ")} endbfchar endcmap`,
    `begincmap\r91 beginbfchar\r${pairs.map((pair) => pair.join(" ")).join("\r")}\rendbfchar\rendcmap\r`,
    `begincmap\n1 beginbfrange\n<21> <7B> [\n${pairs.map(([, text]) => text).join("\n")}\n]\nendbfrange\nendcmap\n`,
    "begincmap\n2 beginbfrange\n<21> <7B> <0020>\n<7C> <7C> <00660069>\nendbfrange\nendcmap\n",
  ];
  const names = ["Nora", "Ivan", "Lena", "Milo", "Vera"];
  const shifted = {
    FirstChar: 33,
    LastChar: 124,
    // The last code is the ligature.
    Widths: [...HELVETICA.slice(0, 91), 500],
  };
  write(
    "tounicode-layouts.pdf",
    [...layouts, null].map((layout, i) => ({
      resources: { Font: { F1: { ref: [20 + i, 0] } } },
      content: lineContent([
        ["F1", layout ? hex(`Will pay ${names[i]} in May`, 1, 1) : pdfString(`Will pay ${names[i]} in May`)],
      ]),
    })),
    [
      ...layouts.map((_, i) => ({
        id: 20 + i,
        value: font("/DemoSans", { ...shifted, ToUnicode: { ref: [30 + i, 0] } }),
      })),
      { id: 24, value: font("/Helvetica", { ...helveticaWidths(32, 126), ToUnicode: "/Identity-H" }) },
      ...layouts.map((data, i) => ({ id: 30 + i, stream: { dict: {}, data } })),
    ],
  );
}
