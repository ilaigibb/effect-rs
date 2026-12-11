## Typed errors

An RPC's errors are Rust types: the imported error itself when there is one, or
an enum named after the RPC (`CompleteTodoError`) when its error is a union. The
enum has a `From` for each member, so `?` and `.into()` work on the shared error
types. A handler fails with that error.

A caller also gets the errors of the group's middleware, as Effect's
`Rpc.exitSchema` adds them. When middleware adds errors, the group's module has
`{Rpc}Failure` (`DeleteTodoFailure`), the RPC's error and the middleware's
together, and `RpcClient` returns it. In generic code it is
`<R as Member<G>>::Failure`.

Return a typed error with `Err`. A broken invariant is a defect: call
`rsfx::die`, as `Effect.die`. A panic is a defect too, and crosses as Effect's
default handler sends a thrown error. Handle the TypeScript side as in
[Error handling](https://github.com/Effect-TS/effect/blob/effect%404.2.0/LLMS.md#error-handling).
