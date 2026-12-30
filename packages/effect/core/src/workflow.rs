//! `effect/workflow`: durable workflows, run in Rust.
//!
//! A [`Workflow`] is its payload type, as an [`Rpc`](crate::rpc::Rpc) is, so a `Workflow.make`
//! contract imports like any other. [`WorkflowEngine`] runs it as Effect's durable engines do: it
//! stores each activity's result in SQLite, and a run that stops, whether it suspends, fails or the
//! process dies, replays from the start, where every activity that already finished returns its
//! stored result instead of running again.
//!
//! - [`WorkflowInstance::activity`] is `Activity.make`: a named step whose result is stored.
//! - [`WorkflowInstance::activity_retry`] is `Activity.retry`: attempts, and the waits between
//!   them, that survive a restart.
//! - [`WorkflowInstance::with_compensation`] is `Workflow.withCompensation`: undo work when the
//!   workflow fails.
//! - [`WorkflowInstance::sleep`] is `DurableClock.sleep`, and [`DurableDeferred`] is Effect's.
//! - [`SUSPEND_ON_FAILURE`] makes a failure suspend the run until [`WorkflowEngine::resume`].
//! - [`WorkflowEngine::interrupt`] is `Workflow.interrupt`: it stops the run and compensates.
//! - `RpcServerBuilder::workflow` is `WorkflowProxyServer.layerRpcHandlers`, with the `rpc` feature.

mod durable_deferred;
mod storage;
#[allow(clippy::module_inception)]
mod workflow;
mod workflow_engine;
#[cfg(feature = "rpc")]
mod workflow_proxy_server;

pub use durable_deferred::DurableDeferred;
#[cfg(feature = "rpc")]
pub use rsfx_macros::workflow_proxy;
pub use workflow::{
    CAPTURE_DEFECTS, SUSPEND_ON_COMPENSATION_FAILURE, SUSPEND_ON_FAILURE, Workflow, WorkflowResult,
    execution_id, hash_digest,
};
pub use workflow_engine::{
    PayloadError, RunStatus, WorkflowEngine, WorkflowEngineOptions, WorkflowInstance, WorkflowRun,
};
#[cfg(feature = "rpc")]
pub use workflow_proxy_server::{BeforeStart, WorkflowProxy};
