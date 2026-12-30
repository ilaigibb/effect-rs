//! The client, mirroring `effect/http-api/HttpApiClient`: it builds requests the way Effect's
//! client does (`encodeURIComponent` path params, `URLSearchParams` query, a no-body payload in
//! the query) and decodes the response by status into the success or a typed error.

use std::fmt;

use crate::http::{Body, BoxError, Bytes, HttpClient, describe, url_params};
use http::header::CONTENT_TYPE;
use http::{HeaderMap, HeaderName, HeaderValue, Request as HttpRequest, StatusCode};

use crate::Never;
use crate::http_api::http_api_endpoint::{HttpApiEndpoint, Request};
use crate::http_api::http_api_schema::{EncodedPayload, Payload, Success};
use crate::http_api::string_tree;

#[derive(Clone)]
pub struct HttpApiClient {
    base_url: String,
    http: HttpClient,
    headers: HeaderMap,
}

#[derive(Debug)]
pub enum ClientError<E> {
    /// The endpoint's typed error.
    Failure(E),
    /// A status that is neither a success nor a declared error.
    UnexpectedStatus { status: StatusCode, body: Bytes },
    /// A success whose body does not decode.
    Decode(String),
    /// A request that cannot be encoded.
    Encode(String),
    /// The request or its answer did not get through. `Display` shows the whole chain of causes.
    Transport(BoxError),
}

impl<E: fmt::Debug> fmt::Display for ClientError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failure(error) => write!(f, "endpoint failed: {error:?}"),
            Self::UnexpectedStatus { status, .. } => write!(f, "unexpected status {status}"),
            Self::Decode(error) => write!(f, "cannot decode the response: {error}"),
            Self::Encode(error) => write!(f, "cannot encode the request: {error}"),
            Self::Transport(error) => write!(f, "transport error: {}", describe(&**error)),
        }
    }
}

impl<E: fmt::Debug> std::error::Error for ClientError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(&**error),
            _ => None,
        }
    }
}

impl<E> ClientError<E> {
    /// The endpoint's typed error, or the call's other failure.
    pub fn failure(self) -> Result<E, ClientError<Never>> {
        match self {
            Self::Failure(error) => Ok(error),
            Self::UnexpectedStatus { status, body } => {
                Err(ClientError::UnexpectedStatus { status, body })
            }
            Self::Decode(error) => Err(ClientError::Decode(error)),
            Self::Encode(error) => Err(ClientError::Encode(error)),
            Self::Transport(error) => Err(ClientError::Transport(error)),
        }
    }
}

impl HttpApiClient {
    /// `base_url` is the server's origin plus any path prefix, such as `http://127.0.0.1:3000`.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_http_client(base_url, HttpClient::new())
    }

    pub fn with_http_client(base_url: impl Into<String>, http: HttpClient) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        Self {
            base_url,
            http,
            headers: HeaderMap::new(),
        }
    }

    /// Sends `value` for `name` on every request, such as an `authorization` header.
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.insert(name, value);
        self
    }

    pub async fn call<E: HttpApiEndpoint>(
        &self,
        _endpoint: E,
        request: Request<E>,
    ) -> Result<E::Success, ClientError<E::Error>> {
        let request = self.encode::<E>(request).map_err(ClientError::Encode)?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|error| ClientError::Transport(error.into()))?;
        let status = response.status();
        if E::Success::accepts(status) {
            return E::Success::from_response(response)
                .await
                .map_err(ClientError::Decode);
        }
        let body = response
            .into_body()
            .bytes()
            .await
            .map_err(ClientError::Transport)?;
        match E::error_from_response(status, &body) {
            Some(error) => Err(ClientError::Failure(error)),
            None => Err(ClientError::UnexpectedStatus { status, body }),
        }
    }

    fn encode<E: HttpApiEndpoint>(&self, request: Request<E>) -> Result<HttpRequest<Body>, String> {
        let params = string_tree::encode(&request.params).map_err(|e| e.to_string())?;
        let mut query = string_tree::encode(&request.query).map_err(|e| e.to_string())?;
        let headers = string_tree::encode(&request.headers).map_err(|e| e.to_string())?;
        let has_body = !matches!(
            E::METHOD,
            http::Method::GET | http::Method::HEAD | http::Method::OPTIONS | http::Method::TRACE
        );
        let payload = if E::Payload::content_types().is_empty() {
            EncodedPayload::None
        } else {
            request.payload.encode(has_body)?
        };
        let (content_type, body) = match payload {
            EncodedPayload::None => (None, Body::empty()),
            EncodedPayload::Body { content_type, body } => (Some(content_type), body),
            EncodedPayload::Query(pairs) => {
                query.extend(pairs);
                (None, Body::empty())
            }
        };
        let mut uri = format!("{}{}", self.base_url, path::<E>(&params)?);
        if !query.is_empty() {
            uri.push('?');
            uri.push_str(&url_params::encode(
                query.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            ));
        }
        let mut builder = HttpRequest::builder().method(E::METHOD).uri(uri);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        for (name, value) in headers {
            builder = builder.header(name.to_lowercase(), value);
        }
        if let Some(content_type) = content_type {
            builder = builder.header(CONTENT_TYPE, content_type);
        }
        builder.body(body).map_err(|e| e.to_string())
    }
}

/// `E::PATH` with its params filled in.
fn path<E: HttpApiEndpoint>(params: &[(String, String)]) -> Result<String, String> {
    let value = |name: &str| {
        params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let mut out = String::new();
    for segment in E::PATH.split('/').filter(|segment| !segment.is_empty()) {
        if segment == "*" {
            let rest = value("*").unwrap_or("");
            for part in rest.split('/').filter(|part| !part.is_empty()) {
                out.push('/');
                out.push_str(&url_params::encode_uri_component(part));
            }
        } else if let Some(name) = segment.strip_prefix(':') {
            let (name, optional) = match name.strip_suffix('?') {
                Some(name) => (name, true),
                None => (name, false),
            };
            match value(name) {
                Some(value) => {
                    out.push('/');
                    out.push_str(&url_params::encode_uri_component(value));
                }
                None if optional => {}
                None => return Err(format!("missing path param {name:?} for {}", E::PATH)),
            }
        } else {
            out.push('/');
            out.push_str(segment);
        }
    }
    Ok(if out.is_empty() { "/".to_owned() } else { out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_transport_error_says_what_went_wrong() {
        let offline = HttpClient::make(|_| async { Err("the Core is not connected".into()) });
        let request = HttpRequest::get("http://core/x").body(Body::empty());
        let error = offline.execute(request.unwrap()).await.unwrap_err();
        let error = ClientError::<Never>::Transport(error.into());
        assert_eq!(
            error.to_string(),
            "transport error: Transport error (GET http://core/x): the Core is not connected"
        );
        let http = std::error::Error::source(&error).unwrap();
        assert_eq!(
            http.source().unwrap().to_string(),
            "the Core is not connected"
        );
    }
}
