//! `effect/http`: the HTTP server, router, client and trace propagation that `http_api` and RPC
//! over HTTP build on. Thin glue over hyper.
//!
//! Without the `http` feature, when `rpc` alone brings this module, only what the wire itself
//! needs is left: [`Headers`], routing, cookies, query strings and trace headers.

#[cfg(feature = "http")]
mod body;
pub mod cookies;
#[cfg(feature = "http")]
mod etag;
pub mod find_my_way;
mod headers;
#[cfg(feature = "http")]
mod http_client;
#[cfg(feature = "http")]
mod http_client_error;
#[cfg(feature = "http")]
mod http_client_request;
#[cfg(feature = "http")]
pub mod http_client_response;
#[cfg(feature = "http")]
mod http_router;
#[cfg(feature = "http")]
mod http_server;
#[cfg(feature = "http")]
pub mod http_static_server;
pub mod http_trace_context;
#[cfg(feature = "http")]
pub mod mime;
#[cfg(feature = "http")]
pub mod multipart;
#[cfg(feature = "websocket")]
mod upgrade;
#[cfg(feature = "http")]
pub mod url;
pub mod url_params;

#[cfg(all(feature = "http", any(feature = "http-api", feature = "rpc")))]
pub(crate) use body::describe;
#[cfg(feature = "http")]
pub use body::{Body, BoxError};
#[cfg(feature = "http")]
pub use bytes::Bytes;
#[cfg(feature = "http")]
pub use etag::Etag;
pub use headers::Headers;
pub use http;
#[cfg(feature = "http")]
pub use http_client::{
    HttpClient, RetryTransient, WithRateLimiter, is_transient_error, is_transient_response,
};
#[cfg(feature = "http")]
pub use http_client_error::{HttpClientError, HttpClientErrorReason};
#[cfg(feature = "http")]
pub use http_client_request::HttpClientRequest;
#[cfg(feature = "http")]
pub use http_router::HttpRouter;
#[cfg(feature = "http")]
pub use http_server::{Handler, HttpServer, RemoteAddress, empty_response};
#[cfg(feature = "http")]
pub use http_static_server::HttpStaticServer;
#[cfg(feature = "http")]
pub use multipart::{Multipart, MultipartError, MultipartLimits};
#[cfg(feature = "tls")]
pub use rustls;
#[cfg(feature = "websocket")]
pub use upgrade::WebSocketUpgrade;
pub use url_params::UrlParams;
