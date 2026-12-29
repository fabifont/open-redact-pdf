---
title: Publishing and Documentation Ingestion
---

# Publishing and Documentation Ingestion

## GitHub Pages

This repository is configured to publish the `docs/` directory through a GitHub Pages workflow, `.github/workflows/docs.yml`, which builds it with MkDocs.

The Pages workflow:

- treats `docs/` as the site source
- builds the pages with `mkdocs build` and the Material theme
- deploys the generated site to GitHub Pages

## Package publishing

This repository also includes a release workflow at `.github/workflows/release.yml`.

That workflow is triggered by tags that match `v*`, for example:

```bash
git tag -a vX.Y.Z -m "Release vX.Y.Z"
git push origin vX.Y.Z
```

[Releasing a new version](guides/releasing.md) has everything that comes before the tag.

The workflow:

- verifies that the Git tag version matches:
  - the root `package.json`
  - `packages/ts-sdk/package.json`
  - `Cargo.toml` workspace version
- runs the release validation build, with the tests and the check of the bundle size
- asks npm who the token belongs to, so that an expired one stops the release before anything is public
- publishes `@fabifont/open-redact-pdf` to npm
- then publishes the Rust crate set to crates.io in dependency order. A crate version cannot be taken back, so it goes last

If you need to retry an existing release, you can also run the workflow manually with the `release_tag` input set to a tag like `v0.1.0`. The workflow checks out that tag directly instead of using the branch you launched the run from. What an earlier run has published already is skipped, on npm and on crates.io, so a run that stopped half way is finished by repeating it.

## Required repository secrets

Set these GitHub Actions secrets before using the release workflow:

- `NPM_TOKEN`: a granular access token of npm with read and write access to the `@fabifont` scope, allowed to publish without a second factor. Such a token expires after at most 90 days, so look at its date before each release and replace it when needed. The classic automation tokens do not work any more
- `CARGO_REGISTRY_TOKEN`: crates.io API token with publish access. It can have an expiry date as well

Before the first npm release, make sure the token owner can publish to the `@fabifont` scope. If the token cannot publish to that scope, `npm publish` commonly fails with `E404` on the scoped package URL.

## Release versioning model

The repo currently uses one shared release version across:

- the root workspace version
- the TypeScript SDK package version
- the published Rust crates

Before tagging a release, update those versions together.

## Rust crate publishing model

The public Rust crate `open-redact-pdf` depends on internal crates in this workspace. Because of that, the release workflow publishes the internal crates and then publishes `open-redact-pdf`.

The internal `pdf_wasm` crate is not published to crates.io.

## Why the docs are organized this way

The documentation tree is intentionally structured for both human readers and later machine ingestion:

- stable page paths
- one major topic per page
- reference pages separated from guides
- code examples kept near the API they describe
- explicit supported-subset and failure-model pages

That structure makes the site suitable for later Context7 ingestion or any other documentation indexer that benefits from stable topical pages.

## Suggested publishing flow

1. Enable GitHub Pages in the repository settings
2. Use GitHub Actions as the Pages source
3. Let the `docs` workflow deploy the site from `main`

## Demo deployment (Cloudflare Pages)

The interactive demo at `apps/demo-web` is deployed separately to Cloudflare Pages via `.github/workflows/deploy-demo.yml`. It is decoupled from the docs deployment because the demo build requires a full Rust/WASM toolchain, while the docs need only MkDocs.

The workflow:

- triggers on pushes to `main` that touch `crates/`, `packages/`, `apps/demo-web/`, `scripts/`, or lock files
- builds the WASM bundle, TS SDK, and demo
- deploys to Cloudflare Pages using `wrangler pages deploy`

### Required repository secrets

- `CLOUDFLARE_API_TOKEN`: Cloudflare API token with Pages edit permission
- `CLOUDFLARE_ACCOUNT_ID`: Cloudflare account ID

### Custom domain

After the first deployment creates the `open-redact-pdf` project in Cloudflare Pages, add a custom domain (e.g., `open-redact-pdf.fabifont.dev`) in the Cloudflare dashboard under Pages > Custom domains.

## Authoring rules for future docs

- Prefer stable file names over changelog-like page names
- Keep one API or workflow topic per page
- Update API reference pages in the same PR as public API changes
- Link from guides back to reference pages instead of duplicating signatures

## Related files

- `docs/index.md`
- `.github/workflows/docs.yml`
- `.github/workflows/deploy-demo.yml`
- `mkdocs.yml`
