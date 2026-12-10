## Typed errors

An RPC's errors are Rust types: the imported error itself when there is one, or
an enum named after the RPC (`CompleteTodoError`) when its error is a union or
its group has middleware with errors. The enum has a `From` for each member, so
`?` and `.into()` work on the shared error types. Middleware errors join it as
they join Effect's `Rpc.exitSchema`.

Return a typed error with `Err`. A broken invariant is a defect: call
`rsfx::die`, as `Effect.die`. A panic is a defect too, and crosses as Effect's
default handler sends a thrown error. Handle the TypeScript side as in
[Error handling](https://github.com/Effect-TS/effect/blob/effect%404.2.0/LLMS.md#error-handling).
