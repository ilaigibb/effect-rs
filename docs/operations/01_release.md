# Release

Every crate and the npm packages `@rsfx/codegen`, `@rsfx/vitest`, `@rsfx/effect` and `@rsfx/platform-tauri` share one version and ship together from one tag. The build refuses an `@rsfx/codegen` whose version differs from the crate's, so they must never drift.

## Cut a release

1. Set the version everywhere, and update the lockfile of each Cargo workspace:

   ```sh
   node scripts/version.ts 0.0.2
   cargo metadata --format-version 1 > /dev/null
   (cd conformance/import && cargo metadata --format-version 1 > /dev/null)
   (cd packages/platform/tauri && cargo metadata --format-version 1 > /dev/null)
   ```

2. Open a pull request with that and merge it. [`release.yml`](../../.github/workflows/release.yml) rehearses the release on it: it packs everything and runs a new app on the packages ([`try-packages.ts`](../../scripts/try-packages.ts)), without publishing. To rehearse `main`, start the workflow by hand.

3. Tag the commit on `main` and push the tag:

   ```sh
   git tag v0.0.2
   git push origin v0.0.2
   ```

The tag rehearses once more, then publishes the crates in dependency order, the Tauri crate, and the npm packages, and makes the GitHub release, whose notes list the merged pull requests.

## Secrets

The repository needs two secrets:

- `CARGO_REGISTRY_TOKEN`: a crates.io token that can publish every `rsfx` crate.
- `NPM_TOKEN`: an npm automation token that can publish to the `@rsfx` org.

## Traps

- Cargo cannot verify `rsfx-platform-tauri` before the `rsfx-core` it needs is on crates.io, so the rehearsal builds its package against the checkout's `rsfx-core`.
- A second `cargo publish --dry-run` at the same version can verify against the first run's code: cargo never unpacks or rebuilds a registry crate version it already has, and the dry run's stand-in registry counts. Clear both first:

  ```sh
  rm -rf ~/.cargo/registry/src/*/rs-effx-0.0.2 ~/.cargo/registry/src/*/rsfx-*-0.0.2
  cargo clean -p rs-effx -p rsfx-core -p rsfx-macros -p rsfx-scan -p rsfx-build -p rsfx-sql-sqlite
  ```

- crates.io takes 5 new crate names at once, then one every 10 minutes, so the workflow cannot publish a version that adds more than 5. Publish those by hand first.
- A crate version on crates.io can be yanked but never replaced. If a later step fails, fix it and publish only what is left, with that step's command from `release.yml`.
