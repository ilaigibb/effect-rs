//! `effect/http/HttpClientRequest`: builds a request from a URL, its params, headers and a body.

use bytes::Bytes;
use futures_core::Stream;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use serde::Serialize;

use crate::http::{Body, BoxError, HttpClientError, HttpClientErrorReason, UrlParams, url};

/// What `Headers.CurrentRedactedNames` starts with in a request, and the secret for a proxy.
const SECRETS: [&str; 4] = [
    "authorization",
    "cookie",
    "proxy-authorization",
    "x-api-key",
];

/// A request being built. Nothing fails before [`build`](Self::build), which reports the first
/// problem as an [`HttpClientError`].
///
/// ```ignore
/// let request = HttpClientRequest::get("https://api.github.com/search/repositories")
///     .set_url_param("q", "effect")
///     .bearer_token(&token)
///     .accept_json()
///     .build()?;
/// let response = client.execute(request).await?;
/// ```
pub struct HttpClientRequest {
    pub method: Method,
    /// An absolute `http` or `https` URL. Its own query is sent as written, before `url_params`.
    pub url: String,
    pub url_params: UrlParams,
    pub headers: HeaderMap,
    pub body: Body,
    problem: Option<BoxError>,
}

impl HttpClientRequest {
    pub fn make(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            url_params: UrlParams::default(),
            headers: HeaderMap::new(),
            body: Body::empty(),
            problem: None,
        }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self::make(Method::GET, url)
    }

    pub fn head(url: impl Into<String>) -> Self {
        Self::make(Method::HEAD, url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::make(Method::POST, url)
    }

    pub fn put(url: impl Into<String>) -> Self {
        Self::make(Method::PUT, url)
    }

    pub fn patch(url: impl Into<String>) -> Self {
        Self::make(Method::PATCH, url)
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self::make(Method::DELETE, url)
    }

    /// Adds `path` to the URL with one `/` between them.
    pub fn append_url(mut self, path: &str) -> Self {
        if !path.is_empty() {
            let base = self.url.strip_suffix('/').unwrap_or(&self.url);
            self.url = format!("{base}/{}", path.strip_prefix('/').unwrap_or(path));
        }
        self
    }

    /// Replaces the values `key` has in [`url_params`](Self::url_params).
    pub fn set_url_param(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.url_params.set(key, value);
        self
    }

    pub fn append_url_param(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.url_params.append(key, value);
        self
    }

    /// `Debug` hides the value of a header that holds a secret, such as `authorization`.
    pub fn set_header<N, V>(mut self, name: N, value: V) -> Self
    where
        N: TryInto<HeaderName>,
        N::Error: Into<http::Error>,
        V: TryInto<HeaderValue>,
        V::Error: Into<http::Error>,
    {
        let name = name.try_into().map_err(Into::into);
        match name.and_then(|name| Ok((name, value.try_into().map_err(Into::into)?))) {
            Ok((name, mut value)) => {
                if SECRETS.contains(&name.as_str()) {
                    value.set_sensitive(true);
                }
                self.headers.insert(name, value);
            }
            Err(problem) => self.fail(problem),
        }
        self
    }

    pub fn bearer_token(self, token: &str) -> Self {
        self.set_header(AUTHORIZATION, format!("Bearer {token}"))
    }

    pub fn accept_json(self) -> Self {
        self.set_header(ACCEPT, "application/json")
    }

    /// Sends `body`. The content headers of an earlier body go with it.
    pub fn set_body(mut self, body: Body, content_type: Option<&str>) -> Self {
        self.body = body;
        self.headers.remove(CONTENT_LENGTH);
        self.headers.remove(CONTENT_TYPE);
        match content_type {
            Some(content_type) => self.set_header(CONTENT_TYPE, content_type),
            None => self,
        }
    }

    pub fn body_text(self, text: impl Into<String>) -> Self {
        self.set_body(text.into().into(), Some("text/plain"))
    }

    pub fn body_json(mut self, value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(json) => self.set_body(json.into(), Some("application/json")),
            Err(problem) => {
                self.fail(problem);
                self
            }
        }
    }

    /// Sends a form, as `application/x-www-form-urlencoded`.
    pub fn body_url_params(self, params: &UrlParams) -> Self {
        let form = "application/x-www-form-urlencoded";
        self.set_body(params.to_string().into(), Some(form))
    }

    /// Sends a body as it is read. It can be read once, so `retry_transient` and
    /// `follow_redirects` do not send it again.
    pub fn body_stream<S, E>(self, stream: S, content_type: Option<&str>) -> Self
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<BoxError>,
    {
        self.set_body(Body::stream(stream), content_type)
    }

    /// The request, for [`HttpClient::execute`](crate::http::HttpClient::execute). Fails with
    /// `InvalidUrl`, or with `Encode` for a header or a body that cannot be sent.
    pub fn build(self) -> Result<Request<Body>, HttpClientError> {
        let reason = match (url::make(&self.url, &self.url_params), self.problem) {
            (Ok(url), None) => {
                let mut request = Request::new(self.body);
                *request.method_mut() = self.method;
                *request.uri_mut() = url;
                *request.headers_mut() = self.headers;
                return Ok(request);
            }
            (_, Some(problem)) => HttpClientErrorReason::Encode(problem),
            (Err(problem), None) => HttpClientErrorReason::InvalidUrl(problem),
        };
        Err(HttpClientError {
            method: self.method,
            url: self.url,
            reason,
        })
    }

    fn fail(&mut self, problem: impl Into<BoxError>) {
        self.problem.get_or_insert(problem.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(request: HttpClientRequest) -> Request<Body> {
        request.build().unwrap()
    }

    #[test]
    fn append_url_joins_with_one_slash() {
        for (url, path, expected) in [
            ("base", "users", "base/users"),
            ("base/", "/users", "base/users"),
            ("base/", "users", "base/users"),
            ("base", "/users", "base/users"),
            ("base", "", "base"),
        ] {
            assert_eq!(HttpClientRequest::get(url).append_url(path).url, expected);
        }
    }

    #[tokio::test]
    async fn builds_the_url_headers_and_body() {
        let request = built(
            HttpClientRequest::post("https://api.test/v1?key=a%20b")
                .append_url_param("tag", "x y")
                .append_url_param("tag", 2)
                .set_url_param("page", 1)
                .set_url_param("page", 3)
                .set_header("x-test", "yes")
                .bearer_token("secret")
                .accept_json()
                .body_json(&serde_json::json!({ "a": 1 })),
        );
        assert_eq!(request.method(), Method::POST);
        assert_eq!(
            request.uri(),
            "https://api.test/v1?key=a%20b&tag=x+y&tag=2&page=3"
        );
        assert_eq!(request.headers()["x-test"], "yes");
        assert_eq!(request.headers()["authorization"], "Bearer secret");
        assert!(!format!("{request:?}").contains("secret"));
        assert_eq!(request.headers()["accept"], "application/json");
        assert_eq!(request.headers()["content-type"], "application/json");
        assert_eq!(request.into_body().bytes().await.unwrap(), r#"{"a":1}"#);
    }

    #[test]
    fn debug_hides_secrets() {
        let request = HttpClientRequest::get("https://a.test/").set_header("x-test", "shown");
        let request = SECRETS
            .into_iter()
            .fold(request, |request, name| request.set_header(name, "hunter2"));
        let shown = format!("{:?}", request.build().unwrap());
        assert!(shown.contains("shown"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
        let request = HttpClientRequest::get("https://a.test/").bearer_token("hunter2");
        assert!(!format!("{:?}", request.build().unwrap()).contains("hunter2"));
    }

    #[tokio::test]
    async fn a_new_body_replaces_the_content_headers() {
        let form = UrlParams::from_iter([("a", "1 2")]);
        let request = HttpClientRequest::post("https://api.test/")
            .set_header("content-length", "999")
            .body_text("text")
            .body_url_params(&form);
        assert_eq!(
            request.headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        assert!(!request.headers.contains_key("content-length"));
        let request = request.set_body(Body::full("raw"), None);
        assert!(!request.headers.contains_key("content-type"));
    }

    #[test]
    fn build_reports_the_first_problem() {
        let error = |request: HttpClientRequest| request.build().unwrap_err();
        let invalid = error(HttpClientRequest::get("https://u:p@exa mple.test/?sig=s"));
        assert!(matches!(
            invalid.reason,
            HttpClientErrorReason::InvalidUrl(_)
        ));
        assert_eq!(
            invalid.to_string(),
            "InvalidUrl error (GET https://REDACTED:REDACTED@exa mple.test/?sig=REDACTED)"
        );
        // JSON object keys are strings.
        let map = std::collections::BTreeMap::from([(vec![1], 1)]);
        let encode = error(HttpClientRequest::put("https://a.test/").body_json(&map));
        assert_eq!(encode.to_string(), "Encode error (PUT https://a.test/)");
        for bad in [
            HttpClientRequest::get("https://a.test/").set_header("a b", "c"),
            HttpClientRequest::get("https://a.test/").set_header("a", "b\r\nc: d"),
            HttpClientRequest::get("https://a.test/").bearer_token("a\nb"),
        ] {
            assert!(matches!(
                error(bad).reason,
                HttpClientErrorReason::Encode(_)
            ));
        }
    }
}
