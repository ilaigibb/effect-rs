# Development

## First checkout

You need the Rust toolchain from `rust-toolchain.toml` (rustup installs it on the first cargo call), Node 24, and pnpm. From the repository root:

```sh
pnpm install
cargo build
```

`pnpm install` also links the repo's own npm packages (`@rsfx/codegen`, `@rsfx/vitest`, `@rsfx/effect`) into `node_modules`, so `import!` finds its codegen here exactly as it does in a user's repo, running the TypeScript source instead of a build.

## The green set

CI ([`ci.yml`](../../.github/workflows/ci.yml)) runs these, and a change keeps them green:

```sh
node scripts/version.ts
node scripts/effect-version.ts
node scripts/licenses.ts
cargo fmt --check
pnpm --filter @rsfx/codegen check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
npx vp test run packages/codegen packages/effect packages/vitest
cd conformance && npx vp test run && cd ..
node conformance/rpc/diff.ts
node conformance/http-api/probe.ts
```

The conformance steps run real `effect@4.2.2` against rsfx. `diff.ts` and `probe.ts` print a count of known differences; that count only goes down.

`cargo test` starts Effect servers with Node, so run `pnpm install` first.

## The Tauri workspace

`packages/platform/tauri` is its own Cargo workspace with the sample app, so the commands above never build Tauri. Its green set, from that folder:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
npx vp test run
```

The TypeScript tests build a mock Tauri app (`examples/tauri_conformance.rs`) and drive it with real Effect. To run the sample, start `npx vp dev` in `sample/`, then `cargo run -p rsfx-platform-tauri-sample` here; open http://localhost:1420 in a browser to use it from a tab too. On Linux, Tauri needs the WebKitGTK packages that CI installs.

## Where the import pipeline lives

`conformance/import` is a small user workspace: a pnpm workspace of contracts and the crates that import them. It keeps its own `target/`, and its tests build it with cargo. [Importing TypeScript contracts](../internals/import.md) explains the pipeline.
