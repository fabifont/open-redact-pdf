# WASM and JavaScript Boundary Design

## 1. Architecture

```
Rust crates (open_redact_pdf, pdf_*)
    ↓ wasm-pack --target bundler
pdf_wasm crate (wasm_api.rs)
    ↓ wasm-bindgen generates, scripts/optimize-wasm.mjs shrinks
packages/ts-sdk/vendor/pdf-wasm/ (JS glue + .wasm binary)
    ↓ dynamic import()
packages/ts-sdk/src/index.ts
    ↓ workspace dependency
apps/demo-web/
```

## 2. PdfHandle and interior mutability

`PdfHandle` wraps `RefCell<PdfDocument>`. Why `RefCell`?

- `wasm_bindgen` exports take `&PdfHandle` (shared reference)
- But `apply_redactions` needs `&mut` access to modify the document
- `RefCell` provides runtime-checked interior mutability
- This is safe because JS is single-threaded — no concurrent borrows are possible

## 3. Serde boundary

- **Input (JS → Rust)**: `serde_wasm_bindgen::from_value::<RedactionPlan>(plan)` deserializes a JS object into a typed Rust struct
- **Output (Rust → JS)**: `serde_wasm_bindgen::to_value(...)` serializes Rust structs to JS objects
- **Direct types**: `Vec<u8>` becomes `Uint8Array`, `usize` becomes JS number, `String` stays string

## 4. Error handling

Every fallible export throws a plain object: `PdfErrorDetails` of the facade, serialized like any result. It has a stable `kind`, the `message`, and the parts of the error in fields of their own. A plan or options object that serde cannot read is `invalidInput`, which has no `PdfError` behind it.

serde passes over names it does not know, so a misspelled option would do nothing in silence. The SDK refuses such names, and page indexes that are not whole numbers, before the call (`packages/ts-sdk/src/input.ts`); its lists of names are typed as complete. `orp-devtool` does the same for a plan file.

A target that cannot be used is `unsupportedOption`. `pdf_targets` calls it `Parse`, which would blame the document, so `PdfDocument::apply_redactions` renames it.

The SDK makes an `Error` subclass of it (`packages/ts-sdk/src/errors.ts`), one per `kind`. It passes on whatever else was thrown, such as wasm-bindgen's own errors for a freed handle and traps.

`PdfError::Unsupported` holds only a sentence, so the plan option that lifts a refusal (`remedy`) is told by how the sentence begins. That is in one function, `remedy_for`, and a test applies each remedy to a real file.

## 5. TS SDK normalization layer

The WASM layer returns snake_case keys. The TS SDK normalizes these to camelCase:

| WASM key | TS SDK key |
|---|---|
| `page_index` | `pageIndex` |
| `byte_start` / `byte_end` | `byteStart` / `byteEnd` |
| `text_glyphs_removed` | `textGlyphsRemoved` |
| `overlay_labels_applied` | `overlayLabelsApplied` |
| `overlay_labels_clipped[].target_index` | `overlayLabelsClipped[].targetIndex` |
| `targets[].plan_index`, `removed_text`, ... | `targets[].planIndex`, `removedText`, ... |
| `{ points: [...] }` quad shape | `[Point, Point, Point, Point]` |

Report fields added after the first release are optional on the raw side and defaulted by the SDK (`?? 0`, `?? []`), so a report produced by an older wasm bundle still maps to a complete `ApplyReport`. Plan fields travel the other way without renaming: `RedactionPlan` and `RedactionTarget` already use `#[serde(rename)]` camelCase on the Rust side, so `pageIndex`, `overlayText`, and the per-target `label` cross the boundary as written.

The casing is not uniform in the outbound direction either. `GlyphInfo`, returned by `getPageGlyphs`, carries `#[serde(rename_all = "camelCase")]` on the Rust side, so `widthUnits` arrives already camelCased and the SDK's raw glyph shape reads camelCase names. `DocumentSignatures` and `SignatureField`, returned by `getSignatures`, do the same, and go one step further: their only nested payload is a `Rect`, whose field names are already caseless, so the SDK declares no `Raw` shape and no normalizer for them at all and returns the wasm value untouched. A pass-through normalizer would be dead code, which is also why `normalizeGlyph` exists only to reach `normalizeQuad`. `TextItem` and `ApplyReport` do not carry the attribute, and are renamed by the SDK.

One consequence of returning the wasm value untouched: `serde_wasm_bindgen` serializes a Rust `None` as `undefined`, not as `null`, so an absent `SignatureField.name` is `undefined` on the JS side, while the same type serialized through `serde_json` in `orp-devtool` writes `null`. The TS types spell the optional fields with `?`, which is the wasm boundary's truth. The split is a wart worth resolving before 1.0; until then, the SDK's `Raw*` types are the authoritative statement of what each payload looks like on the wire.

That rule reaches the renamed payloads too, and there the `Raw*` types state it more widely than the boundary does. `RawApplyReport.signatures_removed` declares `field_name: string | null` and `sub_filter: string | null`, but the wasm bundle sends `undefined` for both, for the same `serde_wasm_bindgen` reason: the `| null` half of each union is reachable only from a hand-built payload or a future `serde_json` producer, never from the shipped bundle. Reading it as the observed shape rather than the accepted one would be a mistake. `normalizeApplyReport` coalesces with `?? undefined`, which collapses the two spellings before a caller sees either, so `RemovedSignature.fieldName` is a plain optional and nothing downstream has to distinguish an absent name from a null one. `?? []` on `signatures_removed` itself is the same defence one level up: an older vendored bundle omits the key entirely.

The `WasmModule` interface and the `Raw*` types in `packages/ts-sdk/src/wire.ts` are the only place where the SDK writes the wire shape down, and the dynamic `import()` of the vendored glue is cast to `WasmModule` at the call site.

They cannot drift from the engine unnoticed. `tests/integration/sdk_types.rs` builds one value of every type that crosses the boundary, with all fields set, and writes it as TypeScript to `packages/ts-sdk/test/engine-samples.ts`, where each has to satisfy the SDK's own type:

- a new field or variant in Rust does not compile in the test until it has a sample
- a changed sample fails `cargo test` until the file is written again with `UPDATE_SDK_TYPES=1`
- the file fails `tsc` in the SDK's `test` script when a name is missing, too many or of another type on the TypeScript side
- `test/types.ts` compares the names of each `Raw*` type with those of the public type, so a field cannot be on the wire and missing from what a caller gets

An earlier `packages/ts-sdk/src/vendor.d.ts` tried to declare the vendored module by its relative path; TypeScript rejects that (TS2436, an ambient module declaration cannot name a relative module), and `skipLibCheck` hid the error while the file typed nothing. It has been deleted. Regenerating the bundle rewrites `packages/ts-sdk/vendor/pdf-wasm/pdf_wasm.d.ts` from the Rust signatures, so when the name or arguments of an export change, `wire.ts` is the one file to update by hand.

## 6. Memory management

- `freePdf(handle)` calls the generated `.free()` method to release WASM heap memory
- `wasm-bindgen` generates a `FinalizationRegistry` fallback for GC-driven cleanup
- Callers should explicitly call `freePdf` — GC timing is unpredictable and the WASM heap is not managed by the JS GC

## 7. PdfHandle as opaque branded type

In TypeScript: `type PdfHandle = { readonly __brand: "PdfHandle" }`. Callers cannot construct one directly. This prevents accidental misuse such as passing an arbitrary object to SDK functions that expect a loaded PDF handle.

## 8. Per-page extraction cache

`extract_text` and `search_text` consult a `Mutex<HashMap<usize, Arc<ExtractedPageText>>>` on `PdfDocument`. On a miss, the call performs the full parse content stream → load fonts → interpret operators → decode glyphs pipeline once and stores the `Arc` result. Subsequent calls for the same page clone the `Arc` and skip the walk entirely. `apply_redactions` takes `&mut self`, clears the cache, then runs the redaction so post-redaction extractions always reflect the rewritten content stream.

The cache lets go of all pages when it would hold more glyphs than one page may have (`ResourceLimits::glyphs`), because a file can have any number of large pages.

## 9. Why it was coded this way

- **Bundler target** (not `web`/`nodejs`): one package for bundlers and Node. Vite needs `vite-plugin-wasm` and webpack `asyncWebAssembly`, see [Loading the module](../guides/browser-integration.md#loading-the-module). `apps/demo-web/test/quickstart.test.mjs` builds the documented set-up from a copy of the package
- **`Mutex<HashMap>` cache**: picks up `Send + Sync` cheaply for native callers that might wrap a document in a background task, and has no practical cost in the single-threaded browser where lock contention does not exist
- **Branded type**: type safety at the TS layer without any runtime cost
- **Cache invalidated on `apply_redactions`**: correctness comes first — stale extractions would mis-locate text that has just been removed

## 10. What would break

| Change | Consequence |
|---|---|
| Forgetting to clear the cache in `apply_redactions` | `extract_text` after redaction would return pre-redaction glyphs and mis-route subsequent target geometry |
| Not normalizing snake_case | TS callers receive wrong property names; all field accesses return `undefined` |
| Not calling `freePdf` | Memory leak; WASM heap grows unbounded across PDF loads |
