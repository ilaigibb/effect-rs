# rsfx

The codegen that [rsfx](https://github.com/ilaigibb/effect-rs)'s `import!` macro runs to give Rust your TypeScript Effect contracts, and `rsfx-codegen rust`, which gives TypeScript your Rust crates as packages. rsfx is the bridge between Rust and TypeScript Effect.

Install it next to the `rsfx` crates, at the same version:

```sh
cargo add rs-effx
pnpm add -D @rsfx/codegen --allow-build=esbuild
```

See [Installing rsfx](https://github.com/ilaigibb/effect-rs/blob/main/LLMS.md#installing-rsfx).
