//! `effect/sql/SqlSchema`: query results decoded through a contract's schema, so a row that does
//! not match the contract fails here, naming the column and the rule it broke.
//!
//! ```ignore
//! let todos: Vec<Todo> = sql_schema::find_all(sqlx::query!("SELECT * FROM todos"), &sql).await?;
//! ```
//!
//! Any sqlx query works, `query!` included: its SQL is still checked at compile time, and the
//! rows decode through `T`'s schema instead of `query!`'s record.

use rsfx::schema::{self, Schema, SchemaError};
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::{Execute, Executor};

use crate::sql::SqlError;
use crate::sql::statement::Dialect;

/// Effect's `SqlError | SchemaError | NoSuchElementError`.
#[derive(Debug, thiserror::Error)]
pub enum SqlSchemaError {
    #[error(transparent)]
    Sql(#[from] SqlError),
    /// A row did not match the schema. Its path names the row and column.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    #[error("NoSuchElementError")]
    NoSuchElement,
}

/// Every row, decoded as `T`, as Effect's `findAll`.
pub async fn find_all<'c, 'q, T, DB>(
    query: impl Execute<'q, DB> + 'q,
    executor: impl Executor<'c, Database = DB>,
) -> Result<Vec<T>, SqlSchemaError>
where
    T: Schema + DeserializeOwned + 'static,
    DB: Dialect,
{
    let rows = executor.fetch_all(query).await.map_err(SqlError::from)?;
    let rows = rows
        .iter()
        .map(|row| DB::row_to_json(row).map(Value::Object))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(schema::decode_js(Value::Array(rows))?)
}

/// The first row, decoded as `T`, or [`SqlSchemaError::NoSuchElement`], as Effect's `findOne`.
pub async fn find_one<'c, 'q, T, DB>(
    query: impl Execute<'q, DB> + 'q,
    executor: impl Executor<'c, Database = DB>,
) -> Result<T, SqlSchemaError>
where
    T: Schema + DeserializeOwned + 'static,
    DB: Dialect,
{
    find_one_option(query, executor)
        .await?
        .ok_or(SqlSchemaError::NoSuchElement)
}

/// The first row, decoded as `T`, if there is one, as Effect's `findOneOption`.
pub async fn find_one_option<'c, 'q, T, DB>(
    query: impl Execute<'q, DB> + 'q,
    executor: impl Executor<'c, Database = DB>,
) -> Result<Option<T>, SqlSchemaError>
where
    T: Schema + DeserializeOwned + 'static,
    DB: Dialect,
{
    let Some(row) = executor
        .fetch_optional(query)
        .await
        .map_err(SqlError::from)?
    else {
        return Ok(None);
    };
    Ok(Some(schema::decode_js(Value::Object(DB::row_to_json(
        &row,
    )?))?))
}
