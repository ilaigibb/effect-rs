# Durable workflows with rsfx::workflow

`rsfx::workflow` is `effect/workflow`'s engine in Rust. Write the workflow once,
with `Workflow.make` in TypeScript, and import it. Rust runs its body and
activities, and keeps every result in SQLite, so a run that a crash or a restart
stops continues where it was the next time the program registers the workflow.
Read Effect's `LLMS.md` on workflows first: the model is the same.

- A run replays the body from the start. An activity that already finished
  returns its stored result instead of running again. One that a crash cut
  short runs again, so give outside services `workflow.idempotency_key(name)`.
- `activity_retry(name, policy, |attempt| ..)` is `Activity.retry`: a `Schedule`
  or `schedule::Options` says when to go again. Attempts and waits are stored, so
  a restart continues with the attempt it was at. Prefer it to `rsfx::retry`
  inside an activity, which starts over.
- `Workflow.SuspendOnFailure` suspends a failed run instead of failing it, and
  `resume` runs the failed step again.
- `with_compensation` undoes a step when the workflow fails, last step first.
  As in Effect, a crash while compensations run runs them all again, so make
  them idempotent.
- `sleep` waits on a durable clock past a restart, and `await_deferred` waits
  until something calls `deferred_done`.
- `interrupt` stops a run at its next activity and runs its compensations.
  `interrupt_unsafe` also ends the activity in progress, without storing it,
  so that step has no compensation: register a compensation before the step
  that makes what it undoes.
- A compensation that panics (`rsfx::die`) is part of the failure, as in
  Effect. rsfx adds `WorkflowAnnotations.SuspendOnCompensationFailure` (from
  `@rsfx/effect`), an annotation with no Effect counterpart: with it, the run
  waits as failed instead, and a resume or another interrupt runs the
  compensations again.
- `runs()` is a `SubscriptionRef` of every live run: running or suspended, and
  the activities it is in.

Turn on the `workflow` feature, which brings `sql-sqlite`:

```toml
[dependencies]
rsfx = { version = "0.1", features = ["workflow"] }
```

`idempotencyKey` is a TypeScript function, so it cannot cross: pass the same
one to `register`. A different key makes a different execution id, and a
TypeScript caller then reaches another execution. Export a workflow's error as
a schema of its own, such as a `Schema.TaggedError`, so the workflow and its
`WorkflowProxy` RPCs return the same Rust type. A workflow given an exported
schema as its payload cannot be imported: Rust names the payload after the
workflow, so give `Workflow.make` the payload's fields.

Not built yet: child workflows.

## A workflow contract

The workflow and the RPC group `WorkflowProxy` makes of it, written once in TypeScript. A
TypeScript app calls the group whether Effect's engine or Rust's runs the workflow.

```ts
import { Schema } from "effect";
import { Workflow, WorkflowProxy } from "effect/workflow";

export class PaymentDeclined extends Schema.TaggedError<PaymentDeclined>()("PaymentDeclined", {
  reason: Schema.String,
}) {}

export const ProcessOrder = Workflow.make("ProcessOrder", {
  payload: { orderId: Schema.String, amount: Schema.Int },
  success: Schema.String,
  error: PaymentDeclined,
  idempotencyKey: ({ orderId }) => orderId,
});

// `ProcessOrder`, `ProcessOrderDiscard` and `ProcessOrderResume`.
export const OrderRpcs = WorkflowProxy.toRpcGroup([ProcessOrder]);
```

## Running it in Rust

Register the body with the engine, then serve `WorkflowProxy`'s RPCs from it, as
`WorkflowProxyServer.layerRpcHandlers` does. Registering also replays every run a crash left
unfinished.

```rust
use rsfx::import;
use rsfx::rpc::RpcServer;
use rsfx::sql_sqlite::sqlite_client::{self, SqliteClientConfig};
use rsfx::workflow::WorkflowEngine;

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

fn server(engine: WorkflowEngine) -> RpcServer {
    use order_rpcs::*;
    let (discard, resume) = (engine.clone(), engine.clone());
    RpcServer::builder::<OrderRpcs>()
        .handle(move |ProcessOrder(order), _| {
            let engine = engine.clone();
            async move { Ok(engine.execute(order).await?) }
        })
        .handle(move |ProcessOrderDiscard(order), _| {
            let engine = discard.clone();
            async move { Ok(engine.execute_discard(order).await) }
        })
        .handle(move |ProcessOrderResume { execution_id }, _| {
            let engine = resume.clone();
            async move {
                engine.resume(&execution_id).await;
                Ok(())
            }
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() {
    let _server = server(engine().await);
}
```
