use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use crate::error::{ApiResponse, AppError, ok};
use crate::service::server::ServerService;
use crate::service::uptime::{UptimeDailyEntry, UptimeService};
use crate::state::AppState;

#[derive(Deserialize, utoipa::IntoParams)]
pub struct UptimeDailyQuery {
    pub days: Option<u32>,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct UptimeDailyBatchQuery {
    pub days: Option<u32>,
    pub server_ids: Option<String>,
}

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/servers/{server_id}/uptime-daily", get(get_uptime_daily))
        .route("/uptime-daily", get(get_uptime_daily_batch))
}

#[utoipa::path(
    get,
    path = "/api/uptime-daily",
    operation_id = "get_uptime_daily_batch",
    tag = "uptime",
    params(UptimeDailyBatchQuery),
    responses(
        (status = 200, description = "Daily uptime entries keyed by server ID", body = ApiResponse<HashMap<String, Vec<UptimeDailyEntry>>>),
        (status = 400, description = "Invalid days parameter"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_uptime_daily_batch(
    State(state): State<Arc<AppState>>,
    Query(query): Query<UptimeDailyBatchQuery>,
) -> Result<Json<ApiResponse<HashMap<String, Vec<UptimeDailyEntry>>>>, AppError> {
    let days = query.days.unwrap_or(90);

    if !(1..=365).contains(&days) {
        return Err(AppError::BadRequest(
            "days must be between 1 and 365".to_string(),
        ));
    }

    let mut server_ids: Vec<String> = query
        .server_ids
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(String::from)
        .collect();
    server_ids.sort_unstable();
    server_ids.dedup();

    let entries = UptimeService::get_daily_filled_batch(&state.db, &server_ids, days).await?;
    ok(entries)
}

#[utoipa::path(
    get,
    path = "/api/servers/{server_id}/uptime-daily",
    operation_id = "get_uptime_daily",
    tag = "servers",
    params(
        ("server_id" = String, Path, description = "Server ID"),
        UptimeDailyQuery,
    ),
    responses(
        (status = 200, description = "Daily uptime entries", body = ApiResponse<Vec<UptimeDailyEntry>>),
        (status = 400, description = "Invalid days parameter"),
        (status = 404, description = "Server not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn get_uptime_daily(
    State(state): State<Arc<AppState>>,
    Path(server_id): Path<String>,
    Query(query): Query<UptimeDailyQuery>,
) -> Result<Json<ApiResponse<Vec<UptimeDailyEntry>>>, AppError> {
    let days = query.days.unwrap_or(90);

    if !(1..=365).contains(&days) {
        return Err(AppError::BadRequest(
            "days must be between 1 and 365".to_string(),
        ));
    }

    // Verify server exists (returns 404 if not)
    ServerService::get_server(&state.db, &server_id).await?;

    let entries = UptimeService::get_daily_filled(&state.db, &server_id, days).await?;
    ok(entries)
}
