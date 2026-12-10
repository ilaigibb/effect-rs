## Fibers, the clock and SubscriptionRef

Rust already has `async`, tasks and channels. rsfx adds the pieces of Effect's
runtime that make cancel and tests behave as they do in Effect:

- `Fiber::spawn` is `Effect.forkChild`: `interrupt` stops the fiber and waits
  for its cleanup, and `join` returns its `Exit`.
- `rsfx::clock` (`sleep`, `timeout`, `now`) is `Clock`. Outside a test it is
  tokio's; under `@rsfx/vitest` it follows the test's `TestClock`.
- `SubscriptionRef` is Effect's: a value with `get`, `set` and `update`, whose
  `changes` stream starts with the current value. Streamed from an RPC, it is a
  live list on the Effect side.
- `rsfx::shutdown_signal()` resolves on Ctrl-C, or when a test stops the
  program.
