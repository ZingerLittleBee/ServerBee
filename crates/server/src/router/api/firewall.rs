//! REST API for the firewall blocklist.
//!
//! Read routes (`list`, `get`, `stats`) are exposed to any authenticated user.
//! Create / delete are admin-only and live on `write_router`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use chrono::{DateTime, Utc};
use sea_orm::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::entity::block_list;
use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::router::utils::extract_client_ip;
use crate::service::alert::{ORIGIN_AUTO, ORIGIN_MANUAL, VALID_COVER_TYPES};
use crate::service::audit::AuditService;
use crate::service::db_error::is_unique_violation;
use crate::service::firewall::FirewallService;
use crate::state::AppState;

const DEFAULT_LIMIT: u64 = 50;
const MAX_LIMIT: u64 = 200;

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/firewall/blocks", get(list_blocks))
        .route("/firewall/blocks/{id}", get(get_block))
        .route("/firewall/stats", get(stats))
}

pub fn write_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/firewall/blocks", post(create_block))
        .route("/firewall/blocks/{id}", delete(delete_block))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateBlockReq {
    /// Bare IP or CIDR. Server canonicalizes to a CIDR (`/32` or `/128` for
    /// bare IPs, network-bits stripped for CIDRs).
    pub target: String,
    #[serde(default = "default_cover")]
    pub cover_type: String,
    #[serde(default)]
    pub server_ids: Option<Vec<String>>,
    #[serde(default)]
    pub comment: Option<String>,
}

fn default_cover() -> String {
    crate::service::alert::COVER_TYPE_ALL.to_string()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct BlockListItem {
    pub id: String,
    pub target: String,
    pub family: i32,
    pub cover_type: String,
    pub server_ids: Option<Vec<String>>,
    pub comment: Option<String>,
    pub origin: String,
    pub origin_event_id: Option<String>,
    pub origin_rule_id: Option<String>,
    pub created_by: Option<String>,
    pub created_at: String,
}

impl From<block_list::Model> for BlockListItem {
    fn from(m: block_list::Model) -> Self {
        let server_ids = m.server_ids_json.as_deref().and_then(|s| {
            serde_json::from_str(s)
                .map_err(|e| {
                    tracing::warn!(
                        block_id = %m.id,
                        error = %e,
                        "failed to parse block_list.server_ids_json; treating as None"
                    );
                })
                .ok()
        });
        Self {
            id: m.id,
            target: m.target,
            family: m.family,
            cover_type: m.cover_type,
            server_ids,
            comment: m.comment,
            origin: m.origin,
            origin_event_id: m.origin_event_id,
            origin_rule_id: m.origin_rule_id,
            created_by: m.created_by,
            created_at: m.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct ListQuery {
    /// Opaque cursor from a previous `next_cursor` response.
    pub cursor: Option<String>,
    pub origin: Option<String>,
    pub target_q: Option<String>,
    pub limit: Option<u64>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ListResp {
    pub items: Vec<BlockListItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct StatsResp {
    pub total: i64,
    pub auto: i64,
    pub manual: i64,
    pub v4: i64,
    pub v6: i64,
}

fn encode_cursor(created_at: DateTime<Utc>, id: &str) -> String {
    let raw = format!("{}|{id}", created_at.to_rfc3339());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

fn decode_cursor(cursor: &str) -> Result<(DateTime<Utc>, String), AppError> {
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor.as_bytes())
        .map_err(|_| AppError::BadRequest("invalid cursor".into()))?;
    let decoded =
        String::from_utf8(raw).map_err(|_| AppError::BadRequest("invalid cursor".into()))?;
    let (timestamp, id) = decoded
        .split_once('|')
        .ok_or_else(|| AppError::BadRequest("invalid cursor".into()))?;
    let created_at = DateTime::parse_from_rfc3339(timestamp)
        .map_err(|_| AppError::BadRequest("invalid cursor timestamp".into()))?
        .with_timezone(&Utc);
    Ok((created_at, id.to_string()))
}

#[utoipa::path(
    get,
    path = "/api/firewall/blocks",
    tag = "firewall",
    params(ListQuery),
    responses(
        (status = 200, description = "Paginated blocklist", body = ListResp),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn list_blocks(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListQuery>,
) -> Result<Json<ApiResponse<ListResp>>, AppError> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let mut find = block_list::Entity::find();
    if let Some(o) = q.origin.as_deref() {
        find = find.filter(block_list::Column::Origin.eq(o));
    }
    if let Some(tq) = q.target_q.as_deref() {
        find = find.filter(block_list::Column::Target.contains(tq));
    }
    if let Some(cursor) = q.cursor.as_deref() {
        let (created_at, id) = decode_cursor(cursor)?;
        find = find.filter(
            Condition::any()
                .add(block_list::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(block_list::Column::CreatedAt.eq(created_at))
                        .add(block_list::Column::Id.lt(id)),
                ),
        );
    }
    let mut items = find
        .order_by_desc(block_list::Column::CreatedAt)
        .order_by_desc(block_list::Column::Id)
        .limit(limit + 1)
        .all(&state.db)
        .await?;
    let next_cursor = if items.len() as u64 > limit {
        items.truncate(limit as usize);
        items
            .last()
            .map(|last| encode_cursor(last.created_at, &last.id))
    } else {
        None
    };
    let items = items.into_iter().map(BlockListItem::from).collect();
    ok(ListResp { items, next_cursor })
}

#[utoipa::path(
    get,
    path = "/api/firewall/blocks/{id}",
    tag = "firewall",
    params(("id" = String, Path, description = "Block id")),
    responses(
        (status = 200, description = "Block detail", body = BlockListItem),
        (status = 404, description = "Not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn get_block(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<BlockListItem>>, AppError> {
    let row = block_list::Entity::find_by_id(&id)
        .one(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("block {id} not found")))?;
    ok(BlockListItem::from(row))
}

fn validate_cover_type(cover_type: &str) -> Result<(), AppError> {
    if VALID_COVER_TYPES.contains(&cover_type) {
        Ok(())
    } else {
        Err(AppError::Validation(format!(
            "Invalid cover_type '{cover_type}': must be one of 'all', 'include', 'exclude'"
        )))
    }
}

#[utoipa::path(
    post,
    path = "/api/firewall/blocks",
    tag = "firewall",
    request_body = CreateBlockReq,
    responses(
        (status = 200, description = "Created", body = BlockListItem),
        (status = 409, description = "Guardrail rejected or duplicate target"),
        (status = 403, description = "Forbidden — admin only"),
        (status = 422, description = "Invalid cover_type"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn create_block(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Json(req): Json<CreateBlockReq>,
) -> Result<Json<ApiResponse<BlockListItem>>, AppError> {
    validate_cover_type(&req.cover_type)?;
    let (target, family) = FirewallService::canonicalize_target(&req.target)?;

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let dynamic_allow = state.firewall.collect_dynamic_allow().await;
    let mut effective_allow: Vec<String> = state.config.firewall.allow_list.clone();
    effective_allow.extend(dynamic_allow);

    if let Some(reason) = FirewallService::is_protected(&target, &effective_allow) {
        AuditService::log(
            &state.db,
            &current_user.user_id,
            "firewall_block_rejected_server",
            Some(&serde_json::json!({ "target": target, "reason": reason }).to_string()),
            &ip,
        )
        .await
        .ok();
        return Err(AppError::Conflict(reason));
    }

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let server_ids_json = req
        .server_ids
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_default());

    let active = block_list::ActiveModel {
        id: Set(id.clone()),
        target: Set(target.clone()),
        family: Set(family as i32),
        cover_type: Set(req.cover_type.clone()),
        server_ids_json: Set(server_ids_json),
        comment: Set(req.comment.clone()),
        origin: Set(ORIGIN_MANUAL.to_string()),
        origin_event_id: Set(None),
        origin_rule_id: Set(None),
        created_by: Set(Some(current_user.user_id.clone())),
        created_at: Set(now),
    };

    let model = match active.insert(&state.db).await {
        Ok(m) => m,
        Err(e) => {
            if is_unique_violation(&e) {
                return Err(AppError::Conflict(format!(
                    "target {target} already blocked"
                )));
            }
            return Err(e.into());
        }
    };

    AuditService::log(
        &state.db,
        &current_user.user_id,
        "firewall_block_created",
        Some(
            &serde_json::json!({
                "id": model.id,
                "target": model.target,
                "origin": ORIGIN_MANUAL,
            })
            .to_string(),
        ),
        &ip,
    )
    .await
    .ok();

    state.firewall.broadcast_changed_created(&model);
    state
        .firewall
        .push_add_to_covered_agents(&model, &state.agent_manager)
        .await;

    ok(BlockListItem::from(model))
}

#[utoipa::path(
    delete,
    path = "/api/firewall/blocks/{id}",
    tag = "firewall",
    params(("id" = String, Path, description = "Block id")),
    responses(
        (status = 200, description = "Deleted"),
        (status = 403, description = "Forbidden — admin only"),
        (status = 404, description = "Not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn delete_block(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(current_user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<bool>>, AppError> {
    let row = block_list::Entity::find_by_id(&id)
        .one(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("block {id} not found")))?;

    block_list::Entity::delete_by_id(&id)
        .exec(&state.db)
        .await?;

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    AuditService::log(
        &state.db,
        &current_user.user_id,
        "firewall_block_deleted",
        Some(&serde_json::json!({ "id": id, "target": row.target }).to_string()),
        &ip,
    )
    .await
    .ok();

    state.firewall.broadcast_changed_deleted(&row);
    state
        .firewall
        .push_remove_to_covered_agents(&row, &state.agent_manager)
        .await;

    ok(true)
}

#[utoipa::path(
    get,
    path = "/api/firewall/stats",
    tag = "firewall",
    operation_id = "firewall_stats",
    responses(
        (status = 200, description = "Aggregate counts", body = StatsResp),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn stats(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<StatsResp>>, AppError> {
    let row = state
        .db
        .query_one(sea_orm::Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT \
                COUNT(*) AS total, \
                COALESCE(SUM(CASE WHEN origin = ? THEN 1 ELSE 0 END), 0) AS auto_count, \
                COALESCE(SUM(CASE WHEN family = 6 THEN 1 ELSE 0 END), 0) AS v6_count \
             FROM block_list",
            [ORIGIN_AUTO.into()],
        ))
        .await?;

    let (total, auto, v6) = match row {
        Some(row) => (
            row.try_get_by_index::<i64>(0)?,
            row.try_get_by_index::<i64>(1)?,
            row.try_get_by_index::<i64>(2)?,
        ),
        None => (0, 0, 0),
    };
    // `manual` is derived as `total - auto`; ORIGIN_MANUAL is used at the
    // create-block site to populate `block_list.origin`.
    ok(StatsResp {
        total,
        auto,
        manual: total - auto,
        v4: total - v6,
        v6,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn test_conn(addr: &str) -> ConnectInfo<SocketAddr> {
        ConnectInfo(addr.parse().unwrap())
    }

    #[test]
    fn cursor_rejects_invalid_input() {
        assert!(matches!(
            decode_cursor("not-a-cursor"),
            Err(AppError::BadRequest(_))
        ));
    }

    #[test]
    fn validate_cover_type_accepts_known_values() {
        assert!(validate_cover_type("all").is_ok());
        assert!(validate_cover_type("include").is_ok());
        assert!(validate_cover_type("exclude").is_ok());
    }

    #[test]
    fn validate_cover_type_rejects_typos_and_unknown_values() {
        for bad in ["included", "excluded", "ALL", "", "some", "none"] {
            let err = validate_cover_type(bad).expect_err("must reject invalid cover_type");
            assert!(
                matches!(err, AppError::Validation(_)),
                "expected Validation error for {bad:?}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn create_block_rejects_invalid_cover_type_without_persisting() {
        use crate::config::AppConfig;
        use crate::test_utils::setup_test_db;

        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        let state = AppState::new(db.clone(), config).await.unwrap();

        let user = CurrentUser {
            user_id: "admin-1".into(),
            username: "admin".into(),
            role: "admin".into(),
            must_change_password: false,
        };
        let req = CreateBlockReq {
            target: "203.0.113.42".into(),
            cover_type: "included".into(),
            server_ids: Some(vec!["srv-1".into()]),
            comment: Some("typo test".into()),
        };

        let err = create_block(
            State(state),
            test_conn("198.51.100.7:54321"),
            Extension(user),
            HeaderMap::new(),
            Json(req),
        )
        .await
        .expect_err("typo cover_type must be rejected");
        assert!(matches!(err, AppError::Validation(_)));

        let rows = block_list::Entity::find().all(&db).await.unwrap();
        assert!(
            rows.is_empty(),
            "rejected cover_type must not insert a block_list row"
        );
    }

    #[tokio::test]
    async fn create_and_delete_block_audit_logs_record_extracted_client_ip() {
        use crate::config::AppConfig;
        use crate::entity::audit_log;
        use crate::service::auth::AuthService;
        use crate::test_utils::setup_test_db;

        let (db, tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.server.data_dir = tmp.path().to_str().unwrap().to_string();
        config.server.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
        let state = AppState::new(db.clone(), config).await.unwrap();

        let created_user = AuthService::create_user(&db, "fw-admin", "pass1234", "admin")
            .await
            .unwrap();
        let user = CurrentUser::from(created_user);

        // 1. Guardrail-rejected block from a direct peer records the peer IP.
        let rejected = create_block(
            State(Arc::clone(&state)),
            test_conn("198.51.100.11:40000"),
            Extension(user.clone()),
            HeaderMap::new(),
            Json(CreateBlockReq {
                target: "127.0.0.1".into(),
                cover_type: "all".into(),
                server_ids: None,
                comment: None,
            }),
        )
        .await
        .expect_err("loopback target must be rejected by guardrail");
        assert!(matches!(rejected, AppError::Conflict(_)));

        // 2. Successful create behind a trusted proxy records X-Forwarded-For IP.
        let mut proxy_headers = HeaderMap::new();
        proxy_headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.99, 10.0.0.2"),
        );
        let created = create_block(
            State(Arc::clone(&state)),
            test_conn("10.0.0.1:40001"),
            Extension(user.clone()),
            proxy_headers,
            Json(CreateBlockReq {
                target: "203.0.113.50".into(),
                cover_type: "all".into(),
                server_ids: None,
                comment: Some("audit ip test".into()),
            }),
        )
        .await
        .expect("create_block should succeed")
        .0
        .data;

        // 3. Delete from an untrusted peer ignores spoofed XFF and records peer IP.
        let mut spoofed_headers = HeaderMap::new();
        spoofed_headers.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        let deleted = delete_block(
            State(Arc::clone(&state)),
            test_conn("198.51.100.22:40002"),
            Extension(user),
            spoofed_headers,
            Path(created.id),
        )
        .await
        .expect("delete_block should succeed")
        .0
        .data;
        assert!(deleted);

        let logs = audit_log::Entity::find()
            .order_by_asc(audit_log::Column::Id)
            .all(&db)
            .await
            .unwrap();
        let by_action = |action: &str| {
            logs.iter()
                .find(|row| row.action == action)
                .unwrap_or_else(|| panic!("missing audit log for action {action}"))
        };
        assert_eq!(
            by_action("firewall_block_rejected_server").ip,
            "198.51.100.11"
        );
        assert_eq!(by_action("firewall_block_created").ip, "203.0.113.99");
        assert_eq!(by_action("firewall_block_deleted").ip, "198.51.100.22");
    }
}
