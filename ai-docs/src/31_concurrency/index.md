## Fibers, the clock, schedules and shared state

Rust already has `async`, tasks and channels. rsfx adds the pieces of Effect's
runtime that make cancel and tests behave as they do in Effect:

- `Fiber::spawn` is `Effect.forkChild`: `interrupt` stops the fiber and waits
  for its cleanup, and `join` returns its `Exit`.
- `FiberMap` is Effect's: background jobs by key. `run` replaces and interrupts
  the key's fiber, or keeps it with `run_with` and `only_if_missing`; `remove`,
  `clear` and `close` wait for cleanup. `FiberSet` has no keys and `FiberHandle`
  holds one fiber. Dropping the last clone interrupts every fiber without
  waiting. A fiber that holds a clone of its own map keeps the map alive, so end
  that one with `close()` or tie it to a scope with `make(&scope)`.
- `rsfx::clock` (`sleep`, `timeout`, `now`) is `Clock`. Outside a test it is
  tokio's; under `@rsfx/vitest` it follows the test's `TestClock`.
- `SubscriptionRef` is Effect's: a value with `get`, `set`, `update` and
  `update_some`, whose `changes` stream starts with the current value. Streamed
  from an RPC, it is a live value on the Effect side.
- `PubSub` is Effect's: `bounded` (a publish waits for room), `dropping`,
  `sliding` and `unbounded`, each with an optional replay. `subscribe` answers
  a `Subscription`, unsubscribed when dropped, with `take`, `take_all`,
  `take_up_to` and `take_between`; as a `Stream` it ends when the PubSub shuts
  down. A take on a shut down PubSub interrupts its fiber.
- `Queue` is Effect's: `bounded` (an offer waits for room), `dropping`,
  `sliding` and `unbounded`, with each message going to one of its takers.
  `take`, `take_all`, `take_n` and `take_between` answer `Ok(None)` once the
  queue `end`ed and `Err` once it `fail`ed, after the messages already offered.
  `end_with` is `Queue.into`: it runs a producer and ends the queue however the
  producer ends, once it has started. `stream` is `Stream.fromQueue`. A take on
  a shut down or interrupted queue interrupts its fiber, and waits forever
  outside one, so run both sides with `Fiber::spawn`. For one consumer and none of this, use tokio's `mpsc`.
- `Deferred` is Effect's: a result set once (`succeed`, `fail`, `done`) for all
  who `wait`. `complete` runs a future and settles it even when the future
  panics or is dropped, once it has started. `exit` waits for the `Exit`, for callers outside a fiber.
- `Latch` is Effect's: `wait` returns once it is `open`, and `release` lets
  through only who waits now.
- `rsfx::retry` and `rsfx::repeat` are `Effect.retry` and `Effect.repeat`,
  with `retry_or_else` and `repeat_or_else`. They take a `Schedule` or
  `schedule::Options` (`schedule`, `times`, `r#while`, `until`). Schedules are
  Effect's: `spaced`, `fixed`, `windowed`, `exponential`, `fibonacci`, `recurs`
  and `during`, combined with `min`, `max` and `concat`, and changed with
  `jittered`, `up_to_times`, `up_to_duration`, `modify_delay` and `r#while`. A
  schedule here has no input or output: `repeat` answers the last value.
  `Schedule::to_step` steps one by hand. `Schedule::delay(n)` answers one delay
  by its count, for a retry whose count is stored. Give backoff that many
  programs share `jittered`, so they do not all come back at once. `rsfx::schedule` is `Effect.schedule`,
  which waits before the first run too and answers how many times it ran, and
  `rsfx::delay` is `Effect.delay`.
- `rsfx::cron::Cron` is Effect's, in any `chrono::TimeZone`:
  `Cron::parse("0 9 * * MON-FRI", chrono_tz::Europe::Berlin)?`, or `Cron::make`
  from `Fields`. `next`, `prev` and `sequence` answer UTC times, and `next` is
  `None` for a date that never comes. `on_dst_overlap` picks which run counts
  when clocks move back and an hour comes twice. `Schedule::cron(cron)` waits
  for each match: use it with `rsfx::schedule`, as `repeat` runs once at the start.
- `Semaphore` is Effect's: `take`, `release`, `with_permits`. A dropped wait or
  `with_permits` gives back what it took.
- `PartitionedSemaphore` is Effect's: permits that keys share, such as downloads
  by host. Waiting keys take turns, so a long queue on one cannot starve another.
- `RcMap` is Effect's: `get` looks a key up once and shares the resource until
  the last scope holding it closes, then keeps it for its `idle_time_to_live`.
  `rsfx::scoped` is `Effect.scoped`, closing a new `Scope` however its work ends.
- `rsfx::shutdown_signal()` resolves on Ctrl-C, or when a test stops the
  program.
