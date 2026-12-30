use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr, Statement, Value};

/// Maximum rows deleted per SQLite autocommit statement. Keeps each WAL write
/// lock brief so concurrent writers never hit multi-second stalls or
/// `SQLITE_BUSY` timeouts during large retention or cascade purges.
pub const DEFAULT_DELETE_CHUNK_SIZE: u64 = 5_000;

/// Brief yield between consecutive chunks when more rows remain. Skipped on the
/// final (or only) chunk so small deletes incur zero extra latency.
const INTER_CHUNK_YIELD: Duration = Duration::from_millis(5);

/// Delete rows matching `where_clause` from `table` in bounded `rowid` chunks
/// (5,000 rows per statement) with a brief yield between chunks.
///
/// `table` and `where_clause` must be static SQL identifiers/predicates (never
/// user-controlled text); bind dynamic values via `values`.
pub async fn delete_in_chunks(
    db: &DatabaseConnection,
    table: &str,
    where_clause: &str,
    values: Vec<Value>,
) -> Result<u64, DbErr> {
    delete_in_chunks_with_size(db, table, where_clause, values, DEFAULT_DELETE_CHUNK_SIZE).await
}

/// Delete matching rows using an explicit `chunk_size` (primarily for tests).
pub async fn delete_in_chunks_with_size(
    db: &DatabaseConnection,
    table: &str,
    where_clause: &str,
    values: Vec<Value>,
    chunk_size: u64,
) -> Result<u64, DbErr> {
    let chunk_size = chunk_size.max(1);
    let sql = format!(
        "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table} WHERE {where_clause} LIMIT {chunk_size})"
    );
    let backend = DatabaseBackend::Sqlite;
    let mut total_deleted: u64 = 0;

    loop {
        let result = db
            .execute(Statement::from_sql_and_values(
                backend,
                sql.clone(),
                values.clone(),
            ))
            .await?;
        let deleted = result.rows_affected();
        total_deleted += deleted;

        if deleted < chunk_size {
            break;
        }

        tokio::time::sleep(INTER_CHUNK_YIELD).await;
    }

    Ok(total_deleted)
}

#[cfg(test)]
mod tests {
    use chrono::{Duration as ChronoDuration, Utc};
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    use crate::entity::ping_record;
    use crate::test_utils::setup_test_db;

    use super::*;

    async fn seed_ping_records(db: &DatabaseConnection, count: usize, days_ago: i64) {
        let ts = Utc::now() - ChronoDuration::days(days_ago);
        for i in 0..count {
            ping_record::ActiveModel {
                id: sea_orm::NotSet,
                task_id: Set(format!("task-{i}")),
                server_id: Set("srv-chunk".to_string()),
                latency: Set(10.0),
                success: Set(true),
                error: Set(None),
                time: Set(ts),
            }
            .insert(db)
            .await
            .expect("seed ping_record");
        }
    }

    #[tokio::test]
    async fn delete_in_chunks_removes_all_matching_rows_across_multiple_batches() {
        let (db, _tmp) = setup_test_db().await;
        seed_ping_records(&db, 12, 40).await;
        seed_ping_records(&db, 3, 1).await;

        let cutoff = Utc::now() - ChronoDuration::days(10);
        let deleted = delete_in_chunks_with_size(&db, "ping_records", "time < ?", vec![cutoff.into()], 5)
            .await
            .expect("chunked delete should succeed");

        assert_eq!(deleted, 12);
        let remaining = ping_record::Entity::find().all(&db).await.unwrap();
        assert_eq!(remaining.len(), 3);
    }

    #[tokio::test]
    async fn delete_in_chunks_handles_exact_multiple_and_empty_match() {
        let (db, _tmp) = setup_test_db().await;
        seed_ping_records(&db, 10, 40).await;

        let cutoff = Utc::now() - ChronoDuration::days(10);
        let deleted = delete_in_chunks_with_size(&db, "ping_records", "time < ?", vec![cutoff.into()], 5)
            .await
            .expect("chunked delete exact multiple should succeed");
        assert_eq!(deleted, 10);

        let second = delete_in_chunks_with_size(&db, "ping_records", "time < ?", vec![cutoff.into()], 5)
            .await
            .expect("chunked delete empty match should succeed");
        assert_eq!(second, 0);
    }
}
