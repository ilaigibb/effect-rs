## Serving an RPC group from Rust

An imported `RpcGroup` is served by `RpcServer`, and a TypeScript Effect client
cannot tell it from an Effect server. Every transport Effect's server has works:
a websocket, HTTP, and any byte stream (see
[HTTP and sockets](#http-and-sockets)).

A group built with Effect's `merge` holds the merged group's RPCs as the same
Rust types, whatever middleware each group adds, and implements
`Includes<MergedGroup>`. Write the shared handlers once, on a
`RpcServerBuilder<MergedGroup>`, and `include` them in each group's server. A
middleware added there runs for the merged group's RPCs only, as Effect's
`group.middleware(...)` does.
