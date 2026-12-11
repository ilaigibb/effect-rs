//! A `DateTimeUtc` column, bound and read as itself, holds what chrono's `DateTime<Utc>` holds.

use rsfx::schema::DateTimeUtc;
use rsfx_sql_sqlite::sqlite_client::{self, SqliteClientConfig};

#[tokio::test]
async fn a_date_time_column_reads_back_what_was_written() {
    let sql = sqlite_client::make(SqliteClientConfig {
        filename: ":memory:".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    sqlx::query("CREATE TABLE stamps (at TEXT NOT NULL)")
        .execute(&sql)
        .await
        .unwrap();
    let at = DateTimeUtc::from_timestamp_millis(1_796_983_200_250).unwrap();
    sqlx::query("INSERT INTO stamps (at) VALUES (?)")
        .bind(at)
        .execute(&sql)
        .await
        .unwrap();

    let read: DateTimeUtc = sqlx::query_scalar("SELECT at FROM stamps")
        .fetch_one(&sql)
        .await
        .unwrap();
    assert_eq!(read, at);
    let chrono: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT at FROM stamps")
        .fetch_one(&sql)
        .await
        .unwrap();
    assert_eq!(chrono, at.0);
}
