//! Middleware contracts, mirroring `effect/http-api/HttpApiMiddleware`.
//!
//! A middleware type declares what it provides, how it fails, and its security schemes; the
//! server registers its implementation with `HttpApiBuilder::middleware`. It runs before the
//! request is decoded, and the middleware added last runs first, as in Effect.

use http::request::Parts;
use http::{HeaderMap, Method, Uri};

use crate::http_api::http_api_error::EndpointError;
use crate::http_api::http_api_security::{Credential, HttpApiSecurity};

pub trait HttpApiMiddleware: Send + Sync + 'static {
    /// The value handed to handlers through `parts.extensions`; `()` for none.
    type Provides: Clone + Send + Sync + 'static;
    type Error: EndpointError;

    /// The schemes to try, in order. The first that the middleware accepts wins; when none does,
    /// the last failure answers. Empty for a middleware without security.
    fn security() -> Vec<HttpApiSecurity> {
        Vec::new()
    }
}

/// What a middleware implementation receives. Owned, so the implementation's future can be sent
/// across threads without borrowing the request.
pub struct MiddlewareRequest {
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    /// The scheme being tried and its credential, for a security middleware.
    pub security: Option<(HttpApiSecurity, Credential)>,
}

impl MiddlewareRequest {
    pub(crate) fn new(parts: &Parts, security: Option<(HttpApiSecurity, Credential)>) -> Self {
        Self {
            method: parts.method.clone(),
            uri: parts.uri.clone(),
            headers: parts.headers.clone(),
            security,
        }
    }

    pub fn credential(&self) -> Option<&Credential> {
        self.security.as_ref().map(|(_, credential)| credential)
    }
}
