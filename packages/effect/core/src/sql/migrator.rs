//! `effect/sql/Migrator`: runs the migrations newer than the latest one recorded, all in one
//! transaction, and records them in the same table, with the same rules and errors, as Effect.
//!
//! A migration is SQL text. Embed it with `include_str!` and [`from_record`], or read a directory
//! at run time with [`from_file_system`].

use std::borrow::Cow;
use std::collections::HashSet;
use std::error::Error as StdError;
use std::path::Path;

use serde_json::Value;
use sqlx::AssertSqlSafe;
use tracing::Instrument;

use crate::sql::statement::{self, Dialect};
use crate::sql::{ReasonKind, SqlClient, SqlError, Transaction};

/// What [`run`] runs, and where it records it.
pub struct MigratorOptions {
    /// The migrations in the order they run, as a loader returns them.
    pub loader: Vec<ResolvedMigration>,
    /// Defaults to Effect's `effect_sql_migrations`.
    pub table: String,
}

impl MigratorOptions {
    pub fn new(loader: Vec<ResolvedMigration>) -> Self {
        Self {
            loader,
            table: "effect_sql_migrations".to_owned(),
        }
    }
}

/// One migration: its id, its name and its SQL.
#[derive(Debug, Clone)]
pub struct ResolvedMigration {
    pub id: i64,
    pub name: String,
    pub sql: Cow<'static, str>,
}

/// Effect's `MigrationError`.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MigrationError {
    pub kind: MigrationErrorKind,
    pub message: String,
    #[source]
    pub cause: Option<Box<dyn StdError + Send + Sync>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationErrorKind {
    BadState,
    ImportError,
    Failed,
    Duplicates,
    Locked,
}

impl MigrationError {
    fn new(kind: MigrationErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            cause: None,
        }
    }
}

/// What [`run`] fails with: Effect's `MigrationError | SqlError`.
#[derive(Debug, thiserror::Error)]
pub enum MigratorError {
    #[error(transparent)]
    Migration(#[from] MigrationError),
    #[error(transparent)]
    Sql(#[from] SqlError),
}

/// Runs the migrations newer than the latest recorded one and returns their ids and names, as
/// Effect's `Migrator.run`. Another migrator already running them is not an error: this one
/// returns nothing.
pub async fn run<DB: Dialect>(
    sql: &SqlClient<DB>,
    options: MigratorOptions,
) -> Result<Vec<(i64, String)>, MigratorError> {
    let MigratorOptions { loader, table } = options;
    let span = statement::child_span();
    let tracing_span = tracing::info_span!(
        "sql.migrator",
        otel.name = "Migrator.run",
        otel.kind = "internal",
        effect.sql.migrator.table = %table,
        trace_id = %span.trace_id,
        span_id = %span.span_id,
        parent_span_id = span.parent_span_id.as_deref(),
    );
    let run = async {
        sqlx::raw_sql(AssertSqlSafe(DB::create_migrations_table(&table)))
            .execute(sql)
            .await
            .map_err(SqlError::from)?;
        let table = DB::quote_identifier(&table);
        let completed = sql
            .with_transaction(async |tx| run_required(tx, &table, &loader).await)
            .await;
        match completed {
            Err(MigratorError::Migration(error)) if error.kind == MigrationErrorKind::Locked => {
                tracing::debug!("{}", error.message);
                Ok(Vec::new())
            }
            completed => completed,
        }
    };
    rsfx::tracer::with_span(span, run.instrument(tracing_span)).await
}

async fn run_required<DB: Dialect>(
    tx: &mut Transaction<DB>,
    table: &str,
    loader: &[ResolvedMigration],
) -> Result<Vec<(i64, String)>, MigratorError> {
    let latest = latest_migration(tx, table).await?;
    let mut ids = HashSet::new();
    if !loader.iter().all(|migration| ids.insert(migration.id)) {
        return Err(MigrationError::new(
            MigrationErrorKind::Duplicates,
            "Found duplicate migration id's",
        )
        .into());
    }
    let required: Vec<_> = loader
        .iter()
        .filter(|migration| latest.is_none_or(|latest| migration.id > latest))
        .collect();
    if !required.is_empty() {
        // Recorded up front, so a second migrator conflicts here instead of running them again.
        let values = required
            .iter()
            .map(|migration| format!("({}, {})", migration.id, quote_literal(&migration.name)))
            .collect::<Vec<_>>()
            .join(", ");
        let insert = format!("INSERT INTO {table} (\"migration_id\", \"name\") VALUES {values}");
        if let Err(error) = sqlx::raw_sql(AssertSqlSafe(insert)).execute(&mut *tx).await {
            let error = SqlError::from(error);
            return Err(match error.reason.kind {
                ReasonKind::ConstraintError | ReasonKind::UniqueViolation { .. } => {
                    MigrationError::new(MigrationErrorKind::Locked, "Migrations already running")
                        .into()
                }
                _ => error.into(),
            });
        }
    }
    for migration in &required {
        let span = statement::child_span();
        let tracing_span = tracing::info_span!(
            "sql.migration",
            otel.name = %format!("Migrator {}_{}", migration.id, migration.name),
            otel.kind = "internal",
            migration_id = migration.id,
            migration_name = %migration.name,
            trace_id = %span.trace_id,
            span_id = %span.span_id,
            parent_span_id = span.parent_span_id.as_deref(),
        );
        let run = sqlx::raw_sql(AssertSqlSafe(migration.sql.clone())).execute(&mut *tx);
        let result = rsfx::tracer::with_span(span, run.instrument(tracing_span)).await;
        if let Err(error) = result {
            return Err(MigrationError {
                kind: MigrationErrorKind::Failed,
                message: format!("Migration \"{}_{}\" failed", migration.id, migration.name),
                cause: Some(Box::new(SqlError::from(error))),
            }
            .into());
        }
    }
    Ok(required
        .iter()
        .map(|migration| (migration.id, migration.name.clone()))
        .collect())
}

async fn latest_migration<DB: Dialect>(
    tx: &mut Transaction<DB>,
    table: &str,
) -> Result<Option<i64>, SqlError> {
    let select =
        format!("SELECT migration_id, name, created_at FROM {table} ORDER BY migration_id DESC");
    let Some(row) = sqlx::raw_sql(AssertSqlSafe(select))
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    match DB::row_to_json(&row)?.get("migration_id") {
        Some(Value::Number(id)) => Ok(id.as_i64()),
        _ => Ok(None),
    }
}

fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Effect's `fromRecord`: migrations keyed `<id>_<name>`, run in order of id. Keys of another
/// shape are skipped.
///
/// ```ignore
/// migrator::from_record([("0001_create_todos", include_str!("../migrations/0001_create_todos.sql"))])
/// ```
pub fn from_record<K, S>(migrations: impl IntoIterator<Item = (K, S)>) -> Vec<ResolvedMigration>
where
    K: AsRef<str>,
    S: Into<Cow<'static, str>>,
{
    let mut resolved: Vec<_> = migrations
        .into_iter()
        .filter_map(|(key, sql)| {
            let (id, name) = split_key(key.as_ref())?;
            Some(ResolvedMigration {
                id,
                name: name.to_owned(),
                sql: sql.into(),
            })
        })
        .collect();
    resolved.sort_by_key(|migration| migration.id);
    resolved
}

/// Effect's `fromFileSystem` for SQL: every `<id>_<name>.sql` file in `directory`, in order of id.
pub fn from_file_system(
    directory: impl AsRef<Path>,
) -> Result<Vec<ResolvedMigration>, MigrationError> {
    let entries = std::fs::read_dir(directory).map_err(|error| MigrationError {
        kind: MigrationErrorKind::Failed,
        message: "Failed to read migrations directory".to_owned(),
        cause: Some(Box::new(error)),
    })?;
    let mut resolved = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| MigrationError {
            kind: MigrationErrorKind::Failed,
            message: "Failed to read migrations directory".to_owned(),
            cause: Some(Box::new(error)),
        })?;
        let file_name = entry.file_name();
        let Some((id, name)) = file_name
            .to_str()
            .and_then(|file| file.strip_suffix(".sql"))
            .and_then(split_key)
            .filter(|(_, name)| !name.contains('.'))
        else {
            continue;
        };
        let sql = std::fs::read_to_string(entry.path()).map_err(|error| MigrationError {
            kind: MigrationErrorKind::ImportError,
            message: format!("Could not import migration \"{id}_{name}\""),
            cause: Some(Box::new(error)),
        })?;
        resolved.push(ResolvedMigration {
            id,
            name: name.to_owned(),
            sql: sql.into(),
        });
    }
    resolved.sort_by_key(|migration| migration.id);
    Ok(resolved)
}

/// `<digits>_<name>` into its id and name.
fn split_key(key: &str) -> Option<(i64, &str)> {
    let (id, name) = key.split_once('_')?;
    // Effect's `.` matches no line terminator.
    let line_break = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if id.is_empty()
        || !id.bytes().all(|byte| byte.is_ascii_digit())
        || name.is_empty()
        || name.contains(line_break)
    {
        return None;
    }
    Some((id.parse().ok()?, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_are_keyed_and_sorted_as_effect_reads_them() {
        let resolved = from_record([
            ("20261113120000_add_users", "b"),
            ("not_a_migration", "x"),
            ("001_init", "a"),
            ("2_", "x"),
        ]);
        let keys: Vec<_> = resolved
            .iter()
            .map(|migration| (migration.id, migration.name.as_str()))
            .collect();
        assert_eq!(keys, [(1, "init"), (20261113120000, "add_users")]);
    }
}
