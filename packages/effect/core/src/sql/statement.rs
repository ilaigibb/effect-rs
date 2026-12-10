//! What `effect/sql/Statement` does around a query that sqlx doesn't: a client span for every
//! statement, and the dialect a statement is written in.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use rsfx::tracer::{self, Span};
use serde_json::{Map, Value};
use sqlx::{Database, Execute, Executor, Pool};
use sqlx_core::sql_str::SqlStr;
use tracing::Instrument;

use crate::sql::SqlError;

/// A database rsfx can run Effect's way: what Effect's drivers and dialect compilers know about
/// it that sqlx doesn't.
pub trait Dialect: Database {
    /// The span's `db.system.name`, and its name, as Effect names a statement's span.
    const SYSTEM_NAME: &'static str;

    /// The connection as an executor. Generic code cannot name that bound (sqlx's own
    /// `Transaction` hits the same wall), so each dialect hands it out.
    fn connection<'c>(connection: &'c mut Self::Connection) -> impl Executor<'c, Database = Self>;

    fn pool<'p>(pool: &'p Pool<Self>) -> impl Executor<'p, Database = Self>;

    /// A row as Effect's driver hands it to Effect, in JSON's terms: one key per column.
    fn row_to_json(row: &Self::Row) -> Result<Map<String, Value>, SqlError>;

    /// Effect `Migrator`'s `CREATE TABLE` for its table in this dialect.
    fn create_migrations_table(table: &str) -> String;

    /// An identifier quoted as Effect's compiler quotes it: `a.b` is `"a"."b"`.
    fn quote_identifier(name: &str) -> String {
        let quoted = name.replace('"', "\"\"").replace('.', "\".\"");
        format!("\"{quoted}\"")
    }
}

/// A query with its text and arguments taken out, so the span can show the text before sqlx runs
/// it. A prepared statement it carried is prepared again from sqlx's cache.
pub(crate) struct Captured<DB: Database> {
    sql: SqlStr,
    arguments: Option<DB::Arguments>,
    persistent: bool,
}

impl<DB: Database> Captured<DB> {
    pub(crate) fn new<'q>(mut query: impl Execute<'q, DB>) -> Result<Self, sqlx::Error> {
        let persistent = query.persistent();
        let arguments = query.take_arguments().map_err(sqlx::Error::Encode)?;
        Ok(Self {
            sql: query.sql(),
            arguments,
            persistent,
        })
    }

    pub(crate) fn text(&self) -> &str {
        self.sql.as_str()
    }
}

impl<DB: Database> Execute<'_, DB> for Captured<DB> {
    fn sql(self) -> SqlStr {
        self.sql
    }

    fn statement(&self) -> Option<&DB::Statement> {
        None
    }

    fn take_arguments(&mut self) -> Result<Option<DB::Arguments>, sqlx_core::error::BoxDynError> {
        Ok(self.arguments.take())
    }

    fn persistent(&self) -> bool {
        self.persistent
    }
}

/// A child of the current span, or the first span of a new trace, as Effect's `useSpan` makes.
pub(crate) fn child_span() -> Span {
    tracer::current_span().map_or_else(Span::root, |parent| parent.child())
}

/// The span of one statement, named and annotated as Effect's `Statement` names its spans.
pub(crate) fn statement_span(system: &'static str, sql: &str) -> tracing::Span {
    let span = child_span();
    tracing::info_span!(
        "sql.execute",
        otel.name = system,
        otel.kind = "client",
        otel.status_code = tracing::field::Empty,
        db.system.name = system,
        effect.sql.method = "execute",
        db.query.text = sql,
        trace_id = %span.trace_id,
        span_id = %span.span_id,
        parent_span_id = span.parent_span_id.as_deref(),
    )
}

/// One item of sqlx's `fetch_many`.
pub(crate) type Step<DB> =
    Result<sqlx::Either<<DB as Database>::QueryResult, <DB as Database>::Row>, sqlx::Error>;

/// Runs `fetch_many` on `executor` inside the statement's span.
pub(crate) fn fetch_many<'e, 'q, DB, E>(
    executor: E,
    query: impl Execute<'q, DB>,
) -> BoxStream<'e, Step<DB>>
where
    DB: Dialect,
    E: Executor<'e, Database = DB> + 'e,
{
    let query = match Captured::new(query) {
        Ok(query) => query,
        Err(error) => return Box::pin(futures_util::stream::once(async { Err(error) })),
    };
    let span = statement_span(DB::SYSTEM_NAME, query.text());
    let inner = span.in_scope(|| executor.fetch_many(query));
    Box::pin(Traced { inner, span })
}

/// Runs `fetch_optional` on `executor` inside the statement's span.
pub(crate) fn fetch_optional<'e, 'q, DB, E>(
    executor: E,
    query: impl Execute<'q, DB>,
) -> BoxFuture<'e, Result<Option<DB::Row>, sqlx::Error>>
where
    DB: Dialect,
    E: Executor<'e, Database = DB> + 'e,
{
    let query = match Captured::new(query) {
        Ok(query) => query,
        Err(error) => return Box::pin(async { Err(error) }),
    };
    let span = statement_span(DB::SYSTEM_NAME, query.text());
    let run = executor.fetch_optional(query);
    let recorded = span.clone();
    Box::pin(
        async move {
            let result = run.await;
            if result.is_err() {
                recorded.record("otel.status_code", "ERROR");
            }
            result
        }
        .instrument(span),
    )
}

/// A statement's stream, polled inside its span; the span ends when the stream is dropped.
struct Traced<'e, T> {
    inner: BoxStream<'e, Result<T, sqlx::Error>>,
    span: tracing::Span,
}

impl<T> Stream for Traced<'_, T> {
    type Item = Result<T, sqlx::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let _entered = this.span.enter();
        let poll = this.inner.as_mut().poll_next(cx);
        if let Poll::Ready(Some(Err(_))) = &poll {
            this.span.record("otel.status_code", "ERROR");
        }
        poll
    }
}

#[cfg(feature = "sql-sqlite")]
mod sqlite {
    use serde_json::{Map, Value};
    use sqlx::sqlite::{SqliteConnection, SqliteRow};
    use sqlx::{Column, Decode, Executor, Row, Sqlite, SqlitePool, TypeInfo, ValueRef};

    use super::Dialect;
    use crate::sql::SqlError;

    impl Dialect for Sqlite {
        const SYSTEM_NAME: &'static str = "sqlite";

        fn connection<'c>(
            connection: &'c mut SqliteConnection,
        ) -> impl Executor<'c, Database = Self> {
            connection
        }

        fn pool<'p>(pool: &'p SqlitePool) -> impl Executor<'p, Database = Self> {
            pool
        }

        /// What `node:sqlite` returns, in JSON: integers and reals are numbers, text is a string,
        /// a blob is the base64 string `Schema.Uint8Array`'s JSON codec reads.
        fn row_to_json(row: &SqliteRow) -> Result<Map<String, Value>, SqlError> {
            let mut out = Map::with_capacity(row.len());
            for (index, column) in row.columns().iter().enumerate() {
                let value = row.try_get_raw(index)?;
                // A null value reports its column's declared type.
                let kind = match value.is_null() {
                    true => "NULL",
                    false => match value.type_info().name() {
                        "INTEGER" => "INTEGER",
                        "REAL" => "REAL",
                        "BLOB" => "BLOB",
                        _ => "TEXT",
                    },
                };
                let json = match kind {
                    "NULL" => Value::Null,
                    "INTEGER" => {
                        Value::from(<i64 as Decode<Sqlite>>::decode(value).map_err(decode)?)
                    }
                    "REAL" => number(<f64 as Decode<Sqlite>>::decode(value).map_err(decode)?),
                    "BLOB" => serde_json::to_value(rsfx::schema::Uint8Array(
                        <Vec<u8> as Decode<Sqlite>>::decode(value).map_err(decode)?,
                    ))
                    .expect("bytes always encode"),
                    _ => Value::String(<String as Decode<Sqlite>>::decode(value).map_err(decode)?),
                };
                out.insert(column.name().to_owned(), json);
            }
            Ok(out)
        }

        fn create_migrations_table(table: &str) -> String {
            format!(
                "CREATE TABLE IF NOT EXISTS {} (\n  migration_id integer PRIMARY KEY NOT NULL,\n  created_at datetime NOT NULL DEFAULT current_timestamp,\n  name VARCHAR(255) NOT NULL\n)",
                Self::quote_identifier(table)
            )
        }
    }

    /// A number as `Schema.Number`'s JSON codec writes it, so infinities survive.
    fn number(value: f64) -> Value {
        match serde_json::Number::from_f64(value) {
            Some(number) => Value::Number(number),
            None if value.is_nan() => Value::String("NaN".into()),
            None if value > 0.0 => Value::String("Infinity".into()),
            None => Value::String("-Infinity".into()),
        }
    }

    fn decode(error: sqlx::error::BoxDynError) -> SqlError {
        SqlError::from(sqlx::Error::Decode(error))
    }
}
