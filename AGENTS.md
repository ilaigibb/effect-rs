# rsfx

`rsfx` brings the highest-leverage parts of Effect (`effect@4.2.0`) to idiomatic Rust and bridges Rust directly into TypeScript Effect apps over native `effect/rpc` and `effect/Schema`.

## North-star bar

1. **Swapability:** Swap one TypeScript Effect package for a Rust `rsfx` package and the TypeScript caller should not notice. Typed errors, streaming with backpressure, cross-wire `Interrupt` cancellation, secret redaction, and `traceId` propagation all work seamlessly.
2. **Effect-lover comfort in Rust:** Someone (human or agent) who knows and loves both Rust and Effect should reach for `rsfx` naturally without fighting Rust syntax or giving up `tokio`, `serde`, `sqlx`, `tauri`, or `axum`.
3. **Zero Amberite coupling:** Amberite is the first dogfood consumer, never a dependency. Keep every crate general-purpose and publishable on crates.io.

## Non-negotiable invariants

- **No custom async executor, no `Effect<A, E, R>` monad:** Build cleanly on standard `tokio`, `async fn`, `Result<T, E>`, `serde`, and `tracing`.
- **Use `Exit` / `Cause` at boundaries only:** Normal Rust functions return `Result<T, E>` so `?` stays ergonomic. Boundaries (fibers, scopes, retries, RPC) classify `Fail` (expected domain error), `Die` (bug/defect, including explicit `.or_die()` for `panic = "abort"` release builds), and `Interrupt` (cancellation).
- **Interrupt safety:** Always provide `scope.uninterruptible(...)` so cancelling a caller cannot cut critical writes or commits in half. `fiber.interrupt().await` waits for child cleanup and reverse-order finalizers.
- **Strict serde <-> `effect/Schema` wire contract:**
  - Tagged enums enforce `#[serde(tag = "_tag")]`.
  - `Redacted<T>` prints `<redacted>` in `Debug`/`Display`/`tracing` and encodes identically to `Schema.Redacted`.
  - Document and test exact encodings for `Option`, `u64`/`i64`, and `Cause` against real `effect@4.2.0` in `conformance/`.
- **Real conformance tests:** Never guess the `effect/rpc` wire format. Every wire feature (`Request`, `Ack` backpressure, `Interrupt`, `Chunk`, `Exit`, `Ping`/`Pong`, `Eof`, `traceId`) must be proven against real `effect@4.2.0` `RpcClient` in `conformance/`.
- **Never write generated TS files inside a proc macro:** Emit TS files from a dedicated generator/test binary or dev watcher, never as a side effect of `rustc` macro expansion.
- **Focused tests, no sleeps:** Tests use deterministic clocks and event milestones, never wall-clock sleeps.

## Target v0.1 scope

- `Cause`, `Exit`, `Redacted<T>`
- `Scope`, `Fiber`, `uninterruptible`, `FiberMap`
- Bounded-concurrency `all`, `for_each`, `race` (fail-fast sibling cancellation)
- Composable `Schedule` (`retry`, `repeat`, exponential, spaced, jitter, recurs, timeouts) + `Clock` / `Random`
- `#[derive(EffectSchema, EffectError)]` + `#[effect_rpc]` + TS `Schema`/`RpcGroup` emission
- `effect/rpc` v4 server with `Ack` backpressure, `Interrupt` -> Rust `Scope` cancel, `traceId` -> Rust `tracing::Span`, over `memory`, `tauri`, and `ws` transports
- Live `effect@4.2.0` <-> Rust conformance suite + `docs/rosetta.md`

## Commands

- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo fmt --all -- --check`
