import assert from "node:assert/strict";
import { test } from "node:test";
import { PdfUnsupportedError, PdfVerificationError } from "@fabifont/open-redact-pdf";
import { inPlainWords, explain, remedyLabels } from "../src/refusal.ts";

test("pages and boxes are counted from one", () => {
  assert.equal(inPlainWords("page 0: target 4 removed nothing"), "page 1: box 5 removed nothing");
  assert.equal(inPlainWords("nothing to count"), "nothing to count");
  assert.match(
    inPlainWords("quoted; set stripNavigation to remove them"),
    /tick "Remove bookmarks/
  );
});

test("a refusal with a place offers the box for it", () => {
  const { text, place } = explain(
    new PdfVerificationError({
      kind: "verificationFailed",
      message: "verification failed",
      check: "residue",
      pageIndex: 2,
      reason: "reason",
      area: { x: 200, y: 20, width: 20, height: 21 },
    })
  );
  assert.match(text, /page 3/);
  assert.deepEqual(place, { kind: "rect", pageIndex: 2, x: 200, y: 20, width: 20, height: 21 });
});

test("a refusal an option lifts names the setting", () => {
  for (const [remedy, label] of Object.entries(remedyLabels)) {
    const error = new PdfUnsupportedError({
      kind: "unsupported",
      message: "unsupported feature: page 0: x",
      feature: "page 0: x",
      remedy,
    });
    assert.ok(explain(error).text.includes(label));
    assert.equal(explain(error).detail, "unsupported feature: page 1: x");
  }
});

test("anything else is said as it is", () => {
  assert.equal(explain(new Error("no network")).text, "no network");
  assert.equal(explain("a string").text, "a string");
  assert.match(explain(new WebAssembly.RuntimeError("unreachable")).text, /Reload/);
});
