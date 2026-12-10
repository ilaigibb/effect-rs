## HTTP and sockets

`rsfx::http` is `effect/http` on hyper: `HttpServer`, `HttpRouter` with
Effect's path syntax, `HttpClient`, and trace headers. `rsfx::socket` is
`effect/socket`: a `Socket` over a websocket or any byte stream, such as a TCP
or QUIC stream. An `RpcServer` serves over all of them at once.

`rsfx::http_api` is `effect/http-api`: declare an `HttpApi` in Rust and serve it
so Effect's `HttpApiClient` cannot tell it from `HttpApiBuilder`. `import!`
cannot bring an `HttpApi` from TypeScript yet, so for now an RPC group is the
contract to share. See the
[conformance `HttpApi`](./packages/effect/core/examples/http_api_conformance/api.rs)
for every feature it supports.
