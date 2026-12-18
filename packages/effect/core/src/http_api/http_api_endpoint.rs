//! An endpoint contract, mirroring `effect/http-api/HttpApiEndpoint`.
//!
//! Each endpoint is a type with one impl of [`HttpApiEndpoint`]: plain Rust items a generator
//! can print. `PATH` is the full path, any group prefix already applied, in Effect's syntax
//! (`/users/:id`, `/files/*`). Use `()` for a part the endpoint does not declare.

use http::request::Parts;
use http::{Method, StatusCode};
use rsfx::schema::Schema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::http_api::http_api_error::Response;
use crate::http_api::http_api_schema::{Payload, Success};

/// A struct of string-tree fields (params, query or headers), or `()`. They decode through its
/// schema, so a hand-written struct derives `Schema` next to serde's derives.
pub trait Fields: Schema + Serialize + DeserializeOwned + Send + 'static {}

impl<T: Schema + Serialize + DeserializeOwned + Send + 'static> Fields for T {}

pub trait HttpApiEndpoint: Send + Sync + 'static {
    /// The endpoint's name in its group.
    const NAME: &'static str;
    const METHOD: Method;
    const PATH: &'static str;
    type Params: Fields;
    type Query: Fields;
    /// Header names are lowercase (`#[serde(rename = "x-request-id")]`).
    type Headers: Fields;
    type Payload: Payload;
    /// `()` is `204 No Content`, Effect's default.
    type Success: Success;
    /// [`std::convert::Infallible`] when the endpoint declares no error.
    type Error: Send + 'static;
    /// The success's content type when it is not its encoding's default, as
    /// `HttpApiSchema.asText({ contentType: "text/html" })` declares.
    const SUCCESS_CONTENT_TYPE: Option<&'static str> = None;

    /// The response for one of its errors. An error's status belongs to the endpoint, as in
    /// Effect, so one error type can answer with different statuses. A type that implements
    /// [`EndpointError`](crate::http_api::EndpointError) delegates to it.
    fn error_response(error: Self::Error) -> Response;

    /// The client side: its error, if a response with `status` and `body` is one.
    fn error_from_response(status: StatusCode, body: &[u8]) -> Option<Self::Error>;
}

/// What a client sends.
pub struct Request<E: HttpApiEndpoint> {
    pub params: E::Params,
    pub query: E::Query,
    pub headers: E::Headers,
    pub payload: E::Payload,
}

impl<E: HttpApiEndpoint> Request<E> {
    pub fn new(
        params: E::Params,
        query: E::Query,
        headers: E::Headers,
        payload: E::Payload,
    ) -> Self {
        Self {
            params,
            query,
            headers,
            payload,
        }
    }
}

impl<E> Default for Request<E>
where
    E: HttpApiEndpoint,
    E::Params: Default,
    E::Query: Default,
    E::Headers: Default,
    E::Payload: Default,
{
    fn default() -> Self {
        Self::new(
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
    }
}

/// What a handler receives: the decoded request, and the raw request head. Values provided by
/// middleware are in `parts.extensions`.
pub struct ServerRequest<E: HttpApiEndpoint> {
    pub params: E::Params,
    pub query: E::Query,
    pub headers: E::Headers,
    pub payload: E::Payload,
    pub parts: Parts,
}

/// What a raw handler (`handleRaw`) receives: the body is left unread.
pub struct RawRequest<E: HttpApiEndpoint> {
    pub params: E::Params,
    pub query: E::Query,
    pub headers: E::Headers,
    pub parts: Parts,
    pub body: crate::http::Body,
}
