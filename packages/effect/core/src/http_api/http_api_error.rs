//! Typed errors, mirroring `effect/http-api/HttpApiError`.
//!
//! An endpoint's error is any [`EndpointError`]. Derive it with `#[derive(HttpApiError)]`: a
//! struct answers with its JSON (serde) and `#[http_api(status = N)]` (500 without one, as in
//! Effect), and an enum of newtype variants delegates to each variant, which is how an endpoint
//! declares several errors. Tag each error struct with `#[serde(tag = "_tag")]` so its JSON
//! carries `_tag` the way Effect's `Schema.TaggedError` does.

use std::convert::Infallible;

use crate::http::Body;
use http::StatusCode;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::http_api::http_api_schema::{APPLICATION_JSON, response};

/// The response type errors produce.
pub type Response = http::Response<Body>;

pub trait EndpointError: Sized + Send + 'static {
    fn into_response(self) -> Response;

    /// The client side: this error, if a response with `status` and `body` is one.
    fn from_response(status: StatusCode, body: &[u8]) -> Option<Self>;
}

impl EndpointError for Infallible {
    fn into_response(self) -> Response {
        match self {}
    }

    fn from_response(_: StatusCode, _: &[u8]) -> Option<Self> {
        None
    }
}

/// An empty response. Used by the derive for `no_content` errors.
pub fn empty_response(status: u16) -> Response {
    response(status, None, Body::empty())
}

/// The JSON response for an error. Used by the derive; an encoding failure is a defect (500).
pub fn json_response<T: Serialize>(status: u16, error: &T) -> Response {
    match rsfx::json::to_vec(error) {
        Ok(body) => response(status, Some(APPLICATION_JSON), body),
        Err(_) => response(500, None, Body::empty()),
    }
}

/// Decodes a JSON error body when the status is the error's. Used by the derive.
pub fn json_from_response<T: DeserializeOwned>(
    expected: u16,
    status: StatusCode,
    body: &[u8],
) -> Option<T> {
    if status.as_u16() != expected {
        return None;
    }
    serde_json::from_slice(body).ok()
}

pub(crate) fn has_tag(body: &[u8], tag: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Tagged {
        #[serde(rename = "_tag")]
        tag: String,
    }
    serde_json::from_slice::<Tagged>(body).is_ok_and(|tagged| tagged.tag == tag)
}

macro_rules! builtin {
    ($($(#[$doc:meta])* $name:ident, $no_content:ident, $status:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub struct $name;

        impl $name {
            pub const STATUS: u16 = $status;
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeStruct;
                let mut s = serializer.serialize_struct(stringify!($name), 1)?;
                s.serialize_field("_tag", stringify!($name))?;
                s.end()
            }
        }

        impl EndpointError for $name {
            fn into_response(self) -> Response {
                json_response($status, &self)
            }

            fn from_response(status: StatusCode, body: &[u8]) -> Option<Self> {
                (status.as_u16() == $status && has_tag(body, stringify!($name))).then_some($name)
            }
        }

        #[doc = concat!("[`", stringify!($name), "`] as an empty response.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub struct $no_content;

        impl EndpointError for $no_content {
            fn into_response(self) -> Response {
                response($status, None, Body::empty())
            }

            fn from_response(status: StatusCode, _: &[u8]) -> Option<Self> {
                (status.as_u16() == $status).then_some($no_content)
            }
        }
    )*};
}

builtin! {
    BadRequest, BadRequestNoContent, 400;
    Unauthorized, UnauthorizedNoContent, 401;
    Forbidden, ForbiddenNoContent, 403;
    NotFound, NotFoundNoContent, 404;
    MethodNotAllowed, MethodNotAllowedNoContent, 405;
    NotAcceptable, NotAcceptableNoContent, 406;
    RequestTimeout, RequestTimeoutNoContent, 408;
    Conflict, ConflictNoContent, 409;
    Gone, GoneNoContent, 410;
    UnprocessableEntity, UnprocessableEntityNoContent, 422;
    InternalServerError, InternalServerErrorNoContent, 500;
    NotImplemented, NotImplementedNoContent, 501;
    ServiceUnavailable, ServiceUnavailableNoContent, 503;
}
