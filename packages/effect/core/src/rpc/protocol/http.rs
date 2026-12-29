//! The HTTP protocol: Effect's `RpcServer.layerProtocolHttp` and `RpcClient.layerProtocolHttp`.
//! Each POST is one client: its body holds the requests, its response the replies. Framed
//! serializations stream the response; the others send it all at once. No acks, and no span
//! propagation, exactly as in Effect.
//!
//! The server side is a [`Handler`] to mount on an [`HttpRouter`](crate::http::HttpRouter), the
//! way Effect's protocol adds a route to its `HttpRouter`.

use std::collections::HashSet;
use std::future::Future;
use std::ops::ControlFlow;
use std::sync::Arc;

use crate::http::http::request::Parts;
use crate::http::http::{Extensions, HeaderMap, Request, Response, StatusCode, Uri};
use crate::http::{Body, Bytes, Handler, HttpClient, empty_response};
use rsfx::tracer::{self, Span};
use serde_json::{Value, json};

use crate::rpc::rpc_client::{Dispatcher, Transport};
use crate::rpc::rpc_message::RequestId;
use crate::rpc::rpc_middleware::BoxFuture;
use crate::rpc::rpc_serialization::DecodeError;
use crate::rpc::rpc_server::{ConnectionOptions, Outgoing};
use crate::rpc::{Headers, RpcClient, RpcClientError, RpcGroup, RpcSerialization, RpcServer};

/// Picks the server for one client from its HTTP request, or refuses it with a status.
pub(crate) type Connect =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<RpcServer, StatusCode>> + Send + Sync>;

pub(crate) fn fixed(server: &RpcServer) -> Connect {
    let server = server.clone();
    Arc::new(move |_| {
        let server = server.clone();
        Box::pin(async move { Ok(server) })
    })
}

pub(crate) fn per_client<F, Fut>(connect: F) -> Connect
where
    F: Fn(&Parts) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<RpcServer, StatusCode>> + Send + 'static,
{
    Arc::new(move |parts| Box::pin(connect(parts)))
}

/// The request's headers, which Effect puts before each RPC request's own.
pub(crate) fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

impl RpcServer {
    /// Answers RPC POSTs, as Effect's `RpcServer.toHttpEffect`. Add it to an
    /// [`HttpRouter`](crate::http::HttpRouter) as a `POST` route.
    pub fn http_handler(&self, serialization: RpcSerialization) -> impl Handler {
        http_handler(fixed(self), serialization)
    }

    /// [`http_handler`](Self::http_handler) with a server `connect` picks per request, for
    /// example one built around the caller's session. An `Err` status refuses the request.
    pub fn http_handler_per_client<F, Fut>(
        serialization: RpcSerialization,
        connect: F,
    ) -> impl Handler
    where
        F: Fn(&Parts) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<RpcServer, StatusCode>> + Send + 'static,
    {
        http_handler(per_client(connect), serialization)
    }
}

fn http_handler(connect: Connect, serialization: RpcSerialization) -> impl Handler {
    move |request: Request<Body>| {
        let connect = Arc::clone(&connect);
        async move {
            let headers = header_pairs(request.headers());
            let (parts, body) = request.into_parts();
            let server = match connect(&parts).await {
                Ok(server) => server,
                Err(code) => return empty_response(code),
            };
            let Ok(body) = body.bytes().await else {
                return empty_response(StatusCode::BAD_REQUEST);
            };
            let body = String::from_utf8_lossy(&body).into_owned();
            serve_post(server, serialization, headers, parts.extensions, body).await
        }
    }
}

/// Answers one RPC POST.
async fn serve_post(
    server: RpcServer,
    serialization: RpcSerialization,
    headers: Vec<(String, String)>,
    annotations: Extensions,
    body: String,
) -> Response<Body> {
    let options = ConnectionOptions {
        supports_ack: false,
        supports_span_propagation: false,
        headers,
        annotations,
    };
    let (connection, mut outbox) = server.connect(options);
    let mut parser = serialization.parser();
    let received = match parser.decode(&body) {
        Ok(messages) => messages
            .into_iter()
            .try_for_each(|message| connection.receive(message)),
        Err(error) => {
            connection.defect(error.defect());
            ControlFlow::Continue(())
        }
    };
    // Only a server that has shut down stops reading a POST. Effect interrupts the request then,
    // which its HTTP server answers with an empty 503.
    if received.is_break() || connection.receive(json!({ "_tag": "Eof" })).is_break() {
        return empty_response(StatusCode::SERVICE_UNAVAILABLE);
    }
    let response = Response::builder().header("content-type", serialization.content_type());

    if !serialization.includes_framing() {
        let mut messages = Vec::new();
        while let Some(Outgoing::Message(message)) = outbox.recv().await {
            messages.push(message);
        }
        drop(connection);
        let body = parser.encode_many(&messages).unwrap_or_default();
        return response.body(Body::full(body)).expect("valid response");
    }

    // The connection lives as long as the body: a client that hangs up drops the body, which
    // interrupts its requests.
    let frames = futures_util::stream::unfold(
        (outbox, parser, connection),
        |(mut outbox, parser, connection)| async move {
            loop {
                match outbox.recv().await? {
                    Outgoing::End => return None,
                    Outgoing::Message(message) => {
                        if let Some(frame) = parser.encode(&message) {
                            return Some((
                                Ok::<_, std::convert::Infallible>(Bytes::from(frame)),
                                (outbox, parser, connection),
                            ));
                        }
                    }
                }
            }
        },
    );
    response.body(Body::stream(frames)).expect("valid response")
}

struct HttpTransport {
    client: HttpClient,
    uri: Uri,
    serialization: RpcSerialization,
    headers: Headers,
    dispatcher: Dispatcher,
}

impl Transport for HttpTransport {
    fn send(&self, message: Value) -> BoxFuture<'static, Result<(), RpcClientError>> {
        // Only requests travel over HTTP; acks and interrupts have nowhere to go.
        if message.get("_tag") != Some(&json!("Request")) {
            return Box::pin(std::future::ready(Ok(())));
        }
        let client = self.client.clone();
        let uri = self.uri.clone();
        let serialization = self.serialization;
        let headers = self.headers.clone();
        let dispatcher = self.dispatcher.clone();
        // Effect's HTTP protocol ignores the span in the body; its server continues the POST's
        // `traceparent` instead.
        let span = request_span(&message);
        let exchange = async move {
            let request_id = message.get("id").and_then(RequestId::from_value);
            match exchange(&client, uri, serialization, &headers, &dispatcher, &message).await? {
                Exchange::Empty => protocol_error("Received empty HTTP response from RPC server"),
                Exchange::Finished(pending)
                    if request_id.as_ref().is_some_and(|id| pending.contains(id)) =>
                {
                    protocol_error("HTTP response ended before RPC request completed")
                }
                Exchange::Finished(_) => Ok(()),
            }
        };
        Box::pin(async move {
            match span {
                Some(span) => tracer::with_span(span, exchange).await,
                None => exchange.await,
            }
        })
    }

    fn supports_ack(&self) -> bool {
        false
    }
}

/// The span a request's envelope carries, which the client made for the call.
fn request_span(request: &Value) -> Option<Span> {
    let field = |name| request.get(name).and_then(Value::as_str).map(str::to_owned);
    Some(Span {
        trace_id: field("traceId")?,
        span_id: field("spanId")?,
        sampled: request
            .get("sampled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        parent_span_id: None,
    })
}

fn protocol_error(message: &str) -> Result<(), RpcClientError> {
    Err(RpcClientError::Protocol {
        message: message.to_owned(),
    })
}

enum Exchange {
    Empty,
    /// Requests left without an `Exit`.
    Finished(HashSet<RequestId>),
}

async fn exchange(
    client: &HttpClient,
    uri: Uri,
    serialization: RpcSerialization,
    headers: &Headers,
    dispatcher: &Dispatcher,
    request: &Value,
) -> Result<Exchange, RpcClientError> {
    let connect = |error: &dyn std::fmt::Display| RpcClientError::Connect {
        message: error.to_string(),
    };
    let mut parser = serialization.parser();
    let body = parser.encode(request).unwrap_or_default();
    let mut http_request = Request::post(uri).header("content-type", serialization.content_type());
    for (name, value) in headers.iter() {
        http_request = http_request.header(name, value);
    }
    let http_request = http_request
        .body(Body::full(body))
        .map_err(|e| connect(&e))?;
    let response = client.execute(http_request).await.map_err(|error| {
        // hyper's error names only its kind; the reason, such as a refused certificate, is below.
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message = format!("{message}: {cause}");
            source = cause.source();
        }
        RpcClientError::Connect { message }
    })?;

    let mut pending: HashSet<RequestId> = request
        .get("id")
        .and_then(RequestId::from_value)
        .into_iter()
        .collect();
    let mut seen = false;
    let mut deliver = |messages: Vec<Value>, pending: &mut HashSet<RequestId>| {
        for message in messages {
            seen = true;
            match message.get("_tag").and_then(Value::as_str) {
                Some("Exit") => {
                    if let Some(id) = message.get("requestId").and_then(RequestId::from_value) {
                        pending.remove(&id);
                    }
                }
                Some("Defect") => pending.clear(),
                _ => {}
            }
            dispatcher.dispatch(message);
        }
    };
    let decode_error = |error: DecodeError| RpcClientError::Protocol {
        message: format!("Error decoding HTTP response: {error}"),
    };
    let mut body = response.into_body();
    if serialization.includes_framing() {
        // A character may be split across chunks. Effect decodes them as one stream and never
        // flushes the rest, which could only end a line the parser would never finish.
        let mut partial = Vec::new();
        while let Some(chunk) = body.chunk().await {
            partial.extend_from_slice(&chunk.map_err(|e| connect(&e))?);
            let complete = match std::str::from_utf8(&partial) {
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                _ => partial.len(),
            };
            let rest = partial.split_off(complete);
            let messages = parser
                .decode(&String::from_utf8_lossy(&partial))
                .map_err(decode_error)?;
            partial = rest;
            deliver(messages, &mut pending);
        }
    } else {
        let mut text = Vec::new();
        while let Some(chunk) = body.chunk().await {
            text.extend_from_slice(&chunk.map_err(|e| connect(&e))?);
        }
        if !text.is_empty() {
            let messages = parser
                .decode(&String::from_utf8_lossy(&text))
                .map_err(decode_error)?;
            deliver(messages, &mut pending);
        }
    }
    Ok(if seen {
        Exchange::Finished(pending)
    } else {
        Exchange::Empty
    })
}

impl<G: RpcGroup> RpcClient<G> {
    /// A client that POSTs each request to `url`, as Effect's `RpcClient.layerProtocolHttp`.
    pub fn http(url: &str, serialization: RpcSerialization) -> Result<Self, RpcClientError> {
        Self::http_with_headers(url, serialization, Headers::default())
    }

    /// [`http`](Self::http), sending `headers` with every POST, such as an `authorization`
    /// the server's HTTP layer checks.
    pub fn http_with_headers(
        url: &str,
        serialization: RpcSerialization,
        headers: Headers,
    ) -> Result<Self, RpcClientError> {
        Self::http_with_client(HttpClient::new(), url, serialization, headers)
    }

    /// [`http_with_headers`](Self::http_with_headers) on `client`, such as one from
    /// `HttpClient::with_tls` that trusts a private authority.
    pub fn http_with_client(
        client: HttpClient,
        url: &str,
        serialization: RpcSerialization,
        headers: Headers,
    ) -> Result<Self, RpcClientError> {
        let uri: Uri = url
            .parse()
            .map_err(
                |error: crate::http::http::uri::InvalidUri| RpcClientError::Connect {
                    message: error.to_string(),
                },
            )?;
        let dispatcher = Dispatcher::default();
        let transport = HttpTransport {
            client,
            uri,
            serialization,
            headers,
            dispatcher: dispatcher.clone(),
        };
        Ok(Self::from_transport(Arc::new(transport), dispatcher))
    }
}
