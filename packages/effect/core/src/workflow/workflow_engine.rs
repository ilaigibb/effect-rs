//! Effect's `WorkflowEngine` and `WorkflowInstance`, durable on SQLite the way Effect's
//! `CloudflareWorkflowEngine` is durable on a Durable Object's SQLite.
//!
//! A run replays the workflow from the start. An activity whose exit is stored returns it without
//! running; one that is not runs and stores its exit. A run ends complete, or suspended when it
//! waits on something that has not happened, and a wake (a deferred or clock completing, `resume`,
//! `interrupt`) replays it. `resume_pending` stays set while a replay is owed or running, so a
//! process that stops mid-run replays it when the workflow is registered again.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::marker::PhantomData;
use std::panic::AssertUnwindSafe;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;
use std::time::{Duration, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::Sqlite;
use tokio::sync::watch;

use super::durable_deferred::DurableDeferred;
use super::storage::{self, ClockRow, ExecutionRow, WakeMode};
use super::workflow::{
    self, CAPTURE_DEFECTS, SUSPEND_ON_COMPENSATION_FAILURE, SUSPEND_ON_FAILURE, Workflow,
    WorkflowResult,
};
use crate::schedule::Options;
use crate::sql::{SqlClient, SqlError};
use crate::{Cause, Defect, Exit, Fiber, Never, Reason, SubscriptionRef, clock, random};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Compensation = Box<dyn FnOnce(Cause<Value>) -> BoxFuture<()> + Send>;

/// The deferred `Workflow.interrupt` completes, as Effect names it.
const INTERRUPT_SIGNAL: &str = "Workflow/InterruptSignal";
const VOID_EXIT: &str = r#"{"_tag":"Success","value":null}"#;

/// How an engine runs workflows.
#[derive(Debug, Clone)]
pub struct WorkflowEngineOptions {
    /// `DurableClock.InMemoryThreshold`: a [`sleep`](WorkflowInstance::sleep) this long or shorter
    /// sleeps in memory as an activity, and a longer one is a durable clock that fires after a
    /// restart. Zero, as Effect's Cloudflare engine sets it, so every sleep is durable.
    pub in_memory_threshold: Duration,
}

impl Default for WorkflowEngineOptions {
    fn default() -> Self {
        Self {
            in_memory_threshold: Duration::ZERO,
        }
    }
}

/// An execution that has not completed, as the engine knows it: what a UI shows of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRun {
    /// The workflow's tag.
    pub workflow: &'static str,
    pub execution_id: String,
    pub status: RunStatus,
    /// The activities running now, by name, in the order they started.
    pub activities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunStatus {
    Running,
    /// Waiting for a wake. `failed` is a suspension by [`SUSPEND_ON_FAILURE`], which only
    /// [`WorkflowEngine::resume`] or [`WorkflowEngine::interrupt`] replays, and `cause` says why.
    Suspended {
        failed: bool,
        cause: Option<Cause<Never>>,
    },
}

/// Runs workflows durably, as Effect's `WorkflowEngine`. Cheap to clone: clones share one engine.
///
/// ```ignore
/// let engine = WorkflowEngine::make(sql).await?;
/// engine
///     .register(
///         |payload: &SendEmail| payload.id.clone(),
///         |payload: SendEmail, workflow| async move {
///             workflow.activity("Send", send(&payload.to)).await
///         },
///     )
///     .await;
/// engine.execute(SendEmail { id: "1".into(), to: "a@b.c".into() }).await
/// ```
#[derive(Clone)]
pub struct WorkflowEngine {
    inner: Arc<Inner>,
}

struct Inner {
    sql: SqlClient<Sqlite>,
    options: WorkflowEngineOptions,
    workflows: Mutex<HashMap<&'static str, Arc<Registration>>>,
    executions: Mutex<HashMap<String, Execution>>,
    /// Clocks with a timer armed, by execution id and name.
    clocks: Mutex<HashSet<(String, String)>>,
    /// Held while a wake, or the end of a run, changes the replay an execution is owed, first in
    /// storage and then in memory: a run that ended in between would clear the wake's. One lock
    /// for every execution, since SQLite has one writer anyway.
    owing: tokio::sync::Mutex<()>,
    runs: SubscriptionRef<BTreeMap<String, WorkflowRun>>,
}

struct Registration {
    tag: &'static str,
    suspend_on_failure: bool,
    capture_defects: bool,
    suspend_on_compensation_failure: bool,
    /// An `IdempotencyKey<W>`.
    idempotency_key: Box<dyn Any + Send + Sync>,
    run: Box<dyn Fn(Arc<InstanceState>, String) -> BoxFuture<Outcome> + Send + Sync>,
}

type IdempotencyKey<W> = Arc<dyn Fn(&W) -> String + Send + Sync>;

enum Outcome {
    Exit(Exit<Value, Value>),
    Suspended,
}

/// Why a run stopped without a result, so a replay runs it again.
enum Abort {
    Storage(SqlError),
    /// A defect, with `CaptureDefects: false`.
    Defect(Cause<Never>),
}

/// What the engine keeps in memory about one execution, for as long as it is in use.
struct Execution {
    /// A run is in progress. At most one runs at a time.
    inflight: bool,
    /// A wake that came while a run was in progress, replayed once it suspends.
    resume_requested: Option<WakeMode>,
    /// The last result saved, which `execute` waits on.
    result: watch::Sender<Option<String>>,
    /// Ends the run in progress, or the one claimed to start, for `interrupt_unsafe`.
    cut: Cut,
}

type Cut = Arc<watch::Sender<bool>>;

impl Execution {
    /// Marks a run in progress, with its own cut so a later run starts uncut.
    fn claim(&mut self) -> Cut {
        self.inflight = true;
        self.cut = Arc::new(watch::Sender::new(false));
        Arc::clone(&self.cut)
    }

    /// Storage has everything else about the execution, so an unused entry is as good as none.
    fn is_unused(&self) -> bool {
        !self.inflight && self.resume_requested.is_none() && self.result.receiver_count() == 0
    }
}

impl WorkflowEngine {
    /// An engine on `sql`, creating its tables if they are missing.
    pub async fn make(sql: SqlClient<Sqlite>) -> Result<Self, SqlError> {
        Self::make_with(sql, WorkflowEngineOptions::default()).await
    }

    pub async fn make_with(
        sql: SqlClient<Sqlite>,
        options: WorkflowEngineOptions,
    ) -> Result<Self, SqlError> {
        storage::ensure(&sql).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                sql,
                options,
                workflows: Mutex::default(),
                executions: Mutex::default(),
                clocks: Mutex::default(),
                owing: tokio::sync::Mutex::default(),
                runs: SubscriptionRef::new(BTreeMap::new()),
            }),
        })
    }

    /// Registers `W`'s implementation, as `Workflow.toLayer`, then replays its executions that a
    /// stopped process left running or owed a replay. `idempotency_key` is the contract's
    /// `idempotencyKey`, which cannot cross from TypeScript.
    pub async fn register<W, K, F, Fut>(&self, idempotency_key: K, execute: F)
    where
        W: Workflow,
        K: Fn(&W) -> String + Send + Sync + 'static,
        F: Fn(W, WorkflowInstance<W>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<W::Success, W::Error>> + Send + 'static,
    {
        let run = move |state: Arc<InstanceState>, payload: String| -> BoxFuture<Outcome> {
            let body = serde_json::from_str::<W>(&payload)
                .map(|payload| execute(payload, WorkflowInstance::new(Arc::clone(&state))));
            Box::pin(async move {
                let body = match body {
                    Ok(body) => body,
                    Err(error) => {
                        return Outcome::Exit(Exit::die(Defect::error(
                            "SchemaError",
                            error.to_string(),
                        )));
                    }
                };
                // Suspension first: a cut ends the run before the body takes another step.
                tokio::select! {
                    biased;
                    () = state.suspended() => Outcome::Suspended,
                    exit = catch_unwind(body) => Outcome::Exit(encode_exit::<W>(exit)),
                }
            })
        };
        let key: IdempotencyKey<W> = Arc::new(idempotency_key);
        let registration = Arc::new(Registration {
            tag: W::TAG,
            suspend_on_failure: workflow::annotation::<W>(SUSPEND_ON_FAILURE)
                == Some(Value::Bool(true)),
            capture_defects: workflow::annotation::<W>(CAPTURE_DEFECTS) != Some(Value::Bool(false)),
            suspend_on_compensation_failure: workflow::annotation::<W>(
                SUSPEND_ON_COMPENSATION_FAILURE,
            ) == Some(Value::Bool(true)),
            idempotency_key: Box::new(key),
            run: Box::new(run),
        });
        lock(&self.inner.workflows).insert(W::TAG, registration);
        let inner = &self.inner;
        for clock in or_die(storage::pending_clocks(&inner.sql, W::TAG).await) {
            inner.arm_clock(clock);
        }
        for row in or_die(storage::open_executions(&inner.sql, W::TAG).await) {
            let result = row.result.as_deref().map(parse_result);
            if let Some(result) = &result {
                inner.set_run(&row.execution_id, W::TAG, status_of(result));
            }
            // A row with no result was mid-way through its first run.
            let owed = row
                .resume_pending
                .or(row.result.is_none().then_some(WakeMode::Automatic));
            if let Some(mode) = owed {
                inner.wake(&row.execution_id, mode).await;
            }
        }
    }

    /// Runs `payload`'s execution, or joins it if it has started, and waits until it completes,
    /// as `Workflow.execute`. A suspended execution is waited for, as Effect's caller waits.
    pub async fn execute<W: Workflow>(&self, payload: W) -> Result<W::Success, W::Error> {
        let execution_id = self.inner.start(&payload).await;
        let exit = self.inner.await_complete(&execution_id).await;
        match exit {
            Exit::Success { value } => Ok(W::decode_success(value).unwrap_or_else(schema_defect)),
            Exit::Failure { cause } => match cause.squash() {
                Reason::Fail { error } => Err(W::decode_error(error).unwrap_or_else(schema_defect)),
                Reason::Die { defect } => crate::die(defect),
                Reason::Interrupt { .. } => match crate::interrupt().await {},
            },
        }
    }

    /// Starts `payload`'s execution without waiting for it, as
    /// `Workflow.execute(payload, { discard: true })`, and answers its execution id.
    pub async fn execute_discard<W: Workflow>(&self, payload: W) -> String {
        self.inner.start(&payload).await
    }

    /// `Workflow.executionId`: the execution `payload` names.
    pub fn execution_id<W: Workflow>(&self, payload: &W) -> String {
        workflow::execution_id::<W>(&self.inner.idempotency_key::<W>()(payload))
    }

    /// The execution's last result, or none before its first run ends, as `Workflow.poll`.
    pub async fn poll<W: Workflow>(
        &self,
        execution_id: &str,
    ) -> Option<WorkflowResult<W::Success, W::Error>> {
        let row = or_die(storage::load_execution(&self.inner.sql, execution_id).await)?;
        Some(match parse_result(&row.result?) {
            WorkflowResult::Complete { exit } => WorkflowResult::Complete {
                exit: match exit {
                    Exit::Success { value } => {
                        Exit::succeed(W::decode_success(value).unwrap_or_else(schema_defect))
                    }
                    Exit::Failure { cause } => Exit::Failure {
                        cause: decode_cause::<W>(cause),
                    },
                },
            },
            WorkflowResult::Suspended { cause, failed } => {
                WorkflowResult::Suspended { cause, failed }
            }
        })
    }

    /// Replays a suspended execution, as `Workflow.resume`, including one a failure suspended.
    pub async fn resume(&self, execution_id: &str) {
        let (inner, execution_id) = (Arc::clone(&self.inner), execution_id.to_owned());
        let resume = async move { inner.wake(&execution_id, WakeMode::Explicit).await };
        self.inner.to_its_end(resume).await;
    }

    /// Interrupts an execution, as `Workflow.interrupt`: it starts no new activity, its
    /// compensations run, and it completes with an interrupt. An activity already running
    /// finishes first, so a run in progress stops at its next activity.
    pub async fn interrupt(&self, execution_id: &str) {
        self.interrupt_with(execution_id, false).await;
    }

    /// `Workflow.interruptUnsafe`: as [`interrupt`](Self::interrupt), but a run in progress ends
    /// at once, dropping the activities it is in without storing them, so an activity that never
    /// returns cannot hold the run. The interrupt's replay then compensates, as Effect's does.
    /// Only the interrupt that stores the signal cuts, and only the run in progress then: a
    /// repeat never cuts the replay that compensates.
    pub async fn interrupt_unsafe(&self, execution_id: &str) {
        self.interrupt_with(execution_id, true).await;
    }

    async fn interrupt_with(&self, execution_id: &str, cut: bool) {
        let (inner, execution_id) = (Arc::clone(&self.inner), execution_id.to_owned());
        let interrupt = async move { inner.interrupt(&execution_id, cut).await };
        self.inner.to_its_end(interrupt).await;
    }

    /// The payload `execution_id` started with, or none when it is no execution of `W`.
    pub async fn payload<W: Workflow>(
        &self,
        execution_id: &str,
    ) -> Result<Option<W>, PayloadError> {
        let Some(row) = storage::load_execution(&self.inner.sql, execution_id).await? else {
            return Ok(None);
        };
        if row.workflow_name != W::TAG {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&row.payload)?))
    }

    /// Whether `execution_id` is an execution of `W`, running or ended.
    #[cfg(feature = "rpc")]
    pub(crate) async fn has_execution<W: Workflow>(&self, execution_id: &str) -> bool {
        or_die(storage::load_execution(&self.inner.sql, execution_id).await)
            .is_some_and(|row| row.workflow_name == W::TAG)
    }

    /// Completes a [`DurableDeferred`] of an execution, as `DurableDeferred.done`, and wakes the
    /// execution if it waits on it. The first exit stored wins.
    pub async fn deferred_done<A: Serialize, E: Serialize>(
        &self,
        execution_id: &str,
        deferred: &DurableDeferred<A, E>,
        exit: Exit<A, E>,
    ) {
        let exit = serde_json::to_string(&exit).unwrap_or_else(schema_defect);
        let inner = Arc::clone(&self.inner);
        let (execution_id, name) = (execution_id.to_owned(), deferred.name.clone());
        let complete = async move {
            let mode = WakeMode::Automatic;
            inner
                .complete_deferred(&execution_id, &name, &exit, mode, None, false)
                .await
        };
        or_die(self.inner.to_its_end(complete).await);
    }

    /// Every execution of a registered workflow that has not completed: running ones, and those
    /// suspended. A completed execution leaves the map; [`poll`](Self::poll) reads its result.
    pub fn runs(&self) -> SubscriptionRef<BTreeMap<String, WorkflowRun>> {
        self.inner.runs.clone()
    }
}

/// Why [`WorkflowEngine::payload`] could not read a payload.
#[derive(Debug, thiserror::Error)]
pub enum PayloadError {
    #[error(transparent)]
    Sql(#[from] SqlError),
    #[error("the stored payload no longer decodes: {0}")]
    Decode(#[from] serde_json::Error),
}

impl Inner {
    /// Runs `change` to its end also when the caller stops waiting for it: stopped halfway, it
    /// would leave storage and memory apart, and the execution waiting for a wake that came.
    async fn to_its_end<T: Send + 'static>(
        &self,
        change: impl Future<Output = T> + Send + 'static,
    ) -> T {
        // The fiber cannot tell that the caller has a transaction open, and would wait for it.
        self.sql.assert_outside_transaction();
        let change = Fiber::<T, Never>::spawn(async move { Ok(change.await) });
        match change.join().await {
            Exit::Success { value } => value,
            Exit::Failure { cause } => match cause.squash() {
                Reason::Fail { error } => match error {},
                Reason::Die { defect } => crate::die(defect),
                Reason::Interrupt { .. } => match crate::interrupt().await {},
            },
        }
    }

    async fn interrupt(self: &Arc<Self>, execution_id: &str, cut: bool) {
        let row = or_die(storage::load_execution(&self.sql, execution_id).await);
        if row.is_none_or(|row| is_complete(&row.result)) {
            return;
        }
        // Interrupted already: a compensation that died left it suspended, so it compensates again.
        if or_die(self.interrupt_pending(execution_id).await) {
            if !self.execution(execution_id).inflight {
                self.wake(execution_id, WakeMode::Explicit).await;
            }
            return;
        }
        or_die(
            self.complete_deferred(
                execution_id,
                INTERRUPT_SIGNAL,
                VOID_EXIT,
                WakeMode::Explicit,
                None,
                cut,
            )
            .await,
        );
    }

    fn idempotency_key<W: Workflow>(&self) -> IdempotencyKey<W> {
        let registration = lock(&self.workflows).get(W::TAG).cloned();
        let Some(registration) = registration else {
            crate::die(format!("Workflow {} is not registered", W::TAG))
        };
        match registration
            .idempotency_key
            .downcast_ref::<IdempotencyKey<W>>()
        {
            Some(key) => Arc::clone(key),
            None => crate::die(format!(
                "Workflow {} is registered with another payload type",
                W::TAG
            )),
        }
    }

    /// Saves `payload`'s execution if it is new and runs it if it has never ended a run, as
    /// Effect's engine does: an existing result, even a suspension, is left as it is.
    async fn start<W: Workflow>(self: &Arc<Self>, payload: &W) -> String {
        let execution_id = workflow::execution_id::<W>(&self.idempotency_key::<W>()(payload));
        let text = serde_json::to_string(payload).unwrap_or_else(schema_defect);
        let (inner, id) = (Arc::clone(self), execution_id.clone());
        let start = async move {
            or_die(storage::create_execution(&inner.sql, W::TAG, &id, &text).await);
            let row = or_die(storage::load_execution(&inner.sql, &id).await)
                .expect("the execution was just saved");
            let inflight = inner.execution(&id).inflight;
            if row.result.is_none() && !inflight {
                inner.wake(&id, WakeMode::Automatic).await;
            }
        };
        self.to_its_end(start).await;
        execution_id
    }

    /// Waits until the execution's result is complete.
    async fn await_complete(&self, execution_id: &str) -> Exit<Value, Value> {
        // Declared before `results`, so it drops after it, also when the caller stops waiting.
        let _release = Release {
            inner: self,
            execution_id,
        };
        // Subscribed before the read, so a result saved in between still arrives.
        let mut results = self.execution(execution_id).result.subscribe();
        let row = or_die(storage::load_execution(&self.sql, execution_id).await)
            .expect("an execution is saved before it is awaited");
        if let Some(text) = &row.result
            && let WorkflowResult::Complete { exit } = parse_result(text)
        {
            return exit;
        }
        loop {
            if let Some(text) = results.borrow_and_update().as_deref()
                && let WorkflowResult::Complete { exit } = parse_result(text)
            {
                return exit;
            }
            if results.changed().await.is_err() {
                crate::die("the workflow engine dropped an execution it was running");
            }
        }
    }

    fn execution(&self, execution_id: &str) -> MappedExecution<'_> {
        let mut executions = lock(&self.executions);
        executions
            .entry(execution_id.to_owned())
            .or_insert_with(|| Execution {
                inflight: false,
                resume_requested: None,
                result: watch::Sender::new(None),
                cut: Arc::new(watch::Sender::new(false)),
            });
        MappedExecution {
            executions,
            id: execution_id.to_owned(),
        }
    }

    /// Asks for a replay. The ask is saved first, so a stopped process still owes it.
    async fn wake(self: &Arc<Self>, execution_id: &str, mode: WakeMode) {
        let _owing = self.owing.lock().await;
        let Some(row) = or_die(storage::load_execution(&self.sql, execution_id).await) else {
            return;
        };
        let owed = or_die(storage::request_wake(&self.sql, execution_id, mode).await);
        self.woken(&row, mode, owed, false);
    }

    /// After a wake is saved: a run in progress queues it until it ends, and otherwise an owed
    /// replay starts, once the workflow is registered.
    /// `cut` ends the run in progress, under the lock that queues the wake, so it never lands
    /// on the replay the wake starts.
    fn woken(self: &Arc<Self>, row: &ExecutionRow, mode: WakeMode, owed: bool, cut: bool) {
        let execution_id = &row.execution_id;
        let registration = lock(&self.workflows)
            .get(row.workflow_name.as_str())
            .cloned();
        let cut = {
            let mut execution = self.execution(execution_id);
            if execution.inflight {
                execution.resume_requested =
                    Some(WakeMode::merge(execution.resume_requested, mode));
                if cut {
                    execution.cut.send_replace(true);
                }
                None
            } else if owed && registration.is_some() {
                execution.resume_requested = None;
                Some(execution.claim())
            } else {
                None
            }
        };
        if let (Some(cut), Some(registration)) = (cut, registration) {
            self.spawn_run(registration, execution_id.clone(), mode, cut, 0);
        }
    }

    /// Starts a run, after a delay when it retries one a storage error stopped.
    fn spawn_run(
        self: &Arc<Self>,
        registration: Arc<Registration>,
        execution_id: String,
        mode: WakeMode,
        cut: Cut,
        attempt: u32,
    ) {
        self.set_run(&execution_id, registration.tag, RunStatus::Running);
        let inner = Arc::clone(self);
        Fiber::<(), Never>::spawn(async move {
            if attempt > 0 {
                clock::sleep(Duration::from_secs(1 << attempt.min(6))).await;
            }
            inner
                .run(registration, execution_id, mode, cut, attempt)
                .await;
            Ok(())
        });
    }

    /// One run: replay the workflow, then save how it ended.
    async fn run(
        self: Arc<Self>,
        registration: Arc<Registration>,
        execution_id: String,
        mode: WakeMode,
        cut: Cut,
        attempt: u32,
    ) {
        // A run that dies must not leave the execution marked in progress.
        let running = Running {
            inner: &self,
            execution_id: &execution_id,
        };
        let row = match storage::load_execution(&self.sql, &execution_id).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(error) => return self.retry(running, registration, mode, cut, attempt, error),
        };
        // Read after the run was claimed: a wake that raced the last run's end finds it ended.
        if is_unwakeable(&row.result, mode) {
            return self.release(running, &registration, &row.result, None);
        }
        let state = Arc::new(InstanceState::new(
            Arc::clone(&self),
            &registration,
            execution_id.clone(),
            Arc::clone(&cut),
        ));
        let outcome = (registration.run)(Arc::clone(&state), row.payload).await;
        // A cut run may not have rebuilt every compensation yet, so the interrupt's replay ends it.
        if *cut.borrow() {
            return self.release(running, &registration, &row.result, None);
        }
        let abort = lock(&state.aborted).take();
        let outcome = match (abort, outcome) {
            (Some(Abort::Storage(error)), _) => {
                return self.retry(running, registration, mode, cut, attempt, error);
            }
            (Some(Abort::Defect(cause)), _) => {
                return self.release(running, &registration, &row.result, Some(cause));
            }
            // `CaptureDefects: false`: a defect ends the run without a result, as in Effect.
            (None, Outcome::Exit(Exit::Failure { cause }))
                if !registration.capture_defects && cause.has_dies() =>
            {
                let cause = squash_to_die(cause);
                return self.release(running, &registration, &row.result, Some(cause));
            }
            (None, outcome) => outcome,
        };
        let interrupted = match self.interrupt_pending(&execution_id).await {
            Ok(interrupted) => interrupted,
            Err(error) => return self.retry(running, registration, mode, cut, attempt, error),
        };
        let result = match outcome {
            Outcome::Exit(Exit::Failure { cause })
                if registration.suspend_on_failure
                    && !interrupted
                    && !cause.is_interrupted_only() =>
            {
                WorkflowResult::Suspended {
                    cause: Some(squash_to_die(cause)),
                    failed: Some(true),
                }
            }
            Outcome::Exit(exit) => WorkflowResult::Complete { exit },
            Outcome::Suspended if interrupted => WorkflowResult::Complete {
                exit: Exit::interrupt(None),
            },
            Outcome::Suspended => WorkflowResult::Suspended {
                cause: lock(&state.cause).take(),
                failed: state.failed.load(Ordering::Acquire).then_some(true),
            },
        };
        let result = match result {
            WorkflowResult::Complete {
                exit: Exit::Failure { cause },
            } => match state.compensate(cause).await {
                (_, Some(died)) if registration.suspend_on_compensation_failure => {
                    return self.release(running, &registration, &row.result, Some(died));
                }
                (cause, _) => WorkflowResult::Complete {
                    exit: Exit::Failure { cause },
                },
            },
            result => result,
        };
        match self.finish(&registration, &execution_id, result).await {
            // `finish` handed the in-progress mark on.
            Ok(()) => std::mem::forget(running),
            Err(error) => self.retry(running, registration, mode, cut, attempt, error),
        }
    }

    /// Saves a run's result, then replays a wake that came while it ran, or ends the run. It
    /// fails only before it changes anything in memory.
    async fn finish(
        self: &Arc<Self>,
        registration: &Arc<Registration>,
        execution_id: &str,
        result: WorkflowResult<Value, Value>,
    ) -> Result<(), SqlError> {
        let text = serde_json::to_string(&result).unwrap_or_else(schema_defect);
        let _owing = self.owing.lock().await;
        if result.is_complete() {
            storage::save_result(&self.sql, execution_id, &text, None).await?;
            {
                let mut execution = self.execution(execution_id);
                execution.inflight = false;
                execution.resume_requested = None;
                execution.result.send_replace(Some(text));
            }
            self.runs.update(|runs| runs.remove(execution_id));
            return Ok(());
        }
        let replay = self
            .execution(execution_id)
            .resume_requested
            .filter(|mode| !(*mode == WakeMode::Automatic && result.is_failed()));
        storage::save_result(&self.sql, execution_id, &text, replay).await?;
        let replay = {
            let mut execution = self.execution(execution_id);
            execution.resume_requested = None;
            execution.inflight = false;
            execution.result.send_replace(Some(text));
            replay.map(|mode| (mode, execution.claim()))
        };
        match replay {
            Some((mode, cut)) => self.spawn_run(
                Arc::clone(registration),
                execution_id.to_owned(),
                mode,
                cut,
                0,
            ),
            None => self.set_run(execution_id, registration.tag, status_of(&result)),
        }
        Ok(())
    }

    /// Ends a run that saved no result: it was not owed, or a defect stopped it. A wake that
    /// came meanwhile replays it; the execution otherwise stays as `result` says, and a defect
    /// shows as a failure suspension until a resume or a restart replays it.
    fn release(
        self: &Arc<Self>,
        running: Running<'_>,
        registration: &Arc<Registration>,
        result: &Option<String>,
        defect: Option<Cause<Never>>,
    ) {
        let execution_id = running.execution_id.to_owned();
        std::mem::forget(running);
        let replay = {
            let mut execution = self.execution(&execution_id);
            let replay = execution
                .resume_requested
                .take()
                .filter(|mode| !is_unwakeable(result, *mode));
            execution.inflight = false;
            replay.map(|mode| (mode, execution.claim()))
        };
        match (replay, defect, result.as_deref().map(parse_result)) {
            (Some((mode, cut)), _, _) => {
                self.spawn_run(Arc::clone(registration), execution_id, mode, cut, 0);
            }
            (None, Some(cause), _) => {
                tracing::error!(execution_id, ?cause, "a workflow run died");
                let status = RunStatus::Suspended {
                    failed: true,
                    cause: Some(cause),
                };
                self.set_run(&execution_id, registration.tag, status);
            }
            (None, None, Some(result)) if result.is_complete() => {
                self.runs.update(|runs| runs.remove(&execution_id));
            }
            (None, None, Some(result)) => {
                self.set_run(&execution_id, registration.tag, status_of(&result));
            }
            (None, None, None) => {}
        }
    }

    /// Replays a run a storage error stopped, keeping it in progress until then. Its
    /// `resume_pending` is still set, so a restart replays it too.
    fn retry(
        self: &Arc<Self>,
        running: Running<'_>,
        registration: Arc<Registration>,
        mode: WakeMode,
        cut: Cut,
        attempt: u32,
        error: impl std::fmt::Display,
    ) {
        let execution_id = running.execution_id.to_owned();
        std::mem::forget(running);
        tracing::warn!(execution_id, %error, "a workflow run stopped on a storage error");
        self.spawn_run(registration, execution_id, mode, cut, attempt + 1);
    }

    async fn interrupt_pending(&self, execution_id: &str) -> Result<bool, SqlError> {
        let signal = storage::load_deferred(&self.sql, execution_id, INTERRUPT_SIGNAL).await?;
        Ok(signal.is_some())
    }

    /// Stores a deferred's exit and the wake it owes together, then wakes the execution.
    async fn complete_deferred(
        self: &Arc<Self>,
        execution_id: &str,
        name: &str,
        exit: &str,
        mode: WakeMode,
        clock: Option<&str>,
        cut: bool,
    ) -> Result<(), SqlError> {
        let _owing = self.owing.lock().await;
        let row = storage::load_execution(&self.sql, execution_id).await?;
        let completed =
            storage::complete_deferred(&self.sql, execution_id, name, exit, mode, clock).await?;
        if let (Some(row), Some(owed)) = (row, completed) {
            self.woken(&row, mode, owed, cut);
        }
        Ok(())
    }

    /// Fires `clock` at its wake-up, once per process however often it is armed.
    fn arm_clock(self: &Arc<Self>, clock: ClockRow) {
        let key = (clock.execution_id.clone(), clock.name.clone());
        if !lock(&self.clocks).insert(key.clone()) {
            return;
        }
        let inner = Arc::clone(self);
        Fiber::<(), Never>::spawn(async move {
            let wait = clock.wake_up - now_millis();
            if wait > 0 {
                clock::sleep(Duration::from_millis(wait as u64)).await;
            }
            let fire = || {
                inner.complete_deferred(
                    &clock.execution_id,
                    &clock.deferred_name,
                    VOID_EXIT,
                    WakeMode::Automatic,
                    Some(&clock.name),
                    false,
                )
            };
            while let Err(error) = fire().await {
                tracing::warn!(execution_id = clock.execution_id, %error, "a durable clock did not fire");
                clock::sleep(Duration::from_secs(1)).await;
            }
            lock(&inner.clocks).remove(&key);
            Ok(())
        });
    }

    fn set_run(&self, execution_id: &str, workflow: &'static str, status: RunStatus) {
        self.runs.update(|runs| {
            runs.insert(
                execution_id.to_owned(),
                WorkflowRun {
                    workflow,
                    execution_id: execution_id.to_owned(),
                    status,
                    activities: Vec::new(),
                },
            );
        });
    }

    fn set_activities(&self, execution_id: &str, activities: &[String]) {
        self.runs.update(|runs| {
            if let Some(run) = runs.get_mut(execution_id) {
                run.activities = activities.to_vec();
            }
        });
    }
}

/// A locked execution, by id. Unlocking it forgets it if it is unused.
struct MappedExecution<'a> {
    executions: MutexGuard<'a, HashMap<String, Execution>>,
    id: String,
}

impl std::ops::Deref for MappedExecution<'_> {
    type Target = Execution;

    fn deref(&self) -> &Execution {
        &self.executions[&self.id]
    }
}

impl std::ops::DerefMut for MappedExecution<'_> {
    fn deref_mut(&mut self) -> &mut Execution {
        self.executions.get_mut(&self.id).expect("inserted on lock")
    }
}

impl Drop for MappedExecution<'_> {
    fn drop(&mut self) {
        if self.is_unused() {
            self.executions.remove(&self.id);
        }
    }
}

/// Forgets an execution its last caller stopped waiting for, if it is unused.
struct Release<'a> {
    inner: &'a Inner,
    execution_id: &'a str,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        drop(self.inner.execution(self.execution_id));
    }
}

/// Clears the in-progress mark of a run that dies before it ends.
struct Running<'a> {
    inner: &'a Inner,
    execution_id: &'a str,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.inner.execution(self.execution_id).inflight = false;
    }
}

/// One run of an execution, shared by the workflow's body and its activities.
pub(crate) struct InstanceState {
    engine: Arc<Inner>,
    execution_id: String,
    suspend_on_failure: bool,
    capture_defects: bool,
    aborted: Mutex<Option<Abort>>,
    /// Effect's `WorkflowInstance.failed`: an activity suspended the run by failing.
    failed: AtomicBool,
    cause: Mutex<Option<Cause<Never>>>,
    /// The activities running now, by name.
    activities: Mutex<Vec<String>>,
    /// The steps under way, each from its first read until what it did is stored.
    busy: watch::Sender<usize>,
    /// Something in the run waits for a wake.
    waiting: AtomicBool,
    /// Set once the run has suspended, which ends it.
    suspended: watch::Sender<bool>,
    /// `interrupt_unsafe` ended the run.
    cut: Cut,
    compensations: Mutex<Vec<Compensation>>,
}

impl InstanceState {
    fn new(
        engine: Arc<Inner>,
        registration: &Registration,
        execution_id: String,
        cut: Cut,
    ) -> Self {
        Self {
            engine,
            execution_id,
            suspend_on_failure: registration.suspend_on_failure,
            capture_defects: registration.capture_defects,
            aborted: Mutex::new(None),
            failed: AtomicBool::new(false),
            cause: Mutex::new(None),
            activities: Mutex::default(),
            busy: watch::Sender::new(0),
            waiting: AtomicBool::new(false),
            suspended: watch::Sender::new(false),
            cut,
            compensations: Mutex::new(Vec::new()),
        }
    }

    /// `Workflow.suspend`: ends the run as suspended once every step beside this one has stored
    /// what it did, so a replay finds it.
    async fn suspend(&self, step: Busy<'_>) -> Never {
        self.waiting.store(true, Ordering::Release);
        drop(step);
        let mut busy = self.busy.subscribe();
        loop {
            let _ = busy.wait_for(|busy| *busy == 0).await;
            // As Effect: a step that starts as the last one ends counts too.
            tokio::task::yield_now().await;
            if *busy.borrow() == 0 {
                break;
            }
        }
        self.suspended.send_replace(true);
        std::future::pending().await
    }

    /// A wake came for a run that waits. It suspends to replay before it starts another step, or
    /// a deadline beside steps that follow each other would never end them.
    fn is_woken(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
            && self
                .engine
                .execution(&self.execution_id)
                .resume_requested
                .is_some()
    }

    fn busy(&self) -> Busy<'_> {
        self.busy.send_modify(|busy| *busy += 1);
        Busy(self)
    }

    /// Ends the run at once without a result: nothing it did since its last stored step is kept.
    async fn abort(&self, abort: Abort) -> Never {
        lock(&self.aborted).get_or_insert(abort);
        self.suspended.send_replace(true);
        std::future::pending().await
    }

    /// The run's own reads and writes: a storage error aborts the run, so a replay retries it
    /// instead of storing the error as the workflow's result.
    async fn stored<T>(&self, result: Result<T, SqlError>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => match self.abort(Abort::Storage(error)).await {},
        }
    }

    async fn suspended(&self) {
        let mut suspended = self.suspended.subscribe();
        let mut cut = self.cut.subscribe();
        tokio::select! {
            _ = suspended.wait_for(|suspended| *suspended) => {}
            _ = cut.wait_for(|cut| *cut) => {}
        }
    }

    fn enter(&self, name: &str) -> Entered<'_> {
        let mut activities = lock(&self.activities);
        activities.push(name.to_owned());
        self.engine.set_activities(&self.execution_id, &activities);
        Entered {
            state: self,
            name: name.to_owned(),
        }
    }

    /// Runs the compensations, last first, as the workflow scope closes with a failure: the
    /// failure with each defect a compensation died with, and those defects alone.
    async fn compensate(&self, mut cause: Cause<Value>) -> (Cause<Value>, Option<Cause<Never>>) {
        let compensations = std::mem::take(&mut *lock(&self.compensations));
        let mut died: Option<Cause<Never>> = None;
        for compensation in compensations.into_iter().rev() {
            if let Err(defect) = catch_unwind(compensation(cause.clone())).await {
                cause = cause.combine(Cause::die(defect.clone()));
                let defect = Cause::die(defect);
                died = Some(match died {
                    Some(before) => before.combine(defect),
                    None => defect,
                });
            }
        }
        (cause, died)
    }
}

/// A step under way, until dropped: the run does not suspend before then.
struct Busy<'a>(&'a InstanceState);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.busy.send_modify(|busy| *busy -= 1);
    }
}

/// An activity in progress, until dropped.
struct Entered<'a> {
    state: &'a InstanceState,
    name: String,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        let mut activities = lock(&self.state.activities);
        if let Some(at) = activities.iter().position(|name| *name == self.name) {
            activities.remove(at);
        }
        self.state
            .engine
            .set_activities(&self.state.execution_id, &activities);
    }
}

/// The running workflow, as the body sees it: Effect's `WorkflowInstance`, with `Activity`,
/// `DurableClock`, `DurableDeferred` and `withCompensation` as methods. Cheap to clone.
pub struct WorkflowInstance<W> {
    state: Arc<InstanceState>,
    workflow: PhantomData<fn() -> W>,
}

impl<W> Clone for WorkflowInstance<W> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            workflow: PhantomData,
        }
    }
}

impl<W: Workflow> WorkflowInstance<W> {
    fn new(state: Arc<InstanceState>) -> Self {
        Self {
            state,
            workflow: PhantomData,
        }
    }

    pub fn execution_id(&self) -> &str {
        &self.state.execution_id
    }

    /// Runs `execute` as the activity `name`, as `Activity.make`, unless an earlier run stored its
    /// exit, which it returns instead. The name must be unique within the workflow.
    ///
    /// The exit is stored once `execute` ends, so a process that stops while it runs runs it
    /// again: make its outside effects idempotent, with
    /// [`idempotency_key`](Self::idempotency_key). With [`SUSPEND_ON_FAILURE`], a failure is not
    /// stored: it suspends the run, and a resume runs the activity again.
    pub async fn activity<A, E, F>(&self, name: &str, execute: F) -> Result<A, E>
    where
        A: Serialize + DeserializeOwned + Send,
        E: Serialize + DeserializeOwned + Send,
        F: Future<Output = Result<A, E>> + Send,
    {
        self.attempt(name, 1, self.state.suspend_on_failure, execute)
            .await
    }

    /// `Activity.retry`: runs `execute` as the activity `name` again after each error, as `policy`
    /// says, and fails with the last error once it stops. `execute` is given the attempt, from 1.
    ///
    /// Every attempt's exit is stored, and with a schedule so is when it failed, and the wait is a
    /// [`sleep`](Self::sleep): a restart goes on with the attempt it was at, and with the wait it
    /// was in. Use it instead of [`retry`](crate::retry) inside an activity, which starts over.
    ///
    /// A replay steps `policy` from the start with the stored errors and times, and the first run
    /// sees an error as it is stored too. So its functions run again, such as a `tap`, and must
    /// decide the same again. A policy that now allows fewer attempts can fail a step that
    /// succeeded.
    ///
    /// With [`SUSPEND_ON_FAILURE`], an attempt that fails does not suspend the run; the last error
    /// does once the workflow fails with it. It is stored, so a resume fails again unless `policy`
    /// now allows more attempts. A panic is stored too, and never retried.
    ///
    /// ```ignore
    /// let backoff = Schedule::exponential(Duration::from_secs(1)).jittered().up_to_times(5);
    /// workflow.activity_retry("Download", backoff, |_attempt| download(&url)).await?;
    /// ```
    pub async fn activity_retry<A, E, F>(
        &self,
        name: &str,
        policy: impl Into<Options<E>>,
        mut execute: impl FnMut(u32) -> F + Send,
    ) -> Result<A, E>
    where
        A: Serialize + DeserializeOwned + Send,
        E: Serialize + DeserializeOwned + Send,
        F: Future<Output = Result<A, E>> + Send,
    {
        let policy = policy.into();
        let timed = policy.has_schedule();
        // Seeded, as in Effect: a replay that drew another jitter could stop the retry early.
        let seed = |key: &str| format!("{}/{key}", self.state.execution_id);
        let mut step = random::seeded(&seed(&format!("Activity.retry/{name}")), || {
            policy.start_at()
        });
        let mut attempt = 1;
        loop {
            // Calls `execute` only once the attempt runs: a stored one must do nothing on replay.
            let run = async { execute(attempt).await };
            let error = match self.attempt(name, attempt, false, run).await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let key = format!("Activity.retry/{name}/{attempt}");
            let failed_at = match timed {
                // A replay steps the schedule with the times the first run saw.
                true => {
                    let now = async { Ok::<_, Never>(now_millis()) };
                    let stored = self.activity(&key, now).await;
                    stored.unwrap_or_else(|never| match never {})
                }
                false => 0,
            };
            let failed_at = Duration::from_millis(failed_at.max(0) as u64);
            // `Schedule::cron` reads the clocks itself, so they stop too.
            let next = random::seeded(&seed(&key), || {
                clock::stopped_at(failed_at, || step(failed_at, &error))
            });
            let Some(next) = next else {
                return Err(error);
            };
            self.sleep(&key, next.duration).await;
            attempt += 1;
        }
    }

    /// Runs the attempt `attempt` of the activity `name`, unless its exit is stored.
    async fn attempt<A, E, F>(
        &self,
        name: &str,
        attempt: u32,
        suspend_on_failure: bool,
        execute: F,
    ) -> Result<A, E>
    where
        A: Serialize + DeserializeOwned + Send,
        E: Serialize + DeserializeOwned + Send,
        F: Future<Output = Result<A, E>> + Send,
    {
        let state = &self.state;
        let engine = &state.engine;
        let busy = state.busy();
        let key = format!("{name}/{attempt}");
        let stored = storage::load_activity(&engine.sql, &state.execution_id, &key).await;
        if let Some(stored) = state.stored(stored).await {
            return into_result(decode_stored(&stored));
        }
        // A pending interrupt replays only to rebuild compensations: no new activity runs.
        let interrupted = engine.interrupt_pending(&state.execution_id).await;
        if state.stored(interrupted).await || state.is_woken() {
            match state.suspend(busy).await {}
        }
        let entered = state.enter(name);
        let exit: Exit<A, E> = match catch_unwind(execute).await {
            Ok(result) => result.into(),
            Err(defect) => Exit::die(defect),
        };
        if suspend_on_failure && let Exit::Failure { cause } = exit {
            drop(entered);
            state.failed.store(true, Ordering::Release);
            let cause = squash_to_die(cause);
            {
                let mut held = lock(&state.cause);
                *held = Some(match held.take() {
                    Some(before) => before.combine(cause),
                    None => cause,
                });
            }
            match state.suspend(busy).await {}
        }
        let exit = match exit {
            Exit::Failure { cause } if !state.capture_defects && cause.has_dies() => {
                drop(entered);
                match state.abort(Abort::Defect(squash_to_die(cause))).await {}
            }
            exit => exit,
        };
        let text = serde_json::to_string(&exit).unwrap_or_else(schema_defect);
        let saved = storage::save_activity(&engine.sql, &state.execution_id, &key, &text).await;
        state.stored(saved).await;
        drop(entered);
        // What a replay gets, also where the stored form leaves something out.
        into_result(decode_stored(&text))
    }

    /// `Activity.idempotencyKey(name)`: a key for an outside call made in an activity, the same
    /// on every run of this execution, so the outside service can drop a repeat. For a key per
    /// attempt, as `includeAttempt`, name it `{attempt}-{name}`.
    pub fn idempotency_key(&self, name: &str) -> String {
        workflow::hash_digest(&format!("{}-{name}", self.state.execution_id))
    }

    /// `Workflow.withCompensation`: once `effect` succeeds, registers `compensation`, which runs
    /// with its value if the workflow fails, last registered first. A replay registers it again
    /// from the stored value, so a workflow that fails after a restart still compensates.
    pub async fn with_compensation<A, E, C, CF>(
        &self,
        effect: impl Future<Output = Result<A, E>>,
        compensation: C,
    ) -> Result<A, E>
    where
        A: Clone + Send + 'static,
        C: FnOnce(A, Cause<W::Error>) -> CF + Send + 'static,
        CF: Future<Output = ()> + Send + 'static,
    {
        let value = effect.await?;
        let kept = value.clone();
        lock(&self.state.compensations).push(Box::new(move |cause| {
            Box::pin(compensation(kept, decode_cause::<W>(cause)))
        }));
        Ok(value)
    }

    /// `DurableClock.sleep`. Up to the engine's
    /// [`in_memory_threshold`](WorkflowEngineOptions::in_memory_threshold) it sleeps as an
    /// activity; longer, it suspends the run and a durable clock wakes it, after a restart too.
    pub async fn sleep(&self, name: &str, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let engine = &self.state.engine;
        if duration <= engine.options.in_memory_threshold {
            let activity = format!("DurableClock/{name}");
            let slept = self.activity(&activity, async {
                clock::sleep(duration).await;
                Ok::<(), Never>(())
            });
            return slept.await.unwrap_or_else(|never| match never {});
        }
        let state = &self.state;
        let busy = state.busy();
        let deferred = DurableDeferred::<(), Never>::make(format!("DurableClock/{name}"));
        let fired = storage::load_deferred(&engine.sql, &state.execution_id, &deferred.name).await;
        if state.stored(fired).await.is_none() {
            let mut clock = ClockRow {
                execution_id: state.execution_id.clone(),
                name: name.to_owned(),
                deferred_name: deferred.name.clone(),
                wake_up: now_millis() + duration.as_nanos().div_ceil(1_000_000) as i64,
            };
            // A replay waits for the wake-up the first run stored, not a new full duration.
            clock.wake_up = state
                .stored(storage::save_clock(&engine.sql, &clock).await)
                .await;
            engine.arm_clock(clock);
        }
        drop(busy);
        let woke = self.await_deferred(&deferred).await;
        woke.unwrap_or_else(|never| match never {})
    }

    /// `DurableDeferred.await`: the deferred's exit once
    /// [`WorkflowEngine::deferred_done`] stored it; until then the run suspends.
    pub async fn await_deferred<A, E>(&self, deferred: &DurableDeferred<A, E>) -> Result<A, E>
    where
        A: DeserializeOwned,
        E: DeserializeOwned,
    {
        let state = &self.state;
        let busy = state.busy();
        let stored = storage::load_deferred(&state.engine.sql, &state.execution_id, &deferred.name);
        match state.stored(stored.await).await {
            Some(text) => into_result(decode_stored(&text)),
            None => match state.suspend(busy).await {},
        }
    }
}

fn encode_exit<W: Workflow>(
    exit: Result<Result<W::Success, W::Error>, Defect>,
) -> Exit<Value, Value> {
    let encoded = match exit {
        Ok(Ok(value)) => W::encode_success(&value).map(Exit::succeed),
        Ok(Err(error)) => W::encode_error(&error).map(Exit::fail),
        Err(defect) => Ok(Exit::die(defect)),
    };
    encoded.unwrap_or_else(|error| Exit::die(Defect::error("SchemaError", error.to_string())))
}

fn decode_cause<W: Workflow>(cause: Cause<Value>) -> Cause<W::Error> {
    let reasons = cause.reasons.into_iter().map(|reason| match reason {
        Reason::Fail { error } => match W::decode_error(error) {
            Ok(error) => Reason::Fail { error },
            Err(error) => Reason::Die {
                defect: Defect::error("SchemaError", error.to_string()),
            },
        },
        Reason::Die { defect } => Reason::Die { defect },
        Reason::Interrupt { fiber_id } => Reason::Interrupt { fiber_id },
    });
    Cause {
        reasons: reasons.collect(),
    }
}

/// Effect's `Cause.die(Cause.squash(cause))`: what a failure suspension keeps of the failure.
fn squash_to_die<E: Serialize>(cause: Cause<E>) -> Cause<Never> {
    Cause::die(match cause.squash() {
        Reason::Fail { error } => Defect(serde_json::to_value(&error).unwrap_or(Value::Null)),
        Reason::Die { defect } => defect,
        Reason::Interrupt { .. } => Defect::message("All fibers interrupted without error"),
    })
}

/// A stored exit as the body sees it: a failure is the error, and a defect dies.
fn into_result<A, E>(exit: Exit<A, E>) -> Result<A, E> {
    match exit {
        Exit::Success { value } => Ok(value),
        Exit::Failure { cause } => match cause.squash() {
            Reason::Fail { error } => Err(error),
            Reason::Die { defect } => crate::die(defect),
            Reason::Interrupt { .. } => crate::die("the stored activity was interrupted"),
        },
    }
}

fn decode_stored<T: DeserializeOwned>(text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|error| {
        crate::die(Defect::error(
            "SchemaError",
            format!("a stored workflow exit no longer decodes: {error}"),
        ))
    })
}

fn parse_result(text: &str) -> WorkflowResult<Value, Value> {
    decode_stored(text)
}

fn is_complete(result: &Option<String>) -> bool {
    result
        .as_deref()
        .is_some_and(|text| parse_result(text).is_complete())
}

/// A complete execution never replays, and an automatic wake leaves a failure suspended.
fn is_unwakeable(result: &Option<String>, mode: WakeMode) -> bool {
    result.as_deref().is_some_and(|text| {
        let result = parse_result(text);
        result.is_complete() || (mode == WakeMode::Automatic && result.is_failed())
    })
}

fn status_of(result: &WorkflowResult<Value, Value>) -> RunStatus {
    match result {
        WorkflowResult::Suspended { cause, failed } => RunStatus::Suspended {
            failed: *failed == Some(true),
            cause: cause.clone(),
        },
        WorkflowResult::Complete { .. } => RunStatus::Running,
    }
}

fn now_millis() -> i64 {
    clock::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// A storage failure outside a run is the caller's defect.
fn or_die<T>(result: Result<T, SqlError>) -> T {
    result.unwrap_or_else(|error| crate::die(Defect::error("SqlError", error.to_string())))
}

fn schema_defect<T>(error: impl std::fmt::Display) -> T {
    crate::die(Defect::error("SchemaError", error.to_string()))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Polls `future`, turning a panic into the defect it carries, as a fiber does.
async fn catch_unwind<F: Future>(future: F) -> Result<F::Output, Defect> {
    let mut future = pin!(future);
    std::future::poll_fn(move |cx| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(payload) => Poll::Ready(Err(Defect::from_panic(payload))),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use serde::Deserialize;
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Approval {
        id: String,
    }

    impl Workflow for Approval {
        const TAG: &'static str = "Approval";
        type Success = ();
        type Error = Never;
    }

    #[tokio::test]
    async fn an_execution_nobody_runs_or_waits_for_is_forgotten() {
        let pool = SqlitePoolOptions::new().max_connections(1);
        let sql = SqlClient::new(pool.connect("sqlite::memory:").await.unwrap());
        let engine = WorkflowEngine::make(sql).await.unwrap();
        let approved = DurableDeferred::<(), Never>::make("approved");
        engine
            .register(|approval: &Approval| approval.id.clone(), {
                let approved = approved.clone();
                move |_, workflow| {
                    let approved = approved.clone();
                    async move { workflow.await_deferred(&approved).await }
                }
            })
            .await;
        let approval = || Approval { id: "a".into() };
        let id = engine.execution_id(&approval());
        let held = || lock(&engine.inner.executions).len();
        let mut runs = engine.runs().changes();

        // The caller gives up once the run is suspended.
        let suspended = async {
            while !matches!(
                runs.next().await.unwrap().get(&id).map(|run| &run.status),
                Some(RunStatus::Suspended { .. })
            ) {}
            assert_eq!(held(), 1, "the caller waits for the result");
        };
        tokio::select! {
            _ = engine.execute(approval()) => panic!("nobody approved"),
            () = suspended => {}
        }
        assert_eq!(held(), 0, "suspended, with no caller");

        let (result, ()) = tokio::join!(
            engine.execute(approval()),
            engine.deferred_done(&id, &approved, Exit::succeed(())),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(held(), 0, "complete");

        assert_eq!(engine.execute(approval()).await, Ok(()));
        engine.resume(&id).await;
        assert_eq!(held(), 0, "asked for again after it completed");
    }
}
