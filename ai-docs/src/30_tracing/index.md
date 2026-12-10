## Tracing

Rust spans are `tracing` spans. Each RPC call runs in one named `rpc.server`
that carries the Effect caller's `trace_id` and `span_id`, so spans opened in a
handler nest under it, and an `RpcClient` call inside a handler continues the
caller's trace. Each `rsfx::sql` statement is a span too. Export them with any
`tracing` subscriber. For the TypeScript side, see Effect's
[Observability](https://github.com/Effect-TS/effect/blob/effect%404.2.0/LLMS.md#observability).
