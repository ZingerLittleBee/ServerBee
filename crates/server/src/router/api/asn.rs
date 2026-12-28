use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::State;
use axum::routing;
use axum::{Json, Router};
use serde::Serialize;
use utoipa::ToSchema;

use crate::error::{ApiResponse, AppError, ok};
use crate::service::asn;
use crate::state::AppState;

/// RAII guard that clears an in-flight download flag on drop (including early
/// return, async future cancellation, or panic).
struct DownloadGuard<'a>(&'a AtomicBool);

impl<'a> DownloadGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Option<Self> {
        if flag.swap(true, Ordering::SeqCst) {
            None
        } else {
            Some(Self(flag))
        }
    }
}

impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Serialize, ToSchema)]
pub struct AsnStatus {
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AsnDownloadResponse {
    pub success: bool,
    pub message: String,
}

#[utoipa::path(
    get,
    path = "/api/asn/status",
    tag = "asn",
    responses(
        (status = 200, description = "ASN database install status", body = AsnStatus),
    )
)]
pub async fn asn_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<AsnStatus>>, AppError> {
    let guard = state.asn.read().unwrap();
    let status = match guard.as_ref() {
        Some(service) => {
            let source = if !state.config.asn.mmdb_path.is_empty() {
                "custom"
            } else {
                "downloaded"
            };
            let (file_size, updated_at) = std::fs::metadata(&service.source_path)
                .map(|m| {
                    let size = m.len() as i64;
                    let modified = m.modified().ok().map(|t| {
                        let dt: chrono::DateTime<chrono::Utc> = t.into();
                        dt.to_rfc3339()
                    });
                    (Some(size), modified)
                })
                .unwrap_or((None, None));
            AsnStatus {
                installed: true,
                source: Some(source.to_string()),
                file_size,
                updated_at,
            }
        }
        None => AsnStatus {
            installed: false,
            source: None,
            file_size: None,
            updated_at: None,
        },
    };
    ok(status)
}

#[utoipa::path(
    post,
    path = "/api/asn/download",
    tag = "asn",
    responses(
        (status = 200, description = "ASN download result", body = AsnDownloadResponse),
    )
)]
pub async fn asn_download(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<AsnDownloadResponse>>, AppError> {
    asn_download_with(state, |data_dir| async move {
        asn::download_dbip_asn(&data_dir).await
    })
    .await
}

async fn asn_download_with<F, Fut>(
    state: Arc<AppState>,
    download: F,
) -> Result<Json<ApiResponse<AsnDownloadResponse>>, AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<asn::AsnService, String>>,
{
    // Concurrent download guard — automatically cleared on return, cancel, or panic.
    let Some(_download_guard) = DownloadGuard::acquire(&state.asn_downloading) else {
        return ok(AsnDownloadResponse {
            success: false,
            message: "Download already in progress".to_string(),
        });
    };

    let result = download(state.config.server.data_dir.clone()).await;

    match result {
        Ok(service) => {
            let mut guard = state.asn.write().unwrap();
            *guard = Some(service);
            ok(AsnDownloadResponse {
                success: true,
                message: "ASN database installed successfully".to_string(),
            })
        }
        Err(e) => ok(AsnDownloadResponse {
            success: false,
            message: e,
        }),
    }
}

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new().route("/asn/status", routing::get(asn_status))
}

pub fn write_router() -> Router<Arc<AppState>> {
    Router::new().route("/asn/download", routing::post(asn_download))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::test_utils::setup_test_db;

    async fn test_state() -> (Arc<AppState>, tempfile::TempDir) {
        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_string_lossy().to_string();
        let state = AppState::new(db, config).await.expect("build test state");
        (state, tmp)
    }

    #[tokio::test]
    async fn download_returns_already_in_progress_when_flag_set() {
        let (state, _tmp) = test_state().await;
        state.asn_downloading.store(true, Ordering::SeqCst);

        let response = asn_download(State(Arc::clone(&state)))
            .await
            .expect("download should return a body, not an error");
        let body = &response.0.data;
        assert!(!body.success);
        assert_eq!(body.message, "Download already in progress");
        assert!(state.asn_downloading.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn download_guard_resets_flag_when_request_future_is_cancelled() {
        let (state, _tmp) = test_state().await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();

        let state_for_task = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            let _ = asn_download_with(state_for_task, move |_| async move {
                let _ = started_tx.send(());
                std::future::pending::<Result<asn::AsnService, String>>().await
            })
            .await;
        });

        started_rx.await.expect("download task should have started");
        assert!(
            state.asn_downloading.load(Ordering::SeqCst),
            "flag must be true while download is in progress"
        );

        // Concurrent request sees "Download already in progress".
        let concurrent = asn_download(State(Arc::clone(&state)))
            .await
            .expect("concurrent request returns body");
        assert!(!concurrent.0.data.success);
        assert_eq!(concurrent.0.data.message, "Download already in progress");

        // Cancel the in-flight request (simulating client disconnect / timeout).
        handle.abort();
        let _ = handle.await;

        assert!(
            !state.asn_downloading.load(Ordering::SeqCst),
            "flag must reset to false after future cancellation"
        );

        // Subsequent download must be allowed to proceed rather than wedged.
        let retry = asn_download_with(Arc::clone(&state), |_| async {
            Err("simulated upstream error".to_string())
        })
        .await
        .expect("retry should return body");
        assert!(!retry.0.data.success);
        assert_eq!(retry.0.data.message, "simulated upstream error");
        assert!(!state.asn_downloading.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn download_guard_resets_flag_on_panic() {
        let (state, _tmp) = test_state().await;
        let state_for_task = Arc::clone(&state);

        let join_err = tokio::spawn(async move {
            let _ = asn_download_with(state_for_task, |_| async {
                panic!("simulated download panic");
            })
            .await;
        })
        .await
        .expect_err("task should panic");
        assert!(join_err.is_panic());
        assert!(
            !state.asn_downloading.load(Ordering::SeqCst),
            "flag must reset to false after panic"
        );
    }
}
