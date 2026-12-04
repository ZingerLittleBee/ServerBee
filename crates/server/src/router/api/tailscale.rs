use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;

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
    LocalTailscaleLoginRequest, LocalTailscaleLoginResponse, LocalTailscaleStatusResponse,
    RejectTailscaleKnockRequest, RejectTailscaleKnockResponse, TailscaleDiscoveryListResponse,
    WellKnownServerBeeResponse,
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
}

pub fn write_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/tailscale/config",
            get(get_tailscale_config).put(update_tailscale_config),
        )
        .route("/tailscale/test", post(test_tailscale_config))
        .route("/tailscale/local/login", post(start_local_tailscale_login))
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
) -> Result<Json<WellKnownServerBeeResponse>, AppError> {
    let resp = state
        .tailscale_discovery
        .well_known(&state.db, &state.tailscale_control, addr)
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
) -> Result<Json<ApiResponse<LocalTailscaleStatusResponse>>, AppError> {
    let status = state
        .tailscale_discovery
        .local_status(&state.db, &state.tailscale_control)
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
