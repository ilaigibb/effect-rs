//! The Rust server for the conformance HttpApi: the twin of `conformance/http-api/server.ts`.
//! Listens on an ephemeral port and prints `{"port":N}` as its first stdout line.

extern crate rsfx_core as rsfx;

mod api;

use std::pin::Pin;
use std::task::{Context, Poll};

use api::*;
use rsfx::http_api::http_api_error::{
    BadRequest, Conflict, Forbidden, NotFound, ServiceUnavailable, Unauthorized,
    UnauthorizedNoContent,
};
use rsfx::http_api::{
    Binary, Body, ByteStream, Credential, Empty, Form, HttpApiBuilder, HttpServer, Json, Ndjson,
    Sse, Text,
};

fn alice() -> User {
    User {
        id: 1,
        name: "Alice".into(),
        email: Some("alice@example.com".into()),
    }
}

fn users() -> Vec<User> {
    vec![
        alice(),
        User {
            id: 2,
            name: "Bob".into(),
            email: None,
        },
    ]
}

fn find_user(id: i64) -> Result<User, UserNotFound> {
    users()
        .into_iter()
        .find(|user| user.id == id)
        .ok_or(UserNotFound { id })
}

fn require_token(
    credential: Option<&Credential>,
    expected: &str,
) -> Result<CurrentUser, Unauthorized> {
    match credential {
        Some(credential) if credential.token() == expected => Ok(CurrentUser(alice())),
        _ => Err(Unauthorized),
    }
}

/// `Stream.range(1, count)` without a streams crate.
struct Range(i64, i64);

impl futures_core::Stream for Range {
    type Item = Item;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Item>> {
        if self.0 > self.1 {
            return Poll::Ready(None);
        }
        self.0 += 1;
        Poll::Ready(Some(Item { n: self.0 - 1 }))
    }
}

fn current_user(parts: &http::request::Parts) -> User {
    parts
        .extensions
        .get::<CurrentUser>()
        .expect("an auth middleware provides CurrentUser")
        .0
        .clone()
}

/// Buffered payloads past this answer 413, as `MaxBodySize` in the Effect twin sets.
const MAX_BODY_SIZE: u64 = 1024;

pub fn app() -> rsfx::http_api::HttpApp {
    HttpApiBuilder::new(api())
        .max_body_size(MAX_BODY_SIZE)
        .handle(
            GetUser,
            |req| async move { find_user(req.params.id).map(Json) },
        )
        .handle(ListUsers, |req| async move {
            let query = req.query;
            let mut result: Vec<User> = users()
                .into_iter()
                .filter(|u| {
                    query
                        .search
                        .as_ref()
                        .is_none_or(|s| u.name.contains(s.as_str()))
                })
                .collect();
            for tag in query.tag.unwrap_or_default() {
                result.push(User {
                    id: -1,
                    name: format!("tag:{tag}"),
                    email: None,
                });
            }
            if let Some(cursor) = query.cursor {
                result.push(User {
                    id: 0,
                    name: format!("cursor:{cursor}"),
                    email: None,
                });
            }
            if let Some(limit) = query.limit {
                result.truncate(limit.max(0) as usize);
            }
            Ok(Json(result))
        })
        .handle(CreateUserEndpoint, |req| async move {
            let Json(payload) = req.payload;
            match payload.email {
                Some(email) if email == "taken@example.com" => Err(EmailTaken { email }),
                email => Ok(Json(User {
                    id: 3,
                    name: payload.name,
                    email,
                })),
            }
        })
        .handle(RenameUser, |req| async move {
            if req.params.id == 2 {
                return Err(RenameError::Forbidden(Forbidden));
            }
            let user = find_user(req.params.id).map_err(RenameError::NotFound)?;
            Ok(Json(User {
                name: format!("{}#{}", req.payload.0.name, req.headers.request_id),
                ..user
            }))
        })
        .handle(RemoveUser, |req| async move {
            find_user(req.params.id).map(|_| ())
        })
        .handle(NoStatus, |_| async {
            Err(NoStatusError {
                reason: "nope".into(),
            })
        })
        .handle(Defect, |_| async { panic!("boom") })
        .handle(Builtin, |req| async move {
            Err(match req.params.kind.as_str() {
                "bad" => BuiltinError::BadRequest(BadRequest),
                "notfound" => BuiltinError::NotFound(NotFound),
                "conflict" => BuiltinError::Conflict(Conflict),
                "unavailable" => BuiltinError::ServiceUnavailable(ServiceUnavailable),
                "unauthorized" => BuiltinError::Unauthorized(UnauthorizedNoContent),
                _ => return Ok(()),
            })
        })
        .handle(EchoText, |req| async move {
            Ok(Text(format!("echo:{}", req.payload.0)))
        })
        .handle(EchoBytes, |req| async move {
            let mut bytes = req.payload.0.to_vec();
            bytes.reverse();
            Ok(Binary(bytes.into()))
        })
        .handle(
            EchoStream,
            |req| async move { Ok(ByteStream(req.payload.0)) },
        )
        // Answers even when the body fails: past `maxBytes` the server answers 413 instead.
        .handle(StreamSize, |req| async move {
            let size = req.payload.0.bytes().await.map_or(0, |bytes| bytes.len());
            Ok(Text(size.to_string()))
        })
        .handle(EchoForm, |req| async move { Ok(Json(req.payload.0)) })
        .handle(Multi, |req| async move { Ok(Json(req.payload)) })
        .handle(SearchEndpoint, |req| async move {
            let Form(search) = req.payload;
            Ok(Json(search))
        })
        .handle(StatusEndpoint, |req| async move {
            Ok(match req.params.which.as_str() {
                "item" => StatusSuccess::Item(Item { n: 1 }),
                "form" => StatusSuccess::Form(FormData {
                    a: "x".into(),
                    b: None,
                }),
                _ => StatusSuccess::Created,
            })
        })
        .handle(AcceptedEndpoint, |_| async { Ok(Empty) })
        .handle(NumbersEndpoint, |req| async move {
            Ok(Json(Sum {
                sum: req.params.a + req.params.b as f64,
                flag: req.query.flag.unwrap_or(false),
            }))
        })
        .handle(NdjsonEndpoint, |req| async move {
            Ok(Ndjson::new(Range(1, req.query.count)))
        })
        .handle(SseEndpoint, |req| async move {
            Ok(Sse::new(Range(1, req.query.count)))
        })
        .handle(Gated, |_| async { Ok(()) })
        .handle(Files, |req| async move {
            Ok(Text(format!("file:{}", req.params.rest)))
        })
        .handle_raw(HookPost, |req| async move {
            let body = req.body.bytes().await.unwrap_or_default();
            let text = format!("raw:{}:{}", req.params.id, String::from_utf8_lossy(&body));
            let mut response = http::Response::new(Body::from(text));
            response
                .headers_mut()
                .insert("content-type", http::HeaderValue::from_static("text/plain"));
            Ok(response)
        })
        .handle(HookGet, |req| async move {
            Ok(Json(format!("get:{}", req.params.id)))
        })
        .handle(HookStatic, |_| async { Ok(Json("static".to_owned())) })
        .handle(SseFail, |_| async {
            let items: Vec<Result<Item, Blocked>> = vec![
                Ok(Item { n: 1 }),
                Err(Blocked {
                    by: "stream".into(),
                }),
            ];
            Ok(Sse::try_new(IterStream(items.into_iter())))
        })
        .handle(
            Bearer,
            |req| async move { Ok(Json(current_user(&req.parts))) },
        )
        .handle(Key, |req| async move { Ok(Json(current_user(&req.parts))) })
        .handle(
            Basic,
            |req| async move { Ok(Json(current_user(&req.parts))) },
        )
        .handle(
            Both,
            |req| async move { Ok(Json(current_user(&req.parts))) },
        )
        .handle(SecureItem, |req| async move {
            find_user(req.params.id)
                .map(Json)
                .map_err(ItemError::NotFound)
        })
        .handle(Health, |_| async { Ok(()) })
        .middleware(BearerAuth, |req| async move {
            require_token(req.credential(), "good-token")
        })
        .middleware(KeyAuth, |req| async move {
            require_token(req.credential(), "good-key")
        })
        .middleware(BasicAuth, |req| async move {
            match req.credential() {
                Some(Credential::Basic { username, password })
                    if username == "alice" && password.value() == "secret" =>
                {
                    Ok(CurrentUser(alice()))
                }
                _ => Err(Unauthorized),
            }
        })
        .middleware(Gate, |req| async move {
            match req.headers.get("x-block") {
                Some(by) => Err(Blocked {
                    by: String::from_utf8_lossy(by.as_bytes()).into_owned(),
                }),
                None => Ok(()),
            }
        })
        .build()
        .expect("the conformance API is complete")
}

struct IterStream<I>(I);

impl<I: Iterator + Unpin> futures_core::Stream for IterStream<I> {
    type Item = I::Item;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<I::Item>> {
        Poll::Ready(self.0.next())
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = HttpServer::bind("127.0.0.1:0").await?;
    println!("{{\"port\":{}}}", server.local_addr()?.port());
    server.serve(app()).await
}
