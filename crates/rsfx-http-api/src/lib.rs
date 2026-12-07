//! rsfx counterpart of `effect/http-api`: declare an HTTP API in Rust, serve it so a TypeScript
//! `HttpApiClient` cannot tell it from an Effect `HttpApiBuilder` server, and call Effect servers
//! with a typed client.

mod http_api;
mod http_api_builder;
mod http_api_client;
mod http_api_endpoint;
pub mod http_api_error;
mod http_api_group;
mod http_api_middleware;
mod http_api_schema;
mod http_api_security;
mod string_tree;

pub use http_api::{HttpApi, MiddlewareDecl};
pub use http_api_builder::{BuildError, HttpApiBuilder, HttpApp};
pub use http_api_client::{ClientError, HttpApiClient};
pub use http_api_endpoint::{Fields, HttpApiEndpoint, RawRequest, Request, ServerRequest};
pub use http_api_error::EndpointError;
pub use http_api_group::{EndpointDecl, HttpApiGroup, endpoint};
pub use http_api_middleware::{HttpApiMiddleware, MiddlewareRequest};
pub use http_api_schema::{
    Accepted, Binary, BoxStream, Created, Empty, EncodedPayload, Form, Json, Ndjson, NoContent,
    Payload, PayloadSource, Sse, StreamFailure, Success, Text,
};
pub use http_api_security::{ApiKeyLocation, Credential, HttpApiSecurity};
pub use rsfx_macros::HttpApiError;

pub use http::{self, Method, StatusCode};
pub use rsfx::Never;
pub use rsfx_http::{Body, Bytes, HttpServer};
