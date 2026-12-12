//! Server and client features Effect has that the conformance contract does not exercise.

extern crate rsfx_core as rsfx;

use rsfx::rpc::{
    Defect, Failure, RpcClient, RpcContext, RpcError, RpcMiddleware, RpcServer, RpcServerOptions,
    rpc, rpc_group,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct Denied {
    id: String,
}

#[rpc(tag = "notes.get", success = String, error = Denied)]
#[derive(Debug, Serialize, Deserialize)]
struct GetNote {
    id: String,
}

#[rpc(tag = "notes.traced", success = bool)]
#[derive(Debug, Serialize, Deserialize)]
struct Traced {}

#[rpc(tag = "notes.traceparent", success = Option<String>)]
#[derive(Debug, Serialize, Deserialize)]
struct Traceparent {}

rpc_group!(struct Notes { GetNote, Traced, Traceparent });

/// Authorizes by the decoded payload, as t3code's scope middleware does.
struct PublicOnly;

impl RpcMiddleware for PublicOnly {
    type Error = Denied;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Denied> {
        assert_eq!(context.tag(), "notes.get");
        match context.payload()["id"].as_str() {
            Some(id) if id.starts_with("secret") => Err(Denied { id: id.to_owned() }),
            _ => Ok(()),
        }
    }
}

fn server(options: RpcServerOptions) -> RpcServer {
    RpcServer::builder::<Notes>()
        .handle(|GetNote { id }, _| async move { Ok(format!("note {id}")) })
        .handle(|Traced {}, context| async move { Ok(context.span().is_some()) })
        // Over HTTP the POST's headers come before the request's own.
        .handle(|Traceparent {}, context| async move {
            Ok(context.headers().get("traceparent").map(str::to_owned))
        })
        .middleware_for::<GetNote>(PublicOnly)
        .options(options)
        .build()
        .unwrap()
}

#[tokio::test]
async fn middleware_reads_the_payload_and_fails_with_a_declared_error() {
    let client = RpcClient::<Notes>::memory(&server(RpcServerOptions::default()));
    let public = GetNote { id: "a".into() };
    assert_eq!(client.call(public).await, Ok("note a".to_owned()));
    let secret = GetNote {
        id: "secret".into(),
    };
    let denied = Denied {
        id: "secret".into(),
    };
    assert_eq!(client.call(secret).await, Err(RpcError::Failure(denied)));
}

#[tokio::test]
async fn disable_tracing_leaves_requests_without_a_span() {
    let traced = RpcClient::<Notes>::memory(&server(RpcServerOptions::default()));
    assert_eq!(traced.call(Traced {}).await, Ok(true));
    let options = RpcServerOptions {
        disable_tracing: true,
        ..RpcServerOptions::default()
    };
    let untraced = RpcClient::<Notes>::memory(&server(options));
    assert_eq!(untraced.call(Traced {}).await, Ok(false));
}

/// Effect's HTTP protocol drops the span in the request body, so the parent must reach the
/// server as `traceparent`, as it does from Effect's client.
#[tokio::test]
async fn an_http_call_sends_its_parent_as_traceparent() {
    use rsfx::http::http::Method;
    use rsfx::http::{HttpRouter, HttpServer};
    use rsfx::rpc::{CallOptions, RpcSerialization};
    use rsfx::tracer::Span;

    let handler = server(RpcServerOptions::default()).http_handler(RpcSerialization::Json);
    let router = HttpRouter::new()
        .add(Method::POST, "/http", handler)
        .unwrap();
    let http = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let address = http.local_addr().unwrap();
    tokio::spawn(http.serve(router));
    let client =
        RpcClient::<Notes>::http(&format!("http://{address}/http"), RpcSerialization::Json)
            .unwrap();
    let parent = Span::root();
    let options = CallOptions::default().parent(parent.clone());
    let traceparent = client.call_with(Traceparent {}, options).await.unwrap();
    let trace_id = traceparent
        .as_deref()
        .and_then(|value| value.split('-').nth(1));
    assert_eq!(trace_id, Some(parent.trace_id.as_str()));
}

/// A server per websocket, built for the caller its `authorization` names, served over sockets
/// a byte-copying proxy hands over.
#[tokio::test]
async fn per_client_servers_behind_a_proxy() {
    use rsfx::http::http::{Method, StatusCode};
    use rsfx::http::{HttpRouter, HttpServer};
    use rsfx::rpc::{Headers, RpcSerialization};
    use tokio::net::{TcpListener, TcpStream};

    let handler = RpcServer::websocket_handler_per_client(RpcSerialization::Json, |request| {
        let user = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_owned);
        async move {
            let user = user.ok_or(StatusCode::UNAUTHORIZED)?;
            Ok(RpcServer::builder::<Notes>()
                .handle(move |GetNote { id }, _| {
                    let user = user.clone();
                    async move { Ok(format!("{user}'s note {id}")) }
                })
                .handle(|Traced {}, _| async { Ok(false) })
                .handle(|Traceparent {}, _| async { Ok(None) })
                .build()
                .unwrap())
        }
    });
    let router = HttpRouter::new().add(Method::GET, "/rpc", handler).unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_address = server.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = server.accept().await.unwrap();
            tokio::spawn(HttpServer::serve_connection(stream, router.clone()));
        }
    });
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/rpc", proxy.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut inbound, _) = proxy.accept().await.unwrap();
            let mut outbound = TcpStream::connect(server_address).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
            });
        }
    });

    let refused = RpcClient::<Notes>::websocket(&url, RpcSerialization::Json).await;
    assert!(refused.is_err());
    let mut headers = Headers::default();
    headers.set("authorization", "Bearer ann");
    let client = RpcClient::<Notes>::websocket_with_headers(&url, RpcSerialization::Json, &headers)
        .await
        .unwrap();
    let note = client.call(GetNote { id: "a".into() }).await;
    assert_eq!(note, Ok("ann's note a".to_owned()));
}

#[rpc(tag = "callers.who", success = String)]
#[derive(Debug, Serialize, Deserialize)]
struct WhoCalls {}

rpc_group!(struct Callers { WhoCalls });

#[derive(Debug, Clone)]
struct Peer(&'static str);

/// What the transport knows about a client reaches every request, as `Rpc.ServerClient`'s
/// annotations: the remote address over HTTP, anything the caller adds over a socket.
#[tokio::test]
async fn transports_annotate_their_clients() {
    use rsfx::http::http::Method;
    use rsfx::http::{HttpRouter, HttpServer, RemoteAddress};
    use rsfx::rpc::{RpcSerialization, serve_socket_annotated};
    use rsfx::socket::Socket;

    let server = RpcServer::builder::<Callers>()
        .handle(|WhoCalls {}, context| async move {
            let client = context.client();
            Ok(
                match (client.get::<RemoteAddress>(), client.get::<Peer>()) {
                    (Some(RemoteAddress(address)), None) => address.ip().to_string(),
                    (None, Some(Peer(peer))) => (*peer).to_owned(),
                    other => format!("unexpected {other:?}"),
                },
            )
        })
        .build()
        .unwrap();

    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .and_then(|router| {
            router.add(
                Method::POST,
                "/http",
                server.http_handler(RpcSerialization::Json),
            )
        })
        .unwrap();
    let http = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let address = http.local_addr().unwrap();
    tokio::spawn(http.serve(router));
    let websocket =
        RpcClient::<Callers>::websocket(&format!("ws://{address}/rpc"), RpcSerialization::Json)
            .await
            .unwrap();
    assert_eq!(
        websocket.call(WhoCalls {}).await,
        Ok("127.0.0.1".to_owned())
    );
    let post =
        RpcClient::<Callers>::http(&format!("http://{address}/http"), RpcSerialization::Json)
            .unwrap();
    assert_eq!(post.call(WhoCalls {}).await, Ok("127.0.0.1".to_owned()));

    let (near, far) = tokio::io::duplex(1024);
    let mut annotations = rsfx::http::http::Extensions::new();
    annotations.insert(Peer("quic-peer"));
    tokio::spawn(serve_socket_annotated(
        server,
        Socket::from_stream(far),
        RpcSerialization::Ndjson,
        annotations,
    ));
    let socket = RpcClient::<Callers>::socket(Socket::from_stream(near), RpcSerialization::Ndjson);
    assert_eq!(socket.call(WhoCalls {}).await, Ok("quic-peer".to_owned()));
}

/// A streamed HTTP reply may split a character across chunks; Effect decodes them as one text.
#[tokio::test]
async fn an_http_reply_split_inside_a_character_decodes_whole() {
    use rsfx::http::http::{Method, Request, Response};
    use rsfx::http::{Body, Bytes, HttpRouter, HttpServer};
    use rsfx::rpc::RpcSerialization;

    let reply = r#"{"_tag":"Exit","requestId":0,"exit":{"_tag":"Success","value":"é"}}
"#;
    let split = reply.find('é').unwrap() + 1;
    let chunks = [&reply.as_bytes()[..split], &reply.as_bytes()[split..]]
        .map(|chunk| Ok::<_, std::convert::Infallible>(Bytes::copy_from_slice(chunk)));
    let handler = move |_: Request<Body>| {
        let body = Body::stream(futures_util::stream::iter(chunks.clone()));
        std::future::ready(Response::new(body))
    };
    let router = HttpRouter::new().add(Method::POST, "/", handler).unwrap();
    let http = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let address = http.local_addr().unwrap();
    tokio::spawn(http.serve(router));
    let client =
        RpcClient::<Notes>::http(&format!("http://{address}/"), RpcSerialization::Ndjson).unwrap();
    let note = client.call(GetNote { id: "a".into() }).await;
    assert_eq!(note, Ok("é".to_owned()));
}

/// Once its server has shut down, Effect interrupts an RPC POST, and its HTTP server answers 503.
#[tokio::test]
async fn a_post_after_shutdown_gets_503() {
    use rsfx::http::http::{Method, Request, StatusCode};
    use rsfx::http::{Body, HttpClient, HttpRouter, HttpServer};
    use rsfx::rpc::RpcSerialization;

    let server = server(RpcServerOptions::default());
    let handler = server.http_handler(RpcSerialization::Json);
    let router = HttpRouter::new().add(Method::POST, "/", handler).unwrap();
    let http = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let address = http.local_addr().unwrap();
    tokio::spawn(http.serve(router));
    server.shutdown().await;
    let body =
        r#"[{"_tag":"Request","id":"1","tag":"notes.get","payload":{"id":"a"},"headers":[]}]"#;
    let post = Request::post(format!("http://{address}/"))
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        HttpClient::new().execute(post),
    )
    .await
    .expect("the server answers")
    .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[rpc(tag = "scoped.run", success = ())]
#[derive(Debug, Serialize, Deserialize)]
struct Scoped {}

rpc_group!(struct ScopedRpcs { Scoped });

/// Effect closes a request's scope inside the handler's span, so its finalizers trace there too.
#[tokio::test]
async fn the_request_scope_closes_in_the_handlers_span() {
    use rsfx::tracer::current_span;
    use std::sync::{Arc, Mutex};

    let (sent, finalized) = tokio::sync::oneshot::channel();
    let sent = Arc::new(Mutex::new(Some(sent)));
    let server = RpcServer::builder::<ScopedRpcs>()
        .handle(move |Scoped {}, context| {
            let sent = sent.lock().unwrap().take();
            async move {
                let handler = context.span().cloned();
                context.scope().add_finalizer(async move {
                    let _ = sent.unwrap().send((handler, current_span()));
                });
                Ok(())
            }
        })
        .build()
        .unwrap();
    let client = RpcClient::<ScopedRpcs>::memory(&server);
    client.call(Scoped {}).await.unwrap();
    let (handler, finalizer) = finalized.await.unwrap();
    assert!(handler.is_some());
    assert_eq!(finalizer, handler);
}

rpc_group!(struct Engine { GetNote });
rpc_group!(struct Host { GetNote, Traced });

impl rsfx::rpc::Includes<Engine> for Host {}

#[tokio::test]
async fn include_keeps_what_the_host_registered() {
    let server = RpcServer::builder::<Host>()
        .handle(|Traced {}, _| async move { Ok(true) })
        .middleware_for::<GetNote>(PublicOnly)
        .include(|_| {
            RpcServer::builder::<Engine>()
                .handle(|GetNote { id }, _| async move { Ok(format!("note {id}")) })
        })
        .build()
        .unwrap();
    let client = RpcClient::<Host>::memory(&server);
    assert_eq!(client.call(Traced {}).await, Ok(true));
    let secret = GetNote {
        id: "secret".into(),
    };
    let denied = Denied {
        id: "secret".into(),
    };
    assert_eq!(client.call(secret).await, Err(RpcError::Failure(denied)));
}

#[derive(Debug, PartialEq, rsfx::schema::Schema, Serialize, Deserialize)]
#[serde(tag = "_tag")]
enum Rejected {
    Rejected {
        #[schema(check(is_min_length(3)))]
        reason: String,
    },
}

/// `notes.reject` as a server that writes its error with plain serde has it.
#[derive(Debug, Serialize, Deserialize)]
struct LooseReject;

impl rsfx::rpc::Rpc for LooseReject {
    const TAG: &'static str = "notes.reject";
    type Kind = rsfx::rpc::Unary;
    type Success = ();
    type Error = Rejected;
}

/// `notes.reject` as generated code has it: its error crosses through its schema.
#[derive(Debug, Serialize, Deserialize)]
struct Reject;

impl rsfx::rpc::Rpc for Reject {
    const TAG: &'static str = "notes.reject";
    type Kind = rsfx::rpc::Unary;
    type Success = ();
    type Error = Rejected;

    fn decode_error(json: serde_json::Value) -> Result<Rejected, rsfx::schema::SchemaError> {
        rsfx::schema::decode(json)
    }
}

rpc_group!(struct Loose { LooseReject });
rpc_group!(struct Strict { Reject });

#[tokio::test]
async fn a_client_reads_an_error_through_its_schema() {
    let server = RpcServer::builder::<Loose>()
        .handle(|LooseReject, _| async move {
            Err(Rejected::Rejected {
                reason: "no".into(),
            }
            .into())
        })
        .build()
        .unwrap();
    let client = RpcClient::<Strict>::memory(&server);
    match client.call(Reject).await {
        Err(RpcError::Defect(defect)) => {
            let defect = format!("{defect:?}");
            assert!(defect.contains("Invalid error from server"), "{defect}");
        }
        other => panic!("{other:?}"),
    }
}

rpc_group!(struct Keyed { GetNote ["notes/Public"] {}, Traced });

/// The key `notes.get` lists, as `import!` generates one for an `RpcMiddleware.Service`.
struct Public;

impl rsfx::rpc::MiddlewareKey for Public {
    const KEY: &'static str = "notes/Public";
    type Error = Denied;
}

fn keyed() -> rsfx::rpc::RpcServerBuilder<Keyed> {
    RpcServer::builder::<Keyed>()
        .handle(|GetNote { id }, _| async move { Ok(format!("note {id}")) })
        .handle(|Traced {}, _| async move { Ok(true) })
}

#[test]
fn a_server_without_a_listed_middleware_never_builds() {
    let Err(missing) = keyed().build() else {
        panic!("built without `notes/Public`");
    };
    assert_eq!(missing.middleware, ["notes/Public"]);
    assert!(missing.to_string().contains("notes/Public"), "{missing}");
}

#[tokio::test]
async fn a_provided_middleware_runs_only_where_its_key_is_listed() {
    // `PublicOnly` panics on any RPC but `notes.get`.
    let server = keyed().provide::<Public>(PublicOnly).build().unwrap();
    let client = RpcClient::<Keyed>::memory(&server);
    assert_eq!(client.call(Traced {}).await, Ok(true));
    let secret = GetNote {
        id: "secret".into(),
    };
    let denied = Denied {
        id: "secret".into(),
    };
    assert_eq!(client.call(secret).await, Err(RpcError::Failure(denied)));
}

#[rpc(tag = "notes.lines", stream, success = String, error = Denied)]
#[derive(Debug, Serialize, Deserialize)]
struct Lines {
    id: String,
}

rpc_group!(struct Failing { GetNote, Lines });

/// A note's text, or `Denied` for a secret one: the typed error a handler's `?` passes on.
fn read(id: &str) -> Result<String, Denied> {
    match id.starts_with("secret") {
        true => Err(Denied { id: id.to_owned() }),
        false => Ok(format!("note {id}")),
    }
}

/// Fails with a defect for `broken`, without a panic, and passes `read`'s error on with `?`.
fn failing() -> RpcServer {
    RpcServer::builder::<Failing>()
        .handle(|GetNote { id }, _| async move {
            if id == "broken" {
                return Err(Failure::die("the note is corrupt"));
            }
            Ok(read(&id)?)
        })
        .handle_stream(|Lines { id }, _| {
            futures_util::stream::iter([Ok("first".to_owned()), Err(Failure::die(id))])
        })
        .options(RpcServerOptions {
            disable_fatal_defects: true,
            ..Default::default()
        })
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_handler_fails_with_its_error_or_a_defect_without_panicking() {
    let client = RpcClient::<Failing>::memory(&failing());
    let secret = GetNote {
        id: "secret".into(),
    };
    let denied = Denied {
        id: "secret".into(),
    };
    assert_eq!(client.call(secret).await, Err(RpcError::Failure(denied)));
    let broken = GetNote {
        id: "broken".into(),
    };
    assert_eq!(
        client.call(broken).await,
        Err(RpcError::Defect(Defect::message("the note is corrupt")))
    );
    // The defect ended only that request.
    let fine = GetNote { id: "a".into() };
    assert_eq!(client.call(fine).await, Ok("note a".to_owned()));
}

#[tokio::test]
async fn a_stream_ends_with_a_defect() {
    use futures_util::StreamExt;

    let client = RpcClient::<Failing>::memory(&failing());
    let items: Vec<_> = client.stream(Lines { id: "gone".into() }).collect().await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0], Ok("first".to_owned()));
    assert_eq!(items[1], Err(RpcError::Defect(Defect::message("gone"))));
}
