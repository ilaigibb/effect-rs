# Test a Rust program from TypeScript

`rsfx/testing` runs your Rust program in a TypeScript test, and hands real `effect/rpc` clients to it. The test then drives the program the way it drives an Effect service: its `TestClock` moves the program's clock, and `TestHost.settle` waits until the program is idle.

## Set up

Give the program a feature that turns on rsfx's `testing` feature, and build with it for tests:

```toml
[features]
testing = ["rsfx/testing"]
```

```sh
cargo build --features testing
```

The feature costs nothing until a test starts the program, and a build without it does not compile the test code at all. Leave it off for release builds.

## Run the program

```ts
import { RustProgram } from "rsfx/testing";

Effect.gen(function* () {
  const program = yield* RustProgram.make({ command: "target/debug/my-app" });
  const client = yield* program.client(TodoRpcs);
  yield* client["todos.create"]({ title: "Ship it" });
});
```

`make` starts the program with `RSFX_TEST=1` and waits until its server listens. Closing the scope stops it. `program.stop` and `program.start` restart it, and its clients carry on.

## Wait until it is idle

`program.settle` returns once the program has nothing left to do and what it sent has arrived. Under `TestHost.layer()`, `TestHost.settle` waits for every program as well as the UI.

Settle sees a request until its answer is sent, and work started with `rsfx::Fiber::spawn`. It cannot see a bare `tokio::spawn`, so start background work with `Fiber::spawn`.

## Drive the clock

Sleep with `rsfx::clock` instead of `tokio::time`:

```rust
use rsfx::clock;

clock::sleep(Duration::from_secs(60)).await;
let now = clock::now();
```

Under `TestClock.layer()`, these follow the test's clock, as an Effect service's `Clock` does. `TestClock.adjust` wakes the program's sleeps in time order with the test's own, and runs each one to the end before the next. Settle first, so the program's sleeps are on the clock before you move it:

```ts
Effect.gen(function* () {
  yield* client["reminders.start"]();
  yield* program.settle;
  yield* TestClock.adjust("1 hour");
});
```

Outside a test, `rsfx::clock` is `tokio::time` and `SystemTime`.

To catch a sleep that skips the clock, add this to `clippy.toml`:

```toml
disallowed-methods = [
  { path = "tokio::time::sleep", reason = "use rsfx::clock::sleep, which tests can drive" },
  { path = "tokio::time::timeout", reason = "use rsfx::clock::timeout, which tests can drive" },
  { path = "std::time::SystemTime::now", reason = "use rsfx::clock::now, which tests can drive" },
]
```

## Check that a contract means the same on both sides

`rsfx::testing::roundtrip()` sends random values of every imported type through real Effect and back, and fails on the first that changes. Add it as a test:

```toml
[dev-dependencies]
rsfx = { version = "...", features = ["roundtrip"] }
```

```rust
#[test]
fn contracts_round_trip() {
    rsfx::testing::roundtrip();
}
```

It is seeded, so a failure repeats. Set `RSFX_ROUNDTRIP_SEED` to try other values.

## Random values

`rsfx::arbitrary::sample::<T>(seed, count)`, behind the `arbitrary` feature, makes values of a contract type that meet its checks, as Effect's `Arbitrary` does. A string checked with a pattern is not supported yet.
