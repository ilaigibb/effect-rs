//! rsfx counterpart of `effect/http`: the HTTP server, router, client and trace propagation that
//! `rsfx-http-api` and `rsfx-rpc`'s HTTP protocol build on. Thin glue over hyper.
//!
//! Without the default `hyper` feature only what the wire itself needs is left: [`Headers`],
//! routing, cookies, query strings and trace headers.

#[cfg(feature = "hyper")]
mod body;
pub mod cookies;
pub mod find_my_way;
mod headers;
#[cfg(feature = "hyper")]
mod http_client;
#[cfg(feature = "hyper")]
mod http_router;
#[cfg(feature = "hyper")]
mod http_server;
pub mod http_trace_context;
#[cfg(feature = "websocket")]
mod upgrade;
pub mod url_params;

#[cfg(feature = "hyper")]
pub use body::{Body, BoxError};
#[cfg(feature = "hyper")]
pub use bytes::Bytes;
pub use headers::Headers;
pub use http;
#[cfg(feature = "hyper")]
pub use http_client::HttpClient;
#[cfg(feature = "hyper")]
pub use http_router::HttpRouter;
#[cfg(feature = "hyper")]
pub use http_server::{Handler, HttpServer, RemoteAddress, empty_response};
#[cfg(feature = "tls")]
pub use rustls;
#[cfg(feature = "websocket")]
pub use upgrade::WebSocketUpgrade;
