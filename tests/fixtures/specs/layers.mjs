// Fixtures: page content divided over several streams, and optional content
// that is hidden.
//
// Pages are 400 x 300 and the font is Helvetica at 20 pt with its own
// /Widths. Every page shows "Dock Lane" at (40, 240) and "Nine" at (40, 40).
// Whatever is hidden says "Harbor" or paints between y = 190 and 220, where
// nothing visible is unless the page says so. The words are, in 1/1000 em:
//
//   Dock 2278, space 278, Harbor 3056, Nine 2056, Lane 2224
//
// Object 20 is a layer that is off, 21 one that is on, and every page calls
// them /Off and /On.

const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

const ref = (id) => ({ ref: [id, 0] });
const OFF = ref(20);
const ON = ref(21);
const names = { Off: OFF, On: ON };
const font = { F1: ref(3) };

const text = (words, x, y) => `BT\n/F1 20 Tf\n${x} ${y} Td\n(${words}) Tj\nET\n`;
const first = text("Dock Lane", 40, 240);
const last = text("Nine", 40, 40);
const word = text("Harbor", 40, 200);
const hide = (content) => `/OC /Off BDC\n${content}EMC\n`;

const form = (id, data, more = {}) => ({
  id,
  stream: {
    dict: { Type: "/XObject", Subtype: "/Form", BBox: [0, 0, 400, 300], ...more },
    data,
  },
});
const own = { Resources: { Font: font, Properties: names } };
const image = (id, more = {}) => ({
  id,
  stream: {
    dict: {
      Type: "/XObject",
      Subtype: "/Image",
      Width: 1,
      Height: 1,
      BitsPerComponent: 8,
      ColorSpace: "/DeviceGray",
      Filter: "/ASCIIHexDecode",
      ...more,
    },
    data: "40>",
  },
});

export default function ({ writeFixture }) {
  // One page per entry: { parts, resources, page }. `parts` are the streams
  // of its content, each a string or the number of an object.
  const pages = (name, contents, { objects = [], hidden = true } = {}) => {
    let next = 100;
    const all = [];
    const kids = contents.map(({ parts, resources = {}, page = {} }) => {
      const id = next++;
      const streams = parts.map((data) => {
        if (typeof data === "number") {
          return ref(data);
        }
        all.push({ id: next, stream: { dict: {}, data } });
        return ref(next++);
      });
      const { Properties = {}, ...others } = resources;
      all.push({
        id,
        value: {
          Type: "/Page",
          Parent: ref(2),
          MediaBox: [0, 0, 400, 300],
          Contents: streams,
          Resources: {
            Font: font,
            ...(hidden && { Properties: { ...names, ...Properties } }),
            ...others,
          },
          ...page,
        },
      });
      return ref(id);
    });
    writeFixture(name, {
      objects: [
        {
          id: 1,
          value: {
            Type: "/Catalog",
            Pages: ref(2),
            ...(hidden && { OCProperties: { OCGs: [OFF, ON], D: { OFF: [OFF] } } }),
          },
        },
        { id: 2, value: { Type: "/Pages", Kids: kids, Count: kids.length } },
        {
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
        },
        ...(hidden
          ? [
              { id: 20, value: { Type: "/OCG", Name: "(Draft)" } },
              { id: 21, value: { Type: "/OCG", Name: "(Final)" } },
            ]
          : []),
        ...objects,
        ...all,
      ],
      trailer: { Root: ref(1) },
    });
  };
  const divided = (...parts) => ({ parts });

  // The streams of a page are one content (ISO 32000-1 7.8.2). No layers
  // here; "Harbor" is visible, at (40, 200) where the page does not say more.
  pages(
    "contents-divided.pdf",
    [
      // 0: between the operand and its operator.
      divided(`${first}BT\n/F1 20 Tf\n40 200 Td\n(Harbor)`, `Tj\nET\n${last}`),
      // 1: between two operands.
      divided(`${first}BT\n/F1 20 Tf\n40 `, `200 Td\n(Harbor) Tj\nET\n${last}`),
      // 2: in the array of a TJ, after a number. Harbor is 14 pt further.
      divided(`${first}BT\n/F1 20 Tf\n40 200 Td\n[-700 `, `(Harbor)] TJ\nET\n${last}`),
      // 3: a text object through three streams.
      divided(`${first}BT\n/F1 20 Tf`, "40 200 Td", `(Harbor) Tj\nET\n${last}`),
      // 4: a state saved in one and restored in the next, with a scale.
      divided(
        `${first}q\n0.5 0 0 0.5 0 0 cm\n`,
        `BT\n/F1 40 Tf\n80 400 Td\n(Harbor) Tj\nET\nQ\n${last}`,
      ),
      // 5: marked content with its replacement text.
      divided(
        `${first}/Span << /ActualText (Harbor)`,
        ">> BDC\nBT\n/F1 20 Tf\n40 200 Td\n(Harbor)",
        `Tj\nET\nEMC\n${last}`,
      ),
      // 6: a path, a frame around "Harbor", and the two halves of its paint.
      divided(
        `${first}${word}38 194 m\n104 194 l\n104 218 l`,
        `38 218 l\nh\n`,
        `S\n${last}`,
      ),
      // 7: the entries of an inline image, 12 pt wide, right of "Harbor".
      divided(
        `${first}${word}q\n12 0 0 12 110 200 cm\nBI\n/W 1\n/H 1`,
        `/BPC 8 /CS /G /F /AHx\nID 40>\nEI\nQ\n${last}`,
      ),
      // 8: one stream twice, the second time 100 pt lower, and an empty one.
      { parts: [90, "", 90, text("Nine", 40, 240)] },
    ],
    {
      hidden: false,
      objects: [{ id: 90, stream: { dict: {}, data: `${first}${word}1 0 0 1 0 -100 cm\n` } }],
    },
  );

  // A hidden layer over the same places.
  pages(
    "layers-divided.pdf",
    [
      // 0, 1: through two streams and through three.
      divided(`${first}/OC /Off BDC\n${word}`, `${text("Harbor", 200, 200)}EMC\n${last}`),
      divided(`${first}/OC /Off BDC\n`, word, `0 190 200 4 re\nf\nEMC\n${last}`),
      // 2: divided before the operators of the mark.
      divided(`${first}/OC /Off `, `BDC\n${word}`, `EMC\n${last}`),
      // 3: a text object that begins before the layer and ends after it,
      // with the font and the lines the visible text needs.
      divided(
        `${first}BT\n/OC /Off BDC\n/F1 20 Tf\n40 200 Td\n[(Har) 10`,
        `(bor)] TJ\n0 -160 Td\nEMC\n(Nine)`,
        `Tj\nET\n`,
      ),
      // 4: a path.
      divided(`${first}/OC /Off BDC\n40 200 m\n100 200 l`, `100 210 l\nh f\nEMC\n${last}`),
      // 5: a layer that is on, in the hidden one.
      divided(`${first}/OC /Off BDC\n/OC /On BDC\n${word}`, `EMC\n${word}EMC\n`, last),
      // 6: the hidden one in a layer that is on, and in other marks.
      divided(`/OC /On BDC\n${first}/Span BMC\n/OC /Off BDC\n${word}`, `EMC\nEMC\n${last}EMC\n`),
      // 7, 8: one content for two pages, of which only the first hides it.
      { parts: [90, last] },
      { parts: [90, last], resources: { Properties: { Off: ON } } },
      // 9: hidden to the end of the page.
      divided(`${first}${last}/OC /Off BDC\n`, word),
      // 10: more ends than beginnings before it.
      divided(`EMC\n${first}`, `/OC /Off BDC\n${word}`, `EMC\n${last}`),
    ],
    { objects: [{ id: 90, stream: { dict: {}, data: `${first}${hide(word)}` } }] },
  );

  // What a hidden layer sets stays set: its operators paint nothing and
  // count all the same. That goes for the pen as well, but Ghostscript does
  // not move it for hidden text; see redact_layers.rs.
  pages("layers-state.pdf", [
    // 0: the font, for "Nine".
    divided(`${first}${hide(word)}BT\n40 40 Td\n(Nine) Tj\nET\n`),
    // 1: the matrix. "Nine" is at (60, 40).
    divided(`${first}${hide(`1 0 0 1 20 0 cm\n${word}`)}${last}`),
    // 2: a state it restores. "Nine" is at (40, 40) again.
    divided(`${first}q\n1 0 0 1 20 0 cm\n${hide(`Q\n${word}`)}${last}`),
    // 3: a clip that leaves of a gray square only its left half.
    divided(
      `${first}q\n${hide(`200 40 20 40 re\nW n\n${word}`)}0.5 g\n200 40 40 40 re\nf\nQ\n${last}`,
    ),
    // 4: the same clip by a path that is also filled.
    divided(`${first}q\n${hide("200 40 20 40 re\nW f\n")}0.5 g\n200 40 40 40 re\nf\nQ\n${last}`),
    // 5: a visible path with one side in the layer.
    divided(`${first}200 40 m\n${hide("240 40 l\n240 80 l\n")}200 80 l\nf\n${last}`),
    // 6: a color.
    divided(`${first}${hide(`0.5 g\n${word}`)}200 40 40 40 re\nf\n${last}`),
  ]);

  // Layers in what a page draws, and XObjects that name their layer.
  const pattern = (id, data) => ({
    id,
    stream: {
      dict: {
        Type: "/Pattern",
        PatternType: 1,
        PaintType: 1,
        TilingType: 1,
        BBox: [0, 0, 400, 300],
        XStep: 400,
        YStep: 300,
        Resources: { Properties: names },
      },
      data,
    },
  });
  const drawn = (content, XObject, more = {}) => ({
    parts: [`${first}${content}`, last],
    resources: { XObject, ...more },
  });
  pages(
    "layers-drawn.pdf",
    [
      // 0: a Form with names of its own.
      drawn("/Fm Do\n", { Fm: ref(30) }),
      // 1: one without, which uses those of the page.
      drawn("/Fm Do\n", { Fm: ref(31) }),
      // 2: a Form in a Form.
      drawn("/Fm Do\n", { Fm: ref(32) }),
      // 3, 4: a Form and an image that are hidden where they are drawn.
      drawn(hide("/Fm Do\n"), { Fm: ref(34) }),
      drawn(hide("q\n60 0 0 15 40 200 cm\n/Im Do\nQ\n"), { Im: ref(35) }),
      // 5, 6: a Form and an image with an /OC of their own.
      drawn("/Fm Do\n", { Fm: ref(36) }),
      drawn("q\n60 0 0 15 40 200 cm\n/Im Do\nQ\n", { Im: ref(37) }),
      // 7: an image that is hidden once and shown once, at (200, 40).
      drawn(
        `q\n60 0 0 15 200 40 cm\n/Im Do\nQ\n${hide("q\n60 0 0 15 40 200 cm\n/Im Do\nQ\n")}`,
        { Im: ref(38) },
      ),
      // 8: a tiling pattern that paints two squares, one of them hidden.
      drawn("/Pattern cs\n/Tile scn\n200 40 80 40 re\nf\n", {}, { Pattern: { Tile: ref(39) } }),
      // 9: a mask that leaves the left half of a square.
      drawn(
        "q\n/Mask gs\n200 40 80 40 re\nf\nQ\n",
        {},
        { ExtGState: { Mask: { SMask: { S: "/Luminosity", G: ref(40) } } } },
      ),
      // 10: the appearance of an annotation, a square and a hidden word.
      { parts: [first, last], page: { Annots: [ref(41)] } },
    ],
    {
      objects: [
        form(30, `200 40 40 40 re\nf\n${hide(word)}`, own),
        form(31, `200 40 40 40 re\nf\n${hide(word)}`),
        form(32, "/In Do\n", { Resources: { XObject: { In: ref(33) } } }),
        form(33, `200 40 40 40 re\nf\n${hide(word)}`, own),
        form(34, word, own),
        image(35),
        form(36, word, { ...own, OC: OFF }),
        image(37, { OC: OFF }),
        image(38),
        pattern(39, `200 40 40 40 re\nf\n${hide("240 40 40 40 re\nf\n")}`),
        form(40, `1 g\n200 40 40 40 re\nf\n${hide("240 40 40 40 re\nf\n")}`, {
          Group: { S: "/Transparency", CS: "/DeviceGray" },
          Resources: { Properties: names },
        }),
        {
          id: 41,
          value: {
            Type: "/Annot",
            Subtype: "/Stamp",
            Rect: [200, 40, 320, 220],
            F: 4,
            AP: { N: ref(42) },
          },
        },
        form(42, `200 40 40 40 re\nf\n${hide(text("Harbor", 205, 200))}`, {
          ...own,
          BBox: [200, 40, 320, 220],
        }),
      ],
    },
  );

  // What only a hidden layer draws, through something else that it draws, in
  // objects that the page lists among its resources as well. Nothing visible
  // draws any of it.
  const nested = (inner, more = {}) => ({ XObject: { Fm: ref(inner), In: ref(50) }, ...more });
  const textTile = (id) => ({
    ...pattern(id, word),
    stream: {
      dict: { ...pattern(id, word).stream.dict, Resources: { Font: font } },
      data: word,
    },
  });
  const tiled = "/Pattern cs\n/Tile scn\n40 190 100 30 re\nf\n";
  const masked = "/Mask gs\n40 190 100 30 re\nf\n";
  const fonts = { Resources: { Font: font } };
  pages(
    "layers-listed.pdf",
    [
      // 0, 1: a hidden Form that draws another, by a name of its own and by
      // that of the page.
      { parts: [`${first}${hide("/Fm Do\n")}`, last], resources: nested(51) },
      { parts: [`${first}${hide("/Fm Do\n")}`, last], resources: nested(52) },
      // 2: the same Form in a hidden layer of its own.
      { parts: [`${first}/Fm Do\n`, last], resources: nested(53) },
      // 3, 4: a pattern that shows text, and one whose colour nothing takes
      // back before the next text, which has a colour of its own.
      drawn(hide(`q\n${tiled}Q\n`), {}, { Pattern: { Tile: ref(54) } }),
      drawn(`${hide(tiled)}0 g\n`, {}, { Pattern: { Tile: ref(54) } }),
      // 5: the pattern in a Form.
      drawn("/Fm Do\n", { Fm: ref(55) }, { Pattern: { Tile: ref(54) } }),
      // 6: the group of a soft mask that shows text.
      drawn(
        hide(`q\n${masked}Q\n`),
        {},
        { ExtGState: { Mask: { SMask: { S: "/Luminosity", G: ref(56) } } } },
      ),
      // 7: the mask of a hidden image.
      drawn(hide("q\n60 0 0 15 40 200 cm\n/Im Do\nQ\n"), { Im: ref(57), Mask: ref(58) }),
      // 8: an annotation that draws the Form in a hidden section.
      { parts: [first, last], page: { Annots: [ref(59)] }, resources: nested(51) },
      // 9: a stamp of which only the pressed look is in the hidden layer.
      { parts: [first, last], page: { Annots: [ref(60)] } },
    ],
    {
      objects: [
        form(50, word, fonts),
        form(51, "/In Do\n", { Resources: { XObject: { In: ref(50) } } }),
        form(52, "/In Do\n"),
        form(53, "/In Do\n", { OC: OFF, Resources: { XObject: { In: ref(50) } } }),
        textTile(54),
        form(55, hide(`q\n${tiled}Q\n`), {
          Resources: { Properties: names, Pattern: { Tile: ref(54) } },
        }),
        form(56, `1 g\n${word}`, {
          Group: { S: "/Transparency", CS: "/DeviceGray" },
          ...fonts,
        }),
        image(57, { SMask: ref(58) }),
        image(58),
        {
          id: 59,
          value: {
            Type: "/Annot",
            Subtype: "/Stamp",
            Rect: [40, 190, 140, 220],
            F: 4,
            AP: { N: ref(63) },
          },
        },
        {
          id: 60,
          value: {
            Type: "/Annot",
            Subtype: "/Stamp",
            Rect: [200, 40, 240, 80],
            F: 4,
            AP: { N: ref(61), D: ref(62) },
          },
        },
        form(63, hide("/Fm Do\n"), {
          BBox: [40, 190, 140, 220],
          Resources: { XObject: { Fm: ref(51) }, Properties: names },
        }),
        form(61, "200 40 40 40 re\nf\n", { BBox: [200, 40, 240, 80] }),
        form(62, word, { ...own, OC: OFF }),
      ],
    },
  );

  // Membership dictionaries (8.11.2.2), as objects and written out. The first
  // group of pages hides "Harbor"; the second shows "Dock", which would be
  // hidden if /Off were turned on. poppler ignores /P next to a single group
  // that is not in an array.
  const member = (entries) => ({ Properties: { M: { Type: "/OCMD", ...entries } } });
  const hides = (Properties) => ({
    parts: [`${first}/OC /M BDC\n${word}`, `EMC\n${last}`],
    resources: Properties,
  });
  const shows = (Properties) => ({
    parts: [`/OC /M BDC\n${first}`, `EMC\n${last}`],
    resources: Properties,
  });
  pages(
    "layers-membership.pdf",
    [
      hides({ Properties: { M: ref(22) } }),
      hides(member({ OCGs: [OFF] })),
      hides(member({ OCGs: [OFF, ON], P: "/AllOn" })),
      hides(member({ OCGs: [ON], P: "/AnyOff" })),
      shows(member({ OCGs: [OFF, ON] })),
      shows(member({ OCGs: [OFF], P: "/AllOff" })),
      shows(member({ OCGs: [OFF, ON], P: "/AnyOff" })),
      shows(member({ VE: ["/Not", OFF] })),
    ],
    { objects: [{ id: 22, value: { Type: "/OCMD", OCGs: OFF } }] },
  );
}
