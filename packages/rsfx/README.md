# rsfx

The TypeScript half of [rsfx](https://github.com/ilaigibb/rsfx), the bridge between Rust and TypeScript Effect. It holds the codegen that the `rsfx::import!` macro runs to give Rust your TypeScript contracts (`rsfx/codegen`), and `RustProgram`, which runs a Rust program in a TypeScript test (`rsfx/testing`).

Install it next to the `rsfx` crates, at the same version:

```sh
cargo add rsfx rsfx-ts
pnpm add -D rsfx --allow-build=esbuild
```

See [Install rsfx](https://github.com/ilaigibb/rsfx/blob/main/docs/user/install.md).
