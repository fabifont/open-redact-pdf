# AGENTS.md

## Project overview

Open Redact PDF is a browser-first PDF redaction engine implemented in Rust and exposed through WebAssembly.

Core product rules:

- Redaction must operate on PDF structure, not canvas overlays.
- Unredacted text should remain searchable and selectable whenever the supported subset allows it.
- Unsupported features must fail explicitly rather than silently degrade or corrupt output.
- Page-space geometry is the canonical redaction input model. UI tools are adapters, not the engine.
- Overlay labels are real page text and must stay clipped to concrete target geometry without undoing earlier resource rewrites.
- Search must never answer "no matches" to a question it cannot ask. A pattern the engine cannot run is an error, not an empty result.
- The wasm bundle is a shipped artefact with a size budget. Raising `scripts/wasm-size-budget.json` is a deliberate act that carries its new measurement and its reason in the same commit.

## Repository map

- `crates/open_redact_pdf`: public Rust facade API
- `crates/pdf_objects`: parser, object model, serializer
- `crates/pdf_content`: content stream parsing
- `crates/pdf_graphics`: matrices, bounds, page-space transforms
- `crates/pdf_text`: extraction, visual search order, literal and regex search, match geometry
- `crates/pdf_targets`: canonical target model and normalization
- `crates/pdf_redact`: apply pipeline
- `crates/pdf_writer`: deterministic full-save rewrite
- `crates/pdf_wasm`: wasm-bindgen wrapper
- `packages/ts-sdk`: typed TypeScript wrapper
- `apps/demo-web`: React + Vite demo
- `tests/fixtures`: generated fixture corpus
- `docs`: publishable reference and architecture docs

## Setup commands

- Install JS dependencies: `pnpm install`
- Run Rust tests: `cargo test --workspace`
- Run Rust lint: `cargo clippy --workspace --all-targets -- -D warnings`
- Build the wasm bundle: `pnpm wasm:build`
- Build the TS SDK: `pnpm --filter @fabifont/open-redact-pdf build`
- Start the demo: `pnpm --filter open-redact-pdf-demo-web dev`
- Build the demo: `pnpm --filter open-redact-pdf-demo-web build`
- Typecheck the demo: `pnpm --filter open-redact-pdf-demo-web test`
- Build the wasm bundle and check it against the gzip budget: `just check-wasm-size`

## Working rules

- If you change Rust code that affects browser behavior, rebuild the wasm bundle with `pnpm wasm:build`.
- If a change adds a dependency the browser downloads, run `just check-wasm-size` before claiming it is done.
- If you change public Rust or TS APIs, update both the code-level docs and the publishable docs in `docs/`.
- Keep the fixture corpus and integration tests aligned with supported behavior. Do not widen support without tests.
- Preserve the current MVP philosophy: smaller correct support is better than broad fragile support.
- Do not claim support for PDF features unless the parser, extraction path, apply path, and save path all agree.

## Testing instructions

- For engine changes, run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.
- For TS SDK or demo changes, run `pnpm --filter @fabifont/open-redact-pdf build`, `pnpm --filter open-redact-pdf-demo-web build`, and `pnpm --filter open-redact-pdf-demo-web test`.
- When redaction behavior changes, prefer adding or updating integration coverage in `tests/integration/end_to_end.rs`.
- Fixture PDFs are generated from `tests/fixtures/generate-fixtures.mjs`; regenerate them when the fixture corpus changes.
- When a change touches the wasm bundle or its dependencies, run `just check-wasm-size`. The same check is a blocking step in CI and in the demo deploy.
- The differential harness under `tests/differential` needs `python3`, `poppler-utils`, `ghostscript` and `qpdf` and is developer-only. It runs advisory-only in CI; run `just test-diff` locally on any extraction, search or redaction change and read the result.

## Documentation instructions

- The human-facing docs site lives in `docs/`.
- The root landing page is `docs/index.md`.
- Stable API references live under `docs/reference/`.
- Workflow and integration guides live under `docs/guides/`.
- `docs/publishing.md` describes the GitHub Pages setup and the documentation layout intended for later Context7 ingestion.
- Deep implementation internals live under `docs/internals/`. Start with `docs/internals/00-reading-order.md` for the recommended reading order.

## Security considerations

- A visible black rectangle is not a redaction result unless the underlying targeted content is removed or neutralized.
- Never introduce a fallback that rasterizes full pages without documenting it as a deliberate, constrained behavior.
- When partial support is not safe, return an explicit `Unsupported` or `UnsupportedOption` error.
- Reject intersecting Image XObjects inside Forms until nested-resource rewriting can remove or mask their raster bytes safely.

## Commit guidance

- Use short imperative commit messages.
- Follow [Conventional Commits](https://www.conventionalcommits.org/) so the changelog generator can pick the right section: `feat`, `fix`, `perf`, `refactor`, `build`, `ops`, `chore`, `docs`, `style`, `test`, `revert`. `feat`, `fix`, `perf`, `refactor`, `build`, `ops`, and `revert` make it into `CHANGELOG.md` (as Added, Fixed, Performance, Changed, Build, Build, and Reverted); `docs`, `style`, `test`, and `chore` are skipped.
- Keep refactors, behavior fixes, and fixture updates together only when they are directly coupled.
- After public API changes, update `README.md`, `AGENTS.md`, and the relevant docs pages in the same change.

## Changelog

- `CHANGELOG.md` is generated from the conventional-commit history by [git-cliff](https://git-cliff.org/) using `cliff.toml`.
- Regenerate the full file before tagging a release:
  ```
  git-cliff -o CHANGELOG.md
  ```
  Or stage just the unreleased range when bumping to a new tag:
  ```
  git-cliff --unreleased --tag v<NEW> --prepend CHANGELOG.md
  ```
- Commit the regenerated `CHANGELOG.md` alongside the version bump.
