use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};

use crate::entity::{service_monitor, service_monitor_record};
use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::service::monitor_check::CheckOutcome;
use crate::service::service_monitor::{
    CreateServiceMonitor, ServiceMonitorService, UpdateServiceMonitor, redact_monitor_for_member,
    redact_record_for_member,
};
use crate::state::AppState;

/// GET endpoints accessible to all authenticated users (admin + member).
pub fn read_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/service-monitors", get(list_monitors))
        .route("/service-monitors/{id}", get(get_monitor))
        .route("/service-monitors/{id}/records", get(get_records))
}

/// Write endpoints (POST/PUT/DELETE) restricted to admin users only.
pub fn write_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/service-monitors", post(create_monitor))
        .route("/service-monitors/{id}", put(update_monitor))
        .route("/service-monitors/{id}", delete(delete_monitor))
        .route("/service-monitors/{id}/check", post(trigger_check))
}

// ---------------------------------------------------------------------------
// Query parameter structs
// ---------------------------------------------------------------------------

#[derive(Deserialize, utoipa::IntoParams)]
pub struct ListQuery {
    /// Filter by monitor type (ssl, dns, http_keyword, tcp, whois).
    #[serde(rename = "type")]
    pub monitor_type: Option<String>,
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct RecordsQuery {
    /// Start of time range (inclusive).
    pub from: Option<DateTime<Utc>>,
    /// End of time range (inclusive).
    pub to: Option<DateTime<Utc>>,
    /// Maximum number of records to return.
    pub limit: Option<u64>,
}

// ---------------------------------------------------------------------------
// Response structs
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MonitorWithRecord {
    #[serde(flatten)]
    pub monitor: service_monitor::Model,
    pub latest_record: Option<service_monitor_record::Model>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[utoipa::path(
    get,
    path = "/api/service-monitors",
    tag = "service-monitors",
    params(ListQuery),
    responses(
        (status = 200, description = "List all service monitors", body = Vec<service_monitor::Model>),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn list_monitors(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Query(q): Query<ListQuery>,
) -> Result<Json<ApiResponse<Vec<service_monitor::Model>>>, AppError> {
    let monitors = ServiceMonitorService::list(&state.db, q.monitor_type.as_deref()).await?;
    let monitors = if current_user.role == "admin" {
        monitors
    } else {
        monitors
            .into_iter()
            .map(redact_monitor_for_member)
            .collect()
    };
    ok(monitors)
}

#[utoipa::path(
    get,
    path = "/api/service-monitors/{id}",
    operation_id = "get_service_monitor",
    tag = "service-monitors",
    params(("id" = String, Path, description = "Service monitor ID")),
    responses(
        (status = 200, description = "Service monitor with latest record", body = MonitorWithRecord),
        (status = 404, description = "Not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn get_monitor(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<MonitorWithRecord>>, AppError> {
    let monitor = ServiceMonitorService::get(&state.db, &id).await?;
    let latest_record = ServiceMonitorService::get_latest_record(&state.db, &id).await?;
    let (monitor, latest_record) = if current_user.role == "admin" {
        (monitor, latest_record)
    } else {
        let monitor_type = monitor.monitor_type.clone();
        (
            redact_monitor_for_member(monitor),
            latest_record.map(|r| redact_record_for_member(r, &monitor_type)),
        )
    };
    ok(MonitorWithRecord {
        monitor,
        latest_record,
    })
}

#[utoipa::path(
    post,
    path = "/api/service-monitors",
    operation_id = "create_service_monitor",
    tag = "service-monitors",
    request_body = CreateServiceMonitor,
    responses(
        (status = 200, description = "Service monitor created", body = service_monitor::Model),
        (status = 422, description = "Validation error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn create_monitor(
    State(state): State<Arc<AppState>>,
    Json(input): Json<CreateServiceMonitor>,
) -> Result<Json<ApiResponse<service_monitor::Model>>, AppError> {
    let monitor = ServiceMonitorService::create(&state.db, input).await?;
    ok(monitor)
}

#[utoipa::path(
    put,
    path = "/api/service-monitors/{id}",
    operation_id = "update_service_monitor",
    tag = "service-monitors",
    params(("id" = String, Path, description = "Service monitor ID")),
    request_body = UpdateServiceMonitor,
    responses(
        (status = 200, description = "Service monitor updated", body = service_monitor::Model),
        (status = 404, description = "Not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn update_monitor(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(input): Json<UpdateServiceMonitor>,
) -> Result<Json<ApiResponse<service_monitor::Model>>, AppError> {
    let monitor = ServiceMonitorService::update(&state.db, &id, input).await?;
    ok(monitor)
}

#[utoipa::path(
    delete,
    path = "/api/service-monitors/{id}",
    operation_id = "delete_service_monitor",
    tag = "service-monitors",
    params(("id" = String, Path, description = "Service monitor ID")),
    responses(
        (status = 200, description = "Service monitor deleted"),
        (status = 404, description = "Not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn delete_monitor(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    ServiceMonitorService::delete(&state.db, &id).await?;
    ok("ok")
}

#[utoipa::path(
    get,
    path = "/api/service-monitors/{id}/records",
    operation_id = "get_service_monitor_records",
    tag = "service-monitors",
    params(
        ("id" = String, Path, description = "Service monitor ID"),
        RecordsQuery,
    ),
    responses(
        (status = 200, description = "Service monitor records", body = Vec<service_monitor_record::Model>),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn get_records(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Path(monitor_id): Path<String>,
    Query(q): Query<RecordsQuery>,
) -> Result<Json<ApiResponse<Vec<service_monitor_record::Model>>>, AppError> {
    let records =
        ServiceMonitorService::get_records(&state.db, &monitor_id, q.from, q.to, q.limit).await?;
    let records = if current_user.role == "admin" {
        records
    } else {
        let monitor_type = service_monitor::Entity::find_by_id(&monitor_id)
            .one(&state.db)
            .await?
            .map(|m| m.monitor_type)
            .unwrap_or_default();
        records
            .into_iter()
            .map(|r| redact_record_for_member(r, &monitor_type))
            .collect()
    };
    ok(records)
}

#[utoipa::path(
    post,
    path = "/api/service-monitors/{id}/check",
    operation_id = "trigger_service_monitor_check",
    tag = "service-monitors",
    params(("id" = String, Path, description = "Service monitor ID")),
    responses(
        (status = 200, description = "Check result", body = service_monitor_record::Model),
        (status = 404, description = "Not found"),
        (status = 409, description = "A check for this monitor is already running"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn trigger_check(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<service_monitor_record::Model>>, AppError> {
    match state
        .monitor_check_runner
        .run_check(&state.db, &state.config, &id)
        .await?
    {
        CheckOutcome::Completed(record) => ok(record),
        CheckOutcome::AlreadyRunning => Err(AppError::Conflict(format!(
            "A check for monitor {id} is already running"
        ))),
    }
}
