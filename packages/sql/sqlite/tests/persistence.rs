//! One database, read and written by `BackingPersistence::sql` and by Effect's
//! `Persistence.layerSql` (conformance/sql/persistence.ts, run with node).

use std::path::Path;
use std::time::Duration;

use rsfx::Exit;
use rsfx::persistence::{BackingPersistence, Persistable, Persistence, PrimaryKey};
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClientConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

struct GetProject(&'static str);

impl PrimaryKey for GetProject {
    fn primary_key(&self) -> String {
        format!("GetProject:{}", self.0)
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Project {
    title: String,
    downloads: f64,
}

impl Persistable for GetProject {
    type Success = Project;
    type Error = String;
}

fn project(title: &str, downloads: f64) -> Exit<Project, String> {
    let title = title.to_owned();
    Exit::succeed(Project { title, downloads })
}

#[tokio::test]
async fn effect_and_rsfx_share_one_table() {
    let dir = std::env::temp_dir().join(format!("rsfx-shared-table-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let filename = dir.join("shared.db");
    let _ = std::fs::remove_file(&filename);
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: filename.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    let backing = BackingPersistence::sql(sql.clone()).await.unwrap();
    let store = Persistence::new(backing.clone()).make("projects", |exit, _: &GetProject| {
        exit.is_success().then_some(Duration::from_secs(3600))
    });
    store
        .set_many(&[
            (GetProject("found"), project("Sodium \"é\"", 1e21)),
            (GetProject("failed"), Exit::fail("NotFound".to_owned())),
        ])
        .await
        .unwrap();
    let expired = json!({ "_tag": "Success", "value": { "title": "Old", "downloads": 1 } });
    backing
        .make("projects")
        .set_many_until(vec![("GetProject:expired".into(), expired, Some(1.0))])
        .await
        .unwrap();

    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../conformance/sql/persistence.ts");
    let output = tokio::process::Command::new("node")
        .arg(script)
        .arg(&filename)
        .output()
        .await
        .expect("node runs Effect's side; install Node and `pnpm install`");
    assert!(
        output.status.success(),
        "persistence.ts failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let effect: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(effect[0]["value"]["title"], "Sodium \"é\"");
    assert_eq!(effect[0]["value"]["downloads"].as_f64(), Some(1e21));
    let failure = effect[1]["failure"].as_str().unwrap();
    assert!(failure.contains("NotFound"), "{failure}");
    assert_eq!(effect[2], Value::Null);
    assert_eq!(effect[3], Value::Null);

    let from_effect = store
        .get_many(&[GetProject("effect-found"), GetProject("effect-failed")])
        .await
        .unwrap();
    assert_eq!(
        from_effect,
        [
            Some(project("É \"quoted\"", 1.5)),
            Some(Exit::fail("NotFound".to_owned()))
        ]
    );
    let expires: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, typeof(expires) FROM effect_persistence
        WHERE id LIKE '%found' ORDER BY id",
    )
    .fetch_all(&sql)
    .await
    .unwrap();
    let integer = |id: &str| (id.to_owned(), "integer".to_owned());
    assert_eq!(
        expires,
        [
            integer("GetProject:effect-found"),
            integer("GetProject:found")
        ]
    );
}
