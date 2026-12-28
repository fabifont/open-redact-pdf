// Small PDFs and readers for the tests. Nothing here asks the engine.
import { readFileSync } from "node:fs";
import { inflateSync } from "node:zlib";

export function fixture(name) {
  return new Uint8Array(readFileSync(new URL(`../../../tests/fixtures/${name}`, import.meta.url)));
}

/** A PDF of these objects: `[number, body]`, object 1 being the catalog. */
export function pdf(objects, trailer = "") {
  let out = "%PDF-1.7\n";
  const offsets = new Map();
  for (const [number, body] of objects) {
    offsets.set(number, out.length);
    out += `${number} 0 obj\n${body}\nendobj\n`;
  }
  const size = Math.max(...offsets.keys()) + 1;
  const start = out.length;
  out += `xref\n0 ${size}\n`;
  for (let number = 0; number < size; number += 1) {
    const offset = offsets.get(number);
    out +=
      offset === undefined
        ? "0000000000 65535 f \n"
        : `${String(offset).padStart(10, "0")} 00000 n \n`;
  }
  out += `trailer\n<< /Size ${size} /Root 1 0 R ${trailer} >>\nstartxref\n${start}\n%%EOF\n`;
  return new Uint8Array(Buffer.from(out, "latin1"));
}

export function stream(dict, data) {
  return `<< ${dict} /Length ${data.length} >>\nstream\n${data}\nendstream`;
}

/**
 * One page of 300 x 300 with Helvetica of 10 pt: "Nora Quill" on the baseline
 * y = 260 and "Vale Road" on y = 248, both from x = 20, a rule at y = 100 and
 * an 8 x 4 gray image from (200, 200) to (280, 240).
 */
export function sheet({ page = "", image = "/ASCIIHexDecode", objects = [] } = {}) {
  const pixels = image === "/ASCIIHexDecode" ? `${"40".repeat(32)}>` : "no picture";
  return pdf([
    [1, "<< /Type /Catalog /Pages 2 0 R >>"],
    [2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"],
    [
      3,
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R ${page}
         /Resources << /Font << /F1 5 0 R >> /XObject << /Im 6 0 R >> >> >>`,
    ],
    [
      4,
      stream(
        "",
        "BT /F1 10 Tf 20 260 Td (Nora Quill) Tj 0 -12 Td (Vale Road) Tj ET " +
          "20 100 100 2 re f q 80 0 0 40 200 200 cm /Im Do Q"
      ),
    ],
    [5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"],
    [
      6,
      stream(
        `/Type /XObject /Subtype /Image /Width 8 /Height 4 /BitsPerComponent 8
         /ColorSpace /DeviceGray /Filter ${image}`,
        pixels
      ),
    ],
    ...objects,
  ]);
}

/**
 * A sheet with a comment that says "Nora" at (200, 20) to (220, 40), or in
 * another rectangle beside every target.
 */
export function sheetWithComment(rect = "200 20 220 40") {
  return sheet({
    page: "/Annots [10 0 R]",
    objects: [
      [10, `<< /Type /Annot /Subtype /Text /Rect [${rect}] /P 3 0 R /Contents (Ask Nora) >>`],
    ],
  });
}

/** Over the ink of "Nora", 21.67 pt wide in 10 pt Helvetica (722 + 556 + 333 + 556). */
export const overNora = { kind: "rect", pageIndex: 0, x: 20, y: 259, width: 21.6, height: 7 };

/** The file with its Flate streams unpacked, as latin1 text. */
export function unpacked(bytes) {
  const file = Buffer.from(bytes);
  let text = file.toString("latin1");
  for (let at = text.indexOf("stream\n"); at >= 0; at = text.indexOf("stream\n", at + 1)) {
    try {
      text += `\n${inflateSync(file.subarray(at + 7)).toString("latin1")}`;
    } catch {
      // Not a Flate stream.
    }
  }
  return text;
}
