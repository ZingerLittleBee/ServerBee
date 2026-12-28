use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Multipart, Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};

use crate::router::utils::extract_client_ip;
use serde::{Deserialize, Serialize};

use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::service::agent_manager::AgentManager;
use crate::service::audit::AuditService;
use crate::service::capability_gate::require_capability_online;
use crate::service::file_transfer::{TransferDirection, TransferInfo};
use crate::state::AppState;
use serverbee_common::constants::{CAP_FILE, MAX_FILE_CHUNK_SIZE};
use serverbee_common::protocol::{AgentMessage, ServerMessage};
use serverbee_common::types::FileEntry;

// ---------------------------------------------------------------------------
// Request / Response DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ListFilesRequest {
    path: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ListFilesResponse {
    entries: Vec<FileEntry>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct StatRequest {
    path: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct StatResponse {
    entry: FileEntry,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ReadRequest {
    path: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ReadResponse {
    content: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct WriteRequest {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct DeleteRequest {
    path: String,
    #[serde(default)]
    recursive: bool,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MkdirRequest {
    path: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MoveRequest {
    from: String,
    to: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct DownloadRequest {
    path: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DownloadResponse {
    transfer_id: String,
    status: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SuccessResponse {
    success: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TransfersResponse {
    transfers: Vec<TransferInfo>,
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// All file endpoints are admin-only. File read/list/stat/download can pull
/// arbitrary files off a managed host (e.g. `/etc/passwd`, application
/// secrets), so they are not exposed to read-only members alongside ordinary
/// monitoring data — the effective access is closer to terminal-level than
/// read-only.
///
/// `max_upload_size` sets the Axum `DefaultBodyLimit` on the upload route
/// so that the framework accepts bodies up to this size before the handler's
/// streaming check kicks in.
pub fn write_router(max_upload_size: usize) -> Router<Arc<AppState>> {
    // Add overhead for multipart metadata (boundaries, headers, path field)
    let body_limit = max_upload_size.saturating_add(5 * 1024 * 1024); // +5 MB overhead
    Router::new()
        .route("/files/{server_id}/list", post(list_files))
        .route("/files/{server_id}/stat", post(stat_file))
        .route("/files/{server_id}/read", post(read_file))
        .route("/files/download/{transfer_id}", get(download_file))
        .route("/files/transfers", get(list_transfers))
        .route("/files/{server_id}/write", post(write_file))
        .route("/files/{server_id}/delete", post(delete_file))
        .route("/files/{server_id}/mkdir", post(mkdir))
        .route("/files/{server_id}/move", post(move_file))
        .route("/files/{server_id}/download", post(start_download))
        .route(
            "/files/{server_id}/upload",
            post(upload_file).layer(axum::extract::DefaultBodyLimit::max(body_limit)),
        )
        .route("/files/transfers/{transfer_id}", delete(cancel_transfer))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Map agent-side error messages to the appropriate HTTP error type.
fn agent_error(msg: String) -> AppError {
    if msg == "File capability disabled" {
        AppError::Forbidden(msg)
    } else {
        AppError::BadRequest(msg)
    }
}

/// Validate that the server exists, has CAP_FILE capability, and is online.
async fn validate_file_access(state: &AppState, server_id: &str) -> Result<(), AppError> {
    require_capability_online(state, server_id, CAP_FILE)
        .await
        .map(|_| ())
}

/// Extract a safe basename from a Unix or Windows path and build a valid
/// RFC 6266 `Content-Disposition` header value.
///
/// Splits on both `/` and `\` after trimming trailing separators, strips
/// control characters (including CR/LF/NUL), neutralizes quotes, backslashes,
/// and semicolons inside the quoted ASCII `filename="..."` parameter so they
/// cannot inject header parameters, and emits an RFC 5987 `filename*=UTF-8''...`
/// parameter when the sanitized name contains characters that were sanitized or
/// are non-ASCII.
fn content_disposition_for_path(file_path: &str) -> axum::http::HeaderValue {
    let raw_name = file_path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");

    // Strip control characters (C0, DEL, C1) to prevent CRLF injection and
    // invalid HTTP header values.
    let cleaned: String = raw_name.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim();
    let effective = if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download"
    } else {
        cleaned
    };

    // Build an ASCII-only fallback safe inside double quotes.
    let mut ascii_fallback = String::with_capacity(effective.len());
    let mut needs_utf8_param = false;
    for ch in effective.chars() {
        if ch.is_ascii() {
            match ch {
                '"' | '\\' | ';' => {
                    ascii_fallback.push('_');
                    needs_utf8_param = true;
                }
                c if (0x20..=0x7E).contains(&(c as u8)) => ascii_fallback.push(c),
                _ => {
                    ascii_fallback.push('_');
                    needs_utf8_param = true;
                }
            }
        } else {
            ascii_fallback.push('_');
            needs_utf8_param = true;
        }
    }
    if ascii_fallback.is_empty() {
        ascii_fallback.push_str("download");
    }

    let header_str = if needs_utf8_param {
        // RFC 5987 attr-char encoding: ALPHA / DIGIT / ! # $ & + - . ^ _ ` | ~
        let mut encoded = String::with_capacity(effective.len() * 3);
        for byte in effective.as_bytes() {
            let is_attr_char = byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'&'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                );
            if is_attr_char {
                encoded.push(*byte as char);
            } else {
                use std::fmt::Write;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
        format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
    } else {
        format!("attachment; filename=\"{ascii_fallback}\"")
    };

    axum::http::HeaderValue::from_str(&header_str).unwrap_or_else(|_| {
        axum::http::HeaderValue::from_static("attachment; filename=\"download\"")
    })
}

// ---------------------------------------------------------------------------
// Read handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/list",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = ListFilesRequest,
    responses(
        (status = 200, description = "Directory listing", body = ListFilesResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn list_files(
    State(state): State<Arc<AppState>>,
    Path(server_id): Path<String>,
    Json(body): Json<ListFilesRequest>,
) -> Result<Json<ApiResponse<ListFilesResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let response = state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileList {
                msg_id,
                path: body.path,
            }
        })
        .await?;

    match response {
        AgentMessage::FileListResult { entries, error, .. } => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            ok(ListFilesResponse { entries })
        }
        _ => Err(AppError::Internal("Unexpected response from agent".into())),
    }
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/stat",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = StatRequest,
    responses(
        (status = 200, description = "File metadata", body = StatResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn stat_file(
    State(state): State<Arc<AppState>>,
    Path(server_id): Path<String>,
    Json(body): Json<StatRequest>,
) -> Result<Json<ApiResponse<StatResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let response = state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileStat {
                msg_id,
                path: body.path,
            }
        })
        .await?;

    match response {
        AgentMessage::FileStatResult { entry, error, .. } => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            let entry = entry.ok_or(AppError::Internal("No entry returned".into()))?;
            ok(StatResponse { entry })
        }
        _ => Err(AppError::Internal("Unexpected response from agent".into())),
    }
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/read",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = ReadRequest,
    responses(
        (status = 200, description = "File content (UTF-8)", body = ReadResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn read_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<ReadRequest>,
) -> Result<Json<ApiResponse<ReadResponse>>, AppError> {
    let path = body.path.clone();

    if let Err(error) = validate_file_access(&state, &server_id).await {
        let ip = extract_client_ip(
            &ConnectInfo(addr),
            &headers,
            &state.config.server.trusted_proxies,
        )
        .to_string();
        let detail = serde_json::json!({
            "server_id": server_id,
            "path": path,
            "deny_reason": error.audit_reason(),
        })
        .to_string();
        let _ = AuditService::log(
            &state.db,
            &current_user.user_id,
            "file_read_denied",
            Some(&detail),
            &ip,
        )
        .await;
        return Err(error);
    }

    let response = state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileRead {
                msg_id,
                path: path.clone(),
                max_size: MAX_FILE_CHUNK_SIZE as u64, // 384KB — stays under WS limit after base64
            }
        })
        .await?;

    match response {
        AgentMessage::FileReadResult { content, error, .. } => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            let content = content.unwrap_or_default();
            let ip = extract_client_ip(
                &ConnectInfo(addr),
                &headers,
                &state.config.server.trusted_proxies,
            )
            .to_string();
            let detail = serde_json::json!({
                "server_id": server_id,
                "path": path,
            })
            .to_string();
            let _ = AuditService::log(
                &state.db,
                &current_user.user_id,
                "file_read",
                Some(&detail),
                &ip,
            )
            .await;
            ok(ReadResponse { content })
        }
        _ => Err(AppError::Internal("Unexpected response from agent".into())),
    }
}

#[utoipa::path(
    get,
    path = "/api/files/download/{transfer_id}",
    tag = "files",
    params(("transfer_id" = String, Path, description = "Transfer ID")),
    responses(
        (status = 200, description = "File download stream"),
        (status = 404, description = "Transfer not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn download_file(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Path(transfer_id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    // Verify ownership: only the user who started the transfer can download it
    let owner = state
        .file_transfers
        .get_user_id(&transfer_id)
        .ok_or(AppError::NotFound("Transfer not found".into()))?;
    if owner != current_user.user_id {
        return Err(AppError::NotFound("Transfer not found".into()));
    }

    let info = state
        .file_transfers
        .get(&transfer_id)
        .ok_or(AppError::NotFound("Transfer not found".into()))?;

    if info.status != "ready" {
        return Err(AppError::BadRequest(format!(
            "Transfer not ready, current status: {}",
            info.status
        )));
    }

    let temp_path = state
        .file_transfers
        .temp_file_path(&transfer_id)
        .ok_or(AppError::NotFound("Transfer not found".into()))?;

    let file = tokio::fs::File::open(&temp_path)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to open temp file: {e}")))?;

    let stream = tokio_util::io::ReaderStream::new(file);
    let body = Body::from_stream(stream);

    // Build and validate response headers before removing the transfer so
    // response conversion cannot fail after the temp file is deleted.
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        content_disposition_for_path(&info.file_path),
    );

    // Clean up the transfer after starting the download
    // (temp file will be streamed and then the OS can reclaim it)
    state.file_transfers.remove(&transfer_id);

    Ok((headers, body))
}

#[utoipa::path(
    get,
    path = "/api/files/transfers",
    tag = "files",
    responses(
        (status = 200, description = "Active file transfers", body = TransfersResponse),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn list_transfers(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
) -> Result<Json<ApiResponse<TransfersResponse>>, AppError> {
    let transfers = state.file_transfers.list_for_user(&current_user.user_id);
    ok(TransfersResponse { transfers })
}

// ---------------------------------------------------------------------------
// Write handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/write",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = WriteRequest,
    responses(
        (status = 200, description = "File written", body = SuccessResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn write_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<WriteRequest>,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let result = match state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileWrite {
                msg_id,
                path: body.path.clone(),
                content: body.content,
            }
        })
        .await
    {
        Ok(AgentMessage::FileOpResult { success, error, .. }) => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            ok(SuccessResponse { success })
        }
        Ok(_) => Err(AppError::Internal("Unexpected response from agent".into())),
        Err(e) => Err(e.into()),
    };

    // Audit log (fire-and-forget)
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let detail = serde_json::json!({
        "server_id": server_id,
        "path": body.path,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_write",
        Some(&detail),
        &ip,
    )
    .await;

    result
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/delete",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = DeleteRequest,
    responses(
        (status = 200, description = "File/directory deleted", body = SuccessResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn delete_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<DeleteRequest>,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let result = match state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileDelete {
                msg_id,
                path: body.path.clone(),
                recursive: body.recursive,
            }
        })
        .await
    {
        Ok(AgentMessage::FileOpResult { success, error, .. }) => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            ok(SuccessResponse { success })
        }
        Ok(_) => Err(AppError::Internal("Unexpected response from agent".into())),
        Err(e) => Err(e.into()),
    };

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let detail = serde_json::json!({
        "server_id": server_id,
        "path": body.path,
        "recursive": body.recursive,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_delete",
        Some(&detail),
        &ip,
    )
    .await;

    result
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/mkdir",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = MkdirRequest,
    responses(
        (status = 200, description = "Directory created", body = SuccessResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn mkdir(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<MkdirRequest>,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let result = match state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileMkdir {
                msg_id,
                path: body.path.clone(),
            }
        })
        .await
    {
        Ok(AgentMessage::FileOpResult { success, error, .. }) => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            ok(SuccessResponse { success })
        }
        Ok(_) => Err(AppError::Internal("Unexpected response from agent".into())),
        Err(e) => Err(e.into()),
    };

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let detail = serde_json::json!({
        "server_id": server_id,
        "path": body.path,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_mkdir",
        Some(&detail),
        &ip,
    )
    .await;

    result
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/move",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = MoveRequest,
    responses(
        (status = 200, description = "File/directory moved", body = SuccessResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 408, description = "Agent timeout"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn move_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<MoveRequest>,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let result = match state
        .agent_manager
        .request(&server_id, Duration::from_secs(30), |msg_id| {
            ServerMessage::FileMove {
                msg_id,
                from: body.from.clone(),
                to: body.to.clone(),
            }
        })
        .await
    {
        Ok(AgentMessage::FileOpResult { success, error, .. }) => {
            if let Some(e) = error {
                return Err(agent_error(e));
            }
            ok(SuccessResponse { success })
        }
        Ok(_) => Err(AppError::Internal("Unexpected response from agent".into())),
        Err(e) => Err(e.into()),
    };

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let detail = serde_json::json!({
        "server_id": server_id,
        "from": body.from,
        "to": body.to,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_move",
        Some(&detail),
        &ip,
    )
    .await;

    result
}

/// RAII guard that removes a newly reserved transfer slot on drop unless
/// defused once the start request has been handed off to the agent.
struct TransferCleanupGuard<'a> {
    transfers: &'a crate::service::file_transfer::FileTransferManager,
    transfer_id: Option<String>,
}

impl<'a> TransferCleanupGuard<'a> {
    fn new(
        transfers: &'a crate::service::file_transfer::FileTransferManager,
        transfer_id: String,
    ) -> Self {
        Self {
            transfers,
            transfer_id: Some(transfer_id),
        }
    }

    fn defuse(&mut self) {
        self.transfer_id = None;
    }
}

impl Drop for TransferCleanupGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.transfer_id.take() {
            self.transfers.remove(&id);
        }
    }
}

/// RAII guard that deletes a temporary upload file on drop (covering early
/// `?` returns, panics, and async future cancellations).
struct TempFileGuard {
    path: Option<std::path::PathBuf>,
}

impl TempFileGuard {
    fn new(path: std::path::PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &std::path::Path {
        self.path.as_deref().expect("temp file guard still active")
    }

    async fn remove_now(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn start_download_after_access(
    state: &AppState,
    server_id: &str,
    user_id: &str,
    path: &str,
) -> Result<String, AppError> {
    let transfer_id = state
        .file_transfers
        .create_transfer(
            server_id.to_string(),
            user_id.to_string(),
            TransferDirection::Download,
            path.to_string(),
        )
        .map_err(AppError::TooManyRequests)?;
    let mut transfer_guard = TransferCleanupGuard::new(&state.file_transfers, transfer_id.clone());

    // Send FileDownloadStart to agent
    let sender = state
        .agent_manager
        .get_sender(server_id)
        .ok_or_else(|| AppError::NotFound("Server offline".into()))?;
    sender
        .send(ServerMessage::FileDownloadStart {
            transfer_id: transfer_id.clone(),
            path: path.to_string(),
        })
        .await
        .map_err(|_| AppError::Internal("Failed to send to agent".into()))?;
    transfer_guard.defuse();
    Ok(transfer_id)
}

#[utoipa::path(
    post,
    path = "/api/files/{server_id}/download",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body = DownloadRequest,
    responses(
        (status = 200, description = "Download transfer started", body = DownloadResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 429, description = "Too many concurrent transfers"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn start_download(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    Json(body): Json<DownloadRequest>,
) -> Result<Json<ApiResponse<DownloadResponse>>, AppError> {
    if let Err(error) = validate_file_access(&state, &server_id).await {
        let ip = extract_client_ip(
            &ConnectInfo(addr),
            &headers,
            &state.config.server.trusted_proxies,
        )
        .to_string();
        let detail = serde_json::json!({
            "server_id": server_id,
            "path": body.path,
            "deny_reason": error.audit_reason(),
        })
        .to_string();
        let _ = AuditService::log(
            &state.db,
            &current_user.user_id,
            "file_download_denied",
            Some(&detail),
            &ip,
        )
        .await;
        return Err(error);
    }

    let transfer_id =
        start_download_after_access(&state, &server_id, &current_user.user_id, &body.path).await?;

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    // Download auditing stays on the transfer-start endpoint so a single action
    // consistently represents the user's export request, even though bytes are
    // later served from the transfer stream endpoint.
    let detail = serde_json::json!({
        "server_id": server_id,
        "path": body.path,
        "transfer_id": transfer_id,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_download",
        Some(&detail),
        &ip,
    )
    .await;

    ok(DownloadResponse {
        transfer_id,
        status: "pending".to_string(),
    })
}

#[allow(clippy::too_many_lines)]
#[utoipa::path(
    post,
    path = "/api/files/{server_id}/upload",
    tag = "files",
    params(("server_id" = String, Path, description = "Server ID")),
    request_body(content = String, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "File uploaded", body = SuccessResponse),
        (status = 403, description = "File capability disabled"),
        (status = 404, description = "Server not found or offline"),
        (status = 429, description = "Too many concurrent transfers"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn upload_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(server_id): Path<String>,
    mut multipart: Multipart,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    validate_file_access(&state, &server_id).await?;

    let mut remote_path: Option<String> = None;
    let mut temp_upload = TempFileGuard::new(
        state
            .file_transfers
            .temp_dir()
            .join(format!("{}.upload", uuid::Uuid::new_v4())),
    );
    let mut file_size: u64 = 0;

    // Extract fields from multipart — stream file data to a temp file to avoid OOM
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "path" => {
                remote_path = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| AppError::BadRequest(format!("Failed to read path: {e}")))?,
                );
            }
            "file" => {
                use tokio::io::AsyncWriteExt;
                let mut temp_file = tokio::fs::File::create(temp_upload.path())
                    .await
                    .map_err(|e| AppError::Internal(format!("Failed to create temp file: {e}")))?;
                let mut field = field;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("Failed to read file chunk: {e}")))?
                {
                    file_size += chunk.len() as u64;
                    if file_size > state.config.file.max_upload_size {
                        return Err(AppError::BadRequest(format!(
                            "File size exceeds limit of {} bytes",
                            state.config.file.max_upload_size
                        )));
                    }
                    temp_file.write_all(&chunk).await.map_err(|e| {
                        AppError::Internal(format!("Failed to write temp file: {e}"))
                    })?;
                }
                temp_file
                    .flush()
                    .await
                    .map_err(|e| AppError::Internal(format!("Failed to flush temp file: {e}")))?;
            }
            _ => {}
        }
    }

    let remote_path =
        remote_path.ok_or_else(|| AppError::BadRequest("Missing 'path' field".into()))?;
    if file_size == 0 {
        return Err(AppError::BadRequest("Missing or empty 'file' field".into()));
    }

    let transfer_id = state
        .file_transfers
        .create_transfer(
            server_id.clone(),
            current_user.user_id.clone(),
            TransferDirection::Upload,
            remote_path.clone(),
        )
        .map_err(AppError::TooManyRequests)?;

    // Send FileUploadStart to agent and wait for ack before sending chunks
    let sender = state.agent_manager.get_sender(&server_id).ok_or_else(|| {
        state.file_transfers.remove(&transfer_id);
        AppError::NotFound("Server offline".into())
    })?;

    // Register pending request for the initial ack
    let init_ack_key = AgentManager::upload_ack_key(&transfer_id);
    let init_ack_rx = state
        .agent_manager
        .register_pending_request(&server_id, init_ack_key.clone());

    sender
        .send(ServerMessage::FileUploadStart {
            transfer_id: transfer_id.clone(),
            path: remote_path.clone(),
            size: file_size,
        })
        .await
        .map_err(|_| {
            state.agent_manager.cancel_pending_request(&init_ack_key);
            state.file_transfers.remove(&transfer_id);
            AppError::Internal("Failed to send to agent".into())
        })?;

    // Wait for agent to accept or reject the upload
    match tokio::time::timeout(Duration::from_secs(30), init_ack_rx).await {
        Ok(Ok(AgentMessage::FileUploadAck { .. })) => {
            // Agent accepted, proceed
        }
        Ok(Ok(AgentMessage::FileUploadError { error, .. })) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, error.clone());
            return Err(agent_error(error));
        }
        Ok(Ok(_)) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, "Agent rejected upload".into());
            return Err(AppError::Internal("Agent rejected upload".into()));
        }
        Ok(Err(_)) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, "Agent disconnected".into());
            return Err(AppError::Internal(
                "Agent disconnected during upload".into(),
            ));
        }
        Err(_) => {
            state.agent_manager.cancel_pending_request(&init_ack_key);
            state
                .file_transfers
                .mark_failed(&transfer_id, "Upload start timeout".into());
            return Err(AppError::RequestTimeout(
                "Agent did not respond to upload start".into(),
            ));
        }
    }

    state.file_transfers.mark_in_progress(&transfer_id);
    state.file_transfers.update_size(&transfer_id, file_size);

    // Read from temp file in chunks and send to agent
    use tokio::io::AsyncReadExt;
    let mut temp_reader = tokio::fs::File::open(temp_upload.path())
        .await
        .map_err(|e| {
            state
                .file_transfers
                .mark_failed(&transfer_id, format!("Failed to open temp file: {e}"));
            AppError::Internal(format!("Failed to open temp file: {e}"))
        })?;

    let mut offset: u64 = 0;
    let mut buf = vec![0u8; MAX_FILE_CHUNK_SIZE];
    loop {
        let n = temp_reader.read(&mut buf).await.map_err(|e| {
            state
                .file_transfers
                .mark_failed(&transfer_id, format!("Failed to read temp file: {e}"));
            AppError::Internal(format!("Failed to read temp file: {e}"))
        })?;
        if n == 0 {
            break;
        }

        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);

        // Register pending request for the ack (one at a time since upload is sequential)
        let ack_msg_id = AgentManager::upload_ack_key(&transfer_id);
        let ack_rx = state
            .agent_manager
            .register_pending_request(&server_id, ack_msg_id.clone());

        sender
            .send(ServerMessage::FileUploadChunk {
                transfer_id: transfer_id.clone(),
                offset,
                data: encoded,
            })
            .await
            .map_err(|_| {
                state.agent_manager.cancel_pending_request(&ack_msg_id);
                state
                    .file_transfers
                    .mark_failed(&transfer_id, "Failed to send chunk".into());
                AppError::Internal("Failed to send chunk to agent".into())
            })?;

        // Wait for ack with timeout
        match tokio::time::timeout(Duration::from_secs(30), ack_rx).await {
            Ok(Ok(AgentMessage::FileUploadAck {
                offset: ack_offset, ..
            })) if ack_offset == offset + n as u64 => {
                state
                    .file_transfers
                    .update_progress(&transfer_id, ack_offset);
            }
            Ok(Ok(AgentMessage::FileUploadAck {
                offset: ack_offset, ..
            })) => {
                state.file_transfers.mark_failed(
                    &transfer_id,
                    format!("Unexpected upload ack offset {ack_offset}"),
                );
                return Err(AppError::Internal("Unexpected upload ack offset".into()));
            }
            Ok(Ok(AgentMessage::FileUploadError { error, .. })) => {
                state
                    .file_transfers
                    .mark_failed(&transfer_id, error.clone());
                return Err(AppError::BadRequest(format!("Upload failed: {error}")));
            }
            Ok(Ok(_)) => {
                state
                    .file_transfers
                    .mark_failed(&transfer_id, "Unexpected upload response".into());
                return Err(AppError::Internal("Unexpected upload response".into()));
            }
            Ok(Err(_)) => {
                state
                    .file_transfers
                    .mark_failed(&transfer_id, "Agent disconnected".into());
                return Err(AppError::Internal(
                    "Agent disconnected during upload".into(),
                ));
            }
            Err(_) => {
                state.agent_manager.cancel_pending_request(&ack_msg_id);
                state
                    .file_transfers
                    .mark_failed(&transfer_id, "Upload timeout".into());
                return Err(AppError::RequestTimeout("Upload chunk ack timeout".into()));
            }
        }

        offset += n as u64;
    }

    // Close the reader and remove the upload temp file before awaiting
    // agent-side completion confirmation.
    drop(temp_reader);
    temp_upload.remove_now().await;

    // Register before sending so a fast agent cannot complete before the
    // response slot exists.
    let complete_msg_id = AgentManager::upload_complete_key(&transfer_id);
    let complete_rx = state
        .agent_manager
        .register_pending_request(&server_id, complete_msg_id.clone());

    sender
        .send(ServerMessage::FileUploadEnd {
            transfer_id: transfer_id.clone(),
        })
        .await
        .map_err(|_| {
            state.agent_manager.cancel_pending_request(&complete_msg_id);
            state
                .file_transfers
                .mark_failed(&transfer_id, "Failed to send upload end".into());
            AppError::Internal("Failed to send upload end".into())
        })?;

    match tokio::time::timeout(Duration::from_secs(30), complete_rx).await {
        Ok(Ok(AgentMessage::FileUploadComplete { .. })) => {
            state.file_transfers.mark_ready(&transfer_id);
        }
        Ok(Ok(AgentMessage::FileUploadError { error, .. })) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, error.clone());
            return Err(AppError::BadRequest(format!("Upload failed: {error}")));
        }
        Ok(Ok(_)) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, "Unexpected upload response".into());
            return Err(AppError::Internal("Unexpected upload response".into()));
        }
        Ok(Err(_)) => {
            state
                .file_transfers
                .mark_failed(&transfer_id, "Agent disconnected".into());
            return Err(AppError::Internal("Agent disconnected".into()));
        }
        Err(_) => {
            state.agent_manager.cancel_pending_request(&complete_msg_id);
            state
                .file_transfers
                .mark_failed(&transfer_id, "Upload completion timeout".into());
            return Err(AppError::RequestTimeout(
                "Agent did not confirm upload completion".into(),
            ));
        }
    }

    // Cleanup transfer entry since upload is done
    state.file_transfers.remove(&transfer_id);

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let detail = serde_json::json!({
        "server_id": server_id,
        "path": remote_path,
        "size": file_size,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &current_user.user_id,
        "file_upload",
        Some(&detail),
        &ip,
    )
    .await;

    ok(SuccessResponse { success: true })
}

#[utoipa::path(
    delete,
    path = "/api/files/transfers/{transfer_id}",
    tag = "files",
    params(("transfer_id" = String, Path, description = "Transfer ID")),
    responses(
        (status = 200, description = "Transfer cancelled", body = SuccessResponse),
        (status = 404, description = "Transfer not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn cancel_transfer(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Path(transfer_id): Path<String>,
) -> Result<Json<ApiResponse<SuccessResponse>>, AppError> {
    // Verify ownership
    let owner = state
        .file_transfers
        .get_user_id(&transfer_id)
        .ok_or(AppError::NotFound("Transfer not found".into()))?;
    if owner != current_user.user_id {
        return Err(AppError::NotFound("Transfer not found".into()));
    }

    let info = state
        .file_transfers
        .get(&transfer_id)
        .ok_or(AppError::NotFound("Transfer not found".into()))?;

    // If it's a download in progress, send cancel to agent
    if info.direction == "download"
        && (info.status == "pending" || info.status == "in_progress")
        && let Some(sender) = state.agent_manager.get_sender(&info.server_id)
    {
        let _ = sender
            .send(ServerMessage::FileDownloadCancel {
                transfer_id: transfer_id.clone(),
            })
            .await;
    }

    state.file_transfers.remove(&transfer_id);
    ok(SuccessResponse { success: true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::test_utils::setup_test_db;
    use axum::body::to_bytes;
    use axum::http::StatusCode;

    #[test]
    fn content_disposition_extracts_unix_and_windows_filenames() {
        assert_eq!(
            content_disposition_for_path("/var/log/app.log")
                .to_str()
                .unwrap(),
            r#"attachment; filename="app.log""#
        );
        assert_eq!(
            content_disposition_for_path(r"C:\Users\alice\report.pdf")
                .to_str()
                .unwrap(),
            r#"attachment; filename="report.pdf""#
        );
        assert_eq!(
            content_disposition_for_path("/var/log/app.log/")
                .to_str()
                .unwrap(),
            r#"attachment; filename="app.log""#
        );
        assert_eq!(
            content_disposition_for_path(r"C:\dir\file.bin\")
                .to_str()
                .unwrap(),
            r#"attachment; filename="file.bin""#
        );
    }

    #[test]
    fn content_disposition_falls_back_for_empty_or_root_paths() {
        for path in ["", "/", "\\", "///", ".", "..", "\r\n"] {
            assert_eq!(
                content_disposition_for_path(path).to_str().unwrap(),
                r#"attachment; filename="download""#,
                "path={path:?}"
            );
        }
    }

    #[test]
    fn content_disposition_sanitizes_quotes_semicolons_and_crlf() {
        let hv = content_disposition_for_path("/tmp/evil\"; filename=\"pwn.exe\r\nX-Injected: 1");
        let s = hv.to_str().expect("must produce valid ASCII HeaderValue");
        assert!(
            !s.contains('\r') && !s.contains('\n'),
            "CRLF must be stripped: {s}"
        );
        // Quoted filename parameter must not contain unescaped quotes or semicolons.
        let rest = s
            .strip_prefix("attachment; filename=\"")
            .expect("must start with attachment; filename=\"");
        let (quoted, after) = rest.split_once('"').expect("closing quote");
        assert!(
            !quoted.contains(';'),
            "semicolon leaked inside quotes: {quoted}"
        );
        assert!(
            after.starts_with("; filename*=UTF-8''"),
            "unexpected trailing parameters: {after}"
        );
        assert!(
            !after.contains("filename=\"pwn.exe"),
            "parameter injection occurred: {s}"
        );
    }

    #[test]
    fn content_disposition_encodes_non_ascii_with_rfc5987() {
        let hv = content_disposition_for_path("/tmp/报告.txt");
        let s = hv.to_str().expect("must produce valid ASCII HeaderValue");
        assert_eq!(
            s,
            "attachment; filename=\"__.txt\"; filename*=UTF-8''%E6%8A%A5%E5%91%8A.txt"
        );
    }

    #[tokio::test]
    async fn download_file_succeeds_with_crlf_and_windows_path() {
        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        let state = AppState::new(db, config).await.unwrap();

        let tid = state
            .file_transfers
            .create_transfer(
                "srv-1".into(),
                "user-1".into(),
                TransferDirection::Download,
                "C:\\Users\\alice\\evil\"\r\nX-Bad: 1.bin".into(),
            )
            .unwrap();
        let temp_path = state.file_transfers.temp_file_path(&tid).unwrap();
        tokio::fs::write(&temp_path, b"hello-bytes").await.unwrap();
        state.file_transfers.mark_ready(&tid);

        let user = CurrentUser {
            user_id: "user-1".into(),
            username: "admin".into(),
            role: "admin".into(),
            must_change_password: false,
        };

        let resp = download_file(State(state), Extension(user), Path(tid))
            .await
            .expect("download_file must succeed")
            .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let cd = resp
            .headers()
            .get(axum::http::header::CONTENT_DISPOSITION)
            .expect("content-disposition header")
            .to_str()
            .expect("valid header string");
        assert!(
            !cd.contains("C:\\Users"),
            "Windows path prefix leaked: {cd}"
        );
        assert!(!cd.contains('\r') && !cd.contains('\n'));
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"hello-bytes");
    }

    async fn setup_online_file_server(
        server_id: &str,
    ) -> (
        Arc<AppState>,
        tempfile::TempDir,
        tokio::sync::mpsc::Receiver<ServerMessage>,
    ) {
        use crate::entity::server;
        use sea_orm::{ActiveModelTrait, Set};

        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        let mut state = AppState::new(db, config).await.unwrap();
        Arc::get_mut(&mut state).unwrap().file_transfers =
            Arc::new(crate::service::file_transfer::FileTransferManager::new(
                tmp.path().join("transfers"),
            ));
        let now = chrono::Utc::now();
        server::ActiveModel {
            id: Set(server_id.to_string()),
            name: Set("File Srv".into()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(CAP_FILE as i32),
            protocol_version: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&state.db)
        .await
        .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        state.agent_manager.add_connection(
            server_id.to_string(),
            "File Srv".into(),
            tx,
            "127.0.0.1:9000".parse().unwrap(),
        );
        (state, tmp, rx)
    }

    fn count_upload_temp_files(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext == "upload")
            })
            .count()
    }

    fn build_upload_request(
        server_id: &str,
        include_path: bool,
        file_bytes: &[u8],
    ) -> axum::http::Request<Body> {
        let boundary = "----ServerBeeTestBoundary";
        let mut payload = Vec::new();
        payload.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        payload.extend_from_slice(file_bytes);
        payload.extend_from_slice(b"\r\n");
        if include_path {
            payload.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n/tmp/dest.bin\r\n"
                )
                .as_bytes(),
            );
        }
        payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/files/{server_id}/upload"))
            .header(
                axum::http::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(payload))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:41234".parse::<SocketAddr>().unwrap(),
        ));
        req.extensions_mut().insert(CurrentUser {
            user_id: "admin-1".into(),
            username: "admin".into(),
            role: "admin".into(),
            must_change_password: false,
        });
        req
    }

    #[tokio::test]
    async fn start_download_releases_slot_when_agent_disconnects_before_get_sender() {
        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        let state = AppState::new(db, config).await.unwrap();

        // Simulate agent disconnecting between validate_file_access and get_sender:
        // agent_manager has no sender for "srv-gone".
        let err = start_download_after_access(&state, "srv-gone", "user-1", "/tmp/a.bin")
            .await
            .expect_err("offline server must fail");
        assert!(matches!(err, AppError::NotFound(_)));
        assert_eq!(
            state.file_transfers.server_transfer_count("srv-gone"),
            0,
            "transfer slot must be released when get_sender returns None"
        );
        assert!(state.file_transfers.list_for_user("user-1").is_empty());

        // Also verify channel send failure releases the reserved slot.
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        state.agent_manager.add_connection(
            "srv-closed".into(),
            "Closed".into(),
            tx,
            "127.0.0.1:9001".parse().unwrap(),
        );
        let send_err = start_download_after_access(&state, "srv-closed", "user-1", "/tmp/b.bin")
            .await
            .expect_err("closed agent channel must fail");
        assert!(matches!(send_err, AppError::Internal(_)));
        assert_eq!(
            state.file_transfers.server_transfer_count("srv-closed"),
            0,
            "transfer slot must be released when send fails"
        );
    }

    #[tokio::test]
    async fn upload_file_cleans_temp_file_on_missing_path_and_concurrency_limit() {
        use serverbee_common::constants::MAX_FILE_CONCURRENT_TRANSFERS;
        use tower::ServiceExt;

        let (state, _tmp, _rx) = setup_online_file_server("srv-up-1").await;
        let app = write_router(1024 * 1024).with_state(Arc::clone(&state));

        // 1. Multipart with `file` written before missing `path` -> 400 and zero .upload leaks.
        let missing_path_req = build_upload_request("srv-up-1", false, b"leaked-payload");
        let resp = app.clone().oneshot(missing_path_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            count_upload_temp_files(state.file_transfers.temp_dir()),
            0,
            "missing path field must not leak .upload temp file"
        );

        // 2. Exhaust concurrent transfer slots -> 429 and zero .upload leaks.
        let mut active_ids = Vec::new();
        for i in 0..MAX_FILE_CONCURRENT_TRANSFERS {
            active_ids.push(
                state
                    .file_transfers
                    .create_transfer(
                        "srv-up-1".into(),
                        "admin-1".into(),
                        TransferDirection::Download,
                        format!("/tmp/busy-{i}"),
                    )
                    .unwrap(),
            );
        }
        let too_many_req = build_upload_request("srv-up-1", true, b"too-many-payload");
        let resp = app.oneshot(too_many_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            count_upload_temp_files(state.file_transfers.temp_dir()),
            0,
            "429 TooManyRequests must not leak .upload temp file"
        );

        for id in active_ids {
            state.file_transfers.remove(&id);
        }
    }

    #[tokio::test]
    async fn upload_file_cleans_temp_file_on_future_cancellation() {
        use tower::ServiceExt;

        let (state, _tmp, mut rx) = setup_online_file_server("srv-up-cancel").await;
        let app = write_router(1024 * 1024).with_state(Arc::clone(&state));
        let req = build_upload_request("srv-up-cancel", true, b"cancelled-upload-bytes");

        let handle = tokio::spawn(async move {
            let _ = app.oneshot(req).await;
        });

        // Wait until upload_file has written the temp file and sent FileUploadStart.
        let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("agent should receive FileUploadStart")
            .expect("channel should stay open");
        assert!(matches!(msg, ServerMessage::FileUploadStart { .. }));
        assert_eq!(
            count_upload_temp_files(state.file_transfers.temp_dir()),
            1,
            "temp .upload file should exist while upload is in-flight"
        );

        // Abort the request future (simulating client disconnect mid-upload).
        handle.abort();
        let _ = handle.await;

        assert_eq!(
            count_upload_temp_files(state.file_transfers.temp_dir()),
            0,
            "cancelling upload_file future must immediately delete .upload temp file"
        );
    }
}
