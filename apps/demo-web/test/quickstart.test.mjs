// The set-up the documentation gives for Vite, in an application outside of
// this workspace that has the package as npm would install it.
import assert from "node:assert/strict";
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join, matchesGlob } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { build } from "vite";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const read = (name) => readFileSync(join(root, name), "utf8");

function block(page, language, part) {
  const blocks = [...read(page).matchAll(/```(\w+)\n([^]*?)```/g)];
  const found = blocks.find(([, tag, code]) => tag === language && code.includes(part));
  assert.ok(found, `${page} has a ${language} block with ${part}`);
  return found[2];
}

/** Builds an application of these files and returns the names of its output. */
async function built(files) {
  // Below node_modules, where `vite` and the plugin are found and git is blind.
  const app = mkdtempSync(fileURLToPath(new URL("../node_modules/.quickstart-", import.meta.url)));
  try {
    const sdk = join(app, "node_modules/@fabifont/open-redact-pdf");
    for (const part of ["package.json", "dist", "vendor"]) {
      cpSync(join(root, "packages/ts-sdk", part), join(sdk, part), { recursive: true });
    }
    mkdirSync(join(app, "src"));
    const page = '<script type="module" src="/src/main.ts"></script>';
    for (const [name, content] of Object.entries({
      "package.json": '{ "type": "module" }',
      "index.html": page,
      ...files,
    })) {
      writeFileSync(join(app, name), content);
    }
    await build({ root: app, logLevel: "silent" });
    return readdirSync(join(app, "dist/assets"));
  } finally {
    rmSync(app, { recursive: true, force: true });
  }
}

const config = block("README.md", "js", "vite.config");
const example = `const inputBytes = new Uint8Array();\n${block("README.md", "ts", "await initWasm")}`;

test("the quick start builds with Vite", async () => {
  const output = await built({ "vite.config.js": config, "src/main.ts": example });
  assert.ok(
    output.some((name) => name.endsWith(".wasm")),
    `${output}`
  );
});

test("it needs the plugin the documentation names", async () => {
  await assert.rejects(built({ "src/main.ts": example }), /vite-plugin-wasm/);
});

// Vite 8 believes `sideEffects` to the letter: with `false` it dropped the
// statements that start the module, and every call failed after a build
// without an error. The Vite of this workspace is older and shows nothing.
test("the package says that loading its wasm glue has an effect", () => {
  const { sideEffects } = JSON.parse(read("packages/ts-sdk/package.json"));
  const glue = "vendor/pdf-wasm/pdf_wasm.js";
  assert.match(read(`packages/ts-sdk/${glue}`), /^wasm\.__wbindgen_start\(\);$/m);
  assert.ok(Array.isArray(sideEffects), `${sideEffects}`);
  assert.ok(sideEffects.some((pattern) => matchesGlob(glue, pattern.replace("./", ""))));
});

test("the set-up for a worker builds", async () => {
  const output = await built({
    "vite.config.js": block("docs/guides/browser-integration.md", "js", "worker:"),
    "src/main.ts": 'new Worker(new URL("./worker.ts", import.meta.url), { type: "module" });',
    "src/worker.ts": example,
  });
  assert.ok(
    output.some((name) => name.endsWith(".wasm")),
    `${output}`
  );
});

test("every quick start gives the same set-up", () => {
  for (const page of ["packages/ts-sdk/README.md", "docs/getting-started.md"]) {
    assert.equal(block(page, "js", "vite.config"), config);
    assert.equal(block(page, "ts", "await initWasm"), block("README.md", "ts", "await initWasm"));
  }
});
