use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, header};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use futures_util::Stream;
use sea_orm::SqlxSqliteConnector;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio_util::io::ReaderStream;

use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::router::utils::extract_client_ip;
use crate::service::audit::AuditService;
use crate::service::config::ConfigService;
use crate::state::AppState;

struct CleanupBackupStream {
    inner: ReaderStream<tokio::fs::File>,
    path: PathBuf,
}

impl Drop for CleanupBackupStream {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Stream for CleanupBackupStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

const CONFIG_KEY_SETTINGS: &str = "system_settings";

#[derive(Debug, Clone, Serialize, Deserialize, Default, utoipa::ToSchema)]
pub struct SystemSettings {
    site_name: Option<String>,
    site_description: Option<String>,
    custom_css: Option<String>,
    custom_js: Option<String>,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/settings", get(get_settings))
        .route("/settings", put(update_settings))
        .route("/settings/backup", post(create_backup))
        .route("/settings/restore", post(restore_backup))
}

#[utoipa::path(
    get,
    path = "/api/settings",
    tag = "settings",
    responses(
        (status = 200, description = "System settings", body = SystemSettings),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn get_settings(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<SystemSettings>>, AppError> {
    let settings: SystemSettings = ConfigService::get_typed(&state.db, CONFIG_KEY_SETTINGS)
        .await?
        .unwrap_or_default();
    ok(settings)
}

#[utoipa::path(
    put,
    path = "/api/settings",
    tag = "settings",
    request_body = SystemSettings,
    responses(
        (status = 200, description = "Settings updated", body = SystemSettings),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn update_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SystemSettings>,
) -> Result<Json<ApiResponse<SystemSettings>>, AppError> {
    ConfigService::set_typed(&state.db, CONFIG_KEY_SETTINGS, &body).await?;
    ok(body)
}

/// Download a backup of the SQLite database.
#[utoipa::path(
    post,
    path = "/api/settings/backup",
    tag = "settings",
    responses(
        (status = 200, description = "Database backup file (SQLite)"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn create_backup(
    State(state): State<Arc<AppState>>,
    Extension(actor): Extension<CurrentUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<axum::response::Response, AppError> {
    let db_path = resolve_db_path(&state.config);

    let backup_path = format!("{db_path}.backup.{}", uuid::Uuid::new_v4());
    use sea_orm::ConnectionTrait;
    let stmt = sea_orm::Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        format!("VACUUM INTO '{backup_path}'"),
    );
    state
        .db
        .execute(stmt)
        .await
        .map_err(|e| AppError::Internal(format!("Backup failed: {e}")))?;

    let file = match tokio::fs::File::open(&backup_path).await {
        Ok(file) => file,
        Err(e) => {
            let _ = tokio::fs::remove_file(&backup_path).await;
            return Err(AppError::Internal(format!(
                "Failed to open backup file: {e}"
            )));
        }
    };
    let file_len = match file.metadata().await {
        Ok(meta) => meta.len(),
        Err(e) => {
            drop(file);
            let _ = tokio::fs::remove_file(&backup_path).await;
            return Err(AppError::Internal(format!(
                "Failed to stat backup file: {e}"
            )));
        }
    };

    let caller_ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "settings.backup",
        Some(&format!("bytes={file_len}")),
        &caller_ip,
    )
    .await;

    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let filename = format!("serverbee_backup_{timestamp}.db");

    let stream = CleanupBackupStream {
        inner: ReaderStream::new(file),
        path: PathBuf::from(&backup_path),
    };

    axum::response::Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, file_len.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from_stream(stream))
        .map_err(|e| AppError::Internal(format!("Response build error: {e}")))
}

/// Restore the database from an uploaded backup file.
/// The server should be restarted after restore.
/// Note: request body is raw binary (application/octet-stream).
#[utoipa::path(
    post,
    path = "/api/settings/restore",
    tag = "settings",
    request_body(content = String, content_type = "application/octet-stream", description = "SQLite backup file"),
    responses(
        (status = 200, description = "Database restored, restart required"),
        (status = 400, description = "Invalid backup file"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn restore_backup(
    State(state): State<Arc<AppState>>,
    Extension(actor): Extension<CurrentUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    if body.len() < 16 {
        return Err(AppError::Validation(
            "Invalid backup file: too small".to_string(),
        ));
    }

    // Validate SQLite header magic
    if &body[..16] != b"SQLite format 3\0" {
        return Err(AppError::Validation(
            "Invalid backup file: not a SQLite database".to_string(),
        ));
    }

    let db_path = resolve_db_path(&state.config);

    // Write the uploaded file to a unique staging path first
    let staging_path = format!("{db_path}.restore.{}", uuid::Uuid::new_v4());
    tokio::fs::write(&staging_path, &body)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to write restore file: {e}")))?;

    replace_database_files(&db_path, &staging_path).await?;

    // Audit: replacing the live DB with an uploaded file can backdoor the whole
    // instance — record it before the operator restarts.
    //
    // `state.db`'s pooled connections still hold the pre-restore inode (the file
    // we just renamed to `.pre-restore`), so a row written through `state.db`
    // would land in the now-discarded database and be lost after the mandatory
    // restart. Open a short-lived connection to the freshly restored file so the
    // forensic record persists into the DB the server will reopen. A tracing
    // line is emitted unconditionally as a durable fallback.
    let caller_ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    tracing::warn!(
        user_id = %actor.user_id,
        ip = %caller_ip,
        bytes = body.len(),
        "audit: settings.restore — live database replaced via restore endpoint"
    );
    match SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&db_path))
        .await
    {
        Ok(pool) => {
            let restored_db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);
            let _ = AuditService::log(
                &restored_db,
                &actor.user_id,
                "settings.restore",
                Some(&format!("bytes={}", body.len())),
                &caller_ip,
            )
            .await;
            let _ = restored_db.close().await;
        }
        Err(e) => {
            tracing::error!("failed to open restored DB to persist restore audit log: {e}");
        }
    }

    ok("Database restored. Please restart the server.")
}

const SQLITE_SIDECAR_SUFFIXES: &[&str] = &["-wal", "-shm", "-journal"];

async fn remove_file_if_exists(path: &str) -> Result<(), std::io::Error> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

async fn move_if_exists(src: &str, dst: &str) -> Result<bool, std::io::Error> {
    match tokio::fs::rename(src, dst).await {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

async fn rollback_moved_files(moved: &[(String, String)]) {
    for (orig, backup) in moved.iter().rev() {
        if let Err(rollback_err) = tokio::fs::rename(backup, orig).await {
            tracing::error!(
                backup = %backup,
                orig = %orig,
                error = %rollback_err,
                "Failed to roll back database file after restore failure"
            );
        }
    }
}

/// Replace `db_path` with `staging_path`, moving the previous database and any
/// SQLite WAL/SHM/journal sidecars to `.pre-restore*` so reopening `db_path`
/// cannot replay stale pre-restore WAL frames onto the restored database.
/// Rolls back every moved file if moving `staging_path` into place fails.
async fn replace_database_files(db_path: &str, staging_path: &str) -> Result<(), AppError> {
    let backup_path = format!("{db_path}.pre-restore");

    let _ = remove_file_if_exists(&backup_path).await;
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let _ = remove_file_if_exists(&format!("{backup_path}{suffix}")).await;
    }

    let mut moved: Vec<(String, String)> = Vec::with_capacity(1 + SQLITE_SIDECAR_SUFFIXES.len());

    // Backup current DB
    match move_if_exists(db_path, &backup_path).await {
        Ok(true) => moved.push((db_path.to_string(), backup_path.clone())),
        Ok(false) => {}
        Err(e) => {
            let _ = remove_file_if_exists(staging_path).await;
            return Err(AppError::Internal(format!(
                "Failed to backup current DB: {e}"
            )));
        }
    }

    // Move SQLite sidecars (-wal, -shm, -journal) away before putting the
    // restored DB in place so SQLite does not recover pre-restore WAL frames
    // against the newly restored database file.
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let sidecar = format!("{db_path}{suffix}");
        let sidecar_backup = format!("{backup_path}{suffix}");
        match move_if_exists(&sidecar, &sidecar_backup).await {
            Ok(true) => moved.push((sidecar, sidecar_backup)),
            Ok(false) => {}
            Err(e) => {
                rollback_moved_files(&moved).await;
                let _ = remove_file_if_exists(staging_path).await;
                return Err(AppError::Internal(format!(
                    "Failed to move SQLite sidecar {sidecar}: {e}"
                )));
            }
        }
    }

    // Move staged file to DB path; roll back previous DB and sidecars on failure.
    if let Err(e) = tokio::fs::rename(staging_path, db_path).await {
        rollback_moved_files(&moved).await;
        let _ = remove_file_if_exists(staging_path).await;
        return Err(AppError::Internal(format!("Failed to restore DB: {e}")));
    }

    Ok(())
}

fn resolve_db_path(config: &crate::config::AppConfig) -> String {
    let data_dir = &config.server.data_dir;
    let db_path = &config.database.path;
    if std::path::Path::new(db_path).is_absolute() {
        db_path.clone()
    } else {
        format!("{}/{}", data_dir.trim_end_matches('/'), db_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqliteJournalMode;
    use sqlx::{Executor, Row};

    #[tokio::test]
    async fn replace_database_files_clears_wal_and_shm_so_reopen_preserves_restored_db() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db_path = tmp.path().join("live.db").to_str().unwrap().to_string();
        let backup_path = tmp.path().join("snapshot.db").to_str().unwrap().to_string();
        let staging_path = format!("{db_path}.restore.test");

        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(opts)
            .await
            .unwrap();

        sqlx::query("CREATE TABLE items (name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO items (name) VALUES ('before_backup')")
            .execute(&pool)
            .await
            .unwrap();

        // Take a consistent snapshot via VACUUM INTO (same as create_backup).
        sqlx::query(&format!("VACUUM INTO '{backup_path}'"))
            .execute(&pool)
            .await
            .unwrap();

        // Hold an open read transaction on one pooled connection so subsequent
        // mutations stay uncheckpointed in the -wal file.
        let mut reader = pool.acquire().await.unwrap();
        reader.execute("BEGIN DEFERRED").await.unwrap();
        let _: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM items")
            .fetch_one(&mut *reader)
            .await
            .unwrap();

        sqlx::query("DELETE FROM items")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO items (name) VALUES ('post_backup_in_wal')")
            .execute(&pool)
            .await
            .unwrap();

        let wal_path = format!("{db_path}-wal");
        let shm_path = format!("{db_path}-shm");
        assert!(
            std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0) > 0,
            "WAL file should contain uncheckpointed post-backup frames"
        );
        assert!(std::path::Path::new(&shm_path).exists());

        // Stage the backup and swap it into place while `pool` is still open.
        tokio::fs::copy(&backup_path, &staging_path).await.unwrap();
        replace_database_files(&db_path, &staging_path)
            .await
            .expect("replace_database_files should succeed");

        assert!(
            !std::path::Path::new(&wal_path).exists(),
            "stale -wal sidecar must be removed from restored DB path"
        );
        assert!(
            !std::path::Path::new(&shm_path).exists(),
            "stale -shm sidecar must be removed from restored DB path"
        );

        // Immediately reopen a fresh connection to db_path (just like restore_backup's
        // audit log connection) and verify integrity and restored contents.
        let reopened = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&db_path))
            .await
            .unwrap();

        let integrity: (String,) = sqlx::query_as("PRAGMA integrity_check")
            .fetch_one(&reopened)
            .await
            .unwrap();
        assert_eq!(integrity.0, "ok");

        sqlx::query("INSERT INTO items (name) VALUES ('audit_after_restore')")
            .execute(&reopened)
            .await
            .unwrap();

        let rows: Vec<String> = sqlx::query("SELECT name FROM items ORDER BY name")
            .fetch_all(&reopened)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>(0))
            .collect();
        assert_eq!(rows, vec!["audit_after_restore", "before_backup"]);

        reopened.close().await;
        drop(reader);
        pool.close().await;
    }

    #[tokio::test]
    async fn replace_database_files_rolls_back_db_and_sidecars_on_staging_rename_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db_path = tmp.path().join("live.db").to_str().unwrap().to_string();
        let wal_path = format!("{db_path}-wal");
        let shm_path = format!("{db_path}-shm");
        let missing_staging = tmp
            .path()
            .join("does-not-exist.restore")
            .to_str()
            .unwrap()
            .to_string();

        tokio::fs::write(&db_path, b"orig-db").await.unwrap();
        tokio::fs::write(&wal_path, b"orig-wal").await.unwrap();
        tokio::fs::write(&shm_path, b"orig-shm").await.unwrap();

        let err = replace_database_files(&db_path, &missing_staging)
            .await
            .expect_err("missing staging file must fail restore");
        assert!(matches!(err, AppError::Internal(_)));

        assert_eq!(tokio::fs::read(&db_path).await.unwrap(), b"orig-db");
        assert_eq!(tokio::fs::read(&wal_path).await.unwrap(), b"orig-wal");
        assert_eq!(tokio::fs::read(&shm_path).await.unwrap(), b"orig-shm");
    }
}
