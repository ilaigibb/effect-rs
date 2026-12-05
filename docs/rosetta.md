# Effect-TS to Rust (`rsfx`) Rosetta Stone

A quick lookup table mapping Effect-TS concepts to idiomatic Rust, Tokio, and `rsfx`.

| Effect-TS | Rust / Tokio / `rsfx` | Notes |
|---|---|---|
| `Effect<A, E>` | `async fn(...) -> Result<A, E>` | Use normal `?` inside functions; no custom monad |
| `Exit<A, E>` / `Cause<E>` | `rsfx::Exit<A, E>` / `rsfx::Cause<E>` | Boundary type distinguishing `Fail`, `Die`, and `Interrupt` |
| `Scope` / `acquireRelease` | `rsfx::Scope` | Hierarchical cancel + tracked child tasks + LIFO uninterruptible finalizers |
| `Fiber` / `Fiber.interrupt` | `rsfx::Fiber` | `interrupt().await` waits for cleanup instead of fire-and-forget `abort()` |
| `Effect.uninterruptible` | `scope.uninterruptible(...)` | Shields atomic writes/commits from cancellation drops |
| `FiberMap` | `rsfx::FiberMap` | Keyed task lifecycle (start, replace, cancel by key) |
| `Effect.all` / `Effect.forEach` | `rsfx::all` / `rsfx::for_each` | Bounded concurrency with fail-fast sibling cancellation |
| `Schedule` / `Effect.retry` | `rsfx::Schedule` | Composable backoff, jitter, recurs, retry predicates, repeat |
| `Redacted.Redacted<A>` | `rsfx::Redacted<T>` | `<redacted>` in `Debug`/`Display`/`tracing`; matches `Schema.Redacted` |
| `Queue` | `tokio::sync::mpsc` | Use Tokio directly |
| `PubSub` | `tokio::sync::broadcast` | Use Tokio directly |
| `Semaphore` | `tokio::sync::Semaphore` | Use Tokio directly |
| `Deferred` | `tokio::sync::oneshot` | Use Tokio directly |
| `SubscriptionRef` | `tokio::sync::watch` | Reactive latest-value stream |
| `Schema` / `TaggedError` | `#[derive(EffectSchema, EffectError)]` | `serde` + generated `effect/Schema` |
| `effect/rpc` | `rsfx-rpc` (`#[effect_rpc]`) | Native `effect/rpc` v4 wire protocol over memory, Tauri IPC, WebSocket |
| `TestClock` | `rsfx::Clock` + Tokio paused time | Deterministic instant time in tests |
| `Effect.withSpan` | `tracing::instrument` + RPC `traceId` | Single trace linking TS Effect spans to Rust spans |
