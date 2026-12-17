//! The Rust client against the real Effect server in `conformance/http-api/server.ts`.
//! Needs `node` and `pnpm install` in `conformance/`.

extern crate rsfx_core as rsfx;

#[allow(
    dead_code,
    reason = "the example's API declares more than these tests call"
)]
#[path = "../examples/http_api_conformance/api.rs"]
mod api;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

use api::*;
use futures_core::Stream;
use rsfx::http_api::http::{HeaderName, HeaderValue};
use rsfx::http_api::http_api_error::{Forbidden, Unauthorized};
use rsfx::http_api::{
    Binary, ByteStream, Bytes, ClientError, Form, HttpApiClient, Json, Ndjson, Request, Sse,
    StatusCode, StreamFailure, Text,
};

/// The Effect server, killed on drop.
struct EffectServer(Child, u16);

impl EffectServer {
    fn start() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut child = Command::new("node")
            .arg("conformance/http-api/server.ts")
            .current_dir(root)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("these tests run `node`; install Node 24 or newer");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port: serde_json::Value = serde_json::from_str(&line)
            .unwrap_or_else(|_| panic!("server.ts printed {line:?}, not its port"));
        Self(child, port["port"].as_u64().unwrap() as u16)
    }

    fn client(&self) -> HttpApiClient {
        HttpApiClient::new(format!("http://127.0.0.1:{}", self.1))
    }
}

impl Drop for EffectServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn collect<S: Stream + Unpin>(mut stream: S) -> Vec<S::Item> {
    let mut items = Vec::new();
    while let Some(item) = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
        items.push(item);
    }
    items
}

fn alice() -> User {
    User {
        id: 1,
        name: "Alice".into(),
        email: Some("alice@example.com".into()),
    }
}

fn bob() -> User {
    User {
        id: 2,
        name: "Bob".into(),
        email: None,
    }
}

#[tokio::test]
async fn users() {
    let server = EffectServer::start();
    let client = server.client();

    let Json(user) = client
        .call(GetUser, Request::new(UserId { id: 1 }, (), (), ()))
        .await
        .unwrap();
    assert_eq!(user, alice());
    let error = client
        .call(GetUser, Request::new(UserId { id: 9 }, (), (), ()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ClientError::Failure(UserNotFound { id: 9 })),
        "{error:?}"
    );

    let query = ListQuery {
        search: Some(String::new()),
        limit: Some(4),
        tag: Some(vec!["a b".into(), "&".into()]),
        cursor: Some("c/1".into()),
    };
    let Json(users) = client
        .call(ListUsers, Request::new((), query, (), ()))
        .await
        .unwrap();
    let tag = |name: &str| User {
        id: -1,
        name: name.into(),
        email: None,
    };
    assert_eq!(users, vec![alice(), bob(), tag("tag:a b"), tag("tag:&")]);
    let Json(users) = client.call(ListUsers, Request::default()).await.unwrap();
    assert_eq!(users, vec![alice(), bob()]);

    let create = |email: Option<&str>| {
        Request::new(
            (),
            (),
            (),
            Json(CreateUser {
                name: "Cy".into(),
                email: email.map(Into::into),
            }),
        )
    };
    let Json(user) = client.call(CreateUserEndpoint, create(None)).await.unwrap();
    assert_eq!(
        user,
        User {
            id: 3,
            name: "Cy".into(),
            email: None
        }
    );
    let error = client
        .call(CreateUserEndpoint, create(Some("taken@example.com")))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Failure(EmailTaken { email }) if email == "taken@example.com"),
        "{error:?}"
    );

    let rename = |id| {
        Request::new(
            UserId { id },
            (),
            RequestId {
                request_id: "r 1".into(),
            },
            Json(Rename { name: "Al".into() }),
        )
    };
    let Json(user) = client.call(RenameUser, rename(1)).await.unwrap();
    assert_eq!(
        user,
        User {
            name: "Al#r 1".into(),
            ..alice()
        }
    );
    let error = client.call(RenameUser, rename(2)).await.unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::Failure(RenameError::Forbidden(Forbidden))
        ),
        "{error:?}"
    );

    client
        .call(RemoveUser, Request::new(UserId { id: 1 }, (), (), ()))
        .await
        .unwrap();
}

#[tokio::test]
async fn errors_and_payloads() {
    let server = EffectServer::start();
    let client = server.client();

    let error = client.call(NoStatus, Request::default()).await.unwrap_err();
    assert!(
        matches!(&error, ClientError::Failure(NoStatusError { reason }) if reason == "nope"),
        "{error:?}"
    );
    let error = client.call(Defect, Request::default()).await.unwrap_err();
    assert!(
        matches!(&error, ClientError::UnexpectedStatus { status, .. } if *status == StatusCode::INTERNAL_SERVER_ERROR)
    );
    let builtin = |kind: &str| {
        client.call(
            Builtin,
            Request::new(Kind { kind: kind.into() }, (), (), ()),
        )
    };
    assert!(matches!(
        builtin("conflict").await,
        Err(ClientError::Failure(BuiltinError::Conflict(_)))
    ));
    assert!(matches!(
        builtin("unauthorized").await,
        Err(ClientError::Failure(BuiltinError::Unauthorized(_)))
    ));
    builtin("a/b c?").await.unwrap();

    let Text(text) = client
        .call(EchoText, Request::new((), (), (), Text("héllo".into())))
        .await
        .unwrap();
    assert_eq!(text, "echo:héllo");
    let Binary(bytes) = client
        .call(
            EchoBytes,
            Request::new((), (), (), Binary(vec![0, 1, 255].into())),
        )
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), [255, 1, 0]);
    let form = FormData {
        a: "1 2".into(),
        b: Some("&=".into()),
    };
    let Json(echoed) = client
        .call(EchoForm, Request::new((), (), (), Form(form.clone())))
        .await
        .unwrap();
    assert_eq!(echoed, form);
    for payload in [
        MultiPayload::Item(Item { n: 7 }),
        MultiPayload::Form(FormData {
            a: "z".into(),
            b: None,
        }),
    ] {
        let Json(echoed) = client
            .call(Multi, Request::new((), (), (), payload.clone()))
            .await
            .unwrap();
        assert_eq!(echoed, payload);
    }
    let search = Search {
        q: "hi".into(),
        page: Some(2),
    };
    let Json(echoed) = client
        .call(
            SearchEndpoint,
            Request::new((), (), (), Form(search.clone())),
        )
        .await
        .unwrap();
    assert_eq!(echoed, search);

    let status = |which: &str| {
        client.call(
            StatusEndpoint,
            Request::new(
                Which {
                    which: which.into(),
                },
                (),
                (),
                (),
            ),
        )
    };
    assert!(matches!(
        status("item").await,
        Ok(StatusSuccess::Item(Item { n: 1 }))
    ));
    assert!(matches!(
        status("form").await,
        Ok(StatusSuccess::Form(FormData { .. }))
    ));
    assert!(matches!(status("none").await, Ok(StatusSuccess::Created)));
    client
        .call(AcceptedEndpoint, Request::default())
        .await
        .unwrap();
    client.call(Health, Request::default()).await.unwrap();

    let numbers = Request::new(
        Numbers { a: 1e21, b: -2 },
        Flag { flag: Some(true) },
        (),
        (),
    );
    let Json(sum) = client.call(NumbersEndpoint, numbers).await.unwrap();
    assert_eq!(
        sum,
        Sum {
            sum: 1e21 - 2.0,
            flag: true
        }
    );
}

/// Chunks sent through a channel, so a test decides when each one goes.
struct Chunks(tokio::sync::mpsc::Receiver<Bytes>);

impl Stream for Chunks {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|chunk| chunk.map(Ok))
    }
}

async fn within<F: std::future::Future>(future: F) -> F::Output {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn byte_streams() {
    let server = EffectServer::start();
    let client = server.client();
    let (send, chunks) = tokio::sync::mpsc::channel(1);
    send.send(Bytes::from_static(b"first")).await.unwrap();
    let request = Request::new((), (), (), ByteStream::new(Chunks(chunks)));
    // The echo answers, and sends the first chunk back, while the request is still open.
    let ByteStream(mut body) = within(client.call(EchoStream, request)).await.unwrap();
    let first = within(body.chunk()).await.unwrap().unwrap();
    assert_eq!(first, "first");
    send.send(Bytes::from_static(b"second")).await.unwrap();
    drop(send);
    assert_eq!(body.bytes().await.unwrap(), "second");
}

#[tokio::test]
async fn streams_and_routes() {
    let server = EffectServer::start();
    let client = server.client();

    let Ndjson(stream) = client
        .call(NdjsonEndpoint, Request::new((), Count { count: 3 }, (), ()))
        .await
        .unwrap();
    let items: Vec<i64> = collect(stream)
        .await
        .into_iter()
        .map(|item| item.unwrap().n)
        .collect();
    assert_eq!(items, [1, 2, 3]);
    let Sse(stream) = client
        .call(SseEndpoint, Request::new((), Count { count: 2 }, (), ()))
        .await
        .unwrap();
    let items: Vec<i64> = collect(stream)
        .await
        .into_iter()
        .map(|item| item.unwrap().n)
        .collect();
    assert_eq!(items, [1, 2]);
    let Sse(stream) = client.call(SseFail, Request::default()).await.unwrap();
    let items = collect(stream).await;
    assert!(
        matches!(items.as_slice(), [Ok(Item { n: 1 }), Err(StreamFailure::Fail(Blocked { by }))] if by == "stream")
    );

    let Text(file) = client
        .call(
            Files,
            Request::new(
                Rest {
                    rest: "a/b c.txt".into(),
                },
                (),
                (),
                (),
            ),
        )
        .await
        .unwrap();
    assert_eq!(file, "file:a/b c.txt");
    let Json(got) = client
        .call(
            HookGet,
            Request::new(HookId { id: "x y".into() }, (), (), ()),
        )
        .await
        .unwrap();
    assert_eq!(got, "get:x y");
    let Json(got) = client.call(HookStatic, Request::default()).await.unwrap();
    assert_eq!(got, "static");
    let Text(got) = client
        .call(
            HookPost,
            Request::new(HookId { id: "7".into() }, (), (), Text("hi".into())),
        )
        .await
        .unwrap();
    assert_eq!(got, "raw:7:hi");
}

#[tokio::test]
async fn security() {
    let server = EffectServer::start();
    let with = |name: &'static str, value: &'static str| {
        server.client().with_header(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    };

    let Json(user) = with("authorization", "Bearer good-token")
        .call(Bearer, Request::default())
        .await
        .unwrap();
    assert_eq!(user, alice());
    let error = server
        .client()
        .call(Bearer, Request::default())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ClientError::Failure(Unauthorized)),
        "{error:?}"
    );
    let Json(user) = with("authorization", "Basic YWxpY2U6c2VjcmV0")
        .call(Basic, Request::default())
        .await
        .unwrap();
    assert_eq!(user, alice());
    let Json(user) = with("x-api-key", "good-key")
        .call(Key, Request::default())
        .await
        .unwrap();
    assert_eq!(user, alice());
    let Json(user) = with("cookie", "session=good-key")
        .call(Key, Request::default())
        .await
        .unwrap();
    assert_eq!(user, alice());
    let error = with("x-block", "me")
        .call(Both, Request::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Failure(BothError::Blocked(Blocked { by })) if by == "me"),
        "{error:?}"
    );
    let error = server
        .client()
        .call(SecureItem, Request::new(UserId { id: 2 }, (), (), ()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ClientError::Failure(ItemError::Unauthorized(_))),
        "{error:?}"
    );
    let authorized = with("authorization", "Bearer good-token");
    let Json(user) = authorized
        .call(SecureItem, Request::new(UserId { id: 2 }, (), (), ()))
        .await
        .unwrap();
    assert_eq!(user, bob());
}
