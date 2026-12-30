import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const repoRoot = resolve(import.meta.dirname, "..");
const wasmPath = resolve(repoRoot, "packages/ts-sdk/vendor/pdf-wasm/pdf_wasm_bg.wasm");
const budgetPath = resolve(repoRoot, "scripts/wasm-size-budget.json");

// Never pass vacuously: a missing bundle means the caller forgot to build, not
// that the bundle is small.
if (!existsSync(wasmPath)) {
  console.error(`wasm bundle not found: ${wasmPath}`);
  console.error("build it first: node scripts/build-wasm.mjs");
  process.exit(1);
}

const budget = JSON.parse(readFileSync(budgetPath, "utf8"));
if (!Number.isInteger(budget.gzipBytes) || budget.gzipBytes <= 0) {
  console.error(`${budgetPath}: gzipBytes must be a positive integer`);
  process.exit(1);
}

const bundle = readFileSync(wasmPath);
const rawBytes = bundle.byteLength;
// node zlib at level 9 is the one compressor this budget is expressed in. The
// zlib differs between Node versions: Node 26 compresses this bundle about 2%
// smaller than Node 22 and 24 do. The budget is set for the Node that CI runs,
// so a newer Node at a desk shows more room than there is. Brotli is the same
// on every version and is informational only.
const gzipBytes = gzipSync(bundle, { level: 9 }).byteLength;
const brotliBytes = brotliCompressSync(bundle, {
  params: { [constants.BROTLI_PARAM_QUALITY]: 11 },
}).byteLength;
const usedPct = (gzipBytes / budget.gzipBytes) * 100;

// Absolute source paths are embedded in the binary, so the same commit built
// from a different checkout path moves the size by ~100 bytes. That is noise
// against the budget headroom; do not chase it.
const report = [
  `raw     ${format(rawBytes)} bytes`,
  `gzip    ${format(gzipBytes)} bytes (node zlib level 9 on Node ${process.versions.node}, the gated number)`,
  `brotli  ${format(brotliBytes)} bytes (informational)`,
  `budget  ${format(budget.gzipBytes)} bytes gzip, ${usedPct.toFixed(1)}% used`,
];
for (const line of report) {
  console.log(line);
}
writeStepSummary(report);

if (gzipBytes > budget.gzipBytes) {
  const over = gzipBytes - budget.gzipBytes;
  const overPct = ((over / budget.gzipBytes) * 100).toFixed(1);
  console.error("");
  console.error(
    `wasm bundle over budget: ${format(gzipBytes)} gzip bytes against a budget of ` +
      `${format(budget.gzipBytes)} (+${format(over)} bytes, +${overPct}%)`
  );
  console.error(
    "if this growth is intended, raise gzipBytes in scripts/wasm-size-budget.json in the same commit and say why"
  );
  process.exit(1);
}

// No proximity warning: the budget is set with single digit percent headroom by
// design, so a "close to budget" warning would fire on every green run and be
// ignored. The percent used above already says how much room is left.
console.log("");
console.log("wasm bundle is within budget");

function format(value) {
  return value.toString().replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

function writeStepSummary(lines) {
  const summaryPath = process.env.GITHUB_STEP_SUMMARY;
  if (!summaryPath) {
    return;
  }
  appendFileSync(summaryPath, ["### wasm bundle size", "", "```", ...lines, "```", ""].join("\n"));
}
