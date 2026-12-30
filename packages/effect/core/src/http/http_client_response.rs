//! `effect/http/HttpClientResponse`: checks and reads what an
//! [`HttpClient`](crate::http::HttpClient) answered, failing with an [`HttpClientError`] that names
//! the request.
//!
//! ```ignore
//! let response = client.execute(request).await?;
//! let release: Release = http_client_response::json(filter_status_ok(response)?).await?;
//! ```

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_core::Stream;
use http::response::Parts;
use http::{Method, Response, StatusCode, Uri};
use http_body::Body as _;
use serde::de::DeserializeOwned;

use crate::http::{Body, BoxError, HttpClientError, HttpClientErrorReason};
use crate::schema::Schema;

/// The request a response answers, which the client that sent it leaves on the response.
#[derive(Clone)]
pub(crate) struct Requested {
    pub method: Method,
    pub url: Uri,
}

/// The URL that answered: the last one, when redirects were followed. `None` for a response no
/// `HttpClient` made.
pub fn url(response: &Response<Body>) -> Option<&Uri> {
    let requested = response.extensions().get::<Requested>()?;
    Some(&requested.url)
}

/// `HttpClientResponse.filterStatus`: fails with `StatusCode` unless `accepts` takes the status.
pub fn filter_status(
    response: Response<Body>,
    accepts: impl FnOnce(StatusCode) -> bool,
) -> Result<Response<Body>, HttpClientError> {
    if accepts(response.status()) {
        return Ok(response);
    }
    Err(failed(response, HttpClientErrorReason::StatusCode))
}

/// `HttpClientResponse.filterStatusOk`: fails with `StatusCode` unless the status is a 2xx.
pub fn filter_status_ok(response: Response<Body>) -> Result<Response<Body>, HttpClientError> {
    filter_status(response, |status| status.is_success())
}

/// Reads the whole body into memory, as `response.arrayBuffer`.
pub async fn bytes(response: Response<Body>) -> Result<Bytes, HttpClientError> {
    Ok(read(response).await?.1)
}

/// Reads the body as UTF-8, as `response.text`: a byte order mark goes, and bytes that are not
/// UTF-8 become U+FFFD.
pub async fn text(response: Response<Body>) -> Result<String, HttpClientError> {
    Ok(decode_text(&read(response).await?.1).into_owned())
}

/// Reads the body as JSON into what serde makes of it. An empty body is `null`, as in Effect.
pub async fn json<T: DeserializeOwned>(response: Response<Body>) -> Result<T, HttpClientError> {
    decode(response, |text| Ok(serde_json::from_str(text)?)).await
}

/// `HttpClientResponse.schemaBodyJson`: [`json`] that also checks every rule of `T`'s schema.
pub async fn schema_body_json<T: Schema + DeserializeOwned + 'static>(
    response: Response<Body>,
) -> Result<T, HttpClientError> {
    decode(response, |text| Ok(crate::schema::decode_str(text)?)).await
}

/// The body as it arrives, as `response.stream`, for one too big to hold. A response that cannot
/// have a body (to a `HEAD`, or a 204, 205 or 304) fails with `EmptyBody`; one that is only empty
/// is an empty stream.
pub fn stream(response: Response<Body>) -> ResponseStream {
    let head = response
        .extensions()
        .get::<Requested>()
        .is_some_and(|requested| requested.method == Method::HEAD);
    let empty = head || matches!(response.status().as_u16(), 100..=199 | 204 | 205 | 304);
    let (parts, body) = response.into_parts();
    ResponseStream {
        parts: Some(parts),
        body,
        empty,
    }
}

/// What [`stream`] returns.
pub struct ResponseStream {
    /// Taken by the error that ends the stream.
    parts: Option<Parts>,
    body: Body,
    empty: bool,
}

impl Stream for ResponseStream {
    type Item = Result<Bytes, HttpClientError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if this.parts.is_none() {
                return Poll::Ready(None);
            }
            let cause = match this.empty {
                true => None,
                false => match std::task::ready!(Pin::new(&mut this.body).poll_frame(cx)) {
                    None => return Poll::Ready(None),
                    Some(Ok(frame)) => match frame.into_data() {
                        Ok(data) => return Poll::Ready(Some(Ok(data))),
                        Err(_trailers) => continue,
                    },
                    Some(Err(cause)) => Some(cause),
                },
            };
            let response = this
                .parts
                .take()
                .map(|parts| Response::from_parts(parts, Body::empty()));
            return Poll::Ready(response.map(|response| {
                Err(match cause {
                    Some(cause) => undecodable(response, cause),
                    None => failed(response, HttpClientErrorReason::EmptyBody),
                })
            }));
        }
    }
}

async fn read(response: Response<Body>) -> Result<(Parts, Bytes), HttpClientError> {
    let (parts, body) = response.into_parts();
    match body.bytes().await {
        Ok(bytes) => Ok((parts, bytes)),
        Err(cause) => Err(undecodable(
            Response::from_parts(parts, Body::empty()),
            cause,
        )),
    }
}

async fn decode<T>(
    response: Response<Body>,
    decode: impl FnOnce(&str) -> Result<T, BoxError>,
) -> Result<T, HttpClientError> {
    let (parts, bytes) = read(response).await?;
    let text = decode_text(&bytes);
    decode(if text.is_empty() { "null" } else { &text }).map_err(|cause| {
        undecodable(
            Response::from_parts(parts, Body::full(bytes.clone())),
            cause,
        )
    })
}

/// `new TextDecoder().decode(bytes)`.
fn decode_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))
}

fn undecodable(response: Response<Body>, cause: BoxError) -> HttpClientError {
    failed(response, |response| HttpClientErrorReason::Decode {
        response,
        cause,
    })
}

/// The error of the request that `parts` answered, whose body did not get through.
pub(crate) fn cut_off(parts: Parts, cause: BoxError) -> HttpClientError {
    let response = Response::from_parts(parts, Body::empty());
    failed(response, |_| HttpClientErrorReason::Transport(cause))
}

fn failed(
    response: Response<Body>,
    reason: impl FnOnce(Box<Response<Body>>) -> HttpClientErrorReason,
) -> HttpClientError {
    let (method, url) = match response.extensions().get::<Requested>() {
        Some(requested) => (requested.method.clone(), requested.url.to_string()),
        None => (Method::GET, "unknown URL".to_owned()),
    };
    HttpClientError {
        method,
        url,
        reason: reason(Box::new(response)),
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use futures_util::stream::iter;
    use http::Request;

    use super::*;
    use crate::http::{HttpClient, HttpServer};

    fn ok(body: impl Into<Body>) -> Response<Body> {
        Response::new(body.into())
    }

    /// A body that sends `chunks` and then breaks.
    fn broken(chunks: &'static [&'static str]) -> Response<Body> {
        let chunks = chunks.iter().map(|chunk| Ok(Bytes::from(*chunk)));
        ok(Body::stream(iter(chunks.chain([Err("reset")]))))
    }

    fn cause(error: &HttpClientError) -> String {
        std::error::Error::source(error).unwrap().to_string()
    }

    #[tokio::test]
    async fn reads_text_as_a_text_decoder_does() {
        assert_eq!(text(ok("\u{FEFF}héllo".to_owned())).await.unwrap(), "héllo");
        assert_eq!(text(ok(b"a\xFFb".to_vec())).await.unwrap(), "a\u{FFFD}b");
        assert_eq!(text(ok(Body::empty())).await.unwrap(), "");
    }

    #[tokio::test]
    async fn reads_json() {
        assert_eq!(
            json::<Vec<u8>>(ok("[1,2]".to_owned())).await.unwrap(),
            [1, 2]
        );
        assert_eq!(
            json::<Vec<u8>>(ok("\u{FEFF}[1]".to_owned())).await.unwrap(),
            [1]
        );
        assert_eq!(json::<Option<u8>>(ok(Body::empty())).await.unwrap(), None);
        assert_eq!(
            json::<Option<u8>>(ok("\u{FEFF}".to_owned())).await.unwrap(),
            None
        );
        assert!(json::<Vec<u8>>(ok(Body::empty())).await.is_err());
        assert!(json::<Vec<u8>>(ok("[1] x".to_owned())).await.is_err());
        assert_eq!(
            schema_body_json::<String>(ok("\"a\"".to_owned()))
                .await
                .unwrap(),
            "a"
        );
        assert!(
            schema_body_json::<String>(ok("1".to_owned()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn what_does_not_decode_can_still_be_read() {
        let mut response = ok("<html>".to_owned());
        *response.status_mut() = StatusCode::BAD_GATEWAY;
        let error = json::<Vec<u8>>(response).await.unwrap_err();
        assert!(matches!(error.reason, HttpClientErrorReason::Decode { .. }));
        assert_eq!(error.status(), Some(StatusCode::BAD_GATEWAY));
        assert_eq!(
            text(error.into_response().unwrap()).await.unwrap(),
            "<html>"
        );
    }

    #[tokio::test]
    async fn a_body_that_breaks_is_a_decode_error() {
        let error = bytes(broken(&["a"])).await.unwrap_err();
        assert!(matches!(error.reason, HttpClientErrorReason::Decode { .. }));
        assert_eq!(cause(&error), "reset");

        let mut chunks = stream(broken(&["a", "b"]));
        assert_eq!(chunks.next().await.unwrap().unwrap(), "a");
        assert_eq!(chunks.next().await.unwrap().unwrap(), "b");
        let error = chunks.next().await.unwrap().unwrap_err();
        assert_eq!(cause(&error), "reset");
        assert!(chunks.next().await.is_none());
    }

    #[tokio::test]
    async fn only_a_response_without_a_body_is_empty() {
        for (method, status, fails) in [
            ("GET", 200, false),
            ("GET", 204, true),
            ("GET", 205, true),
            ("GET", 304, true),
            ("GET", 404, false),
            ("HEAD", 200, true),
        ] {
            let client = HttpClient::make(move |_| async move {
                Ok(Response::builder().status(status).body(Body::empty())?)
            });
            let request = Request::builder().method(method).uri("http://a.test/");
            let response = client
                .execute(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let first = stream(response).next().await;
            match first {
                Some(Err(error)) => {
                    assert!(fails);
                    let message = format!("EmptyBody error ({status} {method} http://a.test/)");
                    assert_eq!(error.to_string(), message);
                }
                Some(Ok(_)) => panic!("nothing was sent"),
                None => assert!(!fails, "{method} {status}"),
            }
        }
    }

    /// The error of a connection that closes before the promised length, over a real socket.
    #[tokio::test]
    async fn a_connection_that_closes_early_fails_the_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            let head = b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nhalf";
            socket.write_all(head).await.unwrap();
        });
        let request = Request::get(&url).body(Body::empty()).unwrap();
        let response = HttpClient::new().execute(request).await.unwrap();
        let mut chunks = stream(response);
        assert_eq!(chunks.next().await.unwrap().unwrap(), "half");
        let error = chunks.next().await.unwrap().unwrap_err();
        assert_eq!(error.to_string(), format!("Decode error (200 GET {url})"));
        assert!(chunks.next().await.is_none());
    }

    #[tokio::test]
    async fn streams_a_body_larger_than_the_sockets_hold() {
        let server = HttpServer::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(server.serve(|_: Request<Body>| async {
            let chunks = (0..200).map(|_| Ok::<_, BoxError>(Bytes::from(vec![7; 64 * 1024])));
            Response::new(Body::stream(iter(chunks)))
        }));
        let request = Request::get(url).body(Body::empty()).unwrap();
        let mut chunks = stream(HttpClient::new().execute(request).await.unwrap());
        let mut size = 0;
        while let Some(chunk) = chunks.next().await {
            size += chunk.unwrap().len();
        }
        assert_eq!(size, 200 * 64 * 1024);
    }

    #[test]
    fn bodies_and_errors_cross_threads() {
        fn is_sync<T: Send + Sync>() {}
        is_sync::<Body>();
        is_sync::<HttpClientError>();
        is_sync::<ResponseStream>();
    }
}
