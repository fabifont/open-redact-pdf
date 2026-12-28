// The examples of the documentation: they typecheck, and the ones that start
// the module run as written.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, test } from "node:test";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import * as sdk from "../dist/index.js";
import { pdf, stream, unpacked } from "./support.mjs";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const dist = join(root, "packages/ts-sdk/dist");
const examples = [
  "README.md",
  "packages/ts-sdk/README.md",
  "docs/getting-started.md",
  "docs/reference/ts-sdk.md",
].map((name) => {
  const blocks = readFileSync(join(root, name), "utf8").matchAll(/```ts\n([^]*?)```/g);
  const [code] = [...blocks].map(([, block]) => block).filter((b) => b.includes("await initWasm"));
  return { name, code };
});

function typeErrors(code) {
  const file = join(dirname(dist), "example.ts");
  const options = {
    ...ts.getDefaultCompilerOptions(),
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    types: [],
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    paths: { "@fabifont/open-redact-pdf": [join(dist, "index.d.ts")] },
  };
  const host = ts.createCompilerHost(options);
  const { getSourceFile, fileExists } = host;
  host.fileExists = (name) => name === file || fileExists(name);
  host.getSourceFile = (name, version) =>
    name === file ? ts.createSourceFile(name, code, version) : getSourceFile(name, version);
  const diagnostics = ts.getPreEmitDiagnostics(ts.createProgram([file], options, host));
  return diagnostics.map(({ messageText }) => ts.flattenDiagnosticMessageText(messageText, "\n"));
}

describe("the examples of the documentation", () => {
  const inputBytes = pdf([
    [1, "<< /Type /Catalog /Pages 2 0 R >>"],
    [2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"],
    [
      3,
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R
         /Resources << /Font << /F1 5 0 R >> >> >>`,
    ],
    [4, stream("", "BT /F1 10 Tf 20 260 Td (Your account is open) Tj ET")],
    [5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"],
  ]);

  for (const { name, code } of examples) {
    test(name, async () => {
      assert.ok(code, "has an example that starts the module");
      const declared = "declare const inputBytes: Uint8Array;\ndeclare const bytes: Uint8Array;\n";
      assert.deepEqual(typeErrors(declared + code), []);

      Object.assign(globalThis, { inputBytes, bytes: inputBytes });
      const runnable = ts
        .transpile(code, { target: "ES2022", module: "ESNext" })
        .replace(
          /"@fabifont\/open-redact-pdf"/,
          JSON.stringify(new URL("../dist/index.js", import.meta.url).href)
        );
      const { output } = await import(
        `data:text/javascript,${encodeURIComponent(`${runnable}\nexport { output };`)}`
      );
      assert.doesNotMatch(unpacked(output), /account/);
      assert.match(sdk.extractText(sdk.openPdf(output), 0).text, /ACCOUNT/);
    });
  }

  test("the function of the migration guide typechecks", () => {
    const guide = readFileSync(join(root, "docs/guides/migrating-to-0.12.md"), "utf8");
    const [, code] = guide.match(/```ts\n(function redact[^]*?)```/);
    const names = "applyRedactions, PdfVerificationError";
    const types = "ApplyReport, PdfHandle, RedactionPlan, RedactionTarget";
    const imports = `import { ${names} } from "@fabifont/open-redact-pdf";
      import type { ${types} } from "@fabifont/open-redact-pdf";\n`;
    assert.deepEqual(typeErrors(`${imports}${code}\nexport { redact };`), []);
  });
});
