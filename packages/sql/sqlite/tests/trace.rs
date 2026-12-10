//! A handler's queries are spans in the trace of the RPC call that ran them.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use rsfx::rpc::{RpcClient, RpcServer, rpc, rpc_group};
use rsfx::sql::SqlError;
use rsfx::tracer::{self, Span};
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClientConfig};
use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

#[rpc(tag = "todos.add", success = i64)]
#[derive(Debug, Serialize, Deserialize)]
struct AddTodo {
    title: String,
}

rpc_group!(struct Todos { AddTodo });

#[tokio::test]
async fn queries_are_spans_under_the_calling_rpc() {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: ":memory:".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    sqlx::query("CREATE TABLE todos (id INTEGER PRIMARY KEY, title TEXT NOT NULL)")
        .execute(&sql)
        .await
        .unwrap();
    let spans = Recorded::default();
    let _subscriber = tracing::subscriber::set_default(spans.clone());
    let server = RpcServer::builder::<Todos>()
        .handle(move |AddTodo { title }, _| {
            let sql = sql.clone();
            async move {
                sql.with_transaction(async |tx| {
                    sqlx::query("INSERT INTO todos (title) VALUES (?)")
                        .bind(title)
                        .execute(&mut *tx)
                        .await?;
                    Ok::<_, SqlError>(())
                })
                .await
                .unwrap();
                let id: i64 = sqlx::query_scalar("SELECT max(id) FROM todos")
                    .fetch_one(&sql)
                    .await
                    .unwrap();
                Ok(id)
            }
        })
        .build()
        .unwrap();
    let client = RpcClient::<Todos>::memory(&server);
    let caller = Span::root();
    let id = tracer::with_span(
        caller.clone(),
        client.call(AddTodo {
            title: "trace me".into(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(id, 1);

    let spans = spans.0.lock().unwrap();
    let named = |name: &str| -> Vec<&HashMap<String, String>> {
        spans
            .iter()
            .filter(|span| span["otel.name"] == name)
            .collect()
    };
    let [rpc] = named("todos.add")[..] else {
        panic!("one RPC span: {spans:?}")
    };
    let [transaction] = named("sql.transaction")[..] else {
        panic!("one transaction span: {spans:?}")
    };
    let [insert, select] = named("sqlite")[..] else {
        panic!("two statement spans: {spans:?}")
    };
    let controls: Vec<_> = spans
        .iter()
        .filter(|span| span.get("db.operation.name").is_some())
        .collect();

    for span in [rpc, transaction, insert, select]
        .into_iter()
        .chain(controls.iter().copied())
    {
        assert_eq!(span["trace_id"], caller.trace_id, "{span:?}");
    }
    assert_eq!(transaction["parent_span_id"], rpc["span_id"]);
    assert_eq!(insert["parent_span_id"], transaction["span_id"]);
    assert_eq!(
        insert["db.query.text"],
        "INSERT INTO todos (title) VALUES (?)"
    );
    assert_eq!(insert["db.system.name"], "sqlite");
    assert_eq!(select["parent_span_id"], rpc["span_id"]);
    let operations: Vec<_> = controls
        .iter()
        .map(|span| span["db.operation.name"].as_str())
        .collect();
    assert_eq!(operations, ["BEGIN", "COMMIT"]);
    for control in controls {
        assert_eq!(control["parent_span_id"], transaction["span_id"]);
    }
}

/// Every span opened while it is the default subscriber, with its fields as text.
#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<HashMap<String, String>>>>);

impl Subscriber for Recorded {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        let mut spans = self.0.lock().unwrap();
        spans.push(fields.0);
        Id::from_u64(spans.len() as u64)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[derive(Default)]
struct Fields(HashMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}
