//! `effect/http/HttpClientError`: why a request failed, with the request that did.

use std::error::Error;
use std::fmt;

use http::{Method, Response, StatusCode};

use crate::http::url::UrlError;
use crate::http::url_params::redact_url;
use crate::http::{Body, BoxError};

/// What every [`HttpClient`](crate::http::HttpClient) and the readers of its responses fail with.
///
/// `Display` and `Debug` show the method, the URL without its secrets, and a response's status,
/// never headers or bodies. What went wrong underneath is the [`source`](Error::source), which
/// `Debug` shows as it is.
pub struct HttpClientError {
    pub method: Method,
    /// As requested, secrets included: log the error itself, or
    /// [`redact_url`](crate::http::url_params::redact_url) this.
    pub url: String,
    pub reason: HttpClientErrorReason,
}

/// Effect's reasons, by the same names without their `Error`.
pub enum HttpClientErrorReason {
    /// No response came, such as when the server is unreachable or took too long.
    Transport(BoxError),
    /// The request could not be written, such as a value that is not JSON.
    Encode(BoxError),
    InvalidUrl(UrlError),
    /// `filter_status` or `filter_status_ok` refused the response. Its body is still unread.
    StatusCode(Box<Response<Body>>),
    /// The body stopped halfway, or is not what the caller asked for. The response's body holds
    /// what was read of it when it was read whole, and nothing otherwise.
    Decode {
        response: Box<Response<Body>>,
        cause: BoxError,
    },
    /// The caller streams the body of a response that cannot have one.
    EmptyBody(Box<Response<Body>>),
}

impl HttpClientError {
    /// The response, for the reasons that have one.
    pub fn response(&self) -> Option<&Response<Body>> {
        match &self.reason {
            HttpClientErrorReason::StatusCode(response)
            | HttpClientErrorReason::Decode { response, .. }
            | HttpClientErrorReason::EmptyBody(response) => Some(response),
            _ => None,
        }
    }

    /// [`Self::response`], owned, such as to read what the server says went wrong.
    pub fn into_response(self) -> Option<Response<Body>> {
        match self.reason {
            HttpClientErrorReason::StatusCode(response)
            | HttpClientErrorReason::Decode { response, .. }
            | HttpClientErrorReason::EmptyBody(response) => Some(*response),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<StatusCode> {
        self.response().map(Response::status)
    }
}

/// Effect's message, such as `StatusCode error (404 GET https://example.test/)`.
impl fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} error (", self.reason.name())?;
        if let Some(status) = self.status() {
            write!(f, "{} ", status.as_u16())?;
        }
        write!(f, "{} {})", self.method, redact_url(&self.url))
    }
}

impl fmt::Debug for HttpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClientError")
            .field("method", &self.method)
            .field("url", &redact_url(&self.url))
            .field("reason", &self.reason)
            .finish()
    }
}

impl Error for HttpClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.reason {
            HttpClientErrorReason::Transport(cause)
            | HttpClientErrorReason::Encode(cause)
            | HttpClientErrorReason::Decode { cause, .. } => Some(&**cause),
            HttpClientErrorReason::InvalidUrl(cause) => Some(cause),
            HttpClientErrorReason::StatusCode(_) | HttpClientErrorReason::EmptyBody(_) => None,
        }
    }
}

impl HttpClientErrorReason {
    fn name(&self) -> &'static str {
        match self {
            Self::Transport(_) => "Transport",
            Self::Encode(_) => "Encode",
            Self::InvalidUrl(_) => "InvalidUrl",
            Self::StatusCode(_) => "StatusCode",
            Self::Decode { .. } => "Decode",
            Self::EmptyBody(_) => "EmptyBody",
        }
    }
}

impl fmt::Debug for HttpClientErrorReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_tuple(self.name());
        match self {
            Self::Transport(cause) | Self::Encode(cause) => out.field(cause),
            Self::InvalidUrl(cause) => out.field(cause),
            Self::StatusCode(response) | Self::EmptyBody(response) => out.field(&response.status()),
            Self::Decode { response, cause } => out.field(&response.status()).field(cause),
        }
        .finish()
    }
}
