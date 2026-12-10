# rsfx documentation

rsfx is the bridge between Rust and TypeScript Effect. A TypeScript Effect app
calls a Rust service like any other Effect service, Rust calls TypeScript the
same way, and both share one set of contracts, written once in TypeScript.

Use rsfx when one app has both languages: an Effect frontend or server with a
Rust core, a Tauri app, or a Rust program a TypeScript service drives. Rust
gets Effect's typed errors, streams, cancel, tracing and schema rules where they
cross; inside Rust you write plain `async` Rust with `Result` and `?`.

This documentation covers only what rsfx adds. For writing Effect code itself
(`Effect.gen`, `Schema`, services, errors, streams, RPC groups), read Effect's
[`LLMS.md`](https://github.com/Effect-TS/effect/blob/effect%404.2.0/LLMS.md).
Everything it says about the TypeScript side holds unchanged when the other side
is Rust.

**Note**: The examples in this documentation contain comments for illustration
purposes. In practice, you would not include these comments in your code.
