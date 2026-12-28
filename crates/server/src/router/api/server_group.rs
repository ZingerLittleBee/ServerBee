use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use sea_orm::*;
use serde::Deserialize;
use uuid::Uuid;

use crate::entity::server_group;
use crate::error::{ApiResponse, AppError, ok};
use crate::service::db_error::is_unique_violation;
use crate::state::AppState;

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateGroupRequest {
    name: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateGroupRequest {
    name: Option<String>,
    weight: Option<i32>,
}

/// GET endpoints accessible to all authenticated users (admin + member).
pub fn read_router() -> Router<Arc<AppState>> {
    Router::new().route("/server-groups", get(list_groups))
}

/// Write endpoints (POST/PUT/DELETE) restricted to admin users only.
pub fn write_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/server-groups", post(create_group))
        .route("/server-groups/{id}", put(update_group))
        .route("/server-groups/{id}", delete(delete_group))
}

#[utoipa::path(
    get,
    path = "/api/server-groups",
    operation_id = "list_server_groups",
    tag = "server-groups",
    responses(
        (status = 200, description = "List all server groups", body = Vec<server_group::Model>),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn list_groups(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<Vec<server_group::Model>>>, AppError> {
    let groups = server_group::Entity::find()
        .order_by_desc(server_group::Column::Weight)
        .order_by_asc(server_group::Column::Name)
        .all(&state.db)
        .await?;
    ok(groups)
}

#[utoipa::path(
    post,
    path = "/api/server-groups",
    operation_id = "create_server_group",
    tag = "server-groups",
    request_body = CreateGroupRequest,
    responses(
        (status = 200, description = "Group created", body = server_group::Model),
        (status = 409, description = "Group name already exists"),
        (status = 422, description = "Validation error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn create_group(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateGroupRequest>,
) -> Result<Json<ApiResponse<server_group::Model>>, AppError> {
    if body.name.is_empty() {
        return Err(AppError::Validation("Name is required".to_string()));
    }

    // Check for duplicate name
    let existing = server_group::Entity::find()
        .filter(server_group::Column::Name.eq(&body.name))
        .one(&state.db)
        .await?;

    if existing.is_some() {
        return Err(AppError::Conflict(format!(
            "Group '{}' already exists",
            body.name
        )));
    }

    let group_name = body.name.clone();
    let new_group = server_group::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        name: Set(body.name),
        weight: Set(0),
        created_at: Set(Utc::now()),
    };

    let result = new_group.insert(&state.db).await.map_err(|e| {
        if is_unique_violation(&e) {
            AppError::Conflict(format!("Group '{group_name}' already exists"))
        } else {
            e.into()
        }
    })?;
    ok(result)
}

#[utoipa::path(
    put,
    path = "/api/server-groups/{id}",
    operation_id = "update_server_group",
    tag = "server-groups",
    params(("id" = String, Path, description = "Server group ID")),
    request_body = UpdateGroupRequest,
    responses(
        (status = 200, description = "Group updated", body = server_group::Model),
        (status = 404, description = "Group not found"),
        (status = 422, description = "Validation error"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn update_group(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateGroupRequest>,
) -> Result<Json<ApiResponse<server_group::Model>>, AppError> {
    let model = server_group::Entity::find_by_id(&id)
        .one(&state.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Server group not found".to_string()))?;

    let mut active: server_group::ActiveModel = model.into();
    let mut conflict_name: Option<String> = None;

    if let Some(name) = body.name {
        if name.is_empty() {
            return Err(AppError::Validation("Name cannot be empty".to_string()));
        }
        let existing = server_group::Entity::find()
            .filter(server_group::Column::Name.eq(&name))
            .filter(server_group::Column::Id.ne(&id))
            .one(&state.db)
            .await?;
        if existing.is_some() {
            return Err(AppError::Conflict(format!("Group '{name}' already exists")));
        }
        conflict_name = Some(name.clone());
        active.name = Set(name);
    }
    if let Some(weight) = body.weight {
        active.weight = Set(weight);
    }

    let updated = active.update(&state.db).await.map_err(|e| {
        if is_unique_violation(&e) {
            AppError::Conflict(format!(
                "Group '{}' already exists",
                conflict_name.as_deref().unwrap_or("")
            ))
        } else {
            e.into()
        }
    })?;
    ok(updated)
}

#[utoipa::path(
    delete,
    path = "/api/server-groups/{id}",
    operation_id = "delete_server_group",
    tag = "server-groups",
    params(("id" = String, Path, description = "Server group ID")),
    responses(
        (status = 200, description = "Group deleted"),
        (status = 404, description = "Group not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
async fn delete_group(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    let result = server_group::Entity::delete_by_id(&id)
        .exec(&state.db)
        .await?;

    if result.rows_affected == 0 {
        return Err(AppError::NotFound("Server group not found".to_string()));
    }

    ok("ok")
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
    async fn update_group_renaming_to_existing_name_returns_conflict() {
        let (state, _tmp) = test_state().await;

        let alpha = create_group(
            State(Arc::clone(&state)),
            Json(CreateGroupRequest {
                name: "Alpha".to_string(),
            }),
        )
        .await
        .expect("create Alpha")
        .0
        .data;
        let beta = create_group(
            State(Arc::clone(&state)),
            Json(CreateGroupRequest {
                name: "Beta".to_string(),
            }),
        )
        .await
        .expect("create Beta")
        .0
        .data;

        let err = update_group(
            State(Arc::clone(&state)),
            Path(beta.id.clone()),
            Json(UpdateGroupRequest {
                name: Some("Alpha".to_string()),
                weight: Some(5),
            }),
        )
        .await
        .expect_err("renaming to an existing group name must fail");
        assert!(
            matches!(err, AppError::Conflict(_)),
            "expected AppError::Conflict (409), got {err:?}"
        );

        // Original groups must remain unmodified.
        let reloaded_beta = server_group::Entity::find_by_id(&beta.id)
            .one(&state.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reloaded_beta.name, "Beta");
        assert_eq!(reloaded_beta.weight, 0);
        assert_eq!(alpha.name, "Alpha");
    }

    #[tokio::test]
    async fn update_group_with_own_name_succeeds() {
        let (state, _tmp) = test_state().await;

        let alpha = create_group(
            State(Arc::clone(&state)),
            Json(CreateGroupRequest {
                name: "Alpha".to_string(),
            }),
        )
        .await
        .expect("create Alpha")
        .0
        .data;

        let updated = update_group(
            State(Arc::clone(&state)),
            Path(alpha.id.clone()),
            Json(UpdateGroupRequest {
                name: Some("Alpha".to_string()),
                weight: Some(42),
            }),
        )
        .await
        .expect("updating a group with its own name must succeed")
        .0
        .data;
        assert_eq!(updated.name, "Alpha");
        assert_eq!(updated.weight, 42);
    }
}
