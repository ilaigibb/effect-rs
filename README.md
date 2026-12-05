# rsfx

**Rust Effects.** Idiomatic Effect patterns for Rust with native `effect@4` (`effect/rpc`, `effect/Schema`, tracing) interoperability.

> Take two TypeScript Effect packages talking to each other. Swap one out for Rust, and you shouldn't notice or be bothered by the difference.

## Design principles

- **Idiomatic Rust, not a JS monad port:** Keep normal `async fn -> Result<T, E>`, `Stream`, `serde`, `tokio`, and `tracing`. Never fork Tokio or fight the borrow checker to copy `Effect.pipe`.
- **Real `effect/rpc` v4 wire compatibility:** Rust natively speaks `effect/rpc`'s message envelope (`Request`, `Ack` stream backpressure, `Interrupt`, `Chunk`, `Exit`, `Ping`/`Pong`, `Eof`, `traceId`/`spanId`) over pluggable transports (in-memory, Tauri IPC, WebSocket).
- **One source of truth for contracts:** `#[derive(EffectSchema, EffectError)]` and `#[effect_rpc]` emit real TypeScript `effect/Schema` and `RpcGroup` definitions (with `Schema.Redacted` and tagged error unions).
- **Structured concurrency & resilience on Tokio:** `Scope`, `Fiber`, `uninterruptible`, `FiberMap`, bounded-concurrency `all`/`for_each`/`race`, `Redacted<T>`, `Cause`/`Exit`, and first-class `Schedule`.

## Workspace layout

- `crates/rsfx`: Core runtime primitives (`Cause`, `Exit`, `Redacted`, `Scope`, `Fiber`, `Schedule`, fan-out combinators, test utilities).
- `crates/rsfx-macros`: Proc macros (`#[derive(EffectSchema, EffectError)]`, `#[effect_rpc]`).
- `crates/rsfx-rpc`: Native `effect/rpc` v4 protocol server and transport adapters (`memory`, `tauri`, `ws` features).
- `conformance/`: Live TypeScript `effect@4.2.0` <-> Rust wire conformance tests.
- `docs/rosetta.md`: Effect-TS to Rust/Tokio/`rsfx` lookup guide.

## Status

Early v0.1 bootstrap, dogfooded first by [Amberite](https://github.com/amberitedev/code).
