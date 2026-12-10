## Serving an RPC group from Rust

An imported `RpcGroup` is served by `RpcServer`, and a TypeScript Effect client
cannot tell it from an Effect server. Every transport Effect's server has works:
a websocket, HTTP, and any byte stream (see
[HTTP and sockets](#http-and-sockets)).
