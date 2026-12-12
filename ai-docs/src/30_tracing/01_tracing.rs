//! @title One trace across both languages
//!
//! A Rust gateway in front of a TypeScript todo service. The Effect caller's trace runs through
//! the Rust handler and on into the TypeScript server, with no code to carry it.
use futures_util::StreamExt;
use rsfx::import;
use rsfx::rpc::{
    Failure, Member, Rpc, RpcClient, RpcContext, RpcError, RpcSerialization, RpcServer, Unary,
};
use tracing::Instrument;

import!({ TodoRpcs } from "@acme/contracts/todos");

use todo_rpcs::*;

/// Forwards one call upstream. An upstream failure that is not the RPC's typed error is a
/// defect, as it would be in an Effect handler that let it through.
async fn forward<R>(
    upstream: &RpcClient<TodoRpcs>,
    payload: R,
) -> Result<R::Success, Failure<R::Error>>
where
    // A call fails with the group's `Failure`. `TodoRpcs` has no middleware, so that is the
    // RPC's own `Error`, which the handler returns.
    R: Rpc<Kind = Unary> + Member<TodoRpcs, Failure = <R as Rpc>::Error>,
    R::Error: std::fmt::Debug,
{
    match upstream.call(payload).await {
        Ok(success) => Ok(success),
        Err(RpcError::Failure(error)) => Err(error.into()),
        // The upstream's defect stays one; a call that never got an answer becomes one.
        Err(RpcError::Defect(defect)) => Err(Failure::Die(defect)),
        Err(other) => Err(Failure::die(other.to_string())),
    }
}

fn gateway(upstream: RpcClient<TodoRpcs>) -> RpcServer {
    RpcServer::builder::<TodoRpcs>()
        .handle({
            let upstream = upstream.clone();
            move |payload: GetTodo, context: RpcContext| {
                let upstream = upstream.clone();
                // The call runs in a `tracing` span named `rpc.server`, which carries the Effect
                // caller's `trace_id` and `span_id`. `context.span()` reads the same ids.
                let trace_id = context.span().map(|span| span.trace_id.clone());
                async move {
                    tracing::info!(?trace_id, id = %payload.id, "forwarding GetTodo");
                    // Spans opened here nest under `rpc.server`. The upstream call's span is a
                    // child of the caller's, so one trace covers all three processes.
                    forward(&upstream, payload)
                        .instrument(tracing::info_span!("todos.upstream"))
                        .await
                }
            }
        })
        .handle({
            let upstream = upstream.clone();
            move |payload: AddTodo, _| {
                let upstream = upstream.clone();
                async move { forward(&upstream, payload).await }
            }
        })
        .handle({
            let upstream = upstream.clone();
            move |payload: CompleteTodo, _| {
                let upstream = upstream.clone();
                async move { forward(&upstream, payload).await }
            }
        })
        // A stream forwards as a stream: dropping it here interrupts it upstream.
        .handle_stream(move |payload: WatchTodos, _| {
            upstream
                .stream(payload)
                .map(|list| list.map_err(|error| Failure::die(error.to_string())))
        })
        .build()
        .expect("every RPC has a handler")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let upstream = RpcClient::websocket("ws://127.0.0.1:3000/rpc", RpcSerialization::Json).await?;
    // Serve it as "Serving an RPC group over a websocket" does. Export the spans with any
    // `tracing` subscriber, such as `tracing-opentelemetry`.
    let _gateway = gateway(upstream);
    Ok(())
}
