# Use rsfx from git

Until rsfx is on crates.io and npm, take both halves from GitHub. Keep them on the same commit: rsfx checks that the crate and `@rsfx/codegen` have one version, and every commit before the first release is `0.1.0`, so a mismatch would not be caught.

## Install

In the crate that imports contracts:

```sh
cargo add --git https://github.com/ilaigibb/rsfx rsfx
```

At the root of the JavaScript workspace:

```sh
pnpm add -D "@rsfx/codegen@github:ilaigibb/rsfx#path:/packages/codegen" --allow-build=esbuild
```

Add `@rsfx/vitest` the same way, with `path:/packages/vitest`, to [test a Rust program from TypeScript](./testing.md).

pnpm builds a package when it installs it from git, and stops until you allow that. Its error names an `allowBuilds` key that ends in the commit. Add it to `pnpm-workspace.yaml` and install again:

```yaml
allowBuilds:
  "@rsfx/codegen@https://codeload.github.com/ilaigibb/rsfx/tar.gz/<commit>#path:/packages/codegen": true
```

## Use a branch

To try a branch before it reaches `main`, name it on both sides:

```toml
rsfx = { git = "https://github.com/ilaigibb/rsfx", branch = "my-branch" }
```

```sh
pnpm add -D "@rsfx/codegen@github:ilaigibb/rsfx#my-branch&path:/packages/codegen"
```

For a fixed commit, use `rev = "<commit>"` in Cargo and `#<commit>&path:/packages/codegen` in pnpm.

## Update

`Cargo.lock` and `pnpm-lock.yaml` each pin a commit, so a build never moves on its own. Update both halves together:

```sh
cargo update -p rsfx
pnpm update @rsfx/codegen
```

The new commit needs its own `allowBuilds` key. pnpm's error names it: replace the old key with it and install again.
