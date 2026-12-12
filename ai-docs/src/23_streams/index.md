## Streams and cancel

An RPC with `stream: true` is a Rust `Stream` on both sides. Cancel is Rust's
`Drop`: when the Effect caller interrupts, rsfx drops the handler's future or
stream, and dropping a client's stream interrupts it on the server.

- `rsfx::ensuring(future, cleanup)` is `Effect.ensuring`: async cleanup the
  interrupt waits for.
- `rsfx::uninterruptible(future)` is `Effect.uninterruptible`: an interrupt
  waits until it ends.
- Start background work with `rsfx::Fiber::spawn`, not `tokio::spawn`: a fiber
  is interrupted with its parent and waits for its cleanup, and tests can see
  it.

A list streams better as changes than as a whole value. Give the stream RPC the
success `LiveMap.Change(Row, Id)` from `@rsfx/effect` and serve it from an
`rsfx::LiveMap`, which Rust imports the change as: `rsfx::MapChange<Row, Id>`.
Each reader gets a `Snapshot` of every row, then an `Upsert` or `Remove` per
change, in order. A reader that falls behind, or reconnects, gets a fresh
snapshot instead of catching up, so nothing has to remember what it missed. On
the screen, `Stream.mapAccum` with `LiveMap.applyChange` folds the changes into
a `ReadonlyMap` a `Query.StreamService` holds. Keep a single value in a
`SubscriptionRef`, which streams the whole value on each change.
