## Testing across both languages

`@rsfx/vitest` runs a Rust program inside an Effect test, the way
`@effect/vitest` runs Effect code, and hands real `effect/rpc` clients to it.
Write the test as Effect's
[Testing](https://github.com/Effect-TS/effect/blob/effect%404.2.2/LLMS.md#testing-effect-programs)
section shows.

Install `@rsfx/vitest` beside `@rsfx/codegen`, at the same version. Give the
program a feature that turns on rsfx's `testing` feature, and build with it for
tests. It costs nothing until a test starts the program; leave it off for
release builds.

```toml
[features]
testing = ["rs-effx/testing"]
```

`program.settle` waits until the program is idle and what it sent has arrived.
It sees requests and work started with `Fiber::spawn`, not a bare
`tokio::spawn`. Under `TestHost.layer()`, `TestHost.settle` waits for every
program as well as the UI. Sleep with `rsfx::clock`, so `TestClock.adjust`
drives the program's sleeps in time order with the test's own. To catch a sleep
that skips it, add this to `clippy.toml`:

```toml
disallowed-methods = [
  { path = "tokio::time::sleep", reason = "use rsfx::clock::sleep, which tests can drive" },
  { path = "tokio::time::timeout", reason = "use rsfx::clock::timeout, which tests can drive" },
  { path = "std::time::SystemTime::now", reason = "use rsfx::clock::now, which tests can drive" },
]
```
