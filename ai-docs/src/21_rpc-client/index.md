## Calling TypeScript from Rust

`RpcClient` calls an Effect RPC server the way Effect's own client does. A call
returns the success, or an `RpcError` whose `Failure` is the RPC's typed error.
`call_with` and `stream_with` take `CallOptions`, for headers and a parent span.
`RpcClient::http` and `RpcClient::socket` connect over the other transports.
