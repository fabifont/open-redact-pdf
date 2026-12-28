// Makes the wasm bundle small to download: wasm-opt, no panic messages, and an
// order of the functions that suits the compressor.
//
// A panic ends in the instruction `unreachable`, and the browser throws a
// RuntimeError. Before that the standard library builds a message and has
// nowhere to print it. Here `unreachable` takes the place of the functions that
// every panic goes through, none of which returns, and wasm-opt drops what only
// they needed.
//
// gzip finds a repetition only within the last 32 KiB, so the order of the
// functions decides how much of the bundle repeats. The order is written into
// the name section, as a number before each name, and wasm-opt sorts by it.
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const SHINGLE = 6;
const SHINGLES_PER_FUNCTION = 400;
// What very many functions share says nothing about which two are alike.
const COMMON = 200;
const LOOK_BACK = 3;

const WASM_OPT_ARGS = [
  // Not -Oz: it shrinks the raw size and grows gzip.
  "-O",
  // A function with one caller is only inlined when it is tiny. Inlined, its
  // locals get other numbers and its bytes no longer resemble anything.
  "--one-caller-inline-max-function-size=10",
  // A constant may move from an addition into the load that uses the sum. That
  // is right as long as no address below 1,024 is read or written. Those are
  // the last bytes of the stack of 1 MiB, so it holds until the stack is about
  // to run out, which is a trap either way.
  "--low-memory-unused",
];

const PANICS = new RegExp(
  "^core::(" +
    "panicking::(panic|panic_fmt|panic_bounds_check|assert_failed|panic_const::panic_const_\\w+)" +
    "|option::(unwrap|expect)_failed|result::unwrap_failed" +
    "|slice::index::slice_index_fail|str::slice_error_fail" +
    ")::h[0-9a-f]{16}$"
);
// No locals, `unreachable`, `end`.
const TRAP = Buffer.from([0x00, 0x00, 0x0b]);

/** Optimises the bundle at `wasmPath` in place. It needs its function names. */
export function optimizeWasm(wasmPath) {
  const wasmOpt = findWasmOpt();
  if (!wasmOpt) {
    console.warn("wasm-opt not found: the bundle is not optimised and much too large");
    return;
  }
  const named = `${wasmPath}.named`;
  try {
    writeFileSync(named, withoutPanics(readFileSync(wasmPath)));
    run(wasmOpt, [named, "-o", named, ...WASM_OPT_ARGS, "-g"]);
    writeFileSync(named, numberNames(readFileSync(named)));
    run(wasmOpt, [named, "-o", wasmPath, "--reorder-functions-by-name", ...WASM_OPT_ARGS]);
  } finally {
    rmSync(named, { force: true });
  }
}

function run(wasmOpt, args) {
  if (spawnSync(wasmOpt, args, { stdio: "inherit" }).status !== 0) {
    throw new Error("wasm-opt failed");
  }
}

/** The one on the path, as wasm-pack does, or the one that wasm-pack fetched. */
function findWasmOpt() {
  if (spawnSync("wasm-opt", ["--version"]).status === 0) {
    return "wasm-opt";
  }
  const caches = [
    process.env.WASM_PACK_CACHE,
    process.env.XDG_CACHE_HOME && join(process.env.XDG_CACHE_HOME, ".wasm-pack"),
    join(homedir(), ".cache", ".wasm-pack"),
    join(homedir(), "Library", "Caches", ".wasm-pack"),
  ];
  return caches
    .filter((cache) => cache && existsSync(cache))
    .flatMap((cache) => readdirSync(cache).map((name) => join(cache, name)))
    .filter((path) => path.includes("wasm-opt-"))
    .map((path) => join(path, "bin", "wasm-opt"))
    .find((path) => existsSync(path));
}

function withoutPanics(wasm) {
  const { sections, imported, bodies, names } = readModule(wasm);
  const panics = new Set(names.filter(([, name]) => PANICS.test(name)).map(([index]) => index));
  if (panics.size === 0) {
    throw new Error("no panic function found in the bundle: were they renamed?");
  }
  const code = Buffer.concat([
    leb(bodies.length),
    ...bodies.flatMap((body, at) => {
      const kept = panics.has(at + imported) ? TRAP : body;
      return [leb(kept.length), kept];
    }),
  ]);
  return Buffer.concat([
    wasm.subarray(0, 8),
    ...sections.map(({ id, bytes }) =>
      id === 10 ? Buffer.concat([Buffer.from([10]), leb(code.length), code]) : bytes
    ),
  ]);
}

function numberNames(wasm) {
  const { sections, imported, bodies, names } = readModule(wasm);
  const rank = new Map(similarFirst(bodies).map((body, at) => [body + imported, at]));
  const entries = names.map(([index, name]) => {
    const number = String(rank.get(index) ?? 0).padStart(6, "0");
    const text = Buffer.from(`${number}:${name}`);
    return Buffer.concat([leb(index), leb(text.length), text]);
  });
  const functions = Buffer.concat([leb(entries.length), ...entries]);
  const title = Buffer.from("\u0004name");
  const section = Buffer.concat([title, Buffer.from([1]), leb(functions.length), functions]);
  return Buffer.concat([
    wasm.subarray(0, 8),
    ...sections.filter(({ name }) => name !== "name").map(({ bytes }) => bytes),
    Buffer.from([0]),
    leb(section.length),
    section,
  ]);
}

/** Each function is followed by the one that shares the most with the last few. */
function similarFirst(bodies) {
  const shingles = bodies.map(shinglesOf);
  const owners = new Map();
  shingles.forEach((own, body) => {
    for (const shingle of own) {
      const list = owners.get(shingle);
      if (list) list.push(body);
      else owners.set(shingle, [body]);
    }
  });
  const left = new Set(bodies.keys());
  const order = [];
  for (let next = 0; next !== undefined; ) {
    order.push(next);
    left.delete(next);
    const shared = new Map();
    for (const recent of order.slice(-LOOK_BACK)) {
      for (const shingle of shingles[recent]) {
        const list = owners.get(shingle);
        if (list.length >= COMMON) continue;
        for (const body of list) {
          if (left.has(body)) shared.set(body, (shared.get(body) ?? 0) + 1);
        }
      }
    }
    let best = -1;
    next = left.values().next().value;
    for (const [body, count] of shared) {
      const score = count / (shingles[body].length + 20);
      if (score > best || (score === best && body < next)) {
        best = score;
        next = body;
      }
    }
  }
  return order;
}

/** A sample of the short byte strings of a body, the same for the same bytes. */
function shinglesOf(body) {
  const found = new Set();
  for (let at = 0; at + SHINGLE <= body.length; at++) {
    let hash = 0x811c9dc5;
    for (let k = 0; k < SHINGLE; k++) hash = Math.imul(hash ^ body[at + k], 0x01000193);
    found.add((hash ^ (hash >>> 15)) >>> 0);
  }
  const all = [...found];
  if (all.length <= SHINGLES_PER_FUNCTION) return all;
  return all.sort((a, b) => a - b).slice(0, SHINGLES_PER_FUNCTION);
}

function readModule(wasm) {
  let at = 8;
  const number = () => {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = wasm[at++];
      value += (byte & 0x7f) * 2 ** shift;
      if (byte < 0x80) return value;
    }
  };
  const text = () => {
    const length = number();
    at += length;
    return wasm.toString("utf8", at - length, at);
  };
  const limits = () => {
    const flags = wasm[at++];
    number();
    if (flags & 1) number();
  };
  const sections = [];
  const bodies = [];
  const names = [];
  let imported = 0;
  while (at < wasm.length) {
    const start = at;
    const id = wasm[at++];
    const size = number();
    const end = at + size;
    let name = null;
    if (id === 2) {
      for (let left = number(); left > 0; left--) {
        text();
        text();
        const kind = wasm[at++];
        if (kind === 0) {
          number();
          imported++;
        } else if (kind === 1) {
          at++;
          limits();
        } else if (kind === 2) {
          limits();
        } else if (kind === 3) {
          at += 2;
        } else {
          throw new Error(`the bundle imports something of the unknown kind ${kind}`);
        }
      }
    } else if (id === 10) {
      for (let left = number(); left > 0; left--) {
        const length = number();
        bodies.push(wasm.subarray(at, at + length));
        at += length;
      }
    } else if (id === 0) {
      name = text();
      while (name === "name" && at < end) {
        const kind = wasm[at++];
        const length = number();
        const next = at + length;
        for (let left = kind === 1 ? number() : 0; left > 0; left--) {
          names.push([number(), text()]);
        }
        at = next;
      }
    }
    sections.push({ id, name, bytes: wasm.subarray(start, end) });
    at = end;
  }
  if (names.length === 0) {
    throw new Error("the bundle has no function names to sort by");
  }
  return { sections, imported, bodies, names };
}

function leb(value) {
  const bytes = [];
  do {
    const low = value & 0x7f;
    value = Math.floor(value / 128);
    bytes.push(value ? low | 0x80 : low);
  } while (value);
  return Buffer.from(bytes);
}
