//! `rsfx::workflow`: runs replay stored activities, survive a killed process, suspend on failure,
//! compensate and interrupt as Effect's durable engines do.

extern crate rsfx_core as rsfx;

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use proxy_rpcs::{Busy, FlakyError};
use rsfx::cron::Cron;
use rsfx::rpc::{Failure, RpcClient, RpcError, RpcServer, rpc, rpc_group};
use rsfx::schedule::{Options, Schedule};
use rsfx::sql::SqlClient;
use rsfx::workflow::{
    BeforeStart, CAPTURE_DEFECTS, DurableDeferred, RunStatus, SUSPEND_ON_COMPENSATION_FAILURE,
    SUSPEND_ON_FAILURE, Workflow, WorkflowEngine, WorkflowResult, WorkflowRun, execution_id,
    workflow_proxy,
};
use rsfx::{Cause, Exit, Fiber, Never, Reason};
use serde::{Deserialize, Serialize};
use sqlx::Sqlite;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tokio::sync::Notify;

/// A database file of its own, removed on drop.
struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("rsfx-workflow-{name}-{}.db", std::process::id()));
        let db = Self(path);
        db.remove();
        db
    }

    async fn client(&self) -> SqlClient<Sqlite> {
        client(&self.0).await
    }

    fn remove(&self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        self.remove();
    }
}

async fn client(path: &std::path::Path) -> SqlClient<Sqlite> {
    // As `rsfx::sql_sqlite` opens one: WAL, on one connection.
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    SqlClient::new(
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap(),
    )
}

/// What the activities did, in order.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self, entry: &str) -> usize {
        self.entries().iter().filter(|e| *e == entry).count()
    }
}

/// Waits until the engine's runs pass `done`.
async fn until(engine: &WorkflowEngine, done: impl Fn(&BTreeMap<String, WorkflowRun>) -> bool) {
    let mut changes = engine.runs().changes();
    let wait = async {
        while let Some(runs) = changes.next().await {
            if done(&runs) {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .expect("the runs reached the state in time");
}

fn status(runs: &BTreeMap<String, WorkflowRun>, id: &str) -> Option<RunStatus> {
    runs.get(id).map(|run| run.status.clone())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct StepFailed {
    step: String,
}

#[derive(Serialize, Deserialize)]
struct Steps {
    id: String,
}

impl Workflow for Steps {
    const TAG: &'static str = "Steps";
    type Success = i64;
    type Error = StepFailed;
}

#[tokio::test]
async fn a_completed_execution_replays_its_result_without_running_again() {
    let db = TempDb::new("complete");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|steps: &Steps| steps.id.clone(), {
            let log = log.clone();
            move |_: Steps, workflow| {
                let log = log.clone();
                async move {
                    let one = workflow
                        .activity("one", async {
                            log.push("one");
                            Ok::<i64, StepFailed>(1)
                        })
                        .await?;
                    let two = workflow
                        .activity("two", async {
                            log.push("two");
                            Ok::<i64, StepFailed>(2)
                        })
                        .await?;
                    Ok(one + two)
                }
            }
        })
        .await;

    let order = || Steps { id: "a".into() };
    assert_eq!(engine.execute(order()).await, Ok(3));
    assert_eq!(engine.execute(order()).await, Ok(3));
    assert_eq!(log.entries(), ["one", "two"]);

    let id = engine.execution_id(&order());
    assert_eq!(id, execution_id::<Steps>("a"));
    assert_eq!(
        engine.poll::<Steps>(&id).await,
        Some(WorkflowResult::Complete {
            exit: Exit::succeed(3)
        })
    );
    assert!(engine.runs().get().is_empty());
}

/// The workflow the crash test runs, in the child that is killed and in the parent after it.
/// `three` makes an outside charge keyed by its idempotency key, then, in the child, hangs
/// until the process is killed, before its result is stored.
async fn register_crashing(engine: &WorkflowEngine, sql: SqlClient<Sqlite>, hang: bool) {
    sqlx::query("CREATE TABLE IF NOT EXISTS effects (name TEXT NOT NULL, key TEXT)")
        .execute(&sql)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE IF NOT EXISTS charges (key TEXT PRIMARY KEY)")
        .execute(&sql)
        .await
        .unwrap();
    let effect = |sql: SqlClient<Sqlite>, name: &'static str, key: Option<String>| async move {
        sqlx::query("INSERT INTO effects (name, key) VALUES (?, ?)")
            .bind(name)
            .bind(key)
            .execute(&sql)
            .await
            .unwrap();
    };
    engine
        .register(
            |steps: &Steps| steps.id.clone(),
            move |_: Steps, workflow| {
                let sql = sql.clone();
                async move {
                    let one = workflow
                        .activity("one", async {
                            effect(sql.clone(), "one", None).await;
                            Ok::<i64, StepFailed>(1)
                        })
                        .await?;
                    let two = workflow
                        .activity("two", async {
                            effect(sql.clone(), "two", None).await;
                            Ok::<i64, StepFailed>(2)
                        })
                        .await?;
                    let key = workflow.idempotency_key("charge");
                    let three = workflow
                        .activity("three", async {
                            // The outside service drops a repeat of a key it has seen.
                            sqlx::query("INSERT OR IGNORE INTO charges (key) VALUES (?)")
                                .bind(&key)
                                .execute(&sql)
                                .await
                                .unwrap();
                            effect(sql.clone(), "three", Some(key.clone())).await;
                            if hang {
                                println!("STOPPING");
                                std::future::pending::<()>().await;
                            }
                            Ok::<i64, StepFailed>(3)
                        })
                        .await?;
                    Ok(one + two + three)
                }
            },
        )
        .await;
}

/// The killed process of `a_run_killed_mid_way_finishes_after_a_restart`. Does nothing unless
/// that test starts it.
#[test]
fn crash_child() {
    let Ok(path) = std::env::var("RSFX_WORKFLOW_CRASH_DB") else {
        return;
    };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let sql = client(path.as_ref()).await;
        let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
        register_crashing(&engine, sql, true).await;
        engine.execute_discard(Steps { id: "order".into() }).await;
        std::future::pending::<()>().await;
    });
}

#[tokio::test]
async fn a_run_killed_mid_way_finishes_after_a_restart() {
    let db = TempDb::new("crash");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["crash_child", "--exact", "--nocapture", "--test-threads=1"])
        .env("RSFX_WORKFLOW_CRASH_DB", &db.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let stopping = tokio::task::spawn_blocking(move || {
        stdout
            .lines()
            .any(|line| line.is_ok_and(|line| line.contains("STOPPING")))
    });
    assert!(stopping.await.unwrap(), "the child reached activity three");
    // Killed, not stopped: nothing in the child runs after this.
    child.kill().unwrap();
    child.wait().unwrap();

    let sql = db.client().await;
    let id = execution_id::<Steps>("order");
    let row: (Option<String>, i64) = sqlx::query_as(
        "SELECT result, resume_pending FROM workflow_executions WHERE execution_id = ?",
    )
    .bind(&id)
    .fetch_one(&sql)
    .await
    .unwrap();
    assert_eq!(row, (None, 2), "the killed run left a replay owed");

    // Registering the workflow replays the execution before anything calls it.
    let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
    register_crashing(&engine, sql.clone(), false).await;
    assert!(engine.runs().get().contains_key(&id) || engine.poll::<Steps>(&id).await.is_some());
    assert_eq!(engine.execute(Steps { id: "order".into() }).await, Ok(6));

    let effects: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT name, key FROM effects ORDER BY rowid")
            .fetch_all(&sql)
            .await
            .unwrap();
    let names: Vec<&str> = effects.iter().map(|(name, _)| name.as_str()).collect();
    // `one` and `two` stored their results before the kill, so they never ran again. `three`
    // was killed before its result was stored, so it ran again, with the same key.
    assert_eq!(names, ["one", "two", "three", "three"]);
    assert_eq!(effects[2].1, effects[3].1);
    let charges: i64 = sqlx::query_scalar("SELECT count(*) FROM charges")
        .fetch_one(&sql)
        .await
        .unwrap();
    assert_eq!(charges, 1, "the repeated charge was dropped by its key");
}

#[derive(Serialize, Deserialize)]
struct Flaky {
    id: String,
}

impl Workflow for Flaky {
    const TAG: &'static str = "Flaky";
    type Success = String;
    type Error = StepFailed;
    const ANNOTATIONS: &'static [(&'static str, &'static str)] = &[(SUSPEND_ON_FAILURE, "true")];
}

#[tokio::test]
async fn a_failure_suspends_and_resume_runs_the_failed_step_again() {
    let db = TempDb::new("suspend");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|flaky: &Flaky| flaky.id.clone(), {
            let log = log.clone();
            move |_: Flaky, workflow| {
                let log = log.clone();
                async move {
                    workflow
                        .activity("prepare", async {
                            log.push("prepare");
                            Ok::<(), StepFailed>(())
                        })
                        .await?;
                    workflow
                        .activity("fetch", async {
                            log.push("fetch");
                            match log.count("fetch") {
                                1 => Err(StepFailed {
                                    step: "fetch".into(),
                                }),
                                _ => Ok("fetched".to_string()),
                            }
                        })
                        .await
                }
            }
        })
        .await;

    let id = engine.execute_discard(Flaky { id: "f".into() }).await;
    let failed = |runs: &BTreeMap<String, WorkflowRun>| {
        matches!(
            status(runs, &id),
            Some(RunStatus::Suspended { failed: true, .. })
        )
    };
    until(&engine, failed).await;
    let Some(WorkflowResult::Suspended {
        cause: Some(cause),
        failed: Some(true),
    }) = engine.poll::<Flaky>(&id).await
    else {
        panic!("the failure suspended the run");
    };
    assert!(
        cause.has_dies(),
        "the failure is kept as a defect, as Effect keeps it"
    );
    assert_eq!(log.entries(), ["prepare", "fetch"]);

    engine.resume(&id).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    assert_eq!(
        engine.poll::<Flaky>(&id).await,
        Some(WorkflowResult::Complete {
            exit: Exit::succeed("fetched".to_string())
        })
    );
    assert_eq!(log.entries(), ["prepare", "fetch", "fetch"]);
}

/// Registers a workflow of one step, retried as `policy` says, that logs `run` for each run of the
/// body and its number for each attempt. The step fails until attempt `succeeds_at`.
async fn register_retry<W>(
    engine: &WorkflowEngine,
    key: fn(&W) -> String,
    policy: fn() -> Options<StepFailed>,
    succeeds_at: u32,
    log: &Log,
) where
    W: Workflow<Success = String, Error = StepFailed>,
{
    let log = log.clone();
    engine
        .register(key, move |_: W, workflow| {
            let log = log.clone();
            async move {
                log.push("run");
                workflow
                    .activity_retry("step", policy(), |attempt| {
                        log.push(attempt.to_string());
                        std::future::ready(match attempt >= succeeds_at {
                            true => Ok("done".to_string()),
                            false => Err(StepFailed {
                                step: attempt.to_string(),
                            }),
                        })
                    })
                    .await
            }
        })
        .await;
}

fn flaky_key(flaky: &Flaky) -> String {
    flaky.id.clone()
}

fn failed(runs: &BTreeMap<String, WorkflowRun>, id: &str) -> bool {
    matches!(
        status(runs, id),
        Some(RunStatus::Suspended { failed: true, .. })
    )
}

#[tokio::test]
async fn a_retried_activity_succeeds_without_suspending_on_its_failures() {
    let db = TempDb::new("retry");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    register_retry(&engine, flaky_key, || Options::new().times(3), 3, &log).await;
    assert_eq!(
        engine.execute(Flaky { id: "r".into() }).await,
        Ok("done".to_string())
    );
    assert_eq!(log.entries(), ["run", "1", "2", "3"]);
}

#[tokio::test]
async fn an_exhausted_retry_suspends_and_a_resume_continues_only_if_the_policy_allows_more() {
    let db = TempDb::new("retry-exhausted");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    register_retry(&engine, flaky_key, || Options::new().times(2), 4, &log).await;
    let id = engine.execute_discard(Flaky { id: "r".into() }).await;
    until(&engine, |runs| failed(runs, &id)).await;
    assert_eq!(log.entries(), ["run", "1", "2", "3"]);

    // The stored failures replay, so no attempt runs again.
    engine.resume(&id).await;
    until(&engine, |runs| failed(runs, &id) && log.count("run") == 2).await;
    assert_eq!(log.entries(), ["run", "1", "2", "3", "run"]);

    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    register_retry(&engine, flaky_key, || Options::new().times(3), 4, &log).await;
    engine.resume(&id).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    assert_eq!(log.count("4"), 1);
    assert_eq!(log.count("1"), 1);
}

#[tokio::test]
async fn a_retry_schedule_continues_across_suspensions_from_its_stored_times() {
    let db = TempDb::new("retry-schedule");
    let sql = db.client().await;
    let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
    let log = Log::default();
    // Every wait suspends the run. A replay that asked the clock again instead of using the stored
    // times would see no time pass, so `up_to_duration` would never end the retry.
    let policy = || {
        Schedule::exponential(Duration::from_millis(100))
            .up_to_duration(Duration::from_millis(250))
            .into()
    };
    register_retry(
        &engine,
        |steps: &Retried| steps.id.clone(),
        policy,
        99,
        &log,
    )
    .await;
    let result = engine.execute(Retried { id: "r".into() });
    let result = tokio::time::timeout(Duration::from_secs(20), result)
        .await
        .expect("the retry ended");

    let failed_at: Vec<i64> = sqlx::query_scalar(
        "SELECT CAST(json_extract(exit, '$.value') AS INTEGER) FROM workflow_activities
         WHERE key LIKE 'Activity.retry/%' ORDER BY key",
    )
    .fetch_all(&sql)
    .await
    .unwrap();
    // A slow machine may need fewer attempts to pass 250 ms, so the times say how many are right.
    let attempts = 1 + failed_at
        .iter()
        .position(|at| at - failed_at[0] > 250)
        .expect("the retry ended past its duration");
    assert_eq!(failed_at.len(), attempts);
    let step = attempts.to_string();
    assert_eq!(result, Err(StepFailed { step }));
    let each_once: Vec<String> = (1..=attempts)
        .flat_map(|attempt| ["run".to_string(), attempt.to_string()])
        .collect();
    assert_eq!(log.entries(), each_once);
    for (at, pair) in failed_at.windows(2).enumerate() {
        let wait = pair[1] - pair[0];
        assert!(wait >= 100 << at, "wait {at} was {wait} ms");
    }
}

/// The schedule stops on its own jittered delay, so a replay that drew other numbers would stop
/// before an attempt that ran.
#[tokio::test]
async fn a_replay_repeats_the_jitter_of_the_first_run() {
    let db = TempDb::new("retry-jitter");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|steps: &Retried| steps.id.clone(), {
            let log = log.clone();
            move |steps: Retried, workflow| {
                let log = log.clone();
                async move {
                    let policy = Schedule::exponential(Duration::from_millis(4))
                        .jittered()
                        .r#while(|meta| meta.duration <= Duration::from_millis(8));
                    let last = workflow
                        .activity_retry("step", policy, |attempt| {
                            log.push(steps.id.clone());
                            let failed = StepFailed {
                                step: attempt.to_string(),
                            };
                            std::future::ready(Err::<String, _>(failed))
                        })
                        .await;
                    // Suspends, so the attempts are decided once more.
                    workflow.sleep("after", Duration::from_millis(1)).await;
                    last
                }
            }
        })
        .await;
    let mut ends = HashSet::new();
    for id in 0..40 {
        let id = id.to_string();
        let result = engine.execute(Retried { id: id.clone() }).await;
        let step = log.count(&id).to_string();
        assert_eq!(result, Err(StepFailed { step: step.clone() }), "run {id}");
        ends.insert(step);
    }
    assert!(ends.len() > 1, "each execution draws its own jitter");
}

/// The first attempt fails 400 ms before a match, a short enough wait, and the second 800 ms before
/// one. A replay that asked the clock would find the first wait too long.
#[tokio::test]
async fn a_replay_of_a_cron_retry_sees_the_time_of_the_first_run() {
    let db = TempDb::new("retry-cron");
    let sql = db.client().await;
    let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
    let log = Log::default();
    engine
        .register(|steps: &Retried| steps.id.clone(), {
            let log = log.clone();
            move |_: Retried, workflow| {
                let log = log.clone();
                async move {
                    let every_second = Cron::parse("* * * * * *", chrono_tz::UTC).unwrap();
                    let policy = Schedule::cron(every_second)
                        .r#while(|meta| meta.duration <= Duration::from_millis(500));
                    let last = workflow
                        .activity_retry("step", policy, |attempt| {
                            log.push("step");
                            async move {
                                until_millisecond(if attempt == 1 { 600 } else { 200 }).await;
                                let step = attempt.to_string();
                                Err::<String, _>(StepFailed { step })
                            }
                        })
                        .await;
                    // Suspends, so the attempts are decided once more.
                    workflow.sleep("after", Duration::from_millis(1)).await;
                    last
                }
            }
        })
        .await;
    let result = engine.execute(Retried { id: "r".into() }).await;
    let attempts = log.count("step");
    let step = attempts.to_string();
    assert_eq!(result, Err(StepFailed { step }));
    // The replay after a wait is the first to decide again, before the attempt it waited for.
    let waits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workflow_clocks WHERE name LIKE 'Activity.retry/%'",
    )
    .fetch_one(&sql)
    .await
    .unwrap();
    assert_eq!(waits, attempts as i64 - 1, "an attempt follows every wait");
}

/// Waits until the clock is `millisecond` into a second.
async fn until_millisecond(millisecond: u32) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let wait = (1000 + millisecond - now.subsec_millis()) % 1000;
    tokio::time::sleep(Duration::from_millis(wait.into())).await;
}

#[tokio::test]
async fn a_retry_policy_sees_an_error_as_it_is_stored() {
    #[derive(Serialize, Deserialize)]
    struct Offline {
        #[serde(skip)]
        retryable: bool,
    }
    let db = TempDb::new("retry-stored-error");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|steps: &Retried| steps.id.clone(), {
            let log = log.clone();
            move |_: Retried, workflow| {
                let log = log.clone();
                async move {
                    let policy = Options::new()
                        .schedule(Schedule::recurs(3))
                        .r#while(|offline: &Offline| offline.retryable);
                    let step = workflow.activity_retry("step", policy, |attempt| {
                        log.push(attempt.to_string());
                        std::future::ready(Err::<String, _>(Offline { retryable: true }))
                    });
                    step.await.map_err(|offline| StepFailed {
                        step: offline.retryable.to_string(),
                    })
                }
            }
        })
        .await;
    let result = engine.execute(Retried { id: "r".into() }).await;
    let step = "false".to_owned();
    assert_eq!(result, Err(StepFailed { step }));
    // A replay reads the stored error, which would stop after the first attempt.
    assert_eq!(log.entries(), ["1"]);
}

#[tokio::test]
async fn a_defect_in_a_retried_activity_is_not_retried() {
    let db = TempDb::new("retry-defect");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|steps: &Retried| steps.id.clone(), {
            let log = log.clone();
            move |_: Retried, workflow| {
                let log = log.clone();
                async move {
                    let step = workflow.activity_retry("step", Schedule::forever(), |_| async {
                        log.push("step");
                        rsfx::die("broken")
                    });
                    step.await
                }
            }
        })
        .await;
    let id = engine.execute_discard(Retried { id: "r".into() }).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    let Some(WorkflowResult::Complete {
        exit: Exit::Failure { cause },
    }) = engine.poll::<Retried>(&id).await
    else {
        panic!("the defect ended the workflow");
    };
    assert!(cause.has_dies());
    assert_eq!(log.entries(), ["step"]);
}

#[derive(Serialize, Deserialize)]
struct Retried {
    id: String,
}

impl Workflow for Retried {
    const TAG: &'static str = "Retried";
    type Success = String;
    type Error = StepFailed;
}

#[derive(Serialize, Deserialize)]
struct Trip {
    id: String,
}

impl Workflow for Trip {
    const TAG: &'static str = "Trip";
    type Success = ();
    type Error = StepFailed;
}

#[tokio::test]
async fn a_failed_workflow_runs_its_compensations_last_first() {
    let db = TempDb::new("compensate");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let log = log.clone();
            move |_: Trip, workflow| {
                let log = log.clone();
                async move {
                    for booking in ["flight", "hotel"] {
                        let book = workflow.activity(booking, {
                            let log = log.clone();
                            async move {
                                log.push(booking);
                                Ok::<String, StepFailed>(format!("{booking}-1"))
                            }
                        });
                        let log = log.clone();
                        workflow
                            .with_compensation(book, move |id: String, cause: Cause<StepFailed>| {
                                let failed = matches!(
                                    cause.squash(),
                                    Reason::Fail { error } if error.step == "pay"
                                );
                                async move { log.push(format!("cancel {id} after pay: {failed}")) }
                            })
                            .await?;
                    }
                    workflow
                        .activity("pay", async {
                            Err::<(), _>(StepFailed { step: "pay".into() })
                        })
                        .await
                }
            }
        })
        .await;

    let failed = engine.execute(Trip { id: "t".into() }).await;
    assert_eq!(failed, Err(StepFailed { step: "pay".into() }));
    assert_eq!(
        log.entries(),
        [
            "flight",
            "hotel",
            "cancel hotel-1 after pay: true",
            "cancel flight-1 after pay: true"
        ]
    );
}

#[tokio::test]
async fn an_interrupt_stops_at_the_next_activity_and_compensates() {
    let db = TempDb::new("interrupt");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let gate = Arc::new(Notify::new());
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let log = log.clone();
            let gate = Arc::clone(&gate);
            move |_: Trip, workflow| {
                let log = log.clone();
                let gate = Arc::clone(&gate);
                async move {
                    let reserve = workflow.activity("reserve", {
                        let log = log.clone();
                        async move {
                            log.push("reserve");
                            Ok::<(), StepFailed>(())
                        }
                    });
                    let release = log.clone();
                    workflow
                        .with_compensation(reserve, move |(), cause| async move {
                            release.push(format!(
                                "release, interrupted: {}",
                                cause.is_interrupted_only()
                            ));
                        })
                        .await?;
                    workflow
                        .activity("wait", async {
                            gate.notified().await;
                            log.push("wait");
                            Ok::<(), StepFailed>(())
                        })
                        .await?;
                    workflow
                        .activity("after", async {
                            log.push("after");
                            Ok::<(), StepFailed>(())
                        })
                        .await
                }
            }
        })
        .await;

    let execute = Fiber::spawn({
        let engine = engine.clone();
        async move { Ok::<_, Never>(engine.execute(Trip { id: "i".into() }).await) }
    });
    let id = execution_id::<Trip>("i");
    until(&engine, |runs| {
        runs.get(&id).is_some_and(|run| run.activities == ["wait"])
    })
    .await;
    engine.interrupt(&id).await;
    gate.notify_one();

    // The caller of `execute` sees the interrupt, as an Effect caller does.
    let Exit::Failure { cause } = execute.join().await else {
        panic!("the execution was interrupted");
    };
    assert!(cause.is_interrupted_only());
    let Some(WorkflowResult::Complete {
        exit: Exit::Failure { cause },
    }) = engine.poll::<Trip>(&id).await
    else {
        panic!("the interrupt completed the execution");
    };
    assert!(cause.is_interrupted_only());
    assert_eq!(
        log.entries(),
        ["reserve", "wait", "release, interrupted: true"]
    );
}

#[tokio::test]
async fn an_unsafe_interrupt_ends_the_activity_in_progress_and_compensates() {
    let db = TempDb::new("interrupt-unsafe");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let log = log.clone();
            move |_: Trip, workflow| {
                let log = log.clone();
                async move {
                    let reserve = workflow.activity("reserve", async { Ok::<(), StepFailed>(()) });
                    let release = log.clone();
                    workflow
                        .with_compensation(reserve, move |(), _| async move {
                            release.push("release");
                        })
                        .await?;
                    workflow
                        .activity("hang", std::future::pending::<Result<(), StepFailed>>())
                        .await?;
                    log.push("after");
                    Ok(())
                }
            }
        })
        .await;

    let id = engine.execute_discard(Trip { id: "u".into() }).await;
    until(&engine, |runs| {
        runs.get(&id).is_some_and(|run| run.activities == ["hang"])
    })
    .await;
    assert_eq!(
        engine
            .payload::<Trip>(&id)
            .await
            .unwrap()
            .map(|trip| trip.id),
        Some("u".into())
    );
    assert!(engine.payload::<Steps>(&id).await.unwrap().is_none());
    engine.interrupt_unsafe(&id).await;

    let execute = Fiber::spawn({
        let engine = engine.clone();
        async move { Ok::<_, Never>(engine.execute(Trip { id: "u".into() }).await) }
    });
    let Exit::Failure { cause } = execute.join().await else {
        panic!("the execution was interrupted");
    };
    assert!(cause.is_interrupted_only());
    assert_eq!(log.entries(), ["release"]);
}

#[tokio::test]
async fn an_unsafe_interrupt_during_a_replay_still_compensates_every_stored_step() {
    let db = TempDb::new("interrupt-unsafe-replay");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let replaying = Arc::new(Notify::new());
    engine
        .register(|flaky: &Flaky| flaky.id.clone(), {
            let (log, runs, replaying) = (log.clone(), Arc::clone(&runs), Arc::clone(&replaying));
            move |_: Flaky, workflow| {
                let (log, runs) = (log.clone(), Arc::clone(&runs));
                let replaying = Arc::clone(&replaying);
                async move {
                    let run = runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if run == 2 {
                        // The resumed run is cut here, before its replay rebuilds a compensation.
                        log.push("replaying");
                        replaying.notify_one();
                        std::future::pending::<()>().await;
                    }
                    let reserve = workflow.activity("reserve", async { Ok::<(), StepFailed>(()) });
                    let release = log.clone();
                    workflow
                        .with_compensation(reserve, move |(), _| async move {
                            release.push("release");
                        })
                        .await?;
                    workflow
                        .activity("fail", async {
                            Err::<String, _>(StepFailed {
                                step: "fail".into(),
                            })
                        })
                        .await
                }
            }
        })
        .await;

    let id = engine.execute_discard(Flaky { id: "r".into() }).await;
    until(&engine, |runs| {
        matches!(
            status(runs, &id),
            Some(RunStatus::Suspended { failed: true, .. })
        )
    })
    .await;
    engine.resume(&id).await;
    replaying.notified().await;
    engine.interrupt_unsafe(&id).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    assert_eq!(log.entries(), ["replaying", "release"]);
}

#[tokio::test]
async fn a_repeated_unsafe_interrupt_leaves_the_compensating_replay_alone() {
    let db = TempDb::new("interrupt-unsafe-repeat");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (replaying, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let (log, runs) = (log.clone(), Arc::clone(&runs));
            let (replaying, go) = (Arc::clone(&replaying), Arc::clone(&go));
            move |_: Trip, workflow| {
                let (log, runs) = (log.clone(), Arc::clone(&runs));
                let (replaying, go) = (Arc::clone(&replaying), Arc::clone(&go));
                async move {
                    let run = runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if run == 2 {
                        // The interrupt's replay waits here, before it rebuilds a compensation.
                        replaying.notify_one();
                        go.notified().await;
                    }
                    let reserve = workflow.activity("reserve", async { Ok::<(), StepFailed>(()) });
                    let release = log.clone();
                    workflow
                        .with_compensation(reserve, move |(), _| async move {
                            release.push("release");
                        })
                        .await?;
                    workflow
                        .activity("hang", std::future::pending::<Result<(), StepFailed>>())
                        .await
                }
            }
        })
        .await;

    let id = engine.execute_discard(Trip { id: "d".into() }).await;
    until(&engine, |runs| {
        runs.get(&id).is_some_and(|run| run.activities == ["hang"])
    })
    .await;
    engine.interrupt_unsafe(&id).await;
    replaying.notified().await;
    engine.interrupt_unsafe(&id).await;
    go.notify_one();
    until(&engine, |runs| !runs.contains_key(&id)).await;
    assert_eq!(log.entries(), ["release"]);
}

#[tokio::test]
async fn an_unsafe_interrupt_right_after_the_start_ends_the_run_in_its_first_step() {
    let db = TempDb::new("interrupt-unsafe-start");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let gate = Arc::new(Notify::new());
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let (log, gate) = (log.clone(), Arc::clone(&gate));
            move |_: Trip, workflow| {
                let (log, gate) = (log.clone(), Arc::clone(&gate));
                async move {
                    workflow
                        .activity("reserve", async {
                            gate.notified().await;
                            log.push("reserve");
                            Ok::<(), StepFailed>(())
                        })
                        .await
                }
            }
        })
        .await;

    // The run may not have started, or may wait in its step: the cut ends it either way.
    let id = engine.execute_discard(Trip { id: "s".into() }).await;
    engine.interrupt_unsafe(&id).await;
    gate.notify_one();
    let Exit::Failure { cause } = Fiber::spawn({
        let engine = engine.clone();
        async move { Ok::<_, Never>(engine.execute(Trip { id: "s".into() }).await) }
    })
    .join()
    .await
    else {
        panic!("the execution was interrupted");
    };
    assert!(cause.is_interrupted_only());
    assert!(log.entries().is_empty());
}

#[derive(Serialize, Deserialize)]
struct Cleanup {
    id: String,
}

impl Workflow for Cleanup {
    const TAG: &'static str = "Cleanup";
    type Success = ();
    type Error = StepFailed;
    const ANNOTATIONS: &'static [(&'static str, &'static str)] =
        &[(SUSPEND_ON_COMPENSATION_FAILURE, "true")];
}

/// Registers `W` as a run that reserves, then hangs, and whose release dies on its first attempt.
async fn register_failing_release<W>(engine: &WorkflowEngine, key: fn(&W) -> String, log: &Log)
where
    W: Workflow<Success = (), Error = StepFailed> + Serialize + serde::de::DeserializeOwned,
{
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    engine
        .register(key, {
            let log = log.clone();
            move |_: W, workflow| {
                let (log, attempts) = (log.clone(), Arc::clone(&attempts));
                async move {
                    let reserve = workflow.activity("reserve", async { Ok::<(), StepFailed>(()) });
                    workflow
                        .with_compensation(reserve, move |(), _| async move {
                            let attempt =
                                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            log.push(format!("release {attempt}"));
                            if attempt == 1 {
                                rsfx::die("the release failed");
                            }
                        })
                        .await?;
                    workflow
                        .activity("hang", std::future::pending::<Result<(), StepFailed>>())
                        .await
                }
            }
        })
        .await;
}

#[tokio::test]
async fn a_compensation_that_dies_ends_the_run_failed_for_good() {
    let db = TempDb::new("compensation-dies");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    register_failing_release(&engine, |trip: &Trip| trip.id.clone(), &log).await;

    let id = engine.execute_discard(Trip { id: "c".into() }).await;
    until(&engine, |runs| {
        runs.get(&id).is_some_and(|run| run.activities == ["hang"])
    })
    .await;
    engine.interrupt_unsafe(&id).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    let Some(WorkflowResult::Complete {
        exit: Exit::Failure { cause },
    }) = engine.poll::<Trip>(&id).await
    else {
        panic!("the run ended failed");
    };
    assert!(cause.has_dies());
    engine.interrupt_unsafe(&id).await;
    engine.resume(&id).await;
    assert_eq!(log.entries(), ["release 1"]);
}

#[tokio::test]
async fn with_suspend_on_compensation_failure_a_failed_compensation_waits_to_run_again() {
    let db = TempDb::new("compensation-suspends");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    register_failing_release(&engine, |cleanup: &Cleanup| cleanup.id.clone(), &log).await;

    let id = engine.execute_discard(Cleanup { id: "c".into() }).await;
    until(&engine, |runs| {
        runs.get(&id).is_some_and(|run| run.activities == ["hang"])
    })
    .await;
    engine.interrupt_unsafe(&id).await;
    until(&engine, |runs| {
        matches!(
            status(runs, &id),
            Some(RunStatus::Suspended { failed: true, .. })
        )
    })
    .await;
    assert!(engine.poll::<Cleanup>(&id).await.is_none());
    engine.resume(&id).await;
    until(&engine, |runs| !runs.contains_key(&id)).await;
    assert_eq!(log.entries(), ["release 1", "release 2"]);
    let Some(WorkflowResult::Complete { exit }) = engine.poll::<Cleanup>(&id).await else {
        panic!("the run completed");
    };
    let Exit::Failure { cause } = exit else {
        panic!("the run was interrupted");
    };
    assert!(cause.is_interrupted_only());
}

#[derive(Serialize, Deserialize)]
struct Approval {
    id: String,
}

impl Workflow for Approval {
    const TAG: &'static str = "Approval";
    type Success = String;
    type Error = Never;
}

#[tokio::test]
async fn a_durable_clock_and_deferred_suspend_the_run_until_they_complete() {
    let db = TempDb::new("deferred");
    // Every sleep is a durable clock by default, as on Effect's Cloudflare engine.
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let decision = DurableDeferred::<String>::make("decision");
    engine
        .register(|approval: &Approval| approval.id.clone(), {
            let log = log.clone();
            let decision = decision.clone();
            move |_: Approval, workflow| {
                let log = log.clone();
                let decision = decision.clone();
                async move {
                    workflow
                        .activity("ask", async {
                            log.push("ask");
                            Ok::<(), Never>(())
                        })
                        .await?;
                    workflow.sleep("cool-off", Duration::from_millis(30)).await;
                    workflow.await_deferred(&decision).await
                }
            }
        })
        .await;

    let id = engine.execute_discard(Approval { id: "a".into() }).await;
    until(&engine, |runs| {
        matches!(
            status(runs, &id),
            Some(RunStatus::Suspended { failed: false, .. })
        )
    })
    .await;
    engine
        .deferred_done(&id, &decision, Exit::succeed("approved".to_string()))
        .await;
    assert_eq!(
        engine.execute(Approval { id: "a".into() }).await,
        Ok("approved".to_string())
    );
    assert_eq!(log.entries(), ["ask"]);
}

#[tokio::test]
async fn steps_beside_a_suspension_run_to_their_end() {
    let db = TempDb::new("beside");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    let decision = DurableDeferred::<String>::make("decision");
    engine
        .register(|approval: &Approval| approval.id.clone(), {
            let log = log.clone();
            let decision = decision.clone();
            move |_: Approval, workflow| {
                let log = log.clone();
                let decision = decision.clone();
                async move {
                    let steps = async {
                        for step in ["pack", "label", "weigh"] {
                            let pushed = async {
                                log.push(step);
                                Ok::<(), Never>(())
                            };
                            workflow.activity(step, pushed).await?;
                        }
                        Ok(())
                    };
                    let (decided, packed) = tokio::join!(workflow.await_deferred(&decision), steps);
                    packed?;
                    decided
                }
            }
        })
        .await;

    let id = engine.execute_discard(Approval { id: "a".into() }).await;
    until(&engine, |runs| {
        matches!(status(runs, &id), Some(RunStatus::Suspended { .. }))
    })
    .await;
    assert_eq!(log.entries(), ["pack", "label", "weigh"]);
    engine
        .deferred_done(&id, &decision, Exit::succeed("approved".to_string()))
        .await;
    assert_eq!(
        engine.execute(Approval { id: "a".into() }).await,
        Ok("approved".to_string())
    );
    assert_eq!(log.entries(), ["pack", "label", "weigh"]);
}

#[tokio::test]
async fn a_deadline_ends_steps_that_follow_each_other() {
    let db = TempDb::new("deadline");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    engine
        .register(
            |approval: &Approval| approval.id.clone(),
            |_: Approval, workflow| async move {
                let polls = async {
                    for n in 0..u32::MAX {
                        let poll = async {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                            Ok::<(), Never>(())
                        };
                        let _ = workflow.activity(&format!("poll {n}"), poll).await;
                    }
                };
                tokio::select! {
                    () = workflow.sleep("deadline", Duration::from_millis(50)) => {}
                    () = polls => {}
                }
                Ok("timed out".to_string())
            },
        )
        .await;
    let result = engine.execute(Approval { id: "a".into() });
    let result = tokio::time::timeout(Duration::from_secs(20), result).await;
    assert_eq!(result, Ok(Ok("timed out".to_string())));
}

/// A caller that goes away halfway, as a client that disconnects does, at many points in time.
#[tokio::test]
async fn a_deferred_completes_whole_when_its_caller_goes_away() {
    let db = TempDb::new("caller");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let decision = DurableDeferred::<String>::make("decision");
    engine
        .register(|approval: &Approval| approval.id.clone(), {
            let decision = decision.clone();
            move |_: Approval, workflow| {
                let decision = decision.clone();
                async move { workflow.await_deferred(&decision).await }
            }
        })
        .await;
    let mut ids = Vec::new();
    for id in 0..60 {
        let id = id.to_string();
        ids.push(engine.execute_discard(Approval { id }).await);
    }
    until(&engine, |runs| {
        let suspended = |run: &WorkflowRun| matches!(run.status, RunStatus::Suspended { .. });
        runs.len() == ids.len() && runs.values().all(suspended)
    })
    .await;
    let approved = || Exit::succeed("approved".to_string());
    for (n, id) in ids.iter().enumerate() {
        let started = std::time::Instant::now();
        let mut done = std::pin::pin!(engine.deferred_done(id, &decision, approved()));
        while started.elapsed() < Duration::from_micros(100) * n as u32 {
            tokio::select! {
                biased;
                () = &mut done => break,
                () = tokio::task::yield_now() => {}
            }
        }
    }
    for id in &ids {
        engine.deferred_done(id, &decision, approved()).await;
    }
    until(&engine, |runs| runs.is_empty()).await;
}

/// A clock that fires as its run suspends starts a replay, which a stopped process must still
/// find owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replay_in_progress_is_always_owed_in_storage() {
    const RUNS: usize = 100;
    let db = TempDb::new("owed");
    let sql = db.client().await;
    let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
    engine
        .register(
            |approval: &Approval| approval.id.clone(),
            |approval: Approval, workflow| async move {
                // Many different waits, so some clocks fire just as their run suspends.
                let wait = 1 + approval.id.parse::<u64>().unwrap() % 20;
                workflow
                    .sleep("cool-off", Duration::from_millis(wait))
                    .await;
                workflow.activity("ship", std::future::pending()).await
            },
        )
        .await;
    for id in 0..RUNS {
        engine
            .execute_discard(Approval { id: id.to_string() })
            .await;
    }
    until(&engine, |runs| {
        let shipping = runs.values().filter(|run| run.activities == ["ship"]);
        shipping.count() == RUNS
    })
    .await;
    let forgotten: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_executions WHERE resume_pending = 0")
            .fetch_one(&sql)
            .await
            .unwrap();
    assert_eq!(forgotten, 0, "a restart would never finish these runs");
}

/// The workflow of `a_clock_and_deferred_outlive_a_restart`: it asks once, sleeps on a durable
/// clock, then waits for a decision.
async fn register_approval(engine: &WorkflowEngine, sql: SqlClient<Sqlite>) {
    sqlx::query("CREATE TABLE IF NOT EXISTS asks (n INTEGER)")
        .execute(&sql)
        .await
        .unwrap();
    engine
        .register(
            |approval: &Approval| approval.id.clone(),
            move |_: Approval, workflow| {
                let sql = sql.clone();
                async move {
                    workflow
                        .activity("ask", async {
                            sqlx::query("INSERT INTO asks VALUES (1)")
                                .execute(&sql)
                                .await
                                .unwrap();
                            Ok::<(), Never>(())
                        })
                        .await?;
                    workflow.sleep("cool-off", Duration::from_millis(300)).await;
                    let decision = DurableDeferred::<String>::make("decision");
                    workflow.await_deferred(&decision).await
                }
            },
        )
        .await;
}

/// The killed process of `a_clock_and_deferred_outlive_a_restart`. Does nothing unless that test
/// starts it.
#[test]
fn approval_child() {
    let Ok(path) = std::env::var("RSFX_WORKFLOW_APPROVAL_DB") else {
        return;
    };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let sql = client(path.as_ref()).await;
        let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
        register_approval(&engine, sql).await;
        let id = engine.execute_discard(Approval { id: "a".into() }).await;
        until(&engine, |runs| {
            matches!(status(runs, &id), Some(RunStatus::Suspended { .. }))
        })
        .await;
        println!("SUSPENDED");
        std::future::pending::<()>().await;
    });
}

#[tokio::test]
async fn a_clock_and_deferred_outlive_a_restart() {
    let db = TempDb::new("approval");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "approval_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("RSFX_WORKFLOW_APPROVAL_DB", &db.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let suspended = tokio::task::spawn_blocking(move || {
        stdout
            .lines()
            .any(|line| line.is_ok_and(|line| line.contains("SUSPENDED")))
    });
    assert!(suspended.await.unwrap(), "the child suspended on its clock");
    child.kill().unwrap();
    child.wait().unwrap();

    // The decision lands after the restart, before the workflow is registered again: the wake
    // it owes is stored with it, so registering replays the execution.
    let sql = db.client().await;
    let engine = WorkflowEngine::make(sql.clone()).await.unwrap();
    let id = execution_id::<Approval>("a");
    let decision = DurableDeferred::<String>::make("decision");
    engine
        .deferred_done(&id, &decision, Exit::succeed("approved".to_string()))
        .await;
    register_approval(&engine, sql.clone()).await;
    // The clock armed again from its stored wake-up, fired, and the decision was there.
    assert_eq!(
        engine.execute(Approval { id: "a".into() }).await,
        Ok("approved".to_string())
    );
    let asks: i64 = sqlx::query_scalar("SELECT count(*) FROM asks")
        .fetch_one(&sql)
        .await
        .unwrap();
    assert_eq!(asks, 1, "the stored ask was not asked again");
}

#[tokio::test]
async fn a_wake_racing_completion_does_not_replay_a_completed_execution() {
    let db = TempDb::new("race");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|trip: &Trip| trip.id.clone(), {
            let log = log.clone();
            move |trip: Trip, workflow| {
                let log = log.clone();
                async move {
                    let book = workflow.activity("book", async { Ok::<(), StepFailed>(()) });
                    workflow
                        .with_compensation(book, move |(), _| async move {
                            log.push(trip.id);
                        })
                        .await?;
                    Err(StepFailed { step: "pay".into() })
                }
            }
        })
        .await;

    let trips: Vec<String> = (0..50).map(|n| format!("t{n}")).collect();
    let mut wakes = Vec::new();
    for trip in &trips {
        let id = engine.execute_discard(Trip { id: trip.clone() }).await;
        for _ in 0..25 {
            let (engine, id) = (engine.clone(), id.clone());
            wakes.push(Fiber::<(), Never>::spawn(async move {
                engine.resume(&id).await;
                Ok(())
            }));
        }
    }
    for wake in wakes {
        assert_eq!(wake.join().await, Exit::succeed(()));
    }
    for trip in &trips {
        let failed = engine.execute(Trip { id: trip.clone() }).await;
        assert_eq!(failed, Err(StepFailed { step: "pay".into() }));
    }
    until(&engine, |runs| runs.is_empty()).await;
    for trip in &trips {
        assert_eq!(log.count(trip), 1, "{trip} compensated once");
    }
}

#[derive(Serialize, Deserialize)]
struct Fragile {
    id: String,
}

impl Workflow for Fragile {
    const TAG: &'static str = "Fragile";
    type Success = String;
    type Error = Never;
    const ANNOTATIONS: &'static [(&'static str, &'static str)] = &[(CAPTURE_DEFECTS, "false")];
}

#[tokio::test]
async fn without_capture_defects_a_defect_stores_no_result_and_resume_replays() {
    let db = TempDb::new("defects");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let log = Log::default();
    engine
        .register(|fragile: &Fragile| fragile.id.clone(), {
            let log = log.clone();
            move |_: Fragile, workflow| {
                let log = log.clone();
                async move {
                    workflow
                        .activity("load", async {
                            log.push("load");
                            if log.count("load") == 1 {
                                panic!("the disk was not ready");
                            }
                            Ok::<_, Never>("loaded".to_string())
                        })
                        .await
                }
            }
        })
        .await;

    let id = engine.execute_discard(Fragile { id: "f".into() }).await;
    until(&engine, |runs| {
        matches!(
            status(runs, &id),
            Some(RunStatus::Suspended { failed: true, .. })
        )
    })
    .await;
    // As in Effect, the defect is not the workflow's result: the replay is still owed.
    assert_eq!(engine.poll::<Fragile>(&id).await, None);
    engine.resume(&id).await;
    assert_eq!(
        engine.execute(Fragile { id: "f".into() }).await,
        Ok("loaded".to_string())
    );
    assert_eq!(log.entries(), ["load", "load"]);
}

/// The RPCs `WorkflowProxy` makes of `Steps`, and those of `Flaky`, whose contract adds a refusal
/// to the two that start it.
mod proxy_rpcs {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "_tag")]
    pub(super) struct Busy {
        pub(super) id: String,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(untagged)]
    pub(super) enum FlakyError {
        Busy(Busy),
        StepFailed(StepFailed),
    }

    impl From<Busy> for FlakyError {
        fn from(error: Busy) -> Self {
            Self::Busy(error)
        }
    }

    impl From<StepFailed> for FlakyError {
        fn from(error: StepFailed) -> Self {
            Self::StepFailed(error)
        }
    }

    #[rpc(success = i64, error = StepFailed)]
    #[derive(Serialize, Deserialize)]
    pub(super) struct Steps(pub(super) super::Steps);

    #[rpc(success = String)]
    #[derive(Serialize, Deserialize)]
    pub(super) struct StepsDiscard(pub(super) super::Steps);

    #[rpc]
    #[derive(Serialize, Deserialize)]
    pub(super) struct StepsResume {
        pub(super) execution_id: String,
    }

    #[rpc(success = String, error = FlakyError)]
    #[derive(Serialize, Deserialize)]
    pub(super) struct Flaky(pub(super) super::Flaky);

    #[rpc(success = String, error = Busy)]
    #[derive(Serialize, Deserialize)]
    pub(super) struct FlakyDiscard(pub(super) super::Flaky);

    #[rpc]
    #[derive(Serialize, Deserialize)]
    pub(super) struct FlakyResume {
        pub(super) execution_id: String,
    }
}

rpc_group!(struct ProxyRpcs {
    proxy_rpcs::Steps,
    proxy_rpcs::StepsDiscard,
    proxy_rpcs::StepsResume,
    proxy_rpcs::Flaky,
    proxy_rpcs::FlakyDiscard,
    proxy_rpcs::FlakyResume,
});

/// Refuses every new run while `busy`, and logs `asked` each time it is asked.
#[derive(Clone, Default)]
struct NotWhileBusy {
    busy: Arc<AtomicBool>,
    log: Log,
}

impl<E: From<Busy>> BeforeStart<Flaky, E> for NotWhileBusy {
    async fn before_start(&self, flaky: &Flaky) -> Result<(), Failure<E>> {
        self.log.push("asked");
        match self.busy.load(Ordering::Relaxed) {
            true => Err(Failure::Fail(
                Busy {
                    id: flaky.id.clone(),
                }
                .into(),
            )),
            false => Ok(()),
        }
    }
}

/// An engine whose `Flaky` runs fail once and then answer `done`, served with `before`.
async fn proxied<B>(
    db: &TempDb,
    before: impl FnOnce(&WorkflowEngine) -> B,
) -> (WorkflowEngine, RpcClient<ProxyRpcs>)
where
    B: BeforeStart<Flaky, FlakyError> + BeforeStart<Flaky, Busy>,
{
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    engine
        .register(
            |steps: &Steps| steps.id.clone(),
            |_: Steps, _| async { Ok(1) },
        )
        .await;
    let runs = Log::default();
    engine
        .register(flaky_key, move |_: Flaky, workflow| {
            let runs = runs.clone();
            async move {
                let step = async {
                    runs.push("run");
                    match runs.count("run") {
                        1 => Err(StepFailed { step: "one".into() }),
                        _ => Ok("done".to_string()),
                    }
                };
                workflow.activity("step", step).await
            }
        })
        .await;
    let server = RpcServer::builder::<ProxyRpcs>()
        .workflow(&engine, workflow_proxy!(proxy_rpcs::Steps))
        .workflow_with(&engine, workflow_proxy!(proxy_rpcs::Flaky), before(&engine))
        .build()
        .unwrap();
    let client = RpcClient::memory(&server);
    (engine, client)
}

fn flaky() -> Flaky {
    Flaky { id: "f".into() }
}

#[tokio::test]
async fn a_refusal_arrives_as_the_error_of_each_rpc_that_starts_a_run() {
    let db = TempDb::new("proxy-refusal");
    let before = NotWhileBusy::default();
    before.busy.store(true, Ordering::Relaxed);
    let (engine, client) = proxied(&db, |_| before.clone()).await;
    let busy = Busy { id: "f".into() };

    // A run that starts anyway suspends, and its call would wait for good.
    let execute = client.call(proxy_rpcs::Flaky(flaky()));
    let executed = tokio::time::timeout(Duration::from_secs(5), execute).await;
    assert_eq!(
        executed.expect("the call was refused"),
        Err(RpcError::Failure(FlakyError::Busy(busy.clone())))
    );
    let discarded = client.call(proxy_rpcs::FlakyDiscard(flaky())).await;
    assert_eq!(discarded, Err(RpcError::Failure(busy)));
    let id = engine.execution_id(&flaky());
    assert!(engine.payload::<Flaky>(&id).await.unwrap().is_none());

    // The other workflow asks nothing.
    let steps = proxy_rpcs::Steps(Steps { id: "a".into() });
    assert_eq!(client.call(steps).await, Ok(1));
}

#[tokio::test]
async fn a_run_that_started_is_joined_and_resumed_without_asking() {
    let db = TempDb::new("proxy-join");
    let before = NotWhileBusy::default();
    let (engine, client) = proxied(&db, |_| before.clone()).await;
    let started = client.call(proxy_rpcs::FlakyDiscard(flaky())).await;
    let id = engine.execution_id(&flaky());
    assert_eq!(started, Ok(id.clone()));
    until(&engine, |runs| failed(runs, &id)).await;

    before.busy.store(true, Ordering::Relaxed);
    let joined = client.call(proxy_rpcs::FlakyDiscard(flaky())).await;
    assert_eq!(joined, Ok(id.clone()));
    let resume = proxy_rpcs::FlakyResume { execution_id: id };
    assert_eq!(client.call(resume).await, Ok(()));
    let done = client.call(proxy_rpcs::Flaky(flaky())).await;
    assert_eq!(done, Ok("done".to_string()));
    assert_eq!(before.log.entries(), ["asked"]);
}

/// The same call sent twice at once: the other one starts the run while this one is asked.
struct Overtaken(WorkflowEngine);

impl<E: From<Busy>> BeforeStart<Flaky, E> for Overtaken {
    async fn before_start(&self, flaky: &Flaky) -> Result<(), Failure<E>> {
        let id = flaky.id.clone();
        self.0.execute_discard(Flaky { id: id.clone() }).await;
        Err(Failure::Fail(Busy { id }.into()))
    }
}

#[tokio::test]
async fn a_call_refused_after_another_started_its_run_joins_it() {
    let db = TempDb::new("proxy-overtaken");
    let (engine, client) = proxied(&db, |engine| Overtaken(engine.clone())).await;
    let joined = client.call(proxy_rpcs::FlakyDiscard(flaky())).await;
    assert_eq!(joined, Ok(engine.execution_id(&flaky())));
}

#[tokio::test]
async fn a_resume_leaves_another_workflows_run_alone() {
    let db = TempDb::new("proxy-resume");
    let (engine, client) = proxied(&db, |_| NotWhileBusy::default()).await;
    let started = client.call(proxy_rpcs::FlakyDiscard(flaky())).await;
    let execution_id = started.unwrap();
    until(&engine, |runs| failed(runs, &execution_id)).await;

    let resume = proxy_rpcs::StepsResume {
        execution_id: execution_id.clone(),
    };
    assert_eq!(client.call(resume).await, Ok(()));
    assert!(failed(&engine.runs().get(), &execution_id));
}

#[tokio::test]
async fn a_workflow_no_one_serves_is_reported_by_its_three_rpcs() {
    let db = TempDb::new("proxy-missing");
    let engine = WorkflowEngine::make(db.client().await).await.unwrap();
    let server = RpcServer::builder::<ProxyRpcs>()
        .workflow(&engine, workflow_proxy!(proxy_rpcs::Steps))
        .build();
    let Err(missing) = server else {
        panic!("built without `Flaky`");
    };
    assert_eq!(missing.missing, ["Flaky", "FlakyDiscard", "FlakyResume"]);
}
