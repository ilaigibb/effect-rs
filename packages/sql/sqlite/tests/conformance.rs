//! Runs conformance/sql/cases.json through Effect's effect/sql on SQLite (conformance/sql/effect.ts,
//! run with node) and through rsfx::sql, and expects every step to come out the same.

use std::path::Path;

use rsfx::schema::Schema;
use rsfx::sql::SqlError;
use rsfx::sql::migrator::{self, MigratorError, MigratorOptions};
use rsfx::sql::sql_schema::{self, SqlSchemaError};
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClient, SqliteClientConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The contract the schema steps decode rows into: effect.ts's `Todo`.
#[derive(Debug, Schema, Serialize, Deserialize)]
struct Todo {
    #[schema(safe_int)]
    id: i64,
    #[schema(check(is_min_length(1)))]
    title: String,
    done: f64,
}

#[tokio::test]
async fn effect_and_rsfx_agree_on_every_case() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let output = tokio::process::Command::new("node")
        .arg(root.join("conformance/sql/effect.ts"))
        .output()
        .await
        .expect("node runs Effect's side; install Node and `pnpm install`");
    assert!(
        output.status.success(),
        "effect.ts failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let effect: Value = serde_json::from_slice(&output.stdout).unwrap();
    let cases: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(root.join("conformance/sql/cases.json")).unwrap(),
    )
    .unwrap();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let sql = sqlite_client::make(SqliteClientConfig {
            filename: ":memory:".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let steps = case["steps"].as_array().unwrap();
        for (index, step) in steps.iter().enumerate() {
            let rsfx = canonical(run_step(&sql, step).await);
            let effect = canonical(effect[name][index].clone());
            assert_eq!(rsfx, effect, "{name}, step {index}: {step}");
        }
    }
}

async fn run_step(sql: &SqliteClient, step: &Value) -> Value {
    if let Some(text) = step["execute"].as_str() {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(text));
        for param in step["params"].as_array().into_iter().flatten() {
            query = match param {
                Value::Null => query.bind(None::<String>),
                Value::String(text) => query.bind(text.clone()),
                Value::Number(number) => match number.as_i64() {
                    Some(integer) => query.bind(integer),
                    None => query.bind(number.as_f64().unwrap()),
                },
                other => panic!("no binding for {other}"),
            };
        }
        return match query.fetch_all(sql).await {
            Ok(rows) => {
                let rows: Vec<_> = rows
                    .iter()
                    .map(|row| {
                        Value::Object(
                            <sqlx::Sqlite as rsfx::sql::Dialect>::row_to_json(row).unwrap(),
                        )
                    })
                    .collect();
                json!({ "rows": rows })
            }
            Err(error) => json!({ "error": sql_error(&error.into()) }),
        };
    }
    if let Some(text) = step["findAll"].as_str() {
        let found =
            sql_schema::find_all::<Todo, _>(sqlx::query(sqlx::AssertSqlSafe(text)), sql).await;
        return decoded(found);
    }
    if let Some(text) = step["findOne"].as_str() {
        let found =
            sql_schema::find_one::<Todo, _>(sqlx::query(sqlx::AssertSqlSafe(text)), sql).await;
        return decoded(found);
    }
    if let Some(text) = step["findOneOption"].as_str() {
        let found =
            sql_schema::find_one_option::<Todo, _>(sqlx::query(sqlx::AssertSqlSafe(text)), sql)
                .await;
        return decoded(found);
    }
    let record = step["migrate"].as_object().expect("a known step");
    let record = record.iter().map(|(key, statements)| {
        let statements: Vec<_> = statements
            .as_array()
            .unwrap()
            .iter()
            .map(|statement| statement.as_str().unwrap())
            .collect();
        (key.clone(), statements.join(";\n"))
    });
    match migrator::run(sql, MigratorOptions::new(migrator::from_record(record))).await {
        Ok(completed) => json!({ "completed": completed }),
        Err(MigratorError::Migration(error)) => {
            let cause = error
                .cause
                .as_deref()
                .and_then(|cause| cause.downcast_ref::<SqlError>())
                .map(|cause| cause.reason.kind.tag());
            let mut out = json!({ "kind": format!("{:?}", error.kind), "message": error.message });
            if let Some(cause) = cause {
                out["cause"] = json!(cause);
            }
            json!({ "migrationError": out })
        }
        Err(MigratorError::Sql(error)) => json!({ "error": sql_error(&error) }),
    }
}

fn decoded<T: Serialize>(found: Result<T, SqlSchemaError>) -> Value {
    match found {
        Ok(value) => json!({ "value": value }),
        Err(SqlSchemaError::Sql(error)) => json!({ "error": sql_error(&error) }),
        Err(SqlSchemaError::Schema(error)) => json!({ "schemaError": error.to_string() }),
        Err(SqlSchemaError::NoSuchElement) => json!({ "noSuchElement": true }),
    }
}

fn sql_error(error: &SqlError) -> Value {
    let mut out = json!({ "tag": error.reason.kind.tag(), "retryable": error.is_retryable() });
    if let Some(cause) = error.database_error() {
        out["cause"] = json!(cause.message());
    }
    if let rsfx::sql::ReasonKind::UniqueViolation { constraint } = &error.reason.kind {
        out["constraint"] = json!(constraint);
    }
    out
}

/// One spelling per number, as JSON has one number type.
fn canonical(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 2f64.powi(53) => {
                json!(float as i64)
            }
            _ => Value::Number(number),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect(),
        ),
        other => other,
    }
}
