//! @title Running it in Rust
//!
//! Register the body with the engine, then serve `WorkflowProxy`'s RPCs from it, as
//! `WorkflowProxyServer.layerRpcHandlers` does. Registering also replays every run a crash left
//! unfinished.
use rsfx::import;
use rsfx::rpc::RpcServer;
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClientConfig};
use rsfx::workflow::{WorkflowEngine, workflow_proxy};

import!({ OrderRpcs, PaymentDeclined, ProcessOrder } from "@acme/contracts/orders");

async fn engine() -> WorkflowEngine {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: "workflows.db".into(),
        ..Default::default()
    })
    .await
    .expect("the database opens");
    let engine = WorkflowEngine::make(sql).await.expect("its tables exist");
    engine
        .register(
            // The TypeScript `idempotencyKey`, so both sides name the same execution.
            |order: &ProcessOrder| order.order_id.clone(),
            |order: ProcessOrder, workflow| async move {
                let key = workflow.idempotency_key("charge");
                // Stored once it finishes: a replay returns it without charging again.
                let receipt = workflow
                    .activity("charge", async move {
                        match order.amount > 0 {
                            true => Ok(charge(&key, order.amount).await),
                            false => Err(PaymentDeclined {
                                reason: "nothing to charge".into(),
                            }),
                        }
                    })
                    .await?;
                workflow
                    .activity("email", async move {
                        // Send the receipt.
                        Ok::<_, PaymentDeclined>(())
                    })
                    .await?;
                Ok(receipt)
            },
        )
        .await;
    engine
}

/// A payment service that drops a second charge with the same key.
async fn charge(key: &str, amount: i64) -> String {
    format!("{key}: {amount}")
}

fn server(engine: &WorkflowEngine) -> RpcServer {
    RpcServer::builder::<OrderRpcs>()
        // `ProcessOrder`, `ProcessOrderDiscard` and `ProcessOrderResume`.
        .workflow(engine, workflow_proxy!(order_rpcs::ProcessOrder))
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() {
    let _server = server(&engine().await);
}
