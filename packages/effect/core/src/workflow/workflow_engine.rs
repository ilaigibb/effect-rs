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
use super::workflow::{self, SUSPEND_ON_FAILURE, Workflow, WorkflowResult};
use crate::sql::{SqlClient, SqlError};
use crate::{Cause, Defect, Exit, Fiber, Never, Reason, SubscriptionRef, clock};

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
    /// restart. Effect's default is 60 seconds.
    pub in_memory_threshold: Duration,
}

impl Default for WorkflowEngineOptions {
    fn default() -> Self {
        Self {
            in_memory_threshold: Duration::from_secs(60),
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
    runs: SubscriptionRef<BTreeMap<String, WorkflowRun>>,
}

struct Registration {
    tag: &'static str,
    suspend_on_failure: bool,
    /// An `IdempotencyKey<W>`.
    idempotency_key: Box<dyn Any + Send + Sync>,
    run: Box<dyn Fn(Arc<InstanceState>, String) -> BoxFuture<Outcome> + Send + Sync>,
}

type IdempotencyKey<W> = Arc<dyn Fn(&W) -> String + Send + Sync>;

enum Outcome {
    Exit(Exit<Value, Value>),
    Suspended,
}

/// What the engine keeps in memory about one execution.
struct Execution {
    /// A run is in progress. At most one runs at a time.
    inflight: bool,
    /// A wake that came while a run was in progress, replayed once it suspends.
    resume_requested: Option<WakeMode>,
    /// The last result saved, which `execute` waits on.
    result: watch::Sender<Option<String>>,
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
                tokio::select! {
                    biased;
                    exit = catch_unwind(body) => Outcome::Exit(encode_exit::<W>(exit)),
                    () = state.suspended() => Outcome::Suspended,
                }
            })
        };
        let key: IdempotencyKey<W> = Arc::new(idempotency_key);
        let registration = Arc::new(Registration {
            tag: W::TAG,
            suspend_on_failure: workflow::annotation::<W>(SUSPEND_ON_FAILURE)
                == Some(Value::Bool(true)),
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
        self.inner.wake(execution_id, WakeMode::Explicit).await;
    }

    /// Interrupts an execution, as `Workflow.interrupt`: it starts no new activity, its
    /// compensations run, and it completes with an interrupt. An activity already running
    /// finishes first, so a run in progress stops at its next activity.
    pub async fn interrupt(&self, execution_id: &str) {
        let row = or_die(storage::load_execution(&self.inner.sql, execution_id).await);
        if row.is_none_or(|row| is_complete(&row.result)) {
            return;
        }
        self.inner
            .complete_deferred(
                execution_id,
                INTERRUPT_SIGNAL,
                VOID_EXIT,
                WakeMode::Explicit,
            )
            .await;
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
        self.inner
            .complete_deferred(execution_id, &deferred.name, &exit, WakeMode::Automatic)
            .await;
    }

    /// Every execution of a registered workflow that has not completed: running ones, and those
    /// suspended. A completed execution leaves the map; [`poll`](Self::poll) reads its result.
    pub fn runs(&self) -> SubscriptionRef<BTreeMap<String, WorkflowRun>> {
        self.inner.runs.clone()
    }
}

impl Inner {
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
        or_die(storage::create_execution(&self.sql, W::TAG, &execution_id, &text).await);
        let row = or_die(storage::load_execution(&self.sql, &execution_id).await)
            .expect("the execution was just saved");
        let inflight = self.execution(&execution_id, &row.result).inflight;
        if row.result.is_none() && !inflight {
            self.wake(&execution_id, WakeMode::Automatic).await;
        }
        execution_id
    }

    /// Waits until the execution's result is complete.
    async fn await_complete(&self, execution_id: &str) -> Exit<Value, Value> {
        let row = or_die(storage::load_execution(&self.sql, execution_id).await)
            .expect("an execution is saved before it is awaited");
        let mut results = self.execution(execution_id, &row.result).result.subscribe();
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

    fn execution(&self, execution_id: &str, result: &Option<String>) -> MappedExecution<'_> {
        let mut executions = lock(&self.executions);
        executions
            .entry(execution_id.to_owned())
            .or_insert_with(|| Execution {
                inflight: false,
                resume_requested: None,
                result: watch::Sender::new(result.clone()),
            });
        MappedExecution {
            executions,
            id: execution_id.to_owned(),
        }
    }

    /// Asks for a replay. A run in progress queues it until it ends; an automatic wake leaves an
    /// execution a failure suspended. The ask is saved first, so a stopped process still owes it.
    async fn wake(self: &Arc<Self>, execution_id: &str, mode: WakeMode) {
        let Some(row) = or_die(storage::load_execution(&self.sql, execution_id).await) else {
            return;
        };
        if is_complete(&row.result) {
            return;
        }
        let queued = {
            let mut execution = self.execution(execution_id, &row.result);
            if execution.inflight {
                execution.resume_requested =
                    Some(WakeMode::merge(execution.resume_requested, mode));
            }
            execution.inflight
        };
        if !queued && is_unwakeable(&row.result, mode) {
            return;
        }
        let pending = WakeMode::merge(row.resume_pending, mode);
        if row.resume_pending != Some(pending) {
            or_die(storage::set_resume_pending(&self.sql, execution_id, Some(pending)).await);
        }
        if queued {
            return;
        }
        // An execution whose workflow is not registered yet replays when it is.
        let registration = lock(&self.workflows)
            .get(row.workflow_name.as_str())
            .cloned();
        if let Some(registration) = registration {
            self.start_run(registration, row);
        }
    }

    fn start_run(self: &Arc<Self>, registration: Arc<Registration>, row: ExecutionRow) {
        {
            let mut execution = self.execution(&row.execution_id, &row.result);
            if execution.inflight {
                return;
            }
            execution.inflight = true;
            execution.resume_requested = None;
        }
        self.spawn_run(registration, row.execution_id, row.payload);
    }

    fn spawn_run(
        self: &Arc<Self>,
        registration: Arc<Registration>,
        execution_id: String,
        payload: String,
    ) {
        self.set_run(&execution_id, registration.tag, RunStatus::Running);
        let inner = Arc::clone(self);
        Fiber::<(), Never>::spawn(async move {
            inner.run(registration, execution_id, payload).await;
            Ok(())
        });
    }

    /// One run: replay the workflow, then save how it ended.
    async fn run(
        self: Arc<Self>,
        registration: Arc<Registration>,
        execution_id: String,
        payload: String,
    ) {
        // A run that dies (its database failing) must not leave the execution marked in progress.
        let running = Running {
            inner: &self,
            execution_id: &execution_id,
        };
        let state = Arc::new(InstanceState::new(
            Arc::clone(&self),
            &registration,
            execution_id.clone(),
        ));
        let outcome = (registration.run)(Arc::clone(&state), payload.clone()).await;
        let interrupted = self.interrupt_pending(&execution_id).await;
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
            } => WorkflowResult::Complete {
                exit: Exit::Failure {
                    cause: state.compensate(cause).await,
                },
            },
            result => result,
        };
        // From here `finish` owns the mark: it may hand it to a replay.
        std::mem::forget(running);
        self.finish(registration, &execution_id, payload, result)
            .await;
    }

    async fn finish(
        self: &Arc<Self>,
        registration: Arc<Registration>,
        execution_id: &str,
        payload: String,
        result: WorkflowResult<Value, Value>,
    ) {
        let text = serde_json::to_string(&result).unwrap_or_else(schema_defect);
        let wakeable = |mode: &WakeMode| !(*mode == WakeMode::Automatic && result.is_failed());
        if result.is_complete() {
            or_die(storage::save_result(&self.sql, execution_id, &text, None).await);
            {
                let mut execution = self.execution(execution_id, &None);
                execution.inflight = false;
                execution.resume_requested = None;
                execution.result.send_replace(Some(text));
            }
            self.runs.update(|runs| runs.remove(execution_id));
            return;
        }
        let requested = self.execution(execution_id, &None).resume_requested;
        let saved = requested.filter(wakeable);
        or_die(storage::save_result(&self.sql, execution_id, &text, saved).await);
        let replay = {
            let mut execution = self.execution(execution_id, &None);
            let replay = execution.resume_requested.take().filter(wakeable);
            execution.inflight = replay.is_some();
            execution.result.send_replace(Some(text));
            replay
        };
        match replay {
            Some(mode) => {
                if saved != Some(mode) {
                    or_die(storage::set_resume_pending(&self.sql, execution_id, Some(mode)).await);
                }
                self.spawn_run(registration, execution_id.to_owned(), payload);
            }
            None => self.set_run(execution_id, registration.tag, status_of(&result)),
        }
    }

    async fn interrupt_pending(&self, execution_id: &str) -> bool {
        or_die(storage::load_deferred(&self.sql, execution_id, INTERRUPT_SIGNAL).await).is_some()
    }

    async fn complete_deferred(
        self: &Arc<Self>,
        execution_id: &str,
        name: &str,
        exit: &str,
        mode: WakeMode,
    ) {
        if or_die(storage::save_deferred(&self.sql, execution_id, name, exit).await) {
            self.wake(execution_id, mode).await;
        }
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
            // Completed before marked fired, so a stop in between fires it again on restart.
            inner
                .complete_deferred(
                    &clock.execution_id,
                    &clock.deferred_name,
                    VOID_EXIT,
                    WakeMode::Automatic,
                )
                .await;
            or_die(storage::mark_clock_fired(&inner.sql, &clock.execution_id, &clock.name).await);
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

/// A locked execution, by id.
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

/// Clears the in-progress mark of a run that dies before it ends.
struct Running<'a> {
    inner: &'a Inner,
    execution_id: &'a str,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(execution) = lock(&self.inner.executions).get_mut(self.execution_id) {
            execution.inflight = false;
        }
    }
}

/// One run of an execution, shared by the workflow's body and its activities.
pub(crate) struct InstanceState {
    engine: Arc<Inner>,
    execution_id: String,
    suspend_on_failure: bool,
    /// Effect's `WorkflowInstance.failed`: an activity suspended the run by failing.
    failed: AtomicBool,
    cause: Mutex<Option<Cause<Never>>>,
    /// The activities running now, by name.
    activities: watch::Sender<Vec<String>>,
    /// Set once the run has suspended, which ends it.
    suspended: watch::Sender<bool>,
    compensations: Mutex<Vec<Compensation>>,
}

impl InstanceState {
    fn new(engine: Arc<Inner>, registration: &Registration, execution_id: String) -> Self {
        Self {
            engine,
            execution_id,
            suspend_on_failure: registration.suspend_on_failure,
            failed: AtomicBool::new(false),
            cause: Mutex::new(None),
            activities: watch::Sender::new(Vec::new()),
            suspended: watch::Sender::new(false),
            compensations: Mutex::new(Vec::new()),
        }
    }

    /// `Workflow.suspend`: ends the run as suspended once the activities running beside it have
    /// stored their results, so a replay finds them.
    async fn suspend(&self) -> Never {
        let mut activities = self.activities.subscribe();
        let _ = activities.wait_for(Vec::is_empty).await;
        self.suspended.send_replace(true);
        std::future::pending().await
    }

    async fn suspended(&self) {
        let _ = self
            .suspended
            .subscribe()
            .wait_for(|suspended| *suspended)
            .await;
    }

    fn enter(&self, name: &str) -> Entered<'_> {
        self.activities
            .send_modify(|activities| activities.push(name.to_owned()));
        self.engine
            .set_activities(&self.execution_id, &self.activities.borrow());
        Entered {
            state: self,
            name: name.to_owned(),
        }
    }

    /// Runs the compensations, last first, as the workflow scope closes with a failure.
    async fn compensate(&self, mut cause: Cause<Value>) -> Cause<Value> {
        let compensations = std::mem::take(&mut *lock(&self.compensations));
        for compensation in compensations.into_iter().rev() {
            if let Err(defect) = catch_unwind(compensation(cause.clone())).await {
                cause = cause.combine(Cause::die(defect));
            }
        }
        cause
    }
}

/// An activity in progress, until dropped.
struct Entered<'a> {
    state: &'a InstanceState,
    name: String,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.state.activities.send_modify(|activities| {
            if let Some(at) = activities.iter().position(|name| *name == self.name) {
                activities.remove(at);
            }
        });
        self.state
            .engine
            .set_activities(&self.state.execution_id, &self.state.activities.borrow());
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
        let state = &self.state;
        let engine = &state.engine;
        let key = format!("{name}/1");
        if let Some(stored) =
            or_die(storage::load_activity(&engine.sql, &state.execution_id, &key).await)
        {
            return into_result(decode_stored(&stored));
        }
        // A pending interrupt replays only to rebuild compensations: no new activity runs.
        if engine.interrupt_pending(&state.execution_id).await {
            match state.suspend().await {}
        }
        let entered = state.enter(name);
        let exit: Exit<A, E> = match catch_unwind(execute).await {
            Ok(result) => result.into(),
            Err(defect) => Exit::die(defect),
        };
        if state.suspend_on_failure
            && let Exit::Failure { cause } = exit
        {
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
            match state.suspend().await {}
        }
        let text = serde_json::to_string(&exit).unwrap_or_else(schema_defect);
        or_die(storage::save_activity(&engine.sql, &state.execution_id, &key, &text).await);
        drop(entered);
        into_result(exit)
    }

    /// `Activity.idempotencyKey(name)`: a key for an outside call made in an activity, the same
    /// on every run of this execution, so the outside service can drop a repeat.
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
        let deferred = DurableDeferred::<(), Never>::make(format!("DurableClock/{name}"));
        let wake_up = now_millis() + duration.as_nanos().div_ceil(1_000_000) as i64;
        let clock = ClockRow {
            execution_id: self.state.execution_id.clone(),
            name: name.to_owned(),
            deferred_name: deferred.name.clone(),
            wake_up,
        };
        or_die(storage::save_clock(&engine.sql, &clock).await);
        engine.arm_clock(clock);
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
        let engine = &self.state.engine;
        let stored = or_die(
            storage::load_deferred(&engine.sql, &self.state.execution_id, &deferred.name).await,
        );
        match stored {
            Some(text) => into_result(decode_stored(&text)),
            None => match self.state.suspend().await {},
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

/// A storage failure is a defect, as in Effect's engines once their retries run out.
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
