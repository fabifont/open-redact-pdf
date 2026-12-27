// Fixtures: finding the text a reader sees.
//
// Every page is 400 x 300. The Latin font is Helvetica with its AFM widths
// written out, so a test can work out where a glyph has to be, and with a few
// glyphs that only /Differences reaches.

// Helvetica AFM advances of codes 32 to 126.
const HELVETICA = [
  278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
  556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
  611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
  667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
  222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const width = (character) => HELVETICA[character.charCodeAt(0) - 32];

const ref = (id) => ({ ref: [id, 0] });

// Codes 1 to 8, with their AFM advances.
const EXTRA = [
  ["/fi", 500],
  ["/fl", 500],
  ["/acute", 333],
  ["/dieresis", 333],
  ["/quoteright", 222],
  ["/endash", 556],
  ["/uni00E9", 556],
  ["/dotlessi", 278],
];

const helvetica = {
  id: 5,
  value: {
    Type: "/Font",
    Subtype: "/Type1",
    BaseFont: "/Helvetica",
    Encoding: {
      Type: "/Encoding",
      BaseEncoding: "/WinAnsiEncoding",
      Differences: [1, ...EXTRA.map(([name]) => name), 11, "/nonesuch"],
    },
    FirstChar: 0,
    LastChar: 126,
    Widths: [0, ...EXTRA.map(([, advance]) => advance), ...Array(23).fill(0), ...HELVETICA],
  },
};

export default function ({ writeFixture }) {
  const page = (name, content, fonts = {}, objects = [], entries = {}) =>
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
            Resources: { Font: { F1: ref(5), ...fonts } },
            ...entries,
          },
        },
        { id: 4, stream: { dict: {}, data: `BT\n${content.join("\n")}\nET\n` } },
        helvetica,
        ...objects,
      ],
      trailer: { Root: ref(1) },
    });

  // One Tj for each glyph and the pen moved in between, the way Chromium
  // writes CSS letter-spacing. `place` gives the x of each glyph.
  const glyphByGlyph = (text, y, place) => {
    let pen = 40;
    let x = 40;
    const operations = [`1 0 0 1 40 ${y} Tm`];
    [...text].forEach((character, index) => {
      const at = place(character, index, pen);
      operations.push(`${Number((at - x).toFixed(4))} 0 Td (${character}) Tj`);
      x = at;
      pen = at;
    });
    return operations.join("\n");
  };
  const tracked = (text, y, size, tracking) => {
    let next = 40;
    return glyphByGlyph(text, y, (character) => {
      const at = next;
      next += (width(character) * size) / 1000 + tracking;
      return at;
    });
  };
  const boxed = (text, y, size, pitch) =>
    glyphByGlyph(
      text,
      y,
      (character, index) => 40 + index * pitch + (pitch - (width(character) * size) / 1000) / 2,
    );

  page("letter-spacing.pdf", [
    "/F1 16 Tf",
    // 2.25 pt after each glyph, spaces included.
    tracked("Nora Quist", 250, 16, 2.25),
    // A quarter em between letters, and no space glyph between the words.
    "1 0 0 1 40 220 Tm",
    "[(V) -250 (A) -250 (L) -250 (E) -528 (D) -250 (U) -250 (N) -250 (E)] TJ",
    // A form with a box of 14 pt for each character.
    "/F1 12 Tf",
    boxed("47110815", 190, 12, 14),
    boxed("LINUS", 170, 12, 14),
    // Figures that may be a number or three numbers.
    "1 0 0 1 40 150 Tm",
    "[(1) -278 (2) -278 (3)] TJ",
    // Character spacing.
    "3 Tc 1 0 0 1 40 130 Tm (Meadow Lane) Tj 0 Tc",
    // Spaces that are only gaps: words, and the signs of a formula.
    "1 0 0 1 40 110 Tm",
    "[(Harbor) -278 (Nine)] TJ",
    "1 0 0 1 40 90 Tm",
    "[(a) -278 (=) -278 (b) -222 (+) -222 (c)] TJ",
  ]);

  page("ligatures-and-quotes.pdf", [
    "/F1 20 Tf",
    "1 0 0 1 40 240 Tm (Grif\\001n Dune \\002ower) Tj",
    "1 0 0 1 40 200 Tm (O\\005Dell Lena\\006Mae) Tj",
    "1 0 0 1 40 160 Tm (Ren\\007e Vale) Tj",
  ]);

  // Accents as TeX sets them: the accent, a move back, the letter. Over a
  // capital the accent is raised.
  page("accents-over-letters.pdf", [
    "/F1 20 Tf",
    // e 556, acute 333: 111.5 to each side.
    "1 0 0 1 40 240 Tm [(Ren) -111.5 (\\003) 444.5 (ee Dune)] TJ",
    // E 667, acute 333: 167 to each side.
    "1 0 0 1 40 200 Tm 5 Ts [-167 (\\003) 500] TJ 0 Ts (Emile Vale) Tj",
    // O 778, dieresis 333: 222.5 to each side.
    "1 0 0 1 40 160 Tm 5 Ts [-222.5 (\\004) 555.5] TJ 0 Ts (Odon Quist) Tj",
    // dotlessi 278, acute 333: 27.5 over on each side.
    "1 0 0 1 40 120 Tm [(Mar) 27.5 (\\003) 305.5 (\\010a Lane)] TJ",
  ]);

  page("slanted-font-matrix.pdf", [
    "/F1 14 Tf",
    "1 0 0.4 1 40 240 Tm (Pay Nora Quist today) Tj",
    // The words are apart by a gap, which the slant must not hide.
    "1 0 0.4 1 40 200 Tm [(Linus) -278 (Vale)] TJ",
  ]);

  page(
    "symbol-text.pdf",
    [
      "/F2 20 Tf 1 0 0 1 40 240 Tm (abgd WS) Tj",
      "/F3 20 Tf 1 0 0 1 40 200 Tm (47 !\\254) Tj",
      "/F1 20 Tf 1 0 0 1 40 160 Tm (Nora Quist) Tj",
    ],
    { F2: ref(6), F3: ref(7) },
    [
      { id: 6, value: { Type: "/Font", Subtype: "/Type1", BaseFont: "/Symbol" } },
      { id: 7, value: { Type: "/Font", Subtype: "/Type1", BaseFont: "/ZapfDingbats" } },
    ],
  );

  // A tab between two words and a code without a glyph inside a word, both
  // without a width.
  page("tab-in-text.pdf", [
    "/F1 20 Tf",
    "1 0 0 1 40 240 Tm (Name\\tNora Quist) Tj",
    "1 0 0 1 40 200 Tm (Lin\\013us Vale) Tj",
  ]);

  page("line-end-hyphens.pdf", [
    "/F1 20 Tf",
    "1 0 0 1 40 240 Tm (Paid by Jean-) Tj",
    "1 0 0 1 40 210 Tm (Pierre Vale, 079-) Tj",
    "1 0 0 1 40 180 Tm (555 Dune, Over-) Tj",
    "1 0 0 1 40 150 Tm (flow) Tj",
  ]);

  // Letter-spaced and kerned, one Tj for each glyph as Chromium writes it.
  // The kerning is that of the Helvetica AFM file.
  const KERNING = { VA: -80, AV: -70, TA: -120, AT: -120, Ta: -120, To: -120, Ve: -80 };
  KERNING.TO = KERNING.OT = KERNING.OV = KERNING.VO = KERNING.DA = -40;
  const kerned = (text, y, size, tracking) => {
    let next = 40;
    return glyphByGlyph(text, y, (character, index) => {
      const at = next;
      const kern = KERNING[text.slice(index, index + 2)] ?? 0;
      next += ((width(character) + kern) * size) / 1000 + tracking;
      return at;
    });
  };
  page("kerned-letter-spacing.pdf", [
    "/F1 10 Tf",
    kerned("VALERIA", 280, 10, 1),
    kerned("TOTAL DATE", 260, 10, 1.2),
    kerned("Tavola Vela", 240, 10, 1.5),
    kerned("AVATAR To", 220, 10, 2),
    // A column 6 pt after a spaced cell with a space glyph in it, as in a
    // table header: narrower than the glyphs are high.
    kerned("Nora Quist", 200, 10, 2),
    "14 0 Td (V) Tj 7.87 0 Td (A) Tj 8.67 0 Td (L) Tj 7.56 0 Td (E) Tj",
    // Narrow spaces between words that are not spaced.
    "1 0 0 1 40 180 Tm",
    "[(Meadow) -200 (Lane) -200 (Dune)] TJ",
  ]);

  // The same on lines that do not run across the page, with raised accents.
  const spacedTurned = (text) =>
    `[${[...text].map((c, i) => `(${c}) ${-260 - (KERNING[text.slice(i, i + 2)] ?? 0)}`).join(" ")}] TJ`;
  const turned = (rotate) =>
    page(
      `letter-spacing-rotate-${rotate}.pdf`,
      [
        "/F1 12 Tf",
        `1 0 0 1 40 260 Tm ${spacedTurned("Linus")}`,
        `1 0 0 1 140 260 Tm ${spacedTurned("VALE")}`,
        // E 667, acute 333: 167 to each side.
        "1 0 0 1 40 220 Tm 3 Ts [-167 (\\003) 500] TJ 0 Ts (Emile Dune) Tj",
        // A line up the page.
        `0 1 -1 0 300 60 Tm ${spacedTurned("Quist")}`,
      ],
      {},
      [],
      { Rotate: rotate },
    );
  turned(90);
  turned(270);

  // Word spaces as Ghostscript writes them: the Tc of a string of two glyphs,
  // taken back before the next one. And a space glyph that Tc and Tw leave
  // no room for.
  page("word-space-in-tc.pdf", [
    "/F1 20 Tf",
    "1 0 0 1 40 240 Tm (W) Tj 5.56 Tc (eo) Tj 0 Tc [278 (ffer VAL)] TJ",
    "5.56 Tc (E4) Tj 0 Tc [278 (711)] TJ",
    // A word of one letter has such a space on both sides.
    "1 0 0 1 40 160 Tm (Pai) Tj 5.56 Tc (dab) Tj 0 Tc [278 (ill)] TJ",
    // The space is 5.56 wide, and 2.7 + 1.82 + 2.7 go off it.
    "1 0 0 1 40 200 Tm (AV) Tj -2.7 Tc -1.82 Tw (A T) Tj 0 Tc 0 Tw (AR Dune) Tj",
  ]);
}
