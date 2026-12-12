//! Runs the TypeScript `ProcessOrder` and `ShipOrder` workflows on `rsfx::workflow`, and serves
//! `WorkflowProxy`'s `OrderRpcs` for them, for orders.test.ts. Its Effect twin is there too.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use rsfx::http::http::Method;
use rsfx::http::{HttpRouter, HttpServer};
use rsfx::import;
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::sql_sqlite::SqliteClientConfig;
use rsfx::workflow::WorkflowEngine;

import!({ CarrierDown, OrderRpcs, PaymentDeclined, ProcessOrder, ShipOrder } from "@acme/contracts");

async fn engine() -> WorkflowEngine {
    let sql = rsfx::sql_sqlite::sqlite_client::make(SqliteClientConfig {
        filename: ":memory:".into(),
        ..Default::default()
    })
    .await
    .expect("an in-memory database");
    let engine = WorkflowEngine::make(sql)
        .await
        .expect("the workflow tables");
    engine
        .register(
            |order: &ProcessOrder| order.order_id.clone(),
            |order: ProcessOrder, workflow| async move {
                workflow
                    .activity("charge", async {
                        match order.amount > 0 {
                            true => Ok(format!("paid {}", order.order_id)),
                            false => Err(PaymentDeclined {
                                reason: "nothing to charge".into(),
                            }),
                        }
                    })
                    .await
            },
        )
        .await;
    let shipped_once = Arc::new(Mutex::new(HashSet::new()));
    engine
        .register(
            |order: &ShipOrder| order.order_id.clone(),
            move |order: ShipOrder, workflow| {
                let shipped_once = Arc::clone(&shipped_once);
                async move {
                    workflow
                        .activity("ship", async {
                            let first = shipped_once.lock().unwrap().insert(order.order_id.clone());
                            match first {
                                true => Err(CarrierDown {}),
                                false => Ok(format!("shipped {}", order.order_id)),
                            }
                        })
                        .await
                }
            },
        )
        .await;
    engine
}

/// `WorkflowProxyServer.layerRpcHandlers`: each workflow's RPC executes it, its `Discard` starts
/// it and answers the execution id, and its `Resume` resumes it.
fn server(engine: WorkflowEngine) -> RpcServer {
    use order_rpcs::*;
    RpcServer::builder::<OrderRpcs>()
        .handle({
            let engine = engine.clone();
            move |ProcessOrder(order), _| {
                let engine = engine.clone();
                async move { Ok(engine.execute(order).await?) }
            }
        })
        .handle({
            let engine = engine.clone();
            move |ProcessOrderDiscard(order), _| {
                let engine = engine.clone();
                async move { Ok(engine.execute_discard(order).await) }
            }
        })
        .handle({
            let engine = engine.clone();
            move |ProcessOrderResume { execution_id }, _| {
                let engine = engine.clone();
                async move {
                    engine.resume(&execution_id).await;
                    Ok(())
                }
            }
        })
        .handle({
            let engine = engine.clone();
            move |ShipOrder(order), _| {
                let engine = engine.clone();
                async move { Ok(engine.execute(order).await?) }
            }
        })
        .handle({
            let engine = engine.clone();
            move |ShipOrderDiscard(order), _| {
                let engine = engine.clone();
                async move { Ok(engine.execute_discard(order).await) }
            }
        })
        .handle(move |ShipOrderResume { execution_id }, _| {
            let engine = engine.clone();
            async move {
                engine.resume(&execution_id).await;
                Ok(())
            }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let server = server(engine().await);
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
