---
title: Releasing a new version
---

# Releasing a new version

The repository ships the Rust workspace to crates.io and the TypeScript SDK to npm from a single Git tag. All artifacts must carry the same semver string — the CI job `release.yml` refuses to publish otherwise.

## Steps

Pushing the tag publishes, and a public tag cannot be taken back, so everything that can fail comes before it. `main` has to be green in CI first, `just check-wasm-size` included.

1. **Bump the version.** With [`cargo-release`](https://github.com/crate-ci/cargo-release) (`cargo install cargo-release --locked`), and without letting it commit, tag or push:

   ```bash
   # pick one of: patch | minor | major | <exact version>
   cargo release version minor --execute
   cargo release replace --execute
   ```

   The first writes `[workspace.package].version` and the `version` of every pin between the crates; the second the two `package.json` files (`release.toml`). By hand it is the same four places: the root `Cargo.toml`, every `path = "../foo", version = "X.Y.Z"` under `crates/*`, `package.json` and `packages/ts-sdk/package.json`.
2. `cargo build --workspace`, so that `Cargo.lock` follows, and `node scripts/third-party-notices.mjs`.
3. **Write the changelog.** What people have to read goes into `cliff.toml`, under its version: what breaks, what is refused now, whether files have to be redacted again. Then:

   ```bash
   git-cliff --tag vX.Y.Z -o CHANGELOG.md
   ```

   It writes the whole file and leaves the older sections as they are. Read the new one: a `fix` can be about something that was never released.
4. **Check.**

   ```bash
   node scripts/check-release-version.mjs vX.Y.Z
   node scripts/third-party-notices.mjs --check
   just check-wasm-size
   ```

   The first compares the version in all places and asks for the section in `CHANGELOG.md`; CI runs it again before it publishes.
5. **Commit** all of it as `chore(release): vX.Y.Z`, push `main`, and wait until CI is green.
6. **Tag** that commit and push this one tag. `git push --tags` would push every tag that is only on this machine.

   ```bash
   git tag -a vX.Y.Z -m "Release vX.Y.Z"
   git push origin vX.Y.Z
   ```

7. Put the introduction of the section into the GitHub release. When files made with older versions can still have the text that was to go, consider a security advisory.

The tag starts `.github/workflows/release.yml`, which tests again, then publishes the npm package, and after it the crates, because a crate version cannot be taken back:

- **npm**: `packages/ts-sdk` is built and pushed as `@fabifont/open-redact-pdf`, with the licence texts that `scripts/copy-licences.mjs` puts into it.
- **crates.io**: `scripts/publish-crates.sh` publishes the eight Rust crates in topological order, and tries again when crates.io is slow to know a crate.

A run that failed can be repeated: what is already published is skipped. The npm token is checked before anything is public, but a `CARGO_REGISTRY_TOKEN` that has expired is only found when the npm package is out. Replace it and repeat the run.

`pdf_wasm` is not on crates.io (`publish = false` in its `Cargo.toml`): it is the wasm-bindgen wrapper inside the npm package.

## Related files

- `release.toml` — cargo-release configuration
- `scripts/check-release-version.mjs` — compares the version in all manifests and asks for the section in the changelog (run in CI)
- `scripts/publish-crates.sh` — ordered crates.io publish with propagation retries
- `.github/workflows/release.yml` — CI glue triggered by the `v*` tag

## Related docs

- [Development workflow](../development.md)
- [Publishing setup](../publishing.md)
