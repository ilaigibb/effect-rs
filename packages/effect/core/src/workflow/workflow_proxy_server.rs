//! Effect's `WorkflowProxyServer`: serves the RPCs `WorkflowProxy.toRpcGroup` makes of a workflow.

use std::future::Future;
use std::sync::Arc;

use super::{Workflow, WorkflowEngine};
use crate::rpc::{Failure, Member, Rpc, RpcGroup, RpcServerBuilder, Unary};

/// The three RPCs `WorkflowProxy` makes of the workflow `W`: `X` runs it, `D` (`XDiscard`) starts
/// it, and `R` (`XResume`) resumes it. [`workflow_proxy!`](crate::workflow::workflow_proxy) writes
/// one, with what takes each RPC's payload out.
pub struct WorkflowProxy<W, X, D, R> {
    pub execute: fn(X) -> W,
    pub discard: fn(D) -> W,
    pub resume: fn(R) -> String,
}

/// Runs before a new execution of `W` starts, for an RPC that fails with `E`: it can refuse the
/// call with one of the RPC's errors, or get ready for the run. A call whose execution has started
/// joins it without asking, and a resume never asks.
///
/// Implement it for every `E` that holds your refusals: a workflow's RPC and its `Discard` have
/// different errors, and one whose contract lacks a refusal then fails to compile.
///
/// ```
/// # extern crate rsfx_core as rsfx;
/// # use rsfx::{rpc::Failure, workflow::BeforeStart};
/// # struct ShopClosed;
/// # struct OpeningHours { open: bool }
/// impl<W: Sync, E: From<ShopClosed>> BeforeStart<W, E> for OpeningHours {
///     async fn before_start(&self, _order: &W) -> Result<(), Failure<E>> {
///         match self.open {
///             true => Ok(()),
///             false => Err(Failure::Fail(ShopClosed.into())),
///         }
///     }
/// }
/// ```
pub trait BeforeStart<W, E>: Send + Sync + 'static {
    fn before_start(&self, payload: &W) -> impl Future<Output = Result<(), Failure<E>>> + Send;
}

/// Every execution may start.
impl<W: Sync, E> BeforeStart<W, E> for () {
    async fn before_start(&self, _: &W) -> Result<(), Failure<E>> {
        Ok(())
    }
}

impl<G: RpcGroup> RpcServerBuilder<G> {
    /// Handles the three RPCs `WorkflowProxy` makes of a workflow by running it on `engine`, as
    /// `WorkflowProxyServer.layerRpcHandlers`.
    ///
    /// ```ignore
    /// RpcServer::builder::<OrderRpcs>()
    ///     .workflow(&engine, workflow_proxy!(order_rpcs::ProcessOrder))
    ///     .build()
    /// ```
    pub fn workflow<W, X, D, R>(
        self,
        engine: &WorkflowEngine,
        proxy: WorkflowProxy<W, X, D, R>,
    ) -> Self
    where
        W: Workflow,
        X: Rpc<Kind = Unary, Success = W::Success, Error: From<W::Error>> + Member<G>,
        D: Rpc<Kind = Unary, Success = String> + Member<G>,
        R: Rpc<Kind = Unary, Success = ()> + Member<G>,
    {
        self.workflow_with(engine, proxy, ())
    }

    /// [`workflow`](Self::workflow), with a check before each new execution starts. Effect has no
    /// counterpart: its middleware knows neither the workflow nor whether the call joins a run.
    pub fn workflow_with<W, X, D, R, B>(
        self,
        engine: &WorkflowEngine,
        proxy: WorkflowProxy<W, X, D, R>,
        before: B,
    ) -> Self
    where
        W: Workflow,
        X: Rpc<Kind = Unary, Success = W::Success, Error: From<W::Error>> + Member<G>,
        D: Rpc<Kind = Unary, Success = String> + Member<G>,
        R: Rpc<Kind = Unary, Success = ()> + Member<G>,
        B: BeforeStart<W, X::Error> + BeforeStart<W, D::Error>,
    {
        let before = Arc::new(before);
        let WorkflowProxy {
            execute,
            discard,
            resume,
        } = proxy;
        self.handle({
            let (engine, before) = (engine.clone(), Arc::clone(&before));
            move |rpc: X, _| {
                let (engine, before) = (engine.clone(), Arc::clone(&before));
                async move {
                    let payload = execute(rpc);
                    ask::<W, X::Error, B>(&engine, &before, &payload).await?;
                    let done = engine.execute(payload).await;
                    done.map_err(|error| Failure::Fail(error.into()))
                }
            }
        })
        .handle({
            let engine = engine.clone();
            move |rpc: D, _| {
                let (engine, before) = (engine.clone(), Arc::clone(&before));
                async move {
                    let payload = discard(rpc);
                    ask::<W, D::Error, B>(&engine, &before, &payload).await?;
                    Ok(engine.execute_discard(payload).await)
                }
            }
        })
        .handle({
            let engine = engine.clone();
            move |rpc: R, _| {
                let engine = engine.clone();
                async move {
                    let execution_id = resume(rpc);
                    // One table holds every workflow's executions. Effect's durable engines look
                    // one up by its workflow too, so another's id resumes nothing there either.
                    if engine.has_execution::<W>(&execution_id).await {
                        engine.resume(&execution_id).await;
                    }
                    Ok(())
                }
            }
        })
    }
}

async fn ask<W: Workflow, E, B: BeforeStart<W, E>>(
    engine: &WorkflowEngine,
    before: &B,
    payload: &W,
) -> Result<(), Failure<E>> {
    let execution_id = engine.execution_id(payload);
    if engine.has_execution::<W>(&execution_id).await {
        return Ok(());
    }
    let asked = before.before_start(payload).await;
    // The same call sent twice at once: the other one may have started the run in the meantime,
    // and what that run did may be why this one is refused.
    if asked.is_err() && engine.has_execution::<W>(&execution_id).await {
        return Ok(());
    }
    asked
}
