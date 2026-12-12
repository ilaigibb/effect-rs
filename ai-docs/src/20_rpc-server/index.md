## Serving an RPC group from Rust

An imported `RpcGroup` is served by `RpcServer`, and a TypeScript Effect client
cannot tell it from an Effect server. Every transport Effect's server has works:
a websocket, HTTP, and any byte stream (see
[HTTP and sockets](#http-and-sockets)).

A group built with Effect's `merge` holds the merged group's RPCs as the same
Rust types, whatever middleware each group adds, and implements
`Includes<MergedGroup>`. Write the shared handlers once, on a
`RpcServerBuilder<MergedGroup>`, and `include` them in each group's server.

Middleware is keyed, as in Effect. `import!` of an `RpcMiddleware.Service` gives
its key, a type with the middleware's `KEY` and `Error`. Register an
implementation with `provide::<Key>(middleware)`; its error must be the key's,
or it does not compile. It runs on each RPC whose contract lists the key, through
`Rpc.middleware` or `group.middleware(...)`, in Effect's order: a group's
middleware before an RPC's own. `build` fails when an RPC lists a key nothing
provides. Plain `middleware(m)` has no key and runs on every RPC, before keyed
middleware.

A handler or middleware reads the RPC as the served group holds it from its
`RpcContext`, as an Effect handler reads `options.rpc`:
`context.annotation_as::<bool>("acme/Remote")` gives what `Rpc.annotate` or
`group.annotateRpcs(...)` set under that key, and `context.rpc().middleware`
lists the keys of its middleware there. Only annotations whose values are JSON
cross; a `Context.Reference` the RPC does not set is `None`, so apply its
default in Rust.
