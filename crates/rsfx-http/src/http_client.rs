//! An HTTP/1.1 client on hyper with connection pooling. Every request carries a child of the
//! current trace span, as Effect's client does.

use http::{Request, Response};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use rsfx::tracer::{self, Span};

use crate::http_trace_context;
use crate::{Body, BoxError};

#[derive(Clone)]
pub struct HttpClient {
    inner: Client<HttpConnector, Body>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    pub fn new() -> Self {
        Self {
            inner: Client::builder(TokioExecutor::new()).build_http(),
        }
    }

    pub async fn execute(&self, mut request: Request<Body>) -> Result<Response<Body>, BoxError> {
        let span = tracer::current_span().map_or_else(Span::root, |parent| parent.child());
        http_trace_context::to_headers(&span, request.headers_mut());
        let response = self.inner.request(request).await?;
        Ok(response.map(Body::from))
    }
}
