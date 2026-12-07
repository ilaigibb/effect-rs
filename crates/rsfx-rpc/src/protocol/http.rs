//! The HTTP protocol: Effect's `RpcServer.layerProtocolHttp` and `RpcClient.layerProtocolHttp`.
//! Each POST is one client: its body holds the requests, its response the replies. Framed
//! serializations stream the response; the others send it all at once. No acks, and no span
//! propagation, exactly as in Effect.

use std::collections::HashSet;
use std::convert::Infallible;
use std::ops::ControlFlow;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use hyper::{Request, Response, Uri};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};

use crate::rpc_client::{Dispatcher, Transport};
use crate::rpc_message::RequestId;
use crate::rpc_middleware::BoxFuture;
use crate::rpc_server::{ConnectionOptions, Outgoing};
use crate::{Headers, RpcClient, RpcClientError, RpcGroup, RpcSerialization, RpcServer};

pub(crate) type Body = BoxBody<Bytes, Infallible>;

pub(crate) fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).boxed()
}

/// Answers one RPC POST.
pub(crate) async fn serve_post(
    server: RpcServer,
    serialization: RpcSerialization,
    headers: Vec<(String, String)>,
    body: String,
) -> Response<Body> {
    let options = ConnectionOptions {
        supports_ack: false,
        supports_span_propagation: false,
        headers,
    };
    let (connection, mut outbox) = server.connect(options);
    let mut parser = serialization.parser();
    let received = match parser.decode(&body) {
        Ok(messages) => messages
            .into_iter()
            .try_for_each(|message| connection.receive(message)),
        Err(error) => {
            connection.defect(error.0);
            ControlFlow::Continue(())
        }
    };
    if received.is_continue() {
        let _ = connection.receive(json!({ "_tag": "Eof" }));
    }
    let response = Response::builder().header("content-type", serialization.content_type());

    if !serialization.includes_framing() {
        let mut messages = Vec::new();
        while let Some(Outgoing::Message(message)) = outbox.recv().await {
            messages.push(message);
        }
        drop(connection);
        let body = parser.encode_many(&messages).unwrap_or_default();
        return response.body(full(body)).expect("valid response");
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
                                Ok(Frame::data(Bytes::from(frame))),
                                (outbox, parser, connection),
                            ));
                        }
                    }
                }
            }
        },
    );
    response
        .body(BodyExt::boxed(StreamBody::new(frames)))
        .expect("valid response")
}

struct HttpTransport {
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
        let uri = self.uri.clone();
        let serialization = self.serialization;
        let headers = self.headers.clone();
        let dispatcher = self.dispatcher.clone();
        Box::pin(async move {
            let request_id = message.get("id").and_then(RequestId::from_value);
            match exchange(&uri, serialization, &headers, &dispatcher, &message).await? {
                Exchange::Empty => protocol_error("Received empty HTTP response from RPC server"),
                Exchange::Finished(pending)
                    if request_id.as_ref().is_some_and(|id| pending.contains(id)) =>
                {
                    protocol_error("HTTP response ended before RPC request completed")
                }
                Exchange::Finished(_) => Ok(()),
            }
        })
    }

    fn supports_ack(&self) -> bool {
        false
    }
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
    uri: &Uri,
    serialization: RpcSerialization,
    headers: &Headers,
    dispatcher: &Dispatcher,
    request: &Value,
) -> Result<Exchange, RpcClientError> {
    let connect = |error: &dyn std::fmt::Display| RpcClientError::Connect {
        message: error.to_string(),
    };
    let host = uri.host().ok_or_else(|| connect(&"URL has no host"))?;
    let port = uri.port_u16().unwrap_or(80);
    let stream = tokio::net::TcpStream::connect((host, port))
        .await
        .map_err(|e| connect(&e))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| connect(&e))?;
    tokio::spawn(connection);

    let mut parser = serialization.parser();
    let body = parser.encode(request).unwrap_or_default();
    let mut http_request = Request::post(uri.path_and_query().map_or("/", |p| p.as_str()))
        .header("host", uri.authority().map_or(host, |a| a.as_str()))
        .header("content-type", serialization.content_type());
    for (name, value) in headers.iter() {
        http_request = http_request.header(name, value);
    }
    let http_request = http_request.body(full(body)).map_err(|e| connect(&e))?;
    let response = sender
        .send_request(http_request)
        .await
        .map_err(|e| connect(&e))?;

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
    let decode_error = |error: crate::rpc_serialization::DecodeError| RpcClientError::Protocol {
        message: format!("Error decoding HTTP response: {}", error.0),
    };
    let mut body = response.into_body().into_data_stream();
    if serialization.includes_framing() {
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| connect(&e))?;
            let messages = parser
                .decode(&String::from_utf8_lossy(&chunk))
                .map_err(decode_error)?;
            deliver(messages, &mut pending);
        }
    } else {
        let mut text = Vec::new();
        while let Some(chunk) = body.next().await {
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
        let uri: Uri =
            url.parse().map_err(
                |error: hyper::http::uri::InvalidUri| RpcClientError::Connect {
                    message: error.to_string(),
                },
            )?;
        let dispatcher = Dispatcher::default();
        let transport = HttpTransport {
            uri,
            serialization,
            headers,
            dispatcher: dispatcher.clone(),
        };
        Ok(Self::from_transport(Arc::new(transport), dispatcher))
    }
}
