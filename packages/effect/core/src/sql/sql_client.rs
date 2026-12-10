//! `effect/sql/SqlClient` on a sqlx pool: every statement is a span in the caller's trace, and a
//! transaction that is interrupted has rolled back by the time the interrupt completes.

use std::fmt;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use sqlx::{Database, Execute, Executor, Pool};
use sqlx_core::describe::Describe;
use sqlx_core::sql_str::{SqlSafeStr, SqlStr};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tracing::Instrument;

use crate::sql::SqlError;
use crate::sql::statement::{self, Dialect, Step};

/// A database client, as Effect's `SqlClient`. Run sqlx queries on `&client` like on a pool:
///
/// ```ignore
/// let todos = sqlx::query!("SELECT id, title FROM todos").fetch_all(&sql).await?;
/// ```
pub struct SqlClient<DB: Dialect> {
    pool: Pool<DB>,
    begin: SqlStr,
    /// Shared by clones, so a clone is the same client.
    identity: Arc<()>,
}

tokio::task_local! {
    /// The client whose transaction body this task is running.
    static IN_TRANSACTION: usize;
}

impl<DB: Dialect> SqlClient<DB> {
    /// A client on `pool` whose transactions start with `BEGIN`.
    pub fn new(pool: Pool<DB>) -> Self {
        Self {
            pool,
            begin: "BEGIN".into_sql_str(),
            identity: Arc::new(()),
        }
    }

    fn id(&self) -> usize {
        Arc::as_ptr(&self.identity) as usize
    }

    /// Effect runs a client's statements inside its open transaction; here they would take
    /// another connection and wait on the transaction's lock, so they fail loudly instead.
    fn assert_outside_transaction(&self) {
        if IN_TRANSACTION.try_with(|id| *id == self.id()) == Ok(true) {
            rsfx::die(rsfx::Defect::error(
                "SqlError",
                "a statement or transaction on the client inside its own `with_transaction` runs outside the transaction; run it on the body's `&mut *tx` instead",
            ));
        }
    }

    /// Starts every transaction with `statement`, as Effect's `beginTransaction` option.
    pub fn begin_transaction(mut self, statement: impl SqlSafeStr) -> Self {
        self.begin = statement.into_sql_str();
        self
    }

    /// The pool underneath. Queries run on it directly have no spans.
    pub fn pool(&self) -> &Pool<DB> {
        &self.pool
    }

    /// Runs `body` in a transaction, as Effect's `withTransaction`: it commits when `body` returns
    /// `Ok` and rolls back when it returns `Err` or is interrupted. Interrupting the fiber waits
    /// for the rollback, so the cancel completes only once the database has undone the writes.
    ///
    /// ```ignore
    /// let id = sql.with_transaction(async |tx| {
    ///     sqlx::query!("INSERT INTO todos (title) VALUES (?)", title).execute(&mut *tx).await?;
    ///     Ok::<_, SqlError>(sqlx::query_scalar!("SELECT last_insert_rowid()").fetch_one(&mut *tx).await?)
    /// }).await?;
    /// ```
    pub async fn with_transaction<A, E>(
        &self,
        body: impl AsyncFnOnce(&mut Transaction<DB>) -> Result<A, E>,
    ) -> Result<A, E>
    where
        E: From<SqlError>,
    {
        self.assert_outside_transaction();
        let span = statement::child_span();
        let tracing_span = tracing::info_span!(
            "sql.transaction",
            otel.name = "sql.transaction",
            otel.kind = "internal",
            db.system.name = DB::SYSTEM_NAME,
            trace_id = %span.trace_id,
            span_id = %span.span_id,
            parent_span_id = span.parent_span_id.as_deref(),
        );
        let run = async {
            // Waiting for a connection can be interrupted; BEGIN cannot, as in Effect, so an
            // interrupt never leaves sqlx to finish a BEGIN and roll it back after we return.
            let connection = self.pool.acquire().await.map_err(SqlError::from)?;
            let begin = sqlx::Transaction::begin(connection, Some(self.begin.clone()));
            let transaction = rsfx::uninterruptible(control::<DB, _>("BEGIN", begin)).await?;
            let slot = Arc::new(Mutex::new(Some(transaction)));
            let connection = Arc::clone(&slot)
                .try_lock_owned()
                .expect("a new transaction is not locked");
            // Holds the transaction only once `body` is gone, which is when an interrupt runs it.
            let on_interrupt = async move {
                if let Some(transaction) = slot.lock().await.take() {
                    rollback(transaction).await;
                }
            };
            let id = self.id();
            let body = async move {
                let mut transaction = Transaction { connection };
                let exit = IN_TRANSACTION.scope(id, body(&mut transaction)).await;
                let inner = transaction
                    .connection
                    .take()
                    .expect("only the transaction's end takes it");
                rsfx::uninterruptible(async move {
                    match exit {
                        Ok(value) => {
                            control::<DB, _>("COMMIT", inner.commit()).await?;
                            Ok(value)
                        }
                        Err(error) => {
                            rollback(inner).await;
                            Err(error)
                        }
                    }
                })
                .await
            };
            rsfx::ensuring(body, on_interrupt).await
        };
        rsfx::tracer::with_span(span, run.instrument(tracing_span)).await
    }
}

/// Rolls back, or fails the fiber with a defect when it cannot, as Effect's `orDie` rollback.
async fn rollback<DB: Dialect>(transaction: sqlx::Transaction<'static, DB>) {
    if let Err(error) = control::<DB, _>("ROLLBACK", transaction.rollback()).await {
        let cause = error
            .reason
            .cause
            .as_ref()
            .map_or_else(String::new, ToString::to_string);
        rsfx::die(rsfx::Defect::error("SqlError", format!("{error}: {cause}")));
    }
}

/// A transaction control statement in its own client span, as Effect runs `BEGIN`, `COMMIT` and
/// `ROLLBACK`.
async fn control<DB: Dialect, T>(
    operation: &'static str,
    run: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, SqlError> {
    let span = statement::child_span();
    let tracing_span = tracing::info_span!(
        "sql.control",
        otel.name = operation,
        otel.kind = "client",
        otel.status_code = tracing::field::Empty,
        db.system.name = DB::SYSTEM_NAME,
        db.operation.name = operation,
        trace_id = %span.trace_id,
        span_id = %span.span_id,
        parent_span_id = span.parent_span_id.as_deref(),
    );
    match run.instrument(tracing_span.clone()).await {
        Ok(value) => Ok(value),
        Err(error) => {
            tracing_span.record("otel.status_code", "ERROR");
            Err(error.into())
        }
    }
}

impl<DB: Dialect> Clone for SqlClient<DB> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            begin: self.begin.clone(),
            identity: Arc::clone(&self.identity),
        }
    }
}

impl<DB: Dialect> fmt::Debug for SqlClient<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlClient")
            .field("system", &DB::SYSTEM_NAME)
            .field("pool", &self.pool)
            .finish()
    }
}

/// The open transaction inside [`SqlClient::with_transaction`]. Run sqlx queries on `&mut *tx`.
pub struct Transaction<DB: Dialect> {
    connection: OwnedMutexGuard<Option<sqlx::Transaction<'static, DB>>>,
}

impl<DB: Dialect> Transaction<DB> {
    fn connection(&mut self) -> &mut DB::Connection {
        self.connection
            .as_mut()
            .expect("the transaction is open while its body runs")
    }
}

impl<DB: Dialect> fmt::Debug for Transaction<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction")
            .field("system", &DB::SYSTEM_NAME)
            .finish_non_exhaustive()
    }
}

impl<'c, DB: Dialect> Executor<'c> for &'c SqlClient<DB> {
    type Database = DB;

    fn fetch_many<'e, 'q: 'e, E>(self, query: E) -> BoxStream<'e, Step<DB>>
    where
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        self.assert_outside_transaction();
        statement::fetch_many(DB::pool(&self.pool), query)
    }

    fn fetch_optional<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        self.assert_outside_transaction();
        statement::fetch_optional(DB::pool(&self.pool), query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [<DB as Database>::TypeInfo],
    ) -> BoxFuture<'e, Result<<DB as Database>::Statement, sqlx::Error>>
    where
        'c: 'e,
    {
        DB::pool(&self.pool).prepare_with(sql, parameters)
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<DB>, sqlx::Error>>
    where
        'c: 'e,
    {
        DB::pool(&self.pool).describe(sql)
    }
}

impl<'c, DB: Dialect> Executor<'c> for &'c mut Transaction<DB> {
    type Database = DB;

    fn fetch_many<'e, 'q: 'e, E>(self, query: E) -> BoxStream<'e, Step<DB>>
    where
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        statement::fetch_many(DB::connection(self.connection()), query)
    }

    fn fetch_optional<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, DB>,
    {
        statement::fetch_optional(DB::connection(self.connection()), query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [<DB as Database>::TypeInfo],
    ) -> BoxFuture<'e, Result<<DB as Database>::Statement, sqlx::Error>>
    where
        'c: 'e,
    {
        DB::connection(self.connection()).prepare_with(sql, parameters)
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<DB>, sqlx::Error>>
    where
        'c: 'e,
    {
        DB::connection(self.connection()).describe(sql)
    }
}
