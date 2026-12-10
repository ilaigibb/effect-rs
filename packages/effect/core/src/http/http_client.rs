//! An HTTP/1.1 client on hyper with connection pooling. Every request carries a child of the
//! current trace span, as Effect's client does.

use http::{Request, Response};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use rsfx::tracer::{self, Span};

use crate::http::http_trace_context;
use crate::http::{Body, BoxError};

#[cfg(not(feature = "tls"))]
type Connector = HttpConnector;
#[cfg(feature = "tls")]
type Connector = hyper_rustls::HttpsConnector<HttpConnector>;

// ring builds fast but lacks post-quantum key exchange: install an aws-lc-rs default for it.
#[cfg(feature = "tls")]
#[allow(deprecated)]
fn tls_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::CryptoProvider::get_default()
        .map(|provider| (**provider).clone())
        .unwrap_or_else(rustls::crypto::ring::default_provider)
}

/// With the `tls` feature it also speaks `https://`, trusting the Mozilla roots.
#[derive(Clone)]
pub struct HttpClient {
    inner: Client<Connector, Body>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    pub fn new() -> Self {
        #[cfg(not(feature = "tls"))]
        let connector = HttpConnector::new();
        #[cfg(feature = "tls")]
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(tls_provider())
            .expect("the provider supports the default TLS versions")
            .https_or_http()
            .enable_http1()
            .build();
        Self::with_connector(connector)
    }

    /// A client whose `https://` trusts what `config` trusts, such as a private certificate
    /// authority.
    #[cfg(feature = "tls")]
    pub fn with_tls(config: std::sync::Arc<rustls::ClientConfig>) -> Self {
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(std::sync::Arc::unwrap_or_clone(config))
            .https_or_http()
            .enable_http1()
            .build();
        Self::with_connector(connector)
    }

    fn with_connector(connector: Connector) -> Self {
        Self {
            inner: Client::builder(TokioExecutor::new()).build(connector),
        }
    }

    pub async fn execute(&self, mut request: Request<Body>) -> Result<Response<Body>, BoxError> {
        let span = tracer::current_span().map_or_else(Span::root, |parent| parent.child());
        http_trace_context::to_headers(&span, request.headers_mut());
        let response = self.inner.request(request).await?;
        Ok(response.map(Body::from))
    }
}
