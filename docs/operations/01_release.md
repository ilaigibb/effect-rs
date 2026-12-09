# Release

Every crate and the npm package `rsfx` share one version and ship together from one tag. The build refuses an npm package whose version differs from the crate's, so the two must never drift.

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
   cd packages/rsfx && pnpm pack && cd ../..
   ```

3. Tag the commit on `main` and push the tag:

   ```sh
   git tag v0.2.0
   git push origin v0.2.0
   ```

[`release.yml`](../../.github/workflows/release.yml) then checks the tag matches the version, publishes every crate with `cargo publish --workspace` (in dependency order, each verified against the ones before it), and then the npm package with `pnpm publish`.

## Secrets

The repository needs two secrets:

- `CARGO_REGISTRY_TOKEN`: a crates.io token that can publish every `rsfx` crate.
- `NPM_TOKEN`: an npm automation token that can publish `rsfx`.

## Traps

- Publish the npm package with pnpm, never npm. Both run `prepack`, which builds `dist/`, but only pnpm swaps in `publishConfig`'s `exports`; npm's package would point `rsfx/codegen` at `src/`, which it does not ship.
- A second `cargo publish --dry-run` at the same version can verify against the first run's code: cargo never unpacks or rebuilds a registry crate version it already has, and the dry run's stand-in registry counts. Clear both first:

  ```sh
  rm -rf ~/.cargo/registry/src/*/rsfx*-0.2.0
  cargo clean -p rsfx -p rsfx-macros -p rsfx-build -p rsfx-socket -p rsfx-http -p rsfx-rpc
  ```

- A crate version on crates.io can be yanked but never replaced. If the crates publish and npm fails, fix npm and publish only it: `pnpm publish --filter rsfx`.
