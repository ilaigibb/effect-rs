## Using rsfx from git

Until rsfx is on crates.io and npm, take every half from GitHub, on the same
commit. Commits between two releases share a version, so the version check
cannot catch a mismatch.

```sh
cargo add --git https://github.com/ilaigibb/effect-rs rs-effx
pnpm add -D "@rsfx/codegen@github:ilaigibb/effect-rs#path:/packages/codegen" --allow-build=esbuild
# The same way for the others: path:/packages/vitest, path:/packages/platform/tauri.
pnpm add -D "@rsfx/vitest@github:ilaigibb/effect-rs#path:/packages/vitest"
```

pnpm builds a package it installs from git, and stops until you allow that. Its
error names an `allowBuilds` key that ends in the commit. Add it to
`pnpm-workspace.yaml` and install again:

```yaml
allowBuilds:
  "@rsfx/codegen@https://codeload.github.com/ilaigibb/effect-rs/tar.gz/<commit>#path:/packages/codegen": true
```

To try a branch, name it on both sides: `branch = "my-branch"` in Cargo, and
`#my-branch&path:/packages/codegen` in pnpm. For a fixed commit, use
`rev = "<commit>"` and `#<commit>&path:/packages/codegen`.

`Cargo.lock` and `pnpm-lock.yaml` each pin a commit, so a build never moves on
its own. Update both together with `cargo update -p rs-effx` and
`pnpm update @rsfx/codegen`; pnpm's error then names the new `allowBuilds` key.
