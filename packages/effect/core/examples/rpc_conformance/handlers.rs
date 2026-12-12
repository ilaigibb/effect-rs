//! The Rust twin of conformance/rpc/handlers.ts.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use futures_util::stream::{self, StreamExt};
use rsfx::http::http::Request;
use rsfx::http::{Body, HttpClient};
use rsfx::rpc::{
    Failure, RpcClient, RpcContext, RpcMiddleware, RpcSerialization, RpcServer, RpcServerOptions,
};
use rsfx::schema::DateTimeUtc;
use tokio::sync::{Notify, mpsc};

use super::contract::*;

/// A latch per key: `Wait` blocks until `Release` opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    notify: Notify,
}

static GATES: LazyLock<Mutex<HashMap<String, Arc<Gate>>>> = LazyLock::new(Default::default);
type Topic = (
    mpsc::UnboundedSender<String>,
    Option<mpsc::UnboundedReceiver<String>>,
);
static TOPICS: LazyLock<Mutex<HashMap<String, Topic>>> = LazyLock::new(Default::default);

fn topic<T>(key: &str, f: impl FnOnce(&mut Topic) -> T) -> T {
    let mut topics = TOPICS.lock().unwrap();
    f(topics.entry(key.to_owned()).or_insert_with(|| {
        let (sender, receiver) = mpsc::unbounded_channel();
        (sender, Some(receiver))
    }))
}

static LOGS: LazyLock<Mutex<HashMap<String, Vec<String>>>> = LazyLock::new(Default::default);

fn gate(key: &str) -> Arc<Gate> {
    Arc::clone(GATES.lock().unwrap().entry(key.to_owned()).or_default())
}

async fn wait(key: &str) {
    let gate = gate(key);
    loop {
        let notified = gate.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if *gate.open.lock().unwrap() {
            return;
        }
        notified.await;
    }
}

fn release(key: &str) {
    let gate = gate(key);
    *gate.open.lock().unwrap() = true;
    gate.notify.notify_waiters();
}

fn record(key: &str, entry: &str) {
    LOGS.lock()
        .unwrap()
        .entry(key.to_owned())
        .or_default()
        .push(entry.to_owned());
}

struct CurrentUser(String);

struct Auth;

impl RpcMiddleware for Auth {
    type Error = Unauthorized;

    async fn call(&self, context: &mut RpcContext) -> Result<(), Unauthorized> {
        let name = context
            .headers()
            .get("x-user")
            .ok_or(Unauthorized {})?
            .to_owned();
        context.provide(CurrentUser(name));
        Ok(())
    }
}

/// Records `entry` when dropped: a stream's synchronous cleanup.
struct RecordOnDrop(String, &'static str);

impl Drop for RecordOnDrop {
    fn drop(&mut self) {
        record(&self.0, self.1);
    }
}

async fn never<T>() -> T {
    std::future::pending().await
}

pub fn server(options: RpcServerOptions) -> RpcServer {
    RpcServer::builder::<Conformance>()
        .handle(|Echo { message }, _| async move { Ok(EchoReply { message }) })
        .handle(|Add { a, b }, _| async move { Ok(a + b) })
        .handle(|Void, _| async { Ok(()) })
        .handle(|Fail { message }, _| async move { Err(TestError { message }.into()) })
        .handle(|Die, _| async { Err(Failure::die("boom")) })
        .handle(|Crash, _| async {
            if true {
                panic!("secret crash detail");
            }
            Ok(())
        })
        .handle_stream(|StreamCount { count }, _| stream::iter((0..count).map(Ok)))
        // One chunk per value: yield between them so each is its own pull.
        .handle_stream(|StreamEach { count }, _| {
            stream::iter(0..count).then(|value| async move {
                tokio::task::yield_now().await;
                Ok(value)
            })
        })
        .handle_stream(|StreamFail { count }, _| {
            stream::iter((0..count).map(Ok)).chain(stream::once(async {
                Err(TestError {
                    message: "stream failed".into(),
                }
                .into())
            }))
        })
        .handle_stream(|StreamEmpty, _| stream::empty())
        .handle_stream(|StreamNever { key }, _| {
            let guard = RecordOnDrop(key.clone(), "finalized");
            stream::iter([Ok(0)]).chain(stream::once(async move {
                let _guard = guard;
                record(&key, "started");
                release(&format!("{key}:started"));
                never().await
            }))
        })
        .handle(|SlowEnsuring { key }, _| {
            let finalizer_key = key.clone();
            rsfx::ensuring(
                async move {
                    release(&format!("{key}:started"));
                    never().await
                },
                async move {
                    wait(&format!("{finalizer_key}:release")).await;
                    record(&finalizer_key, "finalized");
                },
            )
        })
        .handle(|SlowScoped { key }, context| async move {
            let finalizer_key = key.clone();
            context.scope().add_finalizer(async move {
                wait(&format!("{finalizer_key}:release")).await;
                record(&finalizer_key, "finalized");
            });
            release(&format!("{key}:started"));
            never().await
        })
        .handle(|Uninterruptible { key }, _| async move {
            rsfx::uninterruptible(async {
                release(&format!("{key}:started"));
                wait(&format!("{key}:release")).await;
                record(&key, "completed");
            })
            .await;
            Ok("done".to_owned())
        })
        .handle(|Stamp, _| async move {
            Ok(Stamped {
                at: DateTimeUtc::from_timestamp_millis(1_796_983_200_000).unwrap(),
            })
        })
        .handle(|Wait { key }, _| async move {
            wait(&key).await;
            Ok(key)
        })
        .handle(|Release { key }, _| async move {
            release(&key);
            Ok(())
        })
        .handle(|Record { key }, _| async move {
            record(&key, "recorded");
            Ok(())
        })
        .handle(|GetLog { key }, _| async move {
            Ok(LOGS.lock().unwrap().get(&key).cloned().unwrap_or_default())
        })
        .handle(|Headers, context| async move {
            Ok(context
                .headers()
                .iter()
                .filter(|(name, _)| name.starts_with("x-"))
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect())
        })
        .handle(|Span, context| async move {
            let span = context
                .span()
                .expect("the conformance server traces requests");
            Ok(SpanInfo {
                trace_id: span.trace_id.clone(),
                parent_span_id: span.parent_span_id.clone(),
                sampled: span.sampled,
            })
        })
        .handle(|Propagate { rpc, api }, _| async move {
            let handler = rsfx::tracer::current_span().map(|span| span.trace_id);
            let client = RpcClient::<Conformance>::websocket(
                &format!("ws://{rpc}/rpc"),
                RpcSerialization::Ndjson,
            )
            .await
            .expect("the downstream RPC server is up");
            let downstream = client.call(Span).await.expect("downstream Span succeeds");
            let request = Request::get(api)
                .body(Body::empty())
                .expect("valid request");
            let response = HttpClient::new()
                .execute(request)
                .await
                .expect("downstream API answers");
            let status = response.status();
            let body = response
                .into_body()
                .bytes()
                .await
                .expect("downstream API body");
            assert!(status.is_success(), "downstream API answered {status}");
            let body: serde_json::Value = serde_json::from_slice(&body).expect("JSON body");
            Ok(TraceReport {
                handler: handler.unwrap_or_default(),
                rpc: downstream.trace_id,
                api: body["traceId"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .handle(|WhoAmI, context| async move {
            Ok(context
                .get::<CurrentUser>()
                .expect("provided by Auth")
                .0
                .clone())
        })
        .handle(|GetConfig {}, _| async { Ok(()) })
        .handle_stream(|Subscribe { key }, _| {
            let receiver = topic(&key, |topic| topic.1.take()).expect("one subscriber per topic");
            let guard = RecordOnDrop(key, "unsubscribed");
            let live = stream::unfold((receiver, guard), |(mut receiver, guard)| async move {
                let value = receiver.recv().await?;
                Some((Ok(value), (receiver, guard)))
            });
            stream::iter([Ok("snapshot".to_owned())]).chain(live)
        })
        .handle(|Publish { key, value }, _| async move {
            let _ = topic(&key, |topic| topic.0.send(value));
            Ok(())
        })
        .middleware_for::<WhoAmI>(Auth)
        .options(options)
        .build()
        .expect("every conformance RPC has a handler")
}
