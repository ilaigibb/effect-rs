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
