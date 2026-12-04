use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::header::{CACHE_CONTROL, HeaderName};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::router::utils::extract_client_ip;
use crate::router::ws::agent::extract_tailscale_fields;
use crate::service::audit::AuditService;
use crate::service::capability_gate::require_capability;
use crate::service::tailscale_control::{
    TailnetOverviewResponse, TailscaleAdminConfigResponse, TailscaleConnectionTestResponse,
    TestTailscaleConfigRequest, UpdateTailscaleConfigRequest,
};
use crate::service::tailscale_discovery::{
    ApproveTailscaleKnockRequest, ApproveTailscaleKnockResponse,
    BatchApproveTailscaleKnocksRequest, BatchApproveTailscaleKnocksResponse,
    ConfigureLocalTailscaleServeRequest, ConfigureLocalTailscaleServeResponse,
    GenerateBareMetalScriptRequest, GenerateBareMetalScriptResponse,
    LocalTailscaleLoginRequest, LocalTailscaleLoginResponse, LocalTailscaleStatusResponse,
    RejectTailscaleKnockRequest, RejectTailscaleKnockResponse,
    TailscaleCompanionPairingResponse, TailscaleDiscoveryListResponse,
    WellKnownServerBeeResponse,
};
use crate::service::tailscale_ssh_deploy::{
    CancelTailscaleSshDeployResponse, SshDeploySseFrame, SshDeployStreamQuery,
    StartTailscaleSshDeployRequest, StartTailscaleSshDeployResponse,
    TailscaleSshDeployJobResponse,
};
use crate::state::AppState;
use serverbee_common::constants::CAP_TAILSCALE;
use serverbee_common::protocol::{AgentMessage, ServerMessage};
use serverbee_common::tailscale_types::TailscaleStatusReport;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ServerTailscaleStatusResponse {
    pub available: bool,
    pub online: bool,
    pub cached: bool,
    pub tailscale_ipv4: Option<String>,
    pub tailscale_ipv6: Option<String>,
    pub tailscale_dns_name: Option<String>,
    pub tailscale_tailnet: Option<String>,
    pub status: Option<TailscaleStatusReport>,
}

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/servers/{id}/tailscale/status",
            get(get_server_tailscale_status),
        )
        .route("/tailscale/overview", get(get_tailnet_overview))
        .route("/tailscale/local/status", get(get_local_tailscale_status))
        .route(
            "/tailscale/companion-pairing",
            post(create_tailscale_companion_pairing),
        )
}

pub fn write_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/tailscale/config",
            get(get_tailscale_config).put(update_tailscale_config),
        )
        .route("/tailscale/test", post(test_tailscale_config))
        .route("/tailscale/local/login", post(start_local_tailscale_login))
        .route("/tailscale/local/serve", post(configure_local_tailscale_serve))
        .route(
            "/tailscale/bare-metal-script",
            post(generate_tailscale_bare_metal_script),
        )
        .route("/tailscale/discoveries", get(list_tailscale_discoveries))
        .route(
            "/tailscale/discoveries/batch-approve",
            post(batch_approve_tailscale_discoveries),
        )
        .route(
            "/tailscale/discoveries/{knock_id}/approve",
            post(approve_tailscale_discovery),
        )
        .route(
            "/tailscale/discoveries/{knock_id}/reject",
            post(reject_tailscale_discovery),
        )
        .route("/tailscale/ssh-deploy", post(start_tailscale_ssh_deploy))
        .route(
            "/tailscale/ssh-deploy/{job_id}",
            get(get_tailscale_ssh_deploy),
        )
        .route(
            "/tailscale/ssh-deploy/{job_id}/stream",
            get(stream_tailscale_ssh_deploy),
        )
        .route(
            "/tailscale/ssh-deploy/{job_id}/cancel",
            post(cancel_tailscale_ssh_deploy),
        )
}

#[utoipa::path(
    get,
    path = "/api/servers/{id}/tailscale/status",
    tag = "tailscale",
    params(("id" = String, Path, description = "Server ID")),
    responses(
        (status = 200, description = "Per-server Tailscale node & peer status", body = ServerTailscaleStatusResponse),
        (status = 403, description = "Tailscale capability disabled on agent"),
        (status = 404, description = "Server not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_server_tailscale_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<ServerTailscaleStatusResponse>>, AppError> {
    let server = require_capability(&state, &id, CAP_TAILSCALE).await?;
    let online = state.agent_manager.is_online(&id);

    if online {
        match state
            .agent_manager
            .request(&id, Duration::from_secs(5), |msg_id| {
                ServerMessage::TailscaleGetStatus { msg_id }
            })
            .await
        {
            Ok(AgentMessage::TailscaleStatus { status, .. }) => {
                let extracted = extract_tailscale_fields(&status.summary);
                return ok(ServerTailscaleStatusResponse {
                    available: true,
                    online: true,
                    cached: false,
                    tailscale_ipv4: extracted.ipv4.or(server.tailscale_ipv4),
                    tailscale_ipv6: extracted.ipv6.or(server.tailscale_ipv6),
                    tailscale_dns_name: extracted.dns_name.or(server.tailscale_dns_name),
                    tailscale_tailnet: extracted.tailnet.or(server.tailscale_tailnet),
                    status: Some(status),
                });
            }
            Ok(AgentMessage::TailscaleUnavailable { .. }) => {
                return ok(ServerTailscaleStatusResponse {
                    available: false,
                    online: true,
                    cached: false,
                    tailscale_ipv4: server.tailscale_ipv4,
                    tailscale_ipv6: server.tailscale_ipv6,
                    tailscale_dns_name: server.tailscale_dns_name,
                    tailscale_tailnet: server.tailscale_tailnet,
                    status: None,
                });
            }
            Ok(_) | Err(_) => {
                // Fall back to cached report / persisted summary on timeout or disconnect.
            }
        }
    }

    let cached_status = state.agent_manager.get_tailscale_status(&id);
    let extracted = cached_status
        .as_ref()
        .map(|s| extract_tailscale_fields(&s.summary));

    let tailscale_ipv4 = extracted
        .as_ref()
        .and_then(|e| e.ipv4.clone())
        .or(server.tailscale_ipv4);
    let tailscale_ipv6 = extracted
        .as_ref()
        .and_then(|e| e.ipv6.clone())
        .or(server.tailscale_ipv6);
    let tailscale_dns_name = extracted
        .as_ref()
        .and_then(|e| e.dns_name.clone())
        .or(server.tailscale_dns_name);
    let tailscale_tailnet = extracted
        .as_ref()
        .and_then(|e| e.tailnet.clone())
        .or(server.tailscale_tailnet);

    let available = cached_status.is_some()
        || tailscale_ipv4.is_some()
        || tailscale_ipv6.is_some()
        || tailscale_dns_name.is_some();

    ok(ServerTailscaleStatusResponse {
        available,
        online: state.agent_manager.is_online(&id),
        cached: true,
        tailscale_ipv4,
        tailscale_ipv6,
        tailscale_dns_name,
        tailscale_tailnet,
        status: cached_status,
    })
}

#[utoipa::path(
    get,
    path = "/api/tailscale/overview",
    tag = "tailscale",
    responses(
        (status = 200, description = "Global Tailnet / Headscale overview and linked devices", body = TailnetOverviewResponse),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_tailnet_overview(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<TailnetOverviewResponse>>, AppError> {
    let (pending_count, by_stable, by_ip) = state.tailscale_discovery.pending_knock_maps().await;
    let overview = state
        .tailscale_control
        .get_overview_with_pending(&state.db, pending_count, &by_stable, &by_ip)
        .await?;
    ok(overview)
}

#[utoipa::path(
    get,
    path = "/api/tailscale/config",
    tag = "tailscale",
    responses(
        (status = 200, description = "Global Tailscale / Headscale admin configuration (API key redacted)", body = TailscaleAdminConfigResponse),
        (status = 403, description = "Admin role required"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_tailscale_config(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<TailscaleAdminConfigResponse>>, AppError> {
    let cfg = state.tailscale_control.get_admin_config(&state.db).await?;
    ok(cfg)
}

#[utoipa::path(
    put,
    path = "/api/tailscale/config",
    tag = "tailscale",
    request_body = UpdateTailscaleConfigRequest,
    responses(
        (status = 200, description = "Updated Tailscale / Headscale admin configuration", body = TailscaleAdminConfigResponse),
        (status = 403, description = "Admin role required"),
        (status = 422, description = "Validation or SSRF guard error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn update_tailscale_config(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<UpdateTailscaleConfigRequest>,
) -> Result<Json<ApiResponse<TailscaleAdminConfigResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let (response, api_key_modified) = state
        .tailscale_control
        .update_config(&state.db, body)
        .await?;

    let detail = serde_json::json!({
        "enabled": response.enabled,
        "provider": response.provider,
        "api_base_url": response.api_base_url,
        "tailnet": response.tailnet,
        "has_api_key": response.has_api_key,
        "api_key_modified": api_key_modified,
        "preferred_server_url": response.preferred_server_url,
        "auth_enabled": response.auth_enabled,
        "auto_provision_role": response.auto_provision_role,
        "discovery_enabled": response.discovery_enabled,
        "ssh_deploy_enabled": response.ssh_deploy_enabled,
        "ssh_default_user": response.ssh_default_user,
        "auth_mode": response.auth_mode,
        "oauth_client_id": response.oauth_client_id,
        "has_oauth_client_secret": response.has_oauth_client_secret,
        "bare_metal_default_tags": response.bare_metal_default_tags,
        "headscale_user": response.headscale_user,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.config.update",
        Some(&detail),
        &ip,
    )
    .await;

    ok(response)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/test",
    tag = "tailscale",
    request_body = TestTailscaleConfigRequest,
    responses(
        (status = 200, description = "Upstream Tailscale / Headscale connection test result", body = TailscaleConnectionTestResponse),
        (status = 403, description = "Admin role required"),
        (status = 422, description = "Validation or SSRF guard error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn test_tailscale_config(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TestTailscaleConfigRequest>,
) -> Result<Json<ApiResponse<TailscaleConnectionTestResponse>>, AppError> {
    let result = state
        .tailscale_control
        .test_connection(&state.db, body)
        .await?;
    ok(result)
}

pub async fn well_known_serverbee(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<WellKnownServerBeeResponse>, AppError> {
    let resp = state
        .tailscale_discovery
        .well_known(&state.db, &state.tailscale_control, addr, &headers)
        .await?;
    Ok(Json(resp))
}

#[utoipa::path(
    get,
    path = "/api/tailscale/local/status",
    tag = "tailscale",
    responses(
        (status = 200, description = "Local tailscaled daemon status and socket permissions", body = LocalTailscaleStatusResponse),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_local_tailscale_status(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
) -> Result<Json<ApiResponse<LocalTailscaleStatusResponse>>, AppError> {
    let status = state
        .tailscale_discovery
        .local_status(
            &state.db,
            &state.tailscale_control,
            current_user.role == "admin",
        )
        .await?;
    ok(status)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/local/login",
    tag = "tailscale",
    request_body = LocalTailscaleLoginRequest,
    responses(
        (status = 200, description = "Interactive local tailscaled login status and AuthURL", body = LocalTailscaleLoginResponse),
        (status = 400, description = "tailscaled socket not found"),
        (status = 403, description = "Admin role or tailscaled operator permission required"),
        (status = 422, description = "Invalid control_url or hostname"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn start_local_tailscale_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<LocalTailscaleLoginRequest>,
) -> Result<Json<ApiResponse<LocalTailscaleLoginResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let control_url_audit = body.control_url.clone();
    let hostname_audit = body.hostname.clone();
    let resp = state
        .tailscale_discovery
        .start_local_login(&state.db, &state.tailscale_control, body)
        .await?;

    let detail = serde_json::json!({
        "control_url": control_url_audit,
        "hostname": hostname_audit,
        "backend_state": resp.backend_state,
        "already_running": resp.already_running,
        "has_auth_url": resp.auth_url.is_some(),
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.local.login",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    get,
    path = "/api/tailscale/discoveries",
    tag = "tailscale",
    responses(
        (status = 200, description = "Pending Tailscale agent knock discovery inbox", body = TailscaleDiscoveryListResponse),
        (status = 403, description = "Admin role required"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn list_tailscale_discoveries(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<TailscaleDiscoveryListResponse>>, AppError> {
    let resp = state.tailscale_discovery.list_discoveries(&state).await?;
    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/discoveries/{knock_id}/approve",
    tag = "tailscale",
    params(("knock_id" = String, Path, description = "Tailscale knock ID")),
    request_body = ApproveTailscaleKnockRequest,
    responses(
        (status = 200, description = "Tailscale discovery approved and server admitted", body = ApproveTailscaleKnockResponse),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Knock or target server not found"),
        (status = 409, description = "Server limit reached or knock in progress"),
        (status = 410, description = "Knock expired or already decided"),
        (status = 422, description = "Validation error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn approve_tailscale_discovery(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(knock_id): Path<String>,
    Json(body): Json<ApproveTailscaleKnockRequest>,
) -> Result<Json<ApiResponse<ApproveTailscaleKnockResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let resp = state
        .tailscale_discovery
        .approve_knock(&state, &actor.user_id, &knock_id, body, false)
        .await?;

    let detail = serde_json::json!({
        "knock_id": resp.knock_id,
        "server_id": resp.server_id,
        "server_name": resp.server_name,
        "mode": resp.mode,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.discovery.approve",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/discoveries/batch-approve",
    tag = "tailscale",
    request_body = BatchApproveTailscaleKnocksRequest,
    responses(
        (status = 200, description = "Batch approval results (conflicting nodes are skipped)", body = BatchApproveTailscaleKnocksResponse),
        (status = 403, description = "Admin role required"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn batch_approve_tailscale_discoveries(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<BatchApproveTailscaleKnocksRequest>,
) -> Result<Json<ApiResponse<BatchApproveTailscaleKnocksResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let resp = state
        .tailscale_discovery
        .batch_approve_knocks(&state, &actor.user_id, body)
        .await?;

    let detail = serde_json::json!({
        "approved_count": resp.approved.len(),
        "failed_count": resp.failed.len(),
        "approved_server_ids": resp.approved.iter().map(|a| a.server_id.as_str()).collect::<Vec<_>>(),
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.discovery.batch_approve",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/discoveries/{knock_id}/reject",
    tag = "tailscale",
    params(("knock_id" = String, Path, description = "Tailscale knock ID")),
    request_body = RejectTailscaleKnockRequest,
    responses(
        (status = 200, description = "Tailscale discovery rejected", body = RejectTailscaleKnockResponse),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Knock not found"),
        (status = 410, description = "Knock expired or already decided"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn reject_tailscale_discovery(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(knock_id): Path<String>,
    Json(body): Json<RejectTailscaleKnockRequest>,
) -> Result<Json<ApiResponse<RejectTailscaleKnockResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let reason_audit = body.reason.clone();
    let resp = state
        .tailscale_discovery
        .reject_knock(&state, &knock_id, body)
        .await?;

    let detail = serde_json::json!({
        "knock_id": resp.knock_id,
        "reason": reason_audit,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.discovery.reject",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/ssh-deploy",
    tag = "tailscale",
    request_body = StartTailscaleSshDeployRequest,
    responses(
        (status = 200, description = "Tailscale SSH remote agent deployment started", body = StartTailscaleSshDeployResponse),
        (status = 403, description = "Admin role required or ssh_deploy_disabled"),
        (status = 409, description = "Deployment already running for this device or server limit reached"),
        (status = 422, description = "Device not ready or invalid parameters"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn start_tailscale_ssh_deploy(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<StartTailscaleSshDeployRequest>,
) -> Result<Json<ApiResponse<StartTailscaleSshDeployResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let device_id_audit = body.device_id.clone();
    let resp = state
        .tailscale_ssh_deploy
        .start_deploy(&state, &actor.user_id, body)
        .await?;

    let detail = serde_json::json!({
        "job_id": resp.job_id,
        "device_id": device_id_audit,
        "target_hostname": resp.target_hostname,
        "target_ip": resp.target_ip,
        "ssh_user": resp.ssh_user,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.ssh_deploy.start",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    get,
    path = "/api/tailscale/ssh-deploy/{job_id}",
    tag = "tailscale",
    params(("job_id" = String, Path, description = "SSH deploy job ID")),
    responses(
        (status = 200, description = "Tailscale SSH deployment job status and redacted log snapshot", body = TailscaleSshDeployJobResponse),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Job not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_tailscale_ssh_deploy(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Result<Json<ApiResponse<TailscaleSshDeployJobResponse>>, AppError> {
    let job = state.tailscale_ssh_deploy.get_job(&job_id).await?;
    ok(job)
}

struct SseStreamState {
    state: Arc<AppState>,
    job_id: String,
    pending: VecDeque<SshDeploySseFrame>,
    receiver: broadcast::Receiver<SshDeploySseFrame>,
    last_seq: u64,
    finished: bool,
}

#[utoipa::path(
    get,
    path = "/api/tailscale/ssh-deploy/{job_id}/stream",
    tag = "tailscale",
    params(
        ("job_id" = String, Path, description = "SSH deploy job ID"),
        SshDeployStreamQuery,
    ),
    responses(
        (status = 200, description = "Server-Sent Events stream of SSH deployment status, redacted logs, and completion", content_type = "text/event-stream"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Job not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn stream_tailscale_ssh_deploy(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
    Query(query): Query<SshDeployStreamQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let header_since = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let query_since = query.since_seq.unwrap_or(0);
    let since_seq = std::cmp::max(header_since, query_since);

    let snapshot = state
        .tailscale_ssh_deploy
        .subscribe_stream(&job_id, since_seq)
        .await?;

    let mut pending = VecDeque::new();
    pending.push_back(snapshot.initial_status);
    for frame in snapshot.replayed_logs {
        pending.push_back(frame);
    }
    if let Some(done_frame) = snapshot.terminal_done {
        pending.push_back(done_frame);
    }

    let initial_state = SseStreamState {
        state: Arc::clone(&state),
        job_id,
        pending,
        receiver: snapshot.receiver,
        last_seq: snapshot.snapshot_seq,
        finished: false,
    };

    let event_stream = stream::unfold(initial_state, |mut st| async move {
        loop {
            if let Some(frame) = st.pending.pop_front() {
                if frame.event == "done" {
                    st.finished = true;
                }
                let ev = Event::default()
                    .id(frame.seq.to_string())
                    .event(frame.event)
                    .data(frame.data);
                return Some((Ok::<Event, Infallible>(ev), st));
            }

            if st.finished {
                return None;
            }

            match st.receiver.recv().await {
                Ok(frame) => {
                    if frame.seq <= st.last_seq {
                        continue;
                    }
                    st.last_seq = frame.seq;
                    if frame.event == "done" {
                        st.finished = true;
                    }
                    let ev = Event::default()
                        .id(frame.seq.to_string())
                        .event(frame.event)
                        .data(frame.data);
                    return Some((Ok::<Event, Infallible>(ev), st));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    match st
                        .state
                        .tailscale_ssh_deploy
                        .subscribe_stream(&st.job_id, st.last_seq)
                        .await
                    {
                        Ok(resync) => {
                            if resync.initial_status.seq > st.last_seq {
                                st.pending.push_back(resync.initial_status);
                            }
                            for frame in resync.replayed_logs {
                                st.pending.push_back(frame);
                            }
                            if let Some(done_frame) = resync.terminal_done {
                                st.pending.push_back(done_frame);
                            }
                            st.last_seq = resync.snapshot_seq;
                            st.receiver = resync.receiver;
                        }
                        Err(_) => return None,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    let sse = Sse::new(event_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    );

    let mut resp = sse.into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/ssh-deploy/{job_id}/cancel",
    tag = "tailscale",
    params(("job_id" = String, Path, description = "SSH deploy job ID")),
    responses(
        (status = 200, description = "Tailscale SSH deployment cancelled and unconsumed enrollment offer revoked", body = CancelTailscaleSshDeployResponse),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Job not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn cancel_tailscale_ssh_deploy(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Json<ApiResponse<CancelTailscaleSshDeployResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let resp = state
        .tailscale_ssh_deploy
        .cancel_job(&state, &actor.user_id, &job_id)
        .await?;

    let detail = serde_json::json!({
        "job_id": resp.job_id,
        "status": resp.status,
        "cancelled": resp.cancelled,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.ssh_deploy.cancel",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/local/serve",
    tag = "tailscale",
    request_body = ConfigureLocalTailscaleServeRequest,
    responses(
        (status = 200, description = "Local tailscaled HTTPS Serve configuration updated", body = ConfigureLocalTailscaleServeResponse),
        (status = 400, description = "tailscaled socket not found"),
        (status = 403, description = "Admin role or writable tailscaled socket required"),
        (status = 409, description = "Concurrent serve-config ETag conflict"),
        (status = 422, description = "HTTPS certificates unavailable or tailscaled not running"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn configure_local_tailscale_serve(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<ConfigureLocalTailscaleServeRequest>,
) -> Result<Json<ApiResponse<ConfigureLocalTailscaleServeResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let enable_audit = body.enable;
    let resp = state
        .tailscale_discovery
        .configure_local_serve(&state.db, &state.tailscale_control, body)
        .await?;

    let detail = serde_json::json!({
        "enable": enable_audit,
        "serve_https_active": resp.serve_https_active,
        "cert_domain": resp.cert_domain,
        "server_tailnet_url": resp.server_tailnet_url,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.local.serve",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/bare-metal-script",
    tag = "tailscale",
    request_body = GenerateBareMetalScriptRequest,
    responses(
        (status = 200, description = "One-time bare-metal Tailscale + Agent installer command issued", body = GenerateBareMetalScriptResponse),
        (status = 403, description = "Admin role required or OAuth scope missing"),
        (status = 409, description = "Server limit reached"),
        (status = 422, description = "Control API not configured, invalid parameters, missing tagOwners, or unresolved Headscale user"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn generate_tailscale_bare_metal_script(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(actor): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(body): Json<GenerateBareMetalScriptRequest>,
) -> Result<Json<ApiResponse<GenerateBareMetalScriptResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let hostname_audit = body
        .hostname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resp = state
        .tailscale_discovery
        .generate_bare_metal_script(&state, &actor.user_id, body)
        .await?;

    let detail = serde_json::json!({
        "provider": resp.provider,
        "onboarding_mode": resp.onboarding_mode,
        "tags": resp.tags,
        "hostname": hostname_audit,
        "server_id": resp.server_id,
        "auth_key_id": resp.auth_key_id,
        "expires_at": resp.expires_at,
    })
    .to_string();
    let _ = AuditService::log(
        &state.db,
        &actor.user_id,
        "tailscale.bare_metal_script.issue",
        Some(&detail),
        &ip,
    )
    .await;

    ok(resp)
}

#[utoipa::path(
    post,
    path = "/api/tailscale/companion-pairing",
    tag = "tailscale",
    responses(
        (status = 200, description = "iOS-compatible Tailnet QR pairing payload generated", body = TailscaleCompanionPairingResponse),
        (status = 401, description = "Unauthorized"),
        (status = 422, description = "No Tailnet server URL available"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn create_tailscale_companion_pairing(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
) -> Result<Json<ApiResponse<TailscaleCompanionPairingResponse>>, AppError> {
    let resp = state
        .tailscale_discovery
        .create_companion_pairing(&state, &current_user.user_id)
        .await?;
    ok(resp)
}
