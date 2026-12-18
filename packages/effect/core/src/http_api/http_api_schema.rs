//! How payloads and successes travel, mirroring `effect/http-api/HttpApiSchema` encodings:
//! [`Json`] (the default), [`Text`] (`asText`), [`Binary`] (`asUint8Array`), [`Form`]
//! (`asFormUrlEncoded`, and every no-body payload), [`Empty`] (`Empty(status)`, `NoContent`,
//! `Created`, `Accepted`), and the streams [`ByteStream`] (`StreamUint8Array`), [`Ndjson`]
//! (`StreamNdjson`) and [`Sse`] (`StreamSse`).
//!
//! The const parameter on a success type is its status, as `HttpApiSchema.status(...)` sets it.
//! [`WithHeaders`] adds response headers to a success (`HttpApiSchema.WithHeaders`). An endpoint
//! with several successes or several payload encodings uses its own enum that implements
//! [`Success`] or [`Payload`], written by hand: `import!` refuses them.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use crate::http::{Body, BoxError, Bytes, url_params};
use futures_core::Stream;
use http::header::CONTENT_TYPE;
use http::{HeaderName, HeaderValue, Response, StatusCode};
use http_body::Body as _;
use rsfx::Never;
use rsfx::schema::Schema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::http_api::string_tree;

pub const APPLICATION_JSON: &str = "application/json";
pub const TEXT_PLAIN: &str = "text/plain";
pub const OCTET_STREAM: &str = "application/octet-stream";
pub const FORM_URLENCODED: &str = "application/x-www-form-urlencoded";
pub const NDJSON: &str = "application/x-ndjson";
pub const EVENT_STREAM: &str = "text/event-stream";

pub type BoxStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

/// Where a payload is read from: the whole body, the body unread for a payload that streams, or
/// the query string for methods without a body.
pub enum PayloadSource<'a> {
    Body(Bytes),
    Stream(Body),
    Query(&'a [(String, String)]),
}

/// A payload as the client sends it.
pub enum EncodedPayload {
    None,
    Body {
        content_type: &'static str,
        body: Body,
    },
    Query(Vec<(String, String)>),
}

/// A request payload. `()` declares none.
pub trait Payload: Sized + Send + 'static {
    /// The content types the server accepts, lowercase and without parameters. A method without
    /// a body always arrives as [`FORM_URLENCODED`] from the query string. Empty declares no
    /// payload, so the body is never read.
    fn content_types() -> &'static [&'static str];

    /// `Some(max_bytes)` for a payload read as it arrives: `decode` gets the body unread, and it
    /// fails with [`PayloadTooLarge`] past `max_bytes`. A `content-length` past it, or a body that
    /// trips it before the handler answers, is answered with an empty 413 whatever the handler
    /// returns. `None` reads the whole body first.
    fn streams() -> Option<u64> {
        None
    }

    fn decode(content_type: &str, source: PayloadSource<'_>) -> Result<Self, String>;

    fn encode(self, has_body: bool) -> Result<EncodedPayload, String>;
}

/// A success response.
pub trait Success: Sized + Send + 'static {
    fn into_response(self) -> Result<Response<Body>, String>;

    /// The response with its body sent as `content_type`, when given. A header the success
    /// carries still replaces it, as Effect sets explicit headers after encoding the body.
    fn into_response_as(
        self,
        content_type: Option<&'static str>,
    ) -> Result<Response<Body>, String> {
        let mut response = self.into_response()?;
        if let Some(content_type) = content_type {
            let value = HeaderValue::from_str(content_type).map_err(|error| error.to_string())?;
            response.headers_mut().insert(CONTENT_TYPE, value);
        }
        Ok(response)
    }

    /// Whether the client decodes a response with this status as a success.
    fn accepts(status: StatusCode) -> bool;

    fn from_response(response: Response<Body>)
    -> impl Future<Output = Result<Self, String>> + Send;
}

pub(crate) fn response(
    status: u16,
    content_type: Option<&'static str>,
    body: impl Into<Body>,
) -> Response<Body> {
    let mut response = Response::new(body.into());
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    response
}

async fn read(response: Response<Body>) -> Result<Bytes, String> {
    response
        .into_body()
        .bytes()
        .await
        .map_err(|error| error.to_string())
}

/// Decodes a JSON body as Effect does, every check of `T`'s schema included.
pub(crate) fn decode_json<T: Schema + DeserializeOwned + 'static>(
    body: &[u8],
) -> Result<T, String> {
    let body: &[u8] = if body.is_empty() { b"null" } else { body };
    let value = serde_json::from_slice(body).map_err(|error| error.to_string())?;
    rsfx::schema::decode(value).map_err(|error| error.to_string())
}

impl Payload for () {
    fn content_types() -> &'static [&'static str] {
        &[]
    }

    fn decode(_: &str, _: PayloadSource<'_>) -> Result<Self, String> {
        Ok(())
    }

    fn encode(self, _: bool) -> Result<EncodedPayload, String> {
        Ok(EncodedPayload::None)
    }
}

/// No content, `204`. The default success of an endpoint, as in Effect.
impl Success for () {
    fn into_response(self) -> Result<Response<Body>, String> {
        Empty::<204>.into_response()
    }

    fn accepts(status: StatusCode) -> bool {
        Empty::<204>::accepts(status)
    }

    async fn from_response(_: Response<Body>) -> Result<Self, String> {
        Ok(())
    }
}

/// An empty response with a status: `HttpApiSchema.Empty(status)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Empty<const STATUS: u16>;

pub type NoContent = Empty<204>;
pub type Created = Empty<201>;
pub type Accepted = Empty<202>;

impl<const STATUS: u16> Success for Empty<STATUS> {
    fn into_response(self) -> Result<Response<Body>, String> {
        Ok(response(STATUS, None, Body::empty()))
    }

    fn accepts(status: StatusCode) -> bool {
        status.as_u16() == STATUS
    }

    async fn from_response(_: Response<Body>) -> Result<Self, String> {
        Ok(Empty)
    }
}

/// A JSON body, the default encoding.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Json<T, const STATUS: u16 = 200>(pub T);

impl<T: Schema + Serialize + DeserializeOwned + Send + 'static> Payload for Json<T> {
    fn content_types() -> &'static [&'static str] {
        &[APPLICATION_JSON]
    }

    fn decode(_: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        match source {
            PayloadSource::Body(body) => decode_json(&body).map(Json),
            PayloadSource::Stream(_) | PayloadSource::Query(_) => {
                Err("a JSON payload needs a body".into())
            }
        }
    }

    fn encode(self, _: bool) -> Result<EncodedPayload, String> {
        let body = rsfx::json::to_vec(&self.0).map_err(|error| error.to_string())?;
        Ok(EncodedPayload::Body {
            content_type: APPLICATION_JSON,
            body: body.into(),
        })
    }
}

impl<T: Schema + Serialize + DeserializeOwned + Send + 'static, const STATUS: u16> Success
    for Json<T, STATUS>
{
    fn into_response(self) -> Result<Response<Body>, String> {
        let body = rsfx::json::to_vec(&self.0).map_err(|error| error.to_string())?;
        Ok(response(STATUS, Some(APPLICATION_JSON), body))
    }

    fn accepts(status: StatusCode) -> bool {
        status.as_u16() == STATUS
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        decode_json(&read(response).await?).map(Json)
    }
}

/// A `text/plain` body: `HttpApiSchema.asText()`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Text<const STATUS: u16 = 200>(pub String);

impl Payload for Text {
    fn content_types() -> &'static [&'static str] {
        &[TEXT_PLAIN]
    }

    fn decode(_: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        match source {
            PayloadSource::Body(body) => Ok(Text(String::from_utf8_lossy(&body).into_owned())),
            PayloadSource::Stream(_) | PayloadSource::Query(_) => {
                Err("a text payload needs a body".into())
            }
        }
    }

    fn encode(self, _: bool) -> Result<EncodedPayload, String> {
        Ok(EncodedPayload::Body {
            content_type: TEXT_PLAIN,
            body: self.0.into(),
        })
    }
}

impl<const STATUS: u16> Success for Text<STATUS> {
    fn into_response(self) -> Result<Response<Body>, String> {
        Ok(response(STATUS, Some(TEXT_PLAIN), self.0))
    }

    fn accepts(status: StatusCode) -> bool {
        status.as_u16() == STATUS
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        Ok(Text(
            String::from_utf8_lossy(&read(response).await?).into_owned(),
        ))
    }
}

/// An `application/octet-stream` body: `HttpApiSchema.asUint8Array()`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Binary<const STATUS: u16 = 200>(pub Bytes);

impl Payload for Binary {
    fn content_types() -> &'static [&'static str] {
        &[OCTET_STREAM]
    }

    fn decode(_: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        match source {
            PayloadSource::Body(body) => Ok(Binary(body)),
            PayloadSource::Stream(_) | PayloadSource::Query(_) => {
                Err("a binary payload needs a body".into())
            }
        }
    }

    fn encode(self, _: bool) -> Result<EncodedPayload, String> {
        Ok(EncodedPayload::Body {
            content_type: OCTET_STREAM,
            body: self.0.into(),
        })
    }
}

impl<const STATUS: u16> Success for Binary<STATUS> {
    fn into_response(self) -> Result<Response<Body>, String> {
        Ok(response(STATUS, Some(OCTET_STREAM), self.0))
    }

    fn accepts(status: StatusCode) -> bool {
        status.as_u16() == STATUS
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        read(response).await.map(Binary)
    }
}

/// Form fields: `HttpApiSchema.asFormUrlEncoded()` on a body, or the query string on a method
/// without a body (Effect's struct payload on `GET`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Form<T>(pub T);

impl<T: rsfx::schema::Schema + Serialize + DeserializeOwned + Send + 'static> Payload for Form<T> {
    fn content_types() -> &'static [&'static str] {
        &[FORM_URLENCODED]
    }

    fn decode(_: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        let pairs;
        let pairs = match source {
            PayloadSource::Body(body) => {
                pairs = url_params::parse(&String::from_utf8_lossy(&body));
                &pairs[..]
            }
            PayloadSource::Query(query) => query,
            PayloadSource::Stream(_) => return Err("a form payload is never streamed".into()),
        };
        string_tree::decode(pairs)
            .map(Form)
            .map_err(|error| error.to_string())
    }

    fn encode(self, has_body: bool) -> Result<EncodedPayload, String> {
        let pairs = string_tree::encode(&self.0).map_err(|error| error.to_string())?;
        if !has_body {
            return Ok(EncodedPayload::Query(pairs));
        }
        let body = url_params::encode(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        Ok(EncodedPayload::Body {
            content_type: FORM_URLENCODED,
            body: body.into(),
        })
    }
}

/// A body sent and read as it arrives, never held whole: `HttpApiSchema.StreamUint8Array`, as
/// `application/octet-stream`. As a payload, `MAX_BYTES` is Effect's `maxBytes` (`u64::MAX` for
/// none): past it the body fails with [`PayloadTooLarge`]. As a success, `STATUS` is its status.
pub struct ByteStream<const STATUS: u16 = 200, const MAX_BYTES: u64 = { u64::MAX }>(pub Body);

impl<const STATUS: u16, const MAX_BYTES: u64> ByteStream<STATUS, MAX_BYTES> {
    pub fn new<S, E>(stream: S) -> Self
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<BoxError>,
    {
        Self(Body::stream(stream))
    }
}

impl<const MAX_BYTES: u64> Payload for ByteStream<200, MAX_BYTES> {
    fn content_types() -> &'static [&'static str] {
        &[OCTET_STREAM]
    }

    fn streams() -> Option<u64> {
        Some(MAX_BYTES)
    }

    fn decode(_: &str, source: PayloadSource<'_>) -> Result<Self, String> {
        match source {
            PayloadSource::Stream(body) => Ok(Self(body)),
            PayloadSource::Body(bytes) => Ok(Self(Body::full(bytes))),
            PayloadSource::Query(_) => Err("a byte stream payload needs a body".into()),
        }
    }

    fn encode(self, _: bool) -> Result<EncodedPayload, String> {
        Ok(EncodedPayload::Body {
            content_type: OCTET_STREAM,
            body: self.0,
        })
    }
}

impl<const STATUS: u16, const MAX_BYTES: u64> Success for ByteStream<STATUS, MAX_BYTES> {
    fn into_response(self) -> Result<Response<Body>, String> {
        Ok(response(STATUS, Some(OCTET_STREAM), self.0))
    }

    fn accepts(status: StatusCode) -> bool {
        status.as_u16() == STATUS
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        Ok(Self(response.into_body()))
    }
}

/// A streamed payload went past its `maxBytes`: Effect's `HttpApiPayloadTooLarge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadTooLarge {
    pub max_bytes: u64,
}

impl fmt::Display for PayloadTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the payload is larger than {} bytes", self.max_bytes)
    }
}

impl std::error::Error for PayloadTooLarge {}

/// `body`, failing once with [`PayloadTooLarge`] and then ending when it carries more than
/// `max_bytes`, as Effect's `limitBytes`. The flag is set when it trips.
pub(crate) fn limit_bytes(body: Body, max_bytes: u64) -> (Body, Arc<AtomicBool>) {
    let tripped = Arc::new(AtomicBool::new(false));
    let limited = Limited {
        body,
        read: 0,
        max_bytes,
        tripped: Arc::clone(&tripped),
    };
    (Body::stream(limited), tripped)
}

struct Limited {
    body: Body,
    read: u64,
    max_bytes: u64,
    tripped: Arc<AtomicBool>,
}

impl Stream for Limited {
    type Item = Result<Bytes, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.tripped.load(Ordering::Relaxed) {
            return Poll::Ready(None);
        }
        loop {
            let frame = match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(Some(Ok(frame))) => frame,
            };
            let Ok(data) = frame.into_data() else {
                continue;
            };
            self.read += data.len() as u64;
            if self.read > self.max_bytes {
                self.tripped.store(true, Ordering::Relaxed);
                let max_bytes = self.max_bytes;
                return Poll::Ready(Some(Err(Box::new(PayloadTooLarge { max_bytes }))));
            }
            return Poll::Ready(Some(Ok(data)));
        }
    }
}

/// A success and its response headers: `HttpApiSchema.WithHeaders(schema, headers)`, made with
/// `HttpApiSchema.withHeaders({ body, headers })`. `body` keeps its own status and encoding, and
/// `headers` crosses as request headers do: through its schema, by lowercase name. Each replaces
/// one the body set, `content-type` included, as Effect's `HttpServerResponse.setHeaders` does.
#[derive(Debug)]
pub struct WithHeaders<B, H> {
    pub body: B,
    pub headers: H,
}

impl<B, H> Success for WithHeaders<B, H>
where
    B: Success,
    H: rsfx::schema::Schema + Serialize + DeserializeOwned + Send + 'static,
{
    fn into_response(self) -> Result<Response<Body>, String> {
        self.into_response_as(None)
    }

    fn into_response_as(
        self,
        content_type: Option<&'static str>,
    ) -> Result<Response<Body>, String> {
        // An empty array is still a header, its value empty, as Effect's `Headers` joins it.
        let empty: Vec<(String, String)> =
            match rsfx::schema::encode(&self.headers).map_err(|e| e.to_string())? {
                serde_json::Value::Object(fields) => fields
                    .into_iter()
                    .filter(|(_, value)| value.as_array().is_some_and(Vec::is_empty))
                    .map(|(name, _)| (name, String::new()))
                    .collect(),
                _ => Vec::new(),
            };
        let pairs = string_tree::encode(&self.headers).map_err(|e| e.to_string())?;
        let mut joined: Vec<(String, String)> = Vec::new();
        for (name, value) in pairs.into_iter().chain(empty) {
            let name = name.to_lowercase();
            // An array crosses as one header, its values joined, as Effect's `Headers` does.
            match joined.iter_mut().find(|(joined, _)| *joined == name) {
                Some((_, values)) => *values = format!("{values}, {value}"),
                None => joined.push((name, value)),
            }
        }
        let mut response = self.body.into_response_as(content_type)?;
        for (name, value) in joined {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| e.to_string())?;
            let value = HeaderValue::from_str(&value).map_err(|e| e.to_string())?;
            response.headers_mut().insert(name, value);
        }
        Ok(response)
    }

    fn accepts(status: StatusCode) -> bool {
        B::accepts(status)
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        let headers = string_tree::decode(&string_tree::header_pairs(response.headers()))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            body: B::from_response(response).await?,
            headers,
        })
    }
}

/// A stream of JSON values, one per line: `HttpApiSchema.StreamNdjson`. On the server an `Err`
/// aborts the response, as a failing element does in Effect.
pub struct Ndjson<T>(pub BoxStream<Result<T, BoxError>>);

impl<T: Send + 'static> Ndjson<T> {
    pub fn new(stream: impl Stream<Item = T> + Send + 'static) -> Self {
        Self(Box::pin(MapStream(Box::pin(stream), Ok)))
    }
}

impl<T: Schema + Serialize + DeserializeOwned + Send + 'static> Success for Ndjson<T> {
    fn into_response(self) -> Result<Response<Body>, String> {
        let lines = MapStream(self.0, |item: Result<T, BoxError>| {
            let mut line = rsfx::json::to_vec(&item?)?;
            line.push(b'\n');
            Ok::<_, BoxError>(Bytes::from(line))
        });
        Ok(response(200, Some(NDJSON), Body::stream(lines)))
    }

    fn accepts(status: StatusCode) -> bool {
        status == StatusCode::OK
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        let lines = Lines::new(response.into_body());
        let items = MapStream(
            Box::pin(NonBlank(lines)),
            |line: Result<String, BoxError>| Ok(rsfx::schema::decode_str(&line?)?),
        );
        Ok(Ndjson(Box::pin(UntilError(Some(items)))))
    }
}

/// Why a server-sent event stream ended early: the stream's typed error, or a defect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFailure<E> {
    Fail(E),
    Die(String),
}

/// Server-sent events carrying JSON data: `HttpApiSchema.StreamSse({ data, error })`. A failure
/// is sent as Effect's reserved `effect/http-api/stream/failure` event and ends the stream.
pub struct Sse<T, E = Never>(pub BoxStream<Result<T, StreamFailure<E>>>);

impl<T: Send + 'static, E: Send + 'static> Sse<T, E> {
    /// A stream that cannot fail.
    pub fn new(stream: impl Stream<Item = T> + Send + 'static) -> Self {
        Self(Box::pin(MapStream(Box::pin(stream), Ok)))
    }

    /// A stream whose `Err` is sent as the failure event and ends the stream.
    pub fn try_new(stream: impl Stream<Item = Result<T, E>> + Send + 'static) -> Self {
        Self(Box::pin(MapStream(
            Box::pin(stream),
            |item: Result<T, E>| item.map_err(StreamFailure::Fail),
        )))
    }
}

const STREAM_FAILURE_EVENT: &str = "effect/http-api/stream/failure";

impl<T, E> Success for Sse<T, E>
where
    T: Schema + Serialize + DeserializeOwned + Send + 'static,
    E: Schema + Serialize + DeserializeOwned + Send + 'static,
{
    fn into_response(self) -> Result<Response<Body>, String> {
        let events = SseEncoder {
            stream: Some(self.0),
        };
        Ok(response(200, Some(EVENT_STREAM), Body::stream(events)))
    }

    fn accepts(status: StatusCode) -> bool {
        status == StatusCode::OK
    }

    async fn from_response(response: Response<Body>) -> Result<Self, String> {
        let events = SseDecoder::<T, E> {
            lines: Lines::new(response.into_body()),
            event: None,
            data: Vec::new(),
            done: false,
            _marker: std::marker::PhantomData,
        };
        Ok(Sse(Box::pin(events)))
    }
}

struct SseEncoder<T, E> {
    stream: Option<BoxStream<Result<T, StreamFailure<E>>>>,
}

impl<T: Serialize, E: Serialize> Stream for SseEncoder<T, E> {
    type Item = Result<Bytes, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(stream) = self.stream.as_mut() else {
            return Poll::Ready(None);
        };
        let item = match stream.as_mut().poll_next(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(None) => {
                self.stream = None;
                return Poll::Ready(None);
            }
            Poll::Ready(Some(item)) => item,
        };
        let event = match item {
            Ok(value) => rsfx::json::to_string(&value).map(|data| format!("data: {data}\n\n")),
            Err(failure) => {
                self.stream = None;
                let reason = match failure {
                    StreamFailure::Fail(error) => {
                        serde_json::json!({ "_tag": "Fail", "error": error })
                    }
                    StreamFailure::Die(defect) => {
                        serde_json::json!({ "_tag": "Die", "defect": defect })
                    }
                };
                rsfx::json::to_string(&[reason])
                    .map(|data| format!("event: {STREAM_FAILURE_EVENT}\ndata: {data}\n\n"))
            }
        };
        Poll::Ready(Some(event.map(Bytes::from).map_err(Into::into)))
    }
}

struct SseDecoder<T, E> {
    lines: Lines,
    event: Option<String>,
    data: Vec<String>,
    done: bool,
    _marker: std::marker::PhantomData<fn() -> (T, E)>,
}

impl<T: Schema + DeserializeOwned + 'static, E: Schema + DeserializeOwned + 'static>
    SseDecoder<T, E>
{
    fn dispatch(&mut self) -> Option<Result<T, StreamFailure<E>>> {
        let event = self.event.take();
        if self.data.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.data).join("\n");
        if event.as_deref() == Some(STREAM_FAILURE_EVENT) {
            self.done = true;
            #[derive(serde::Deserialize)]
            #[serde(tag = "_tag")]
            enum Reason {
                Fail { error: serde_json::Value },
                Die { defect: serde_json::Value },
            }
            let failure = match serde_json::from_str::<Vec<Reason>>(&data) {
                Ok(reasons) => match reasons.into_iter().next() {
                    Some(Reason::Fail { error }) => rsfx::schema::decode(error).map_or_else(
                        |error| StreamFailure::Die(error.to_string()),
                        StreamFailure::Fail,
                    ),
                    Some(Reason::Die { defect }) => StreamFailure::Die(defect.to_string()),
                    None => StreamFailure::Die("empty failure".into()),
                },
                Err(error) => StreamFailure::Die(error.to_string()),
            };
            return Some(Err(failure));
        }
        let item =
            rsfx::schema::decode_str(&data).map_err(|error| StreamFailure::Die(error.to_string()));
        // An Effect stream ends at its first failure.
        self.done = item.is_err();
        Some(item)
    }
}

impl<T: Schema + DeserializeOwned + 'static, E: Schema + DeserializeOwned + 'static> Stream
    for SseDecoder<T, E>
{
    type Item = Result<T, StreamFailure<E>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if self.done {
                return Poll::Ready(None);
            }
            let line = match Pin::new(&mut self.lines).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    self.done = true;
                    return Poll::Ready(self.dispatch());
                }
                Poll::Ready(Some(Err(error))) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(StreamFailure::Die(error.to_string()))));
                }
                Poll::Ready(Some(Ok(line))) => line,
            };
            if line.is_empty() {
                if let Some(item) = self.dispatch() {
                    return Poll::Ready(Some(item));
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value).to_owned();
            match field {
                "data" => self.data.push(value),
                "event" => self.event = Some(value),
                _ => {}
            }
        }
    }
}

/// Lines of a body, split on `\n` (a trailing `\r` is dropped).
struct Lines {
    body: Body,
    buffer: Vec<u8>,
    finished: bool,
}

impl Lines {
    fn new(body: Body) -> Self {
        Self {
            body,
            buffer: Vec::new(),
            finished: false,
        }
    }
}

impl Stream for Lines {
    type Item = Result<String, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Poll::Ready(Some(String::from_utf8(line).map_err(Into::into)));
            }
            if self.finished {
                if self.buffer.is_empty() {
                    return Poll::Ready(None);
                }
                let rest = std::mem::take(&mut self.buffer);
                return Poll::Ready(Some(String::from_utf8(rest).map_err(Into::into)));
            }
            match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => self.finished = true,
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        self.buffer.extend_from_slice(&data);
                    }
                }
            }
        }
    }
}

/// Lines without the blank ones (empty, or only spaces and tabs), which Effect's NDJSON decoder
/// skips.
struct NonBlank(Lines);

impl Stream for NonBlank {
    type Item = Result<String, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match std::task::ready!(Pin::new(&mut self.0).poll_next(cx)) {
                Some(Ok(line)) if line.bytes().all(|b| b == b' ' || b == b'\t') => continue,
                item => return Poll::Ready(item),
            }
        }
    }
}

/// Ends `stream` after its first `Err`, as an Effect stream ends at its first failure.
struct UntilError<S>(Option<S>);

impl<S: Stream<Item = Result<T, E>> + Unpin, T, E> Stream for UntilError<S> {
    type Item = Result<T, E>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(stream) = self.0.as_mut() else {
            return Poll::Ready(None);
        };
        let item = std::task::ready!(Pin::new(stream).poll_next(cx));
        if !matches!(item, Some(Ok(_))) {
            self.0 = None;
        }
        Poll::Ready(item)
    }
}

/// `stream.map(f)` without pulling in `futures-util`.
struct MapStream<S: ?Sized, F>(Pin<Box<S>>, F);

impl<S: Stream + ?Sized, F: FnMut(S::Item) -> U + Unpin, U> Stream for MapStream<S, F> {
    type Item = U;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<U>> {
        let this = &mut *self;
        this.0
            .as_mut()
            .poll_next(cx)
            .map(|item| item.map(&mut this.1))
    }
}

impl<const STATUS: u16, const MAX_BYTES: u64> fmt::Debug for ByteStream<STATUS, MAX_BYTES> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ByteStream(..)")
    }
}

impl<T> fmt::Debug for Ndjson<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ndjson(..)")
    }
}

impl<T, E> fmt::Debug for Sse<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sse(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chunks(Vec<&'static str>);

    impl Stream for Chunks {
        type Item = Result<Bytes, BoxError>;

        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready((!self.0.is_empty()).then(|| Ok(Bytes::from(self.0.remove(0)))))
        }
    }

    async fn next(body: &mut Body) -> Option<Result<http_body::Frame<Bytes>, BoxError>> {
        std::future::poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)).await
    }

    #[tokio::test]
    async fn a_limited_body_ends_after_its_one_error() {
        let chunks = Chunks(vec!["abcd", "efgh", "ijkl"]);
        let (mut body, tripped) = limit_bytes(Body::stream(chunks), 6);
        assert!(next(&mut body).await.unwrap().is_ok());
        let error = next(&mut body).await.unwrap().unwrap_err();
        assert!(error.to_string().contains("larger than 6 bytes"));
        assert!(tripped.load(Ordering::Relaxed));
        assert!(next(&mut body).await.is_none());
    }
    #[derive(Debug, Serialize, serde::Deserialize, rsfx::schema::Schema)]
    struct Tags {
        #[serde(rename = "content-type")]
        content_type: String,
        #[serde(rename = "x-tag")]
        tag: Vec<String>,
    }

    /// Serde reads any `i64`; the schema takes only what a JavaScript number holds exactly.
    #[derive(Debug, PartialEq, Serialize, serde::Deserialize, rsfx::schema::Schema)]
    struct Small {
        #[schema(safe_int)]
        n: i64,
    }

    const UNSAFE: i64 = 9_007_199_254_740_993;

    fn streamed(content_type: &'static str, body: String) -> Response<Body> {
        response(200, Some(content_type), body)
    }

    async fn collect<T>(mut stream: BoxStream<T>) -> Vec<T> {
        let mut items = Vec::new();
        while let Some(item) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            items.push(item);
        }
        items
    }

    #[tokio::test]
    async fn stream_items_decode_through_their_schema_and_a_failure_ends_the_stream() {
        let body = format!(
            "{{\"n\":1}}
{{\"n\":{UNSAFE}}}
{{\"n\":2}}
"
        );
        let Ndjson(lines) = Ndjson::<Small>::from_response(streamed(NDJSON, body))
            .await
            .unwrap();
        let lines = collect(lines).await;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].as_ref().unwrap(), &Small { n: 1 });
        assert!(lines[1].is_err());

        let body = format!(
            "data: {{\"n\":1}}

data: {{\"n\":{UNSAFE}}}

data: {{\"n\":2}}

"
        );
        let Sse(events) = Sse::<Small>::from_response(streamed(EVENT_STREAM, body))
            .await
            .unwrap();
        let events = collect(events).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], Ok(Small { n: 1 }));
        assert!(matches!(events[1], Err(StreamFailure::Die(_))));

        let body = format!(
            "event: {STREAM_FAILURE_EVENT}
data: [{{\"_tag\":\"Fail\",\"error\":{{\"n\":{UNSAFE}}}}}]

"
        );
        let Sse(events) = Sse::<Small, Small>::from_response(streamed(EVENT_STREAM, body))
            .await
            .unwrap();
        assert!(matches!(
            collect(events).await[..],
            [Err(StreamFailure::Die(_))]
        ));
    }

    #[tokio::test]
    async fn ndjson_skips_blank_lines() {
        let body = "{\"n\":1}\n\n \t\r\n{\"n\":2}\n".to_owned();
        let Ndjson(lines) = Ndjson::<Small>::from_response(streamed(NDJSON, body))
            .await
            .unwrap();
        let lines = collect(lines).await;
        let lines = lines
            .iter()
            .map(|line| line.as_ref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(lines, [&Small { n: 1 }, &Small { n: 2 }]);
    }

    #[test]
    fn a_derived_error_decodes_through_its_schema() {
        use crate::http_api::http_api_error::json_from_response;
        let read = |n: i64| {
            json_from_response::<Small>(
                404,
                StatusCode::NOT_FOUND,
                format!("{{\"n\":{n}}}").as_bytes(),
            )
        };
        assert_eq!(read(1), Some(Small { n: 1 }));
        assert_eq!(read(UNSAFE), None);
    }

    #[test]
    fn response_headers_replace_the_bodys_and_join_arrays() {
        let headers = Tags {
            content_type: "text/csv".into(),
            tag: vec!["a".into(), "b".into()],
        };
        let response = WithHeaders {
            body: Text::<200>("x".into()),
            headers,
        }
        .into_response()
        .unwrap();
        let values = |name| response.headers().get_all(name).iter().collect::<Vec<_>>();
        assert_eq!(values("content-type"), ["text/csv"]);
        assert_eq!(values("x-tag"), ["a, b"]);
    }

    #[derive(Debug, Serialize, serde::Deserialize, rsfx::schema::Schema)]
    struct Cleared {
        #[serde(rename = "content-type")]
        content_type: Vec<String>,
    }

    #[test]
    fn an_empty_array_replaces_the_bodys_header_with_an_empty_one() {
        let response = WithHeaders {
            body: Text::<200>("x".into()),
            headers: Cleared {
                content_type: Vec::new(),
            },
        }
        .into_response()
        .unwrap();
        let values = response
            .headers()
            .get_all("content-type")
            .iter()
            .collect::<Vec<_>>();
        assert_eq!(values, [""]);
    }
}
