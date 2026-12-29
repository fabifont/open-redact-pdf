// The examples of the documentation: they typecheck, and the ones that start
// the module run as written.
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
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

  test("the example for encrypted documents typechecks", () => {
    const guide = readFileSync(join(root, "docs/guides/encrypted-pdfs.md"), "utf8");
    const [, code] = guide.match(/```ts\n([^]*?)```/);
    const declared = `declare const bytes: Uint8Array;
      declare const pdfBytes: Uint8Array;
      declare function promptForPassword(): Promise<string>;\n`;
    assert.deepEqual(typeErrors(declared + code), []);
    assert.doesNotMatch(code, /\.message/);
  });
});

describe("the reference", () => {
  const reference = readFileSync(join(root, "docs/reference/ts-sdk.md"), "utf8");

  test("has every function of the package", () => {
    const functions = Object.entries(sdk).filter(
      ([, value]) => typeof value === "function" && !/^class /.test(String(value))
    );
    assert.ok(functions.length >= 15);
    for (const [name] of functions) assert.match(reference, new RegExp(`^### \`${name}\\(`, "m"));
  });

  // What the engine says, and what the table of warnings calls it. A warning
  // that is not in here has to be written into both.
  const warnings = [
    ["removed nothing", "removed nothing"],
    ["lies outside the visible page area", "lies outside the visible page area"],
    ["character(s) outside the visible page area", "characters outside the visible page area"],
    ["still quoted in the document's", "still quoted in the outline"],
    ["still said elsewhere in the document", "still said elsewhere in the document"],
    ["have no Unicode value", "have no Unicode value"],
    ["that the plan keeps lie on a target", "that the plan keeps lie on a target"],
    ["have a word in common", "have a word in common"],
    ["has a word in common", "have a word in common"],
    ["an annotation that no viewer shows", "an annotation that no viewer shows"],
    ["a form field keeps its value", "a form field keeps its value"],
    ["remains referenced by content", "remains referenced by content"],
    ["the original content of a redacted page", "the original content of a redacted page"],
    ["a removed annotation is also shown", "a removed annotation is also shown"],
    ["still in a property list", "still in a property list"],
    ["that no target touches", "marked content in a Form that no target touches"],
    ["that the resources of the page list", "that the resources of the page list"],
    ["with could not be read", "are drawn with could not be read"],
    ["to be searched for removed text", "too many to be searched"],
    ["does not say which element owns", "does not say which element owns"],
    ["images were removed at invocation level", "images were removed at invocation level"],
    ["removed entirely instead", "image(s) removed entirely"],
    ["colour-key /Mask dropped", "colour-key `/Mask` dropped"],
    ["image(s) {names}: {note}", "nearest palette entry used"],
    ["covered in part at too many", "covered in part at too many places"],
    ["lost a whole shape", "lost a whole shape"],
    ["a picture in a tiling pattern went whole", "a picture in a tiling pattern went whole"],
    ["painted through the soft mask", "painted through the soft mask"],
    ["a picture in the soft mask", "a picture in the soft mask lies under a target"],
    ["closed or opened more", "closed or opened more"],
    ["the XFA description of the form was removed", "the XFA description of the form was removed"],
    ["the XFA description of the form stays", "the XFA description of the form stays"],
    ["names a hidden layer", "what is left could not be checked"],
    ["only a hidden layer draws", "only a hidden layer draws"],
  ];

  test("has every warning of the engine", () => {
    const folder = join(root, "crates/pdf_redact/src");
    const said = readdirSync(folder, { recursive: true })
      .filter((name) => name.endsWith(".rs"))
      .flatMap((name) => {
        const code = readFileSync(join(folder, name), "utf8");
        const pushed = /(?:warnings\s*\.push\(\s*(?:format!\()?|_warning\([^)]*\) -> String \{\s*format!\()\s*"((?:[^"\\]|\\[^])*)"/g;
        return [...code.matchAll(pushed)].map(([, text]) => text.replace(/\\\n\s*/g, ""));
      });
    assert.ok(said.length >= 25, `only ${said.length} found`);
    const table = reference.slice(reference.indexOf("### Warnings"));
    for (const text of said) {
      const known = warnings.find(([part]) => text.includes(part));
      assert.ok(known, `not in the table of warnings: ${text}`);
      assert.ok(table.includes(known[1]), `not in the reference: ${known[1]}`);
    }
  });
});
