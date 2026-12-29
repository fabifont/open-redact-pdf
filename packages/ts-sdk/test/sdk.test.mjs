// The SDK as an application uses it, over the wasm bundle that is published.
// Needs `pnpm wasm:build` and the `build` script of this package first.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { before, describe, test } from "node:test";
import * as sdk from "../dist/index.js";
import { fixture, overNora, pdf, sheet, sheetWithComment, stream, unpacked } from "./support.mjs";

test("a call before initWasm says so", () => {
  assert.throws(() => sdk.openPdf(sheet()), /Call initWasm\(\) first/);
});

describe("with the module loaded", () => {
  before(() => sdk.initWasm());

  /** Applies a plan and reopens what was saved. */
  function redact(bytes, plan) {
    const handle = sdk.openPdf(bytes);
    const report = sdk.applyRedactions(handle, plan);
    const saved = sdk.savePdf(handle);
    sdk.freePdf(handle);
    return { report, saved, raw: unpacked(saved), after: sdk.openPdf(saved) };
  }

  function thrownBy(run) {
    try {
      run();
    } catch (error) {
      return error;
    }
    return assert.fail("nothing was thrown");
  }

  const text = (handle, page = 0) => sdk.extractText(handle, page).text;
  const leftOf = (handle, letter) =>
    sdk.getPageGlyphs(handle, 0).find((glyph) => glyph.text === letter).bbox.x;

  test("a choice of a form that says the name is warned of behind a reference", () => {
    const field =
      "<< /Type /Annot /Subtype /Widget /FT /Ch /T (a) /Rect [9 9 29 29] /Opt 11 0 R >>";
    const bytes = sheet({
      page: "/Annots [10 0 R]",
      objects: [
        [10, field],
        [11, "[(Otto Vale) (Nora Quill)]"],
      ],
    });
    const { report } = redact(bytes, { targets: [overNora] });
    assert.match(report.warnings.join(), /choices of form fields/);
    assert.doesNotMatch(report.warnings.join(), /Quill/);
  });

  describe("reading", () => {
    test("page size, text, glyphs and search share one space", () => {
      const handle = sdk.openPdf(sheet());
      assert.equal(sdk.getPageCount(handle), 1);
      assert.deepEqual(sdk.getPageSize(handle, 0), { width: 300, height: 300 });

      const page = sdk.extractText(handle, 0);
      assert.equal(page.pageIndex, 0);
      assert.equal(page.text, "Nora Quill\nVale Road");
      assert.deepEqual(
        page.items.map(({ byteStart, byteEnd }) => page.text.slice(byteStart, byteEnd)),
        ["Nora Quill", "Vale Road"]
      );

      const [first] = sdk.getPageGlyphs(handle, 0);
      assert.equal(first.text, "N");
      assert.equal(first.visible, true);
      assert.equal(first.widthUnits, 722);
      assert.equal(first.quad[0].x, 20);

      const [match] = sdk.searchText(handle, 0, "nora");
      assert.equal(match.text, "Nora");
      assert.equal(match.quads.length, 1);
      assert.ok(Math.abs(match.quads[0][1].x - (20 + 21.67)) < 0.01);
    });

    test("a turned page is measured as it is displayed", () => {
      // 400 x 300 in the file, turned by 90.
      const handle = sdk.openPdf(fixture("page-rotate-90.pdf"));
      assert.deepEqual(sdk.getPageSize(handle, 0), { width: 300, height: 400 });
    });

    test("wordBoundary keeps whole words, and a pattern keeps the case", () => {
      const handle = sdk.openPdf(sheet());
      assert.equal(sdk.searchText(handle, 0, "or").length, 1);
      assert.equal(sdk.searchText(handle, 0, "or", { wordBoundary: true }).length, 0);
      assert.equal(sdk.searchRegex(handle, 0, "[A-Z]ora").length, 1);
      assert.equal(sdk.searchRegex(handle, 0, "[A-Z]or", { wordBoundary: true }).length, 0);
    });

    test("signatures are reported", () => {
      const signed = sdk.getSignatures(sdk.openPdf(fixture("signed-approval.pdf")));
      assert.equal(signed.signedCount, 1);
      assert.equal(signed.fields[0].kind, "approval");
      assert.equal(sdk.getSignatures(sdk.openPdf(sheet())).signedCount, 0);
    });
  });

  describe("plan options", () => {
    test("each kind of target removes what it covers", () => {
      const { x, y, width, height } = overNora;
      const points = [
        { x, y },
        { x: x + width, y },
        { x: x + width, y: y + height },
        { x, y: y + height },
      ];
      for (const target of [
        overNora,
        { kind: "quad", pageIndex: 0, points },
        { kind: "quadGroup", pageIndex: 0, quads: [points] },
      ]) {
        const { after, report } = redact(sheet(), { targets: [target] });
        assert.equal(text(after), " Quill\nVale Road", target.kind);
        assert.equal(report.textGlyphsRemoved, 4);
      }
    });

    test("mode decides on the mark and on the rest of the line", () => {
      const quill = leftOf(sdk.openPdf(sheet()), "Q");
      const mark = /1\.000 0\.000 0\.000 rg/;
      const plan = (mode) => ({ targets: [overNora], mode, fillColor: { r: 255, g: 0, b: 0 } });

      const marked = redact(sheet(), plan("redact"));
      assert.match(marked.raw, mark);
      assert.ok(Math.abs(leftOf(marked.after, "Q") - quill) < 0.05);

      const erased = redact(sheet(), plan("erase"));
      assert.doesNotMatch(erased.raw, mark);
      assert.ok(Math.abs(leftOf(erased.after, "Q") - quill) < 0.05);

      const stripped = redact(sheet(), plan("strip"));
      assert.doesNotMatch(stripped.raw, mark);
      assert.ok(Math.abs(leftOf(stripped.after, "Q") - (quill - 21.67)) < 0.05);

      assert.match(redact(sheet(), plan(undefined)).raw, mark, "redact is the default");
    });

    test("a label of the target wins over overlayText", () => {
      const vale = { ...overNora, y: 247 };
      const { after, report } = redact(sheet(), {
        targets: [{ ...overNora, label: "ONE" }, vale],
        overlayText: "TWO",
      });
      assert.match(text(after), /ONE[^]*TWO/);
      assert.equal(report.overlayLabelsApplied, 2);
      assert.deepEqual(report.overlayLabelsClipped, []);
    });

    test("a label that does not fit is named with its target", () => {
      const label = "a label far too long for this box";
      const { report } = redact(sheet(), { targets: [{ ...overNora, label }] });
      assert.deepEqual(report.overlayLabelsClipped, [{ pageIndex: 0, targetIndex: 0 }]);
    });

    test("minGlyphOverlap spares the row a loose box grazes", () => {
      // In 10 pt a letter's box reaches from 2.4 below the baseline to 7.6
      // above it, so "Vale" ends at 255.6 and this box covers a tenth of it.
      const loose = { kind: "rect", pageIndex: 0, x: 20, y: 254.6, width: 21.6, height: 15 };
      const kept = (minGlyphOverlap) =>
        text(redact(sheet(), { targets: [loose], minGlyphOverlap }).after);
      assert.doesNotMatch(kept(undefined), /Vale/);
      assert.doesNotMatch(kept(0.05), /Vale/);
      assert.equal(kept(0.2), " Quill\nVale Road");
    });

    test("removeIntersectingAnnotations is on by default", () => {
      const target = { kind: "rect", pageIndex: 0, x: 199, y: 19, width: 22, height: 22 };
      const gone = redact(sheetWithComment(), { targets: [target] });
      assert.equal(gone.report.annotationsRemoved, 1);
      assert.doesNotMatch(gone.raw, /\/Annot\b/);
      const kept = redact(sheetWithComment(), {
        targets: [target],
        removeIntersectingAnnotations: false,
      });
      assert.equal(kept.report.annotationsRemoved, 0);
      assert.match(kept.raw, /\/Annot\b/);
    });

    test("stripMetadata, stripAttachments and stripNavigation are off by default", () => {
      const cases = [
        ["metadata-attachments.pdf", "stripMetadata", /Metadata Fixture/],
        ["metadata-attachments.pdf", "stripAttachments", /\/EmbeddedFiles\b/],
        ["navigation-text.pdf", "stripNavigation", /\/Outlines\b/],
      ];
      for (const [name, option, trace] of cases) {
        assert.match(redact(fixture(name), { targets: [] }).raw, trace, option);
        assert.doesNotMatch(redact(fixture(name), { targets: [], [option]: true }).raw, trace);
      }
    });
  });

  test("every plan option is met by a test here", () => {
    const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
    // The engine writes this file, so an option it gains shows up here.
    const [, plan] = read("engine-samples.ts").match(/const plan = \{([^]*?)\n\} satisfies/);
    const options = [...plan.matchAll(/^ {2}"(\w+)":/gm)].map(([, name]) => name);
    assert.ok(options.length >= 12, `${options}`);
    for (const option of options) assert.ok(read("sdk.test.mjs").includes(option), option);
  });

  describe("the report", () => {
    test("says what each target removed", () => {
      const rule = { kind: "rect", pageIndex: 0, x: 50, y: 95, width: 20, height: 12 };
      const image = { kind: "rect", pageIndex: 0, x: 210, y: 210, width: 20, height: 20 };
      const comment = { kind: "rect", pageIndex: 0, x: 199, y: 19, width: 22, height: 22 };
      const nothing = { kind: "rect", pageIndex: 0, x: 250, y: 280, width: 5, height: 5 };
      const { report } = redact(sheetWithComment(), {
        targets: [overNora, rule, image, comment, nothing],
      });
      const empty = {
        glyphsRemoved: 0,
        removedText: "",
        pathsRemoved: 0,
        imagesRemoved: 0,
        annotationsRemoved: 0,
      };
      assert.deepEqual(report.targets, [
        { ...empty, planIndex: 0, glyphsRemoved: 4, removedText: "Nora" },
        { ...empty, planIndex: 1, pathsRemoved: 1 },
        { ...empty, planIndex: 2, imagesRemoved: 1 },
        { ...empty, planIndex: 3, annotationsRemoved: 1 },
        { ...empty, planIndex: 4 },
      ]);
      assert.deepEqual(report.warnings, ["page 0: target 4 removed nothing"]);
      assert.equal(report.pagesTouched, 1);
      assert.equal(report.pathPaintsRemoved, 1);
      assert.equal(report.imageDrawsMasked, 1);
      assert.equal(report.annotationsRemoved, 1);
      assert.deepEqual(report.signaturesRemoved, []);
    });

    test("counts an image that is covered whole as removed", () => {
      const { report } = redact(sheet(), {
        targets: [{ kind: "rect", pageIndex: 0, x: 199, y: 199, width: 82, height: 42 }],
      });
      assert.equal(report.imageDrawsRemoved, 1);
      assert.equal(report.imageDrawsMasked, 0);
    });

    test("counts the Forms it copied", () => {
      const bytes = fixture("form-xobject-text.pdf");
      const handle = sdk.openPdf(bytes);
      const { width, height } = sdk.getPageSize(handle, 0);
      const page = { kind: "rect", pageIndex: 0, x: 0, y: 0, width, height };
      assert.ok(redact(bytes, { targets: [page] }).report.formXObjectsRewritten >= 1);
    });

    test("warns of removed text that is still said elsewhere, without saying it", () => {
      const bytes = fixture("navigation-text.pdf");
      const [match] = sdk.searchText(sdk.openPdf(bytes), 0, "Nora");
      const targets = [{ kind: "quadGroup", pageIndex: 0, quads: match.quads }];
      const { report } = redact(bytes, { targets });
      assert.equal(report.warnings.length, 1);
      assert.match(report.warnings[0], /still quoted[^]*stripNavigation/);
      assert.doesNotMatch(report.warnings[0], /Nora/);
      assert.deepEqual(redact(bytes, { targets, stripNavigation: true }).report.warnings, []);
    });
  });

  describe("what no target touches", () => {
    const targets = [{ kind: "rect", pageIndex: 0, x: 80.5, y: 240, width: 42, height: 14 }];

    test("a layer keeps its name and its content", () => {
      const { report, raw } = redact(fixture("layers-named-like-text.pdf"), { targets });
      assert.match(report.warnings.join(), /in the names of layers/);
      assert.equal(report.warnings.length, 1);
      assert.match(raw, /\/OC \/L0 BDC/);
    });

    test("a mark in a Form beside the target is warned of", () => {
      const { report, after } = redact(fixture("marks-in-forms.pdf"), { targets });
      assert.match(report.warnings.join(), /in a Form XObject that no target touches/);
      assert.doesNotMatch(report.warnings.join(), /Nora/);
      assert.doesNotMatch(text(after), /Nora/);
    });

    test("a copy that the page lists is warned of", () => {
      const { report } = redact(fixture("undrawn-resources.pdf"), { targets });
      assert.match(report.warnings.join(), /that the resources of the page list;/);
      assert.doesNotMatch(report.warnings.join(), /Nora/);
    });

    test("a pattern that a stamp borrows stays, and the report says so", () => {
      const over = [{ kind: "rect", pageIndex: 0, x: 59, y: 159, width: 62, height: 42 }];
      const { report } = redact(fixture("borrowed-paint.pdf"), { targets: over });
      assert.match(report.warnings.join(), /tiling pattern: a picture in it .* remains referenced/);
    });

    test("a masked drawing stays when it shows nothing under the target", () => {
      for (const pageIndex of [0, 1]) {
        for (const unsupportedImageFallback of ["error", "remove"]) {
          const over = [{ ...targets[0], pageIndex }];
          const plan = { targets: over, unsupportedImageFallback };
          const { report } = redact(fixture("masked-drawings.pdf"), plan);
          assert.equal(report.textGlyphsRemoved, 4);
          assert.equal(report.warnings.length, 1);
          assert.match(report.warnings[0], /a picture in the soft mask .* is not removed/);
        }
      }
    });

    test("an original kept for a stamp that cannot be read is explained", () => {
      const over = [{ kind: "rect", pageIndex: 0, x: 299, y: 159, width: 62, height: 42 }];
      const source = Buffer.from(fixture("borrowed-by-glyphs.pdf")).toString("latin1");
      const stamp = "BT /T3 40 Tf 0 0 Td ( ) Tj ET";
      assert.ok(source.includes(stamp));
      const broken = Buffer.from(source.replace(stamp, stamp.replace("( )", "( (")), "latin1");
      const { report } = redact(broken, { targets: over });
      assert.match(report.warnings.join(), /are drawn with could not be read/);
    });

    test("a page that names metadata, files and destinations can be stripped of them", () => {
      for (const option of ["stripMetadata", "stripAttachments", "stripNavigation"]) {
        const { after } = redact(fixture("strip-everything.pdf"), { targets, [option]: true });
        assert.equal(sdk.getPageCount(after), 2, option);
      }
    });
  });

  describe("errors", () => {
    /** Checks what holds for every refusal, and the class of this one. */
    function refusal(run, PdfErrorClass, kind) {
      const error = thrownBy(run);
      assert.ok(error instanceof PdfErrorClass, `${error}`);
      assert.ok(error instanceof sdk.PdfError);
      assert.ok(error instanceof Error);
      assert.equal(error.kind, kind);
      assert.equal(error.name, PdfErrorClass.name);
      const details = error.toJSON();
      assert.equal(details.kind, kind);
      assert.equal(details.message, error.message);
      assert.deepEqual(structuredClone(details), details, "can be posted from a worker");
      return error;
    }

    const over = (width, height) => [{ kind: "rect", pageIndex: 0, x: 0, y: 0, width, height }];

    test("parse", () => {
      const bytes = new TextEncoder().encode("no pdf at all");
      refusal(() => sdk.openPdf(bytes), sdk.PdfParseError, "parse");
    });

    test("corrupt", () => {
      const bytes = pdf([
        [1, "<< /Type /Catalog /Pages 2 0 R >>"],
        [2, "<< /Type /Pages /Kids [2 0 R] /Count 1 >>"],
      ]);
      refusal(() => sdk.openPdf(bytes), sdk.PdfCorruptError, "corrupt");
    });

    test("missingObject", () => {
      const bytes = pdf([[1, "<< /Type /Catalog /Pages 9 0 R >>"]]);
      refusal(() => sdk.openPdf(bytes), sdk.PdfMissingObjectError, "missingObject");
    });

    const encrypted = () =>
      pdf(
        [
          [1, "<< /Type /Catalog /Pages 2 0 R >>"],
          [2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"],
          [3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 9 9] /Contents 4 0 R >>"],
          [4, stream("", "q Q")],
          [
            5,
            `<< /Filter /Standard /V 1 /R 2 /P -4 /O <${"11".repeat(32)}> /U <${"22".repeat(32)}> >>`,
          ],
        ],
        "/Encrypt 5 0 R /ID [<33> <33>]"
      );

    test("invalidPassword", () => {
      const bytes = encrypted();
      const kind = "invalidPassword";
      refusal(() => sdk.openPdf(bytes), sdk.PdfPasswordError, kind);
      refusal(() => sdk.openPdfWithPassword(bytes, "wrong"), sdk.PdfPasswordError, kind);
    });

    test("invalidPageIndex", () => {
      const handle = sdk.openPdf(sheet());
      const calls = [
        () => sdk.getPageSize(handle, 7),
        () => sdk.extractText(handle, 7),
        () => sdk.getPageGlyphs(handle, 7),
        () => sdk.searchText(handle, 7, "x"),
        () => sdk.searchRegex(handle, 7, "x"),
        () => sdk.applyRedactions(handle, { targets: [{ ...overNora, pageIndex: 7 }] }),
      ];
      for (const run of calls) {
        const error = refusal(run, sdk.PdfPageIndexError, "invalidPageIndex");
        assert.equal(error.pageIndex, 7);
      }
    });

    test("unsupportedOption", () => {
      const handle = sdk.openPdf(sheet());
      const kind = "unsupportedOption";
      refusal(() => sdk.searchRegex(handle, 0, "[a"), sdk.PdfOptionError, kind);
      refusal(() => sdk.searchRegex(handle, 0, "\\n"), sdk.PdfOptionError, kind);
      const plans = [
        { targets: [], minGlyphOverlap: 0.21 },
        { targets: [], minGlyphOverlap: -0.1 },
        { targets: [], minGlyphOverlap: Number.NaN },
        { targets: [{ ...overNora, label: "x" }], mode: "erase" },
        { targets: [overNora], overlayText: "日本" },
        // The file is fine, so a target that is not may not blame it.
        { targets: [{ ...overNora, x: Number.NaN }] },
        { targets: [{ ...overNora, width: Infinity }] },
        { targets: [{ ...overNora, width: 0 }] },
        { targets: [{ ...overNora, x: -1e300, width: 2e300 }] },
        { targets: [{ kind: "quadGroup", pageIndex: 0, quads: [] }] },
      ];
      for (const plan of plans) {
        refusal(() => sdk.applyRedactions(handle, plan), sdk.PdfOptionError, kind);
      }
    });

    test("invalidInput", () => {
      const handle = sdk.openPdf(sheet());
      const plans = [
        undefined,
        {},
        { targets: [{ kind: "circle", pageIndex: 0 }] },
        { targets: [], mode: "hide" },
        { targets: [], fillColor: { r: 256, g: 0, b: 0 } },
        // Names that are not there would otherwise be passed over in silence.
        { targets: [], stripAttachment: true },
        { targets: [], strip_metadata: true },
        { targets: [], fillColor: { r: 0, g: 0, b: 0, a: 0 } },
        { targets: [{ ...overNora, lable: "x" }] },
      ];
      for (const plan of plans) {
        refusal(() => sdk.applyRedactions(handle, plan), sdk.PdfInputError, "invalidInput");
      }
      refusal(
        () => sdk.searchText(handle, 0, "x", { wordBoundary: "yes" }),
        sdk.PdfInputError,
        "invalidInput"
      );
      const unknown = refusal(
        () => sdk.searchRegex(handle, 0, "x", { wholeWord: true }),
        sdk.PdfInputError,
        "invalidInput"
      );
      assert.match(unknown.message, /wholeWord/);
    });

    test("a page index that is none is not taken for page 0", () => {
      const handle = sdk.openPdf(sheet());
      const calls = [
        (page) => sdk.getPageSize(handle, page),
        (page) => sdk.extractText(handle, page),
        (page) => sdk.getPageGlyphs(handle, page),
        (page) => sdk.searchText(handle, page, "x"),
        (page) => sdk.searchRegex(handle, page, "x"),
      ];
      for (const page of [undefined, null, "0", Number.NaN, 0.9, -1, Infinity, 2 ** 32]) {
        for (const run of calls) {
          const error = refusal(() => run(page), sdk.PdfInputError, "invalidInput");
          assert.ok(error.message.includes(String(page)), error.message);
        }
      }
    });

    test("unsupported names the feature, and the option that lifts it", () => {
      const cases = [
        [fixture("signed-approval.pdf"), "allowInvalidatingSignatures", true, /signature/],
        [fixture("ocg-hidden-layer.pdf"), "sanitizeHiddenOcgs", true, /Optional Content/],
        [sheet({ image: "/JPXDecode" }), "unsupportedImageFallback", "remove", /JPXDecode/],
      ];
      for (const [bytes, option, value, feature] of cases) {
        // Over a part of the image, and a corner without anything otherwise.
        const targets = [{ kind: "rect", pageIndex: 0, x: 210, y: 210, width: 20, height: 20 }];
        const handle = sdk.openPdf(bytes);
        const error = refusal(
          () => sdk.applyRedactions(handle, { targets }),
          sdk.PdfUnsupportedError,
          "unsupported"
        );
        assert.match(error.feature, feature);
        assert.equal(error.remedy, option);
        const report = sdk.applyRedactions(handle, { targets, [error.remedy]: value });
        if (option === "allowInvalidatingSignatures") {
          assert.equal(report.signaturesRemoved.length, 1);
          const [{ kind, fieldName }] = report.signaturesRemoved;
          assert.deepEqual([kind, fieldName], ["approval", "Signature1"]);
          assert.equal(sdk.getSignatures(handle).signedCount, 0);
        }
        if (option === "unsupportedImageFallback") {
          assert.equal(report.imageDrawsRemovedUnsupported, 1);
        }
      }
    });

    test("a picture behind a soft mask is refused, and the option lets it go", () => {
      // In a pattern of the mask, in a mask of its own, in a line of the mask.
      for (const x of [45, 145, 245]) {
        const targets = [{ kind: "rect", pageIndex: 0, x, y: 145, width: 30, height: 20 }];
        const handle = sdk.openPdf(fixture("pictures-behind-masks.pdf"));
        const error = refusal(
          () => sdk.applyRedactions(handle, { targets }),
          sdk.PdfUnsupportedError,
          "unsupported"
        );
        assert.match(error.feature, /a picture in the soft mask/);
        assert.equal(error.remedy, "unsupportedImageFallback");
        const report = sdk.applyRedactions(handle, { targets, [error.remedy]: "remove" });
        assert.match(report.warnings.join(), /soft mask .* is not shown any more/);
      }
    });

    test("a mask that a stamp borrows is refused, whatever the option says", () => {
      const targets = [{ kind: "rect", pageIndex: 0, x: 185, y: 165, width: 20, height: 20 }];
      const handle = sdk.openPdf(fixture("borrowed-paint.pdf"));
      const error = refusal(
        () => sdk.applyRedactions(handle, { targets, unsupportedImageFallback: "remove" }),
        sdk.PdfUnsupportedError,
        "unsupported"
      );
      assert.match(error.feature, /other content is drawn with it as well/);
      assert.equal(error.remedy, undefined);
    });

    test("a tree that leads to itself ends, and a name shared too often is refused", () => {
      const names = (objects) => {
        const catalog = "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 11 0 R >> >>";
        const page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R";
        return pdf([
          [1, catalog],
          [2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"],
          [3, `${page} /Resources << /Font << /F1 5 0 R >> >> >>`],
          [4, stream("", "BT /F1 10 Tf 20 260 Td (Nora Quill) Tj ET")],
          [5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"],
          ...objects,
        ]);
      };
      const loop = names([
        [11, "<< /Kids 12 0 R >>"],
        [12, "[<< /Kids 12 0 R >>]"],
      ]);
      const { report } = redact(loop, { targets: [overNora] });
      assert.deepEqual(report.warnings, []);
      const shared = names([
        [11, `<< /Names [${"12 0 R null ".repeat(20_000)}] >>`],
        [12, `(${"\xff".repeat(65_536)})`],
      ]);
      const limited = sdk.openPdfWithLimits(shared, { memory: 64 << 20 });
      const error = refusal(
        () => sdk.applyRedactions(limited, { targets: [overNora] }),
        sdk.PdfLimitError,
        "limitExceeded"
      );
      assert.equal(error.limit, "memory");
    });

    test("a message shows only the beginning of a long name", () => {
      const page = sheet({ image: `/${"Zz".repeat(30_000)}` });
      const targets = [{ kind: "rect", pageIndex: 0, x: 210, y: 210, width: 20, height: 20 }];
      const error = refusal(
        () => sdk.applyRedactions(sdk.openPdf(page), { targets }),
        sdk.PdfUnsupportedError,
        "unsupported"
      );
      assert.match(error.message, /ZzZz/);
      assert.ok(error.message.length < 1500 && error.feature.length < 1500);
    });

    test("unsupported without a remedy names none", () => {
      const handle = sdk.openPdf(fixture("inline-image.pdf"));
      const error = refusal(
        () => sdk.applyRedactions(handle, { targets: over(612, 792) }),
        sdk.PdfUnsupportedError,
        "unsupported"
      );
      assert.equal(error.remedy, undefined);
      assert.equal("remedy" in error.toJSON(), false);
    });

    test("a certificate for a document with a password is unsupported", () => {
      const none = new Uint8Array();
      const error = refusal(
        () => sdk.openPdfWithCertificate(encrypted(), none, none),
        sdk.PdfUnsupportedError,
        "unsupported"
      );
      assert.match(error.feature, /requires a password/);
      // And is not needed for one that is not encrypted.
      assert.equal(sdk.getPageCount(sdk.openPdfWithCertificate(sheet(), none, none)), 1);
    });

    test("verificationFailed gives the place, and a target there completes the plan", () => {
      const handle = sdk.openPdf(sheetWithComment());
      const before = sdk.savePdf(handle);
      const error = refusal(
        () => sdk.applyRedactions(handle, { targets: [overNora] }),
        sdk.PdfVerificationError,
        "verificationFailed"
      );
      assert.equal(error.check, "residue");
      assert.equal(error.pageIndex, 0);
      assert.deepEqual(error.area, { x: 200, y: 20, width: 20, height: 20 });
      assert.match(error.reason, /comment/);
      assert.doesNotMatch(error.message, /Nora/);
      assert.deepEqual(sdk.savePdf(handle), before, "the document is what it was");

      const { pageIndex, area } = error;
      const targets = [overNora, { kind: "rect", pageIndex, ...area }];
      const report = sdk.applyRedactions(handle, { targets });
      assert.equal(report.targets[1].annotationsRemoved, 1);
      assert.doesNotMatch(unpacked(sdk.savePdf(handle)), /Nora/);
    });

    test("limitExceeded names the limit, and leaves the document alone", () => {
      const handle = sdk.openPdfWithLimits(sheet(), { glyphs: 18 });
      const before = sdk.savePdf(handle);
      for (const run of [
        () => sdk.extractText(handle, 0),
        () => sdk.applyRedactions(handle, { targets: [overNora] }),
      ]) {
        const error = refusal(run, sdk.PdfLimitError, "limitExceeded");
        assert.deepEqual([error.limit, error.allowed], ["glyphs", 18]);
      }
      assert.deepEqual(sdk.savePdf(handle), before);
      // "Nora Quill" and "Vale Road" are 19.
      const enough = sdk.openPdfWithLimits(sheet(), { glyphs: 19 });
      assert.equal(sdk.applyRedactions(enough, { targets: [overNora] }).textGlyphsRemoved, 4);
    });

    test("every limit can be set, and is the one that refuses", () => {
      const read = readFileSync(new URL("engine-samples.ts", import.meta.url), "utf8");
      // The engine writes this file, so a limit it gains shows up here.
      const [, limits] = read.match(/const limits = \{([^]*?)\n\} satisfies/);
      const names = [...limits.matchAll(/^ {2}"(\w+)":/gm)].map(([, name]) => name);
      assert.ok(names.length >= 13, `${names}`);
      const everything = { targets: over(300, 300) };
      const part = [{ kind: "rect", pageIndex: 0, x: 210, y: 210, width: 20, height: 20 }];
      for (const name of names) {
        const bytes = name === "formDraws" ? fixture("form-xobject-text.pdf") : sheet();
        const redact = (limits) => {
          const handle = sdk.openPdfWithLimits(bytes, limits);
          sdk.applyRedactions(handle, name === "imageBytes" ? { targets: part } : everything);
        };
        redact({ [name]: Number.MAX_SAFE_INTEGER });
        // What a page brings on top of the steps is no limit by itself.
        const limits = name === "pageSteps" ? { steps: 1000, pageSteps: 0 } : { [name]: 0 };
        const error = refusal(() => redact(limits), sdk.PdfLimitError, "limitExceeded");
        assert.equal(error.limit, name === "pageSteps" ? "steps" : name);
      }
    });

    test("limits that do not exist or are no number are invalidInput", () => {
      for (const limits of [
        undefined,
        { glyph: 5 },
        { glyphs: -1 },
        { glyphs: 1.5 },
        { glyphs: "5" },
        { glyphs: Number.NaN },
        { glyphs: null },
      ]) {
        const open = () => sdk.openPdfWithLimits(sheet(), limits);
        refusal(open, sdk.PdfInputError, "invalidInput");
      }
      const open = (credential) => sdk.openPdfWithLimits(encrypted(), {}, credential);
      refusal(() => open({ certDer: new Uint8Array() }), sdk.PdfInputError, "invalidInput");
      refusal(() => open({ password: "wrong" }), sdk.PdfPasswordError, "invalidPassword");
      // The type allows a limit that is undefined, which is one left out.
      for (const limits of [{}, { glyphs: undefined }]) {
        assert.equal(sdk.getPageCount(sdk.openPdfWithLimits(sheet(), limits)), 1);
      }
    });

    test("a target at the place completes the plan, whatever the comment's rectangle", () => {
      for (const rect of [
        "200 20 200 20",
        "200 20 200 40",
        "200 20 220 20",
        "200.4 20.4 200.6 20.6",
      ]) {
        for (const removeIntersectingAnnotations of [true, false]) {
          const handle = sdk.openPdf(sheetWithComment(rect));
          const plan = (targets) => ({ targets, removeIntersectingAnnotations });
          const { check, pageIndex, area } = refusal(
            () => sdk.applyRedactions(handle, plan([overNora])),
            sdk.PdfVerificationError,
            "verificationFailed"
          );
          assert.equal(check, "residue");
          sdk.applyRedactions(handle, plan([overNora, { kind: "rect", pageIndex, ...area }]));
          assert.doesNotMatch(unpacked(sdk.savePdf(handle)), /Nora/, rect);
        }
      }
    });

    test("what the engine did not throw is passed on as it is", () => {
      const handle = sdk.openPdf(sheet());
      sdk.freePdf(handle);
      const error = thrownBy(() => sdk.getPageCount(handle));
      assert.ok(error instanceof Error);
      assert.ok(!(error instanceof sdk.PdfError));
    });

    test("every class is met by a test above", () => {
      const source = readFileSync(new URL(import.meta.url), "utf8");
      const classes = Object.keys(sdk).filter((name) => /^Pdf\w+Error$/.test(name));
      assert.equal(classes.length, 10);
      for (const name of classes) assert.ok(source.includes(`sdk.${name}`), name);
    });
  });
});
