use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::error::{ApiResponse, AppError, ErrorBody, ErrorDetail, ok};
use crate::router::utils::extract_client_ip;
use crate::service::agent_authority::{
    ClaimAgent, ClaimError, EnrollmentCode, ProposedRunToken, RequestSource,
};
use crate::service::tailscale_discovery::{
    KnockHttpError, TailscaleKnockRequest, TailscaleKnockResponse, TailscaleKnockWaitQuery,
    TailscaleKnockWaitResponse,
};
use crate::service::upgrade_release::LatestAgentVersionResponse;
use crate::state::AppState;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RegisterRequest {
    proposed_run_token: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RegisterResponse {
    server_id: String,
}

pub fn public_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/agent/register", post(register))
        .route("/agent/tailscale-knock", post(tailscale_knock))
        .route(
            "/agent/tailscale-knock/{knock_id}/wait",
            get(tailscale_knock_wait),
        )
}

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new().route("/agent/latest-version", get(latest_version))
}

#[utoipa::path(
    get,
    path = "/api/agent/latest-version",
    tag = "agent",
    responses(
        (status = 200, description = "Latest agent release metadata", body = LatestAgentVersionResponse),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn latest_version(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<LatestAgentVersionResponse>>, AppError> {
    ok(state.upgrade_release_service.latest().await)
}

#[utoipa::path(
    post,
    path = "/api/agent/register",
    tag = "agent",
    request_body = RegisterRequest,
    responses(
        (status = 200, description = "Agent claimed the bound Server authority", body = RegisterResponse),
        (status = 400, description = "Missing or invalid Agent-proposed run token"),
        (status = 401, description = "Enrollment claim rejected"),
    ),
    security(("bearer_token" = []))
)]
async fn register(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<RegisterRequest>,
) -> Result<Json<ApiResponse<RegisterResponse>>, AppError> {
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    if !state.check_register_rate(&ip) {
        return Err(AppError::TooManyRequests(
            "Too many registration attempts, please try later".to_string(),
        ));
    }

    let code = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)
        .and_then(|value| EnrollmentCode::parse(value).map_err(|_| AppError::Unauthorized))?;
    let proposed_run_token =
        ProposedRunToken::parse(body.proposed_run_token).map_err(AppError::BadRequest)?;
    let source = RequestSource::parse("agent:register")
        .map_err(|error| AppError::Internal(format!("invalid request source: {error}")))?;

    let receipt = state
        .agent_authority
        .claim(ClaimAgent {
            code,
            proposed_run_token,
            source,
            remote_addr: Some(ip),
        })
        .await
        .map_err(|error| match error {
            ClaimError::Rejected => AppError::Unauthorized,
            ClaimError::Store(error) => error,
        })?;

    ok(RegisterResponse {
        server_id: receipt.server_id.into_inner(),
    })
}

#[utoipa::path(
    post,
    path = "/api/agent/tailscale-knock",
    tag = "agent",
    request_body = TailscaleKnockRequest,
    responses(
        (status = 200, description = "Tailscale knock verified via LocalAPI WhoIs and queued", body = TailscaleKnockResponse),
        (status = 400, description = "Invalid proposed_run_token"),
        (status = 403, description = "Direct Tailnet connection or WhoIs verification failed"),
        (status = 404, description = "Tailscale discovery is disabled"),
        (status = 429, description = "Rate limit exceeded or discovery inbox full"),
        (status = 503, description = "Local tailscaled socket unavailable"),
    )
)]
pub async fn tailscale_knock(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(body): Json<TailscaleKnockRequest>,
) -> Response {
    match state
        .tailscale_discovery
        .handle_knock(&state, addr, body)
        .await
    {
        Ok(resp) => Json(ApiResponse { data: resp }).into_response(),
        Err(KnockHttpError::RateLimited {
            retry_after,
            message,
        }) => {
            let body = ErrorBody {
                error: ErrorDetail {
                    code: "TOO_MANY_REQUESTS".to_string(),
                    message,
                    details: None,
                },
            };
            let mut resp = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, val);
            }
            resp
        }
        Err(KnockHttpError::App(err)) => err.into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/api/agent/tailscale-knock/{knock_id}/wait",
    tag = "agent",
    params(
        ("knock_id" = String, Path, description = "Tailscale knock ID"),
        TailscaleKnockWaitQuery,
    ),
    responses(
        (status = 200, description = "Current knock decision state", body = TailscaleKnockWaitResponse),
        (status = 401, description = "Missing or invalid knock secret"),
        (status = 403, description = "Direct Tailnet connection or WhoIs identity mismatch"),
        (status = 404, description = "Knock not found or discovery disabled"),
        (status = 503, description = "Local tailscaled socket unavailable"),
    ),
    security(("bearer_token" = []))
)]
pub async fn tailscale_knock_wait(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(knock_id): Path<String>,
    Query(query): Query<TailscaleKnockWaitQuery>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<TailscaleKnockWaitResponse>>, AppError> {
    let secret = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(AppError::Unauthorized)?;

    let timeout_secs = query.timeout_secs.unwrap_or(25);
    let resp = state
        .tailscale_discovery
        .wait_for_knock(&state, addr, &knock_id, secret, timeout_secs)
        .await?;
    ok(resp)
}
