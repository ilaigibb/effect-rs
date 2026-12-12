//! The engine's SQLite tables: the tables of Effect's `CloudflareWorkflowEngine`, which keeps one
//! execution per database, keyed here by execution id so one database holds them all.

use sqlx::{Executor, Row, Sqlite};

use crate::sql::{SqlClient, SqlError};

const DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS workflow_executions (
        execution_id TEXT PRIMARY KEY,
        workflow_name TEXT NOT NULL,
        payload TEXT NOT NULL,
        result TEXT,
        resume_pending INTEGER NOT NULL DEFAULT 0
    )",
    "CREATE INDEX IF NOT EXISTS workflow_executions_open_idx
        ON workflow_executions (workflow_name) WHERE result IS NULL OR resume_pending != 0
            OR json_extract(result, '$._tag') != 'Complete'",
    "CREATE TABLE IF NOT EXISTS workflow_activities (
        execution_id TEXT NOT NULL,
        key TEXT NOT NULL,
        exit TEXT NOT NULL,
        PRIMARY KEY (execution_id, key)
    )",
    "CREATE TABLE IF NOT EXISTS workflow_deferreds (
        execution_id TEXT NOT NULL,
        name TEXT NOT NULL,
        exit TEXT NOT NULL,
        PRIMARY KEY (execution_id, name)
    )",
    "CREATE TABLE IF NOT EXISTS workflow_clocks (
        execution_id TEXT NOT NULL,
        name TEXT NOT NULL,
        deferred_name TEXT NOT NULL,
        wake_up INTEGER NOT NULL,
        fired INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (execution_id, name)
    )",
];

/// How a replay was asked for, as Effect's `WakeMode`. An explicit wake (`resume`, `interrupt`)
/// always replays; an automatic one (a deferred or clock completing) leaves a failure suspended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeMode {
    Explicit,
    Automatic,
}

impl WakeMode {
    pub(crate) fn merge(current: Option<Self>, mode: Self) -> Self {
        match current {
            Some(Self::Explicit) => Self::Explicit,
            _ => mode,
        }
    }
}

// Effect's encoding: 0 for none, 1 explicit, 2 automatic.
fn encode_wake(mode: Option<WakeMode>) -> i64 {
    match mode {
        None => 0,
        Some(WakeMode::Explicit) => 1,
        Some(WakeMode::Automatic) => 2,
    }
}

fn decode_wake(value: i64) -> Option<WakeMode> {
    match value {
        1 => Some(WakeMode::Explicit),
        2 => Some(WakeMode::Automatic),
        _ => None,
    }
}

pub(crate) struct ExecutionRow {
    pub workflow_name: String,
    pub execution_id: String,
    pub payload: String,
    /// The last run's `Workflow.Result` as JSON, or none while the first run has not ended.
    pub result: Option<String>,
    /// A replay asked for and not yet run, or a run in progress when the process stopped.
    pub resume_pending: Option<WakeMode>,
}

fn execution_row(row: sqlx::sqlite::SqliteRow) -> ExecutionRow {
    ExecutionRow {
        workflow_name: row.get("workflow_name"),
        execution_id: row.get("execution_id"),
        payload: row.get("payload"),
        result: row.get("result"),
        resume_pending: decode_wake(row.get("resume_pending")),
    }
}

pub(crate) async fn ensure(sql: &SqlClient<Sqlite>) -> Result<(), SqlError> {
    for statement in DDL {
        sqlx::query(sqlx::AssertSqlSafe(*statement))
            .execute(sql)
            .await?;
    }
    Ok(())
}

pub(crate) async fn load_execution(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
) -> Result<Option<ExecutionRow>, SqlError> {
    let row = sqlx::query(
        "SELECT workflow_name, execution_id, payload, result, resume_pending
         FROM workflow_executions WHERE execution_id = ?",
    )
    .bind(execution_id)
    .fetch_optional(sql)
    .await?;
    Ok(row.map(execution_row))
}

/// Executions of `workflow` that have not completed, or that a replay is pending for.
pub(crate) async fn open_executions(
    sql: &SqlClient<Sqlite>,
    workflow: &str,
) -> Result<Vec<ExecutionRow>, SqlError> {
    let rows = sqlx::query(
        "SELECT workflow_name, execution_id, payload, result, resume_pending
         FROM workflow_executions
         WHERE workflow_name = ? AND (result IS NULL OR resume_pending != 0
            OR json_extract(result, '$._tag') != 'Complete')",
    )
    .bind(workflow)
    .fetch_all(sql)
    .await?;
    Ok(rows.into_iter().map(execution_row).collect())
}

pub(crate) async fn create_execution(
    sql: &SqlClient<Sqlite>,
    workflow: &str,
    execution_id: &str,
    payload: &str,
) -> Result<(), SqlError> {
    sqlx::query(
        "INSERT OR IGNORE INTO workflow_executions (execution_id, workflow_name, payload)
         VALUES (?, ?, ?)",
    )
    .bind(execution_id)
    .bind(workflow)
    .bind(payload)
    .execute(sql)
    .await?;
    Ok(())
}

/// Records a replay asked for, unless the execution is complete or `mode` is automatic and a
/// failure suspended it. One statement, so an explicit ask is never downgraded. Answers whether
/// the replay is owed.
pub(crate) async fn request_wake<'c>(
    sql: impl Executor<'c, Database = Sqlite>,
    execution_id: &str,
    mode: WakeMode,
) -> Result<bool, SqlError> {
    let mode = encode_wake(Some(mode));
    let owed = sqlx::query(
        "UPDATE workflow_executions
         SET resume_pending = CASE WHEN resume_pending = 1 THEN 1 ELSE ? END
         WHERE execution_id = ?
            AND (result IS NULL OR json_extract(result, '$._tag') != 'Complete')
            AND NOT (? = 2 AND coalesce(json_extract(result, '$.failed'), 0) = 1)",
    )
    .bind(mode)
    .bind(execution_id)
    .bind(mode)
    .execute(sql)
    .await?;
    Ok(owed.rows_affected() > 0)
}

/// Saves a run's result, with the replay still pending after it, if any.
pub(crate) async fn save_result(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
    result: &str,
    pending: Option<WakeMode>,
) -> Result<(), SqlError> {
    sqlx::query(
        "UPDATE workflow_executions SET result = ?, resume_pending = ? WHERE execution_id = ?",
    )
    .bind(result)
    .bind(encode_wake(pending))
    .bind(execution_id)
    .execute(sql)
    .await?;
    Ok(())
}

pub(crate) async fn load_activity(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
    key: &str,
) -> Result<Option<String>, SqlError> {
    Ok(sqlx::query_scalar(
        "SELECT exit FROM workflow_activities WHERE execution_id = ? AND key = ?",
    )
    .bind(execution_id)
    .bind(key)
    .fetch_optional(sql)
    .await?)
}

pub(crate) async fn save_activity(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
    key: &str,
    exit: &str,
) -> Result<(), SqlError> {
    sqlx::query(
        "INSERT OR IGNORE INTO workflow_activities (execution_id, key, exit) VALUES (?, ?, ?)",
    )
    .bind(execution_id)
    .bind(key)
    .bind(exit)
    .execute(sql)
    .await?;
    Ok(())
}

pub(crate) async fn load_deferred(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
    name: &str,
) -> Result<Option<String>, SqlError> {
    Ok(sqlx::query_scalar(
        "SELECT exit FROM workflow_deferreds WHERE execution_id = ? AND name = ?",
    )
    .bind(execution_id)
    .bind(name)
    .fetch_optional(sql)
    .await?)
}

/// Stores a deferred's exit unless one is stored already (the first wins), marks `clock` fired,
/// and records the wake, in one transaction, as Effect's Durable Object writes them in one batch:
/// a stop in between would leave the execution waiting on a deferred that is done. Answers
/// none when an exit was stored already, else whether the replay is owed.
pub(crate) async fn complete_deferred(
    sql: &SqlClient<Sqlite>,
    execution_id: &str,
    name: &str,
    exit: &str,
    mode: WakeMode,
    clock: Option<&str>,
) -> Result<Option<bool>, SqlError> {
    sql.with_transaction(async |tx| {
        let stored = sqlx::query(
            "INSERT OR IGNORE INTO workflow_deferreds (execution_id, name, exit) VALUES (?, ?, ?)",
        )
        .bind(execution_id)
        .bind(name)
        .bind(exit)
        .execute(&mut *tx)
        .await?;
        if let Some(clock) = clock {
            sqlx::query("UPDATE workflow_clocks SET fired = 1 WHERE execution_id = ? AND name = ?")
                .bind(execution_id)
                .bind(clock)
                .execute(&mut *tx)
                .await?;
        }
        if stored.rows_affected() == 0 {
            return Ok(None);
        }
        Ok(Some(request_wake(&mut *tx, execution_id, mode).await?))
    })
    .await
}

pub(crate) struct ClockRow {
    pub execution_id: String,
    pub name: String,
    pub deferred_name: String,
    /// Milliseconds since the Unix epoch.
    pub wake_up: i64,
}

/// Saves `clock` unless one by its name is saved, and answers the stored wake-up: a replay keeps
/// the first.
pub(crate) async fn save_clock(sql: &SqlClient<Sqlite>, clock: &ClockRow) -> Result<i64, SqlError> {
    sqlx::query(
        "INSERT OR IGNORE INTO workflow_clocks (execution_id, name, deferred_name, wake_up)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&clock.execution_id)
    .bind(&clock.name)
    .bind(&clock.deferred_name)
    .bind(clock.wake_up)
    .execute(sql)
    .await?;
    Ok(sqlx::query_scalar(
        "SELECT wake_up FROM workflow_clocks WHERE execution_id = ? AND name = ?",
    )
    .bind(&clock.execution_id)
    .bind(&clock.name)
    .fetch_one(sql)
    .await?)
}

/// The clocks of `workflow`'s executions that have not fired.
pub(crate) async fn pending_clocks(
    sql: &SqlClient<Sqlite>,
    workflow: &str,
) -> Result<Vec<ClockRow>, SqlError> {
    let rows = sqlx::query(
        "SELECT c.execution_id, c.name, c.deferred_name, c.wake_up
         FROM workflow_clocks c JOIN workflow_executions e ON e.execution_id = c.execution_id
         WHERE e.workflow_name = ? AND c.fired = 0",
    )
    .bind(workflow)
    .fetch_all(sql)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ClockRow {
            execution_id: row.get("execution_id"),
            name: row.get("name"),
            deferred_name: row.get("deferred_name"),
            wake_up: row.get("wake_up"),
        })
        .collect())
}
