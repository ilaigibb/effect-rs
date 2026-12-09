//! Serves the TypeScript `TickerRpcs` with rsfx's `testing` feature, for testing.test.ts. Its
//! Effect twin is there too.

use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use futures_util::stream;
use rsfx::rpc::RpcSerialization;
use rsfx::rpc::RpcServer;
use rsfx::rpc::http::http::Method;
use rsfx::rpc::http::{HttpRouter, HttpServer};
use rsfx::{Fiber, Never, clock, import};
use tokio::sync::broadcast;

import!({ TickerRpcs } from "@acme/contracts");

use ticker_rpcs::*;

#[derive(Clone)]
struct Records {
    log: Arc<Mutex<Vec<String>>>,
    sent: broadcast::Sender<String>,
}

impl Records {
    fn record(&self, entry: String) {
        self.log.lock().unwrap().push(entry.clone());
        let _ = self.sent.send(entry);
    }
}

fn millis_now() -> f64 {
    clock::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0
}

fn server() -> RpcServer {
    let records = Records {
        log: Arc::default(),
        sent: broadcast::channel(64).0,
    };
    RpcServer::builder::<TickerRpcs>()
        .handle(|TickerDelay { millis }, _| async move {
            clock::sleep(Duration::from_secs_f64(millis / 1000.0)).await;
            Ok(TickerDelaySuccess(millis_now()))
        })
        .handle({
            let records = records.clone();
            move |_: TickerStart, _| {
                let records = records.clone();
                async move {
                    Fiber::<(), Never>::spawn(async move {
                        let mut count = 0;
                        loop {
                            clock::sleep(Duration::from_secs(1)).await;
                            count += 1;
                            records.record(format!("tick {count} at {}", millis_now()));
                        }
                    });
                    Ok(())
                }
            }
        })
        .handle({
            let records = records.clone();
            move |_: TickerLater, _| {
                let records = records.clone();
                async move {
                    // Real time on another thread, as a database call takes.
                    let _ = tokio::task::spawn_blocking(|| {
                        std::thread::sleep(Duration::from_millis(200))
                    })
                    .await;
                    records.record("later".into());
                    Ok(())
                }
            }
        })
        .handle({
            let records = records.clone();
            move |_: TickerLog, _| {
                let log = records.log.lock().unwrap().clone();
                async move { Ok(log) }
            }
        })
        .handle_stream(move |_: TickerRecords, _| {
            stream::unfold(records.sent.subscribe(), |mut received| async move {
                let entry = received.recv().await.ok()?;
                Some((Ok(entry), received))
            })
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server();
    let router = HttpRouter::new()
        .add(
            Method::GET,
            "/rpc",
            server.websocket_handler(RpcSerialization::Json),
        )
        .expect("a valid route");
    tokio::select! {
        served = HttpServer::bind("127.0.0.1:0").await?.serve(router) => served?,
        () = rsfx::shutdown_signal() => {}
    }
    server.shutdown().await;
    Ok(())
}
