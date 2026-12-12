# Release

Every crate and the npm packages `@rsfx/codegen`, `@rsfx/vitest` and `@rsfx/effect` share one version and ship together from one tag. The build refuses an `@rsfx/codegen` whose version differs from the crate's, so they must never drift.

## Cut a release

1. Set the version everywhere and commit it:

   ```sh
   node scripts/version.ts 0.2.0
   cargo check   # updates Cargo.lock
   git commit -am "chore: release 0.2.0"
   ```

2. Check that both halves package:

   ```sh
   cargo publish --dry-run --workspace
   pnpm --filter @rsfx/codegen --filter @rsfx/vitest --filter @rsfx/effect pack
   ```

3. Tag the commit on `main` and push the tag:

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

[`release.yml`](../../.github/workflows/release.yml) then checks the tag matches the version, publishes every crate with `cargo publish --workspace` (in dependency order, each verified against the ones before it), and then the npm packages with `pnpm publish`.

## Secrets

The repository needs two secrets:

- `CARGO_REGISTRY_TOKEN`: a crates.io token that can publish every `rsfx` crate.
- `NPM_TOKEN`: an npm automation token that can publish to the `@rsfx` org.

## Traps

- A second `cargo publish --dry-run` at the same version can verify against the first run's code: cargo never unpacks or rebuilds a registry crate version it already has, and the dry run's stand-in registry counts. Clear both first:

  ```sh
  rm -rf ~/.cargo/registry/src/*/rsfx*-0.2.0
  cargo clean -p rsfx -p rsfx-core -p rsfx-macros -p rsfx-build -p rsfx-sql-sqlite
  ```

- A crate version on crates.io can be yanked but never replaced. If the crates publish and npm fails, fix npm and publish only the npm packages: `pnpm publish --filter @rsfx/codegen --filter @rsfx/vitest --filter @rsfx/effect`.
