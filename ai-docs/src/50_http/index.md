## HTTP and sockets

`rsfx::http` is `effect/http` on hyper: `HttpServer`, `HttpRouter` with
Effect's path syntax, `HttpClient`, and trace headers. `rsfx::socket` is
`effect/socket`: a `Socket` over a websocket or any byte stream, such as a TCP
or QUIC stream. An `RpcServer` serves over all of them at once.

Requests, responses and headers are the `http` crate's, with one `Body` type, so
`HttpClientRequest` is only a builder and `http_client_response` a module of
functions. `HttpClient::make` turns any function into a client, for tests.

`HttpStaticServer` serves a folder and `Multipart` reads uploads. With only
those pieces needed, `Etag` and `mime::get_type` stand on their own.

`rsfx::http_api` is `effect/http-api`. Import an `HttpApi` from TypeScript and
Rust serves it so Effect's `HttpApiClient` cannot tell it from `HttpApiBuilder`,
and calls it, Effect's server included, as `HttpApiClient.make` does. A
`StreamUint8Array` payload or success is a `Body` that is never held whole, for
big files: the handler reads it as it arrives, and a payload's `maxBytes` caps
it. Any other payload is read whole, so a server that takes requests from
strangers sets `HttpApiBuilder::max_body_size`, Effect's `MaxBodySize`, which
has no default. Bytes (`asUint8Array`) and text (`asText`) cross as `Bytes` and `String`,
a success answering with the `contentType` they declare, such as `text/html`,
and a `WithHeaders` success as `WithHeaders { body, headers }`, its headers
read and written like request headers. An endpoint Rust cannot make yet (a
stream of values, several successes, a form response, middleware) fails where it is
named, and so does serving its API. To declare an
`HttpApi` in Rust instead, see the
[conformance `HttpApi`](./packages/effect/core/examples/http_api_conformance/api.rs).
