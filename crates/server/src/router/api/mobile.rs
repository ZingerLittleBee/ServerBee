use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rand::RngCore;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    Set, TransactionTrait, sea_query::Expr,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{ApiResponse, AppError, ok};
use crate::middleware::auth::CurrentUser;
use crate::router::api::auth::login_audit_detail;
use crate::router::utils::extract_client_ip;
use crate::service::audit::AuditService;
use crate::service::mobile_auth::{MobileAuthService, MobileLoginParams, MobileTokenResponse};
use crate::service::mobile_auth_recovery::{MobileRecoveryParams, MobileRecoveryResponse};
use crate::state::{AppState, PendingPair};

// ── DTOs ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MobileLoginRequest {
    username: String,
    password: String,
    installation_id: String,
    device_name: String,
    totp_code: Option<String>,
}

/// Reauthentication and captured identity for deletion-only login recovery.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct MobileRecoveryRequest {
    username: Option<String>,
    password: Option<String>,
    /// One-use QR pairing code, mutually exclusive with password or grant.
    pairing_code: Option<String>,
    /// Five-minute cleanup-only grant, never an ordinary login token.
    recovery_token: Option<String>,
    totp_code: Option<String>,
    expected_user_id: String,
    installation_id: String,
    expected_session_id: Option<String>,
    access_token: String,
    refresh_token: String,
    revocation_token: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MobileRefreshRequest {
    refresh_token: String,
    installation_id: String,
    /// Persisted by the client before dispatch; accepted only with rotation.
    revocation_proof: Option<String>,
}

/// A deletion-only proof for one installation's original mobile session.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MobileRevokeRequest {
    installation_id: String,
    revocation_token: String,
    /// Required by durable callers to fence recovery to the original login.
    expected_session_id: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct MobilePairRedeemRequest {
    code: String,
    installation_id: String,
    device_name: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MobilePairCodeResponse {
    code: String,
    expires_in_secs: i64,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct PushRegisterRequest {
    /// The APNs device token obtained from the iOS device.
    pub device_token: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MobileDeviceResponse {
    id: String,
    device_name: String,
    installation_id: String,
    created_at: String,
    last_used_at: String,
}

// ── Routers ──────────────────────────────────────────────────────────────────

/// Public routes (no auth required).
pub fn public_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/mobile/auth/login", post(mobile_login))
        .route("/mobile/auth/refresh", post(mobile_refresh))
        .route("/mobile/auth/revoke", post(mobile_revoke))
        .route("/mobile/auth/recover", post(mobile_recover))
        .route("/mobile/auth/pair", post(mobile_pair_redeem))
}

/// Protected routes (auth required).
pub fn protected_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/mobile/auth/logout", post(mobile_logout))
        .route("/mobile/auth/devices", get(list_devices))
        .route("/mobile/auth/devices/{id}", delete(revoke_device))
        .route("/mobile/pair", post(generate_pair_code))
        .route("/mobile/push/register", post(push_register))
        .route("/mobile/push/unregister", post(push_unregister))
}

// ── Handlers ─────────────────────────────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/api/mobile/auth/login",
    tag = "mobile-auth",
    request_body = MobileLoginRequest,
    responses(
        (status = 200, description = "Mobile login successful", body = MobileTokenResponse),
        (status = 401, description = "Invalid credentials"),
        (status = 422, description = "2FA code required (code: 2fa_required)"),
        (status = 429, description = "Too many login attempts"),
    )
)]
pub async fn mobile_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    Json(body): Json<MobileLoginRequest>,
) -> Result<Json<ApiResponse<MobileTokenResponse>>, AppError> {
    if body.username.is_empty() || body.password.is_empty() {
        return Err(AppError::Validation(
            "Username and password are required".to_string(),
        ));
    }
    if body.installation_id.is_empty() || body.device_name.is_empty() {
        return Err(AppError::Validation(
            "installation_id and device_name are required".to_string(),
        ));
    }

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &req_headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let user_agent = extract_user_agent(&req_headers);

    // Rate limiting (shares the per-IP counter with the web login endpoint).
    if !state.check_login_rate(&ip) {
        let _ = AuditService::log(
            &state.db,
            "anonymous",
            "login_rate_limited",
            Some(&login_audit_detail(&body.username)),
            &ip,
        )
        .await;
        return Err(AppError::TooManyRequests(
            "Too many login attempts. Please try again later.".to_string(),
        ));
    }

    let response = match MobileAuthService::login(
        &state.db,
        &state.config.mobile,
        MobileLoginParams {
            username: &body.username,
            password: &body.password,
            totp_code: body.totp_code.as_deref(),
            installation_id: &body.installation_id,
            device_name: &body.device_name,
            ip: &ip,
            user_agent: &user_agent,
        },
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            // Mirror the web login audit so brute force cannot dodge the trail
            // by targeting the mobile endpoint. Only genuine credential
            // failures are recorded; the password is never included.
            if matches!(&e, AppError::Unauthorized) {
                let _ = AuditService::log(
                    &state.db,
                    "anonymous",
                    "login_failed",
                    Some(&login_audit_detail(&body.username)),
                    &ip,
                )
                .await;
            }
            return Err(e);
        }
    };

    ok(response)
}

#[utoipa::path(
    post,
    path = "/api/mobile/auth/recover",
    tag = "mobile-auth",
    request_body = MobileRecoveryRequest,
    responses(
        (status = 200, description = "Original session deleted, confirmed absent, or explicit session selection required", body = MobileRecoveryResponse),
        (status = 401, description = "Invalid credentials or identity mismatch"),
        (status = 403, description = "Password onboarding required"),
        (status = 409, description = "Original session identity is ambiguous or unknown state remains"),
        (status = 422, description = "Validation error or 2fa_required"),
        (status = 429, description = "Too many login attempts"),
    )
)]
pub async fn mobile_recover(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<MobileRecoveryRequest>,
) -> Result<Json<ApiResponse<MobileRecoveryResponse>>, AppError> {
    let password_mode = body.username.is_some() || body.password.is_some();
    let qr_mode = body.pairing_code.is_some();
    let grant_mode = body.recovery_token.is_some();
    if u8::from(password_mode) + u8::from(qr_mode) + u8::from(grant_mode) != 1
        || (!password_mode && body.totp_code.is_some())
        || (password_mode
            && (body.username.as_deref().is_none_or(str::is_empty)
                || body.password.as_deref().is_none_or(str::is_empty)))
        || body.pairing_code.as_deref().is_some_and(str::is_empty)
        || body.recovery_token.as_deref().is_some_and(str::is_empty)
        || body.expected_user_id.is_empty()
        || body.installation_id.is_empty()
        || body.access_token.is_empty()
        || body.refresh_token.is_empty()
    {
        return Err(AppError::Validation(
            "Exactly one authentication mode and original mobile identity are required".into(),
        ));
    }
    crate::service::mobile_auth_recovery::normalize_session_id(
        body.expected_session_id.as_deref(),
    )?;
    let audit_username = body.username.as_deref().unwrap_or("qr-recovery");
    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    if !state.check_login_rate(&ip) {
        let _ = AuditService::log(
            &state.db,
            "anonymous",
            "login_rate_limited",
            Some(&login_audit_detail(audit_username)),
            &ip,
        )
        .await;
        return Err(AppError::TooManyRequests(
            "Too many login attempts. Please try again later.".into(),
        ));
    }
    let params = MobileRecoveryParams {
        username: body.username.as_deref().unwrap_or(""),
        password: body.password.as_deref().unwrap_or(""),
        totp_code: body.totp_code.as_deref(),
        expected_user_id: &body.expected_user_id,
        installation_id: &body.installation_id,
        expected_session_id: body.expected_session_id.as_deref(),
        access_token: &body.access_token,
        refresh_token: &body.refresh_token,
        revocation_token: body.revocation_token.as_deref(),
    };
    let recovered = if let Some(code) = &body.pairing_code {
        // Remove once before any asynchronous validation. A failed recovery or
        // lost response cannot turn this code into a normal replacement login.
        match state.pending_pairs.remove(code) {
            Some((_, pending))
                if Utc::now() - pending.created_at
                    < chrono::Duration::seconds(PAIR_CODE_TTL_SECS) =>
            {
                state
                    .mobile_recovery_grants
                    .issue_and_recover(&state.db, params, pending.recovery_account)
                    .await
            }
            _ => Err(AppError::Unauthorized),
        }
    } else if let Some(token) = &body.recovery_token {
        state
            .mobile_recovery_grants
            .recover(&state.db, params, token)
            .await
    } else {
        crate::service::mobile_auth_recovery::recover(&state.db, params).await
    };
    match recovered {
        Ok(response) => {
            let _ = AuditService::log(
                &state.db,
                &response.user_id,
                "mobile_session_recovered",
                None,
                &ip,
            )
            .await;
            ok(response)
        }
        Err(error) => {
            if matches!(error, AppError::Unauthorized) {
                let _ = AuditService::log(
                    &state.db,
                    "anonymous",
                    "login_failed",
                    Some(&login_audit_detail(audit_username)),
                    &ip,
                )
                .await;
            }
            Err(error)
        }
    }
}

#[utoipa::path(
    post,
    path = "/api/mobile/auth/refresh",
    tag = "mobile-auth",
    request_body = MobileRefreshRequest,
    responses(
        (status = 200, description = "Token refreshed", body = MobileTokenResponse),
        (status = 401, description = "Invalid or expired refresh token"),
    )
)]
pub async fn mobile_refresh(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    Json(body): Json<MobileRefreshRequest>,
) -> Result<Json<ApiResponse<MobileTokenResponse>>, AppError> {
    if body.refresh_token.is_empty() || body.installation_id.is_empty() {
        return Err(AppError::Validation(
            "refresh_token and installation_id are required".to_string(),
        ));
    }

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &req_headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let user_agent = extract_user_agent(&req_headers);

    let response = MobileAuthService::refresh_with_revocation_proof(
        &state.db,
        &state.config.mobile,
        &body.refresh_token,
        &body.installation_id,
        &ip,
        &user_agent,
        body.revocation_proof.as_deref(),
    )
    .await?;

    ok(response)
}

#[utoipa::path(
    post,
    path = "/api/mobile/auth/logout",
    tag = "mobile-auth",
    responses(
        (status = 200, description = "Logged out"),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn mobile_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    let token = extract_bearer(&headers).ok_or(AppError::Unauthorized)?;

    // Find the session row by token to get mobile_session_id
    let session = crate::entity::session::Entity::find()
        .filter(crate::entity::session::Column::Token.eq(
            crate::service::auth::AuthService::hash_session_token(&token),
        ))
        .one(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;

    let mobile_session_id = session
        .mobile_session_id
        .ok_or_else(|| AppError::BadRequest("This session is not a mobile session".to_string()))?;

    MobileAuthService::logout(&state.db, &mobile_session_id).await?;

    ok("ok")
}

#[utoipa::path(
    post,
    path = "/api/mobile/auth/revoke",
    tag = "mobile-auth",
    request_body = MobileRevokeRequest,
    responses(
        (status = 200, description = "Original mobile session revoked (ok) or confirmed absent (already_absent)"),
        (status = 401, description = "Invalid installation revocation credential"),
        (status = 422, description = "Missing credential or invalid expected session UUID"),
    )
)]
pub async fn mobile_revoke(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MobileRevokeRequest>,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    if body.installation_id.is_empty() || body.revocation_token.is_empty() {
        return Err(AppError::Validation(
            "installation_id and revocation_token are required".to_string(),
        ));
    }
    let outcome = MobileAuthService::revoke_with_credential_for_session(
        &state.db,
        &body.installation_id,
        &body.revocation_token,
        body.expected_session_id.as_deref(),
    )
    .await?;
    ok(outcome)
}

#[utoipa::path(
    get,
    path = "/api/mobile/auth/devices",
    tag = "mobile-auth",
    responses(
        (status = 200, description = "List of mobile devices", body = Vec<MobileDeviceResponse>),
        (status = 401, description = "Unauthorized"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn list_devices(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
) -> Result<Json<ApiResponse<Vec<MobileDeviceResponse>>>, AppError> {
    let devices = MobileAuthService::list_devices(&state.db, &current_user.user_id).await?;

    let response: Vec<MobileDeviceResponse> = devices
        .into_iter()
        .map(|d| MobileDeviceResponse {
            id: d.id,
            device_name: d.device_name,
            installation_id: d.installation_id,
            created_at: d.created_at.to_rfc3339(),
            last_used_at: d.last_used_at.to_rfc3339(),
        })
        .collect();

    ok(response)
}

#[utoipa::path(
    delete,
    path = "/api/mobile/auth/devices/{id}",
    tag = "mobile-auth",
    params(("id" = String, Path, description = "Mobile session ID")),
    responses(
        (status = 200, description = "Device revoked"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Cannot revoke another user's device"),
        (status = 404, description = "Mobile session not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn revoke_device(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    MobileAuthService::revoke_device(&state.db, &id, &current_user.user_id).await?;
    ok("ok")
}

/// Pairing code TTL in seconds.
const PAIR_CODE_TTL_SECS: i64 = 300;

pub(crate) async fn issue_mobile_pair_code(
    state: &AppState,
    user_id: &str,
) -> Result<(String, i64), AppError> {
    let recovery_account = crate::entity::user::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let now = chrono::Utc::now();
    state.pending_pairs.retain(|_, v| {
        v.user_id != user_id && (now - v.created_at) < chrono::Duration::minutes(5)
    });

    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let code = format!("sb_pair_{}", URL_SAFE_NO_PAD.encode(bytes));

    state.pending_pairs.insert(
        code.clone(),
        PendingPair {
            user_id: user_id.to_string(),
            created_at: chrono::Utc::now(),
            recovery_account,
        },
    );

    Ok((code, PAIR_CODE_TTL_SECS))
}

#[utoipa::path(
    post,
    path = "/api/mobile/pair",
    tag = "mobile-auth",
    responses(
        (status = 200, description = "Pairing code generated", body = MobilePairCodeResponse),
        (status = 401, description = "Unauthorized"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn generate_pair_code(
    State(state): State<Arc<AppState>>,
    Extension(current_user): Extension<CurrentUser>,
) -> Result<Json<ApiResponse<MobilePairCodeResponse>>, AppError> {
    let (code, expires_in_secs) = issue_mobile_pair_code(&state, &current_user.user_id).await?;
    ok(MobilePairCodeResponse {
        code,
        expires_in_secs,
    })
}

#[utoipa::path(
    post,
    path = "/api/mobile/auth/pair",
    tag = "mobile-auth",
    request_body = MobilePairRedeemRequest,
    responses(
        (status = 200, description = "Pairing successful", body = MobileTokenResponse),
        (status = 400, description = "Invalid or expired pairing code"),
        (status = 422, description = "Validation error"),
    )
)]
pub async fn mobile_pair_redeem(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    Json(body): Json<MobilePairRedeemRequest>,
) -> Result<Json<ApiResponse<MobileTokenResponse>>, AppError> {
    if body.code.is_empty() || body.installation_id.is_empty() || body.device_name.is_empty() {
        return Err(AppError::Validation(
            "code, installation_id, and device_name are required".to_string(),
        ));
    }

    // Look up and remove the pairing code
    let (_, pending) = state
        .pending_pairs
        .remove(&body.code)
        .ok_or_else(|| AppError::BadRequest("Invalid pairing code".to_string()))?;

    // Check 5-minute TTL
    if chrono::Utc::now() - pending.created_at > chrono::Duration::seconds(PAIR_CODE_TTL_SECS) {
        return Err(AppError::BadRequest("Pairing code has expired".to_string()));
    }

    // Fetch the user who generated this code
    let user = crate::entity::user::Entity::find_by_id(&pending.user_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("User not found".to_string()))?;

    let ip = extract_client_ip(
        &ConnectInfo(addr),
        &req_headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    let user_agent = extract_user_agent(&req_headers);

    let response = MobileAuthService::login_for_user(
        &state.db,
        &state.config.mobile,
        &user,
        &body.installation_id,
        &body.device_name,
        &ip,
        &user_agent,
    )
    .await?;

    ok(response)
}

// ── Push token management ────────────────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/api/mobile/push/register",
    tag = "mobile-auth",
    request_body = PushRegisterRequest,
    responses(
        (status = 200, description = "Device token registered"),
        (status = 401, description = "Unauthorized"),
        (status = 422, description = "Validation error"),
    ),
    security(("bearer_token" = []))
)]
pub async fn push_register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PushRegisterRequest>,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    if body.device_token.is_empty() {
        return Err(AppError::Validation("device_token is required".to_string()));
    }

    let token = extract_bearer(&headers).ok_or(AppError::Unauthorized)?;

    let txn = state.db.begin().await?;
    let (session, mobile_session) = push_session(&txn, &token).await?;
    let mobile_session_id = &mobile_session.id;

    let migrated = txn.query_one(sea_orm::Statement::from_sql_and_values(
        sea_orm::DatabaseBackend::Sqlite,
        "SELECT 1 AS migrated FROM mobile_push_migrations WHERE installation_id=? AND user_id=?",
        [mobile_session.installation_id.clone().into(), session.user_id.clone().into()],
    )).await?;
    if migrated.is_some() {
        return Err(AppError::Conflict(
            "This installation uses encrypted relay delivery".into(),
        ));
    }

    // Upsert: find by installation_id, update if exists, insert if not
    let existing = crate::entity::device_token::Entity::find()
        .filter(
            crate::entity::device_token::Column::InstallationId.eq(&mobile_session.installation_id),
        )
        .one(&txn)
        .await?;

    let now = Utc::now();

    if let Some(existing) = existing {
        // installation_id is a client-supplied value and must not be treated
        // as an ownership boundary. A device_token row belongs to whichever
        // user registered it; legitimate device hand-off already deletes the
        // previous owner's row when their mobile session is invalidated
        // (see mobile_auth session cleanup). Reaching here with a different
        // user_id therefore means a caller is trying to overwrite another
        // user's push registration via a forged installation_id — reject it.
        if existing.user_id != session.user_id {
            tracing::warn!(
                "Rejected push_register hijack attempt: user {} tried to overwrite installation {} owned by user {}",
                session.user_id,
                mobile_session.installation_id,
                existing.user_id
            );
            return Err(AppError::Forbidden(
                "This device is registered to another account".to_string(),
            ));
        }
        let mut model: crate::entity::device_token::ActiveModel = existing.into();
        model.token = Set(body.device_token);
        model.mobile_session_id = Set(mobile_session_id.to_string());
        model.updated_at = Set(now);
        model.update(&txn).await?;
    } else {
        let model = crate::entity::device_token::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(session.user_id.clone()),
            mobile_session_id: Set(mobile_session_id.to_string()),
            installation_id: Set(mobile_session.installation_id.clone()),
            token: Set(body.device_token),
            created_at: Set(now),
            updated_at: Set(now),
        };
        model.insert(&txn).await?;
    }

    txn.commit().await?;
    ok("ok")
}

#[utoipa::path(
    post,
    path = "/api/mobile/push/unregister",
    tag = "mobile-auth",
    responses(
        (status = 200, description = "Device token unregistered"),
        (status = 401, description = "Unauthorized"),
    ),
    security(("bearer_token" = []))
)]
pub async fn push_unregister(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResponse<&'static str>>, AppError> {
    let token = extract_bearer(&headers).ok_or(AppError::Unauthorized)?;

    let txn = state.db.begin().await?;
    let (session, mobile_session) = push_session(&txn, &token).await?;

    // Delete the device token for this installation, scoped to the caller's
    // own user. installation_id is a client-supplied value and must not be
    // treated as an ownership boundary: filtering by user_id as well prevents
    // a member from deleting another user's push registration by forging the
    // victim's installation_id. Bind cleanup to this mobile session too: a
    // delayed logout from an old login must not delete its replacement's row.
    crate::entity::device_token::Entity::delete_many()
        .filter(
            crate::entity::device_token::Column::InstallationId.eq(&mobile_session.installation_id),
        )
        .filter(crate::entity::device_token::Column::UserId.eq(&session.user_id))
        .filter(crate::entity::device_token::Column::MobileSessionId.eq(&mobile_session.id))
        .exec(&txn)
        .await?;

    crate::entity::mobile_push_registration::Entity::delete_many()
        .filter(
            crate::entity::mobile_push_registration::Column::InstallationId
                .eq(&mobile_session.installation_id),
        )
        .filter(crate::entity::mobile_push_registration::Column::UserId.eq(&session.user_id))
        .filter(
            crate::entity::mobile_push_registration::Column::MobileSessionId.eq(&mobile_session.id),
        )
        .exec(&txn)
        .await?;
    txn.commit().await?;
    ok("ok")
}

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Lock and revalidate mobile authorization in the same transaction as the
/// registration mutation. A request admitted before refresh/logout must not
/// write after that credential has been rotated or revoked.
pub(super) async fn push_session(
    txn: &DatabaseTransaction,
    token: &str,
) -> Result<
    (
        crate::entity::session::Model,
        crate::entity::mobile_session::Model,
    ),
    AppError,
> {
    use crate::entity::{mobile_session, session, user};
    use crate::service::auth::AuthService;

    let now = Utc::now();
    let token_hash = AuthService::hash_session_token(token);
    // A no-op write takes SQLite's writer lock before any authorization reads.
    let locked = session::Entity::update_many()
        .col_expr(
            session::Column::Token,
            Expr::col(session::Column::Token).into(),
        )
        .filter(session::Column::Token.eq(&token_hash))
        .filter(session::Column::Source.eq("mobile"))
        .filter(session::Column::ExpiresAt.gt(now))
        .exec(txn)
        .await?;
    if locked.rows_affected != 1 {
        return Err(AppError::Unauthorized);
    }
    let session = session::Entity::find()
        .filter(session::Column::Token.eq(token_hash))
        .one(txn)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let mobile = mobile_session::Entity::find_by_id(
        session
            .mobile_session_id
            .as_deref()
            .ok_or(AppError::Unauthorized)?,
    )
    .filter(mobile_session::Column::UserId.eq(&session.user_id))
    .filter(mobile_session::Column::ExpiresAt.gt(now))
    .one(txn)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let owner = user::Entity::find_by_id(&session.user_id)
        .one(txn)
        .await?
        .ok_or(AppError::Unauthorized)?;
    if owner.must_change_password
        || owner
            .password_changed_at
            .is_some_and(|changed| mobile.created_at < changed)
    {
        return Err(AppError::Unauthorized);
    }
    Ok((session, mobile))
}

/// Extract the User-Agent from request headers.
fn extract_user_agent(headers: &HeaderMap) -> String {
    headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string()
}

/// Extract Bearer token from Authorization header.
pub(super) fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(|s| s.to_string())
}

#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::entity::audit_log;
    use crate::service::auth::AuthService;
    use crate::test_utils::setup_test_db;
    use sea_orm::EntityTrait;

    fn conn() -> ConnectInfo<SocketAddr> {
        ConnectInfo("198.51.100.9:7777".parse().unwrap())
    }

    fn req(username: &str, password: &str) -> MobileLoginRequest {
        MobileLoginRequest {
            username: username.to_string(),
            password: password.to_string(),
            installation_id: "inst-test".to_string(),
            device_name: "Test Device".to_string(),
            totp_code: None,
        }
    }

    #[tokio::test]
    async fn mobile_login_wrong_password_is_audited() {
        let (db, _tmp) = setup_test_db().await;
        AuthService::create_user(&db, "dave", "correct-horse", "member")
            .await
            .unwrap();
        let state = AppState::new(db.clone(), AppConfig::default())
            .await
            .unwrap();

        let result = mobile_login(
            State(state.clone()),
            conn(),
            HeaderMap::new(),
            Json(req("dave", "wrong-password")),
        )
        .await;
        assert!(result.is_err(), "wrong password must fail");

        let logs = audit_log::Entity::find().all(&db).await.unwrap();
        assert!(
            logs.iter().any(|l| l.action == "login_failed"
                && l.detail.as_deref().is_some_and(|d| d.contains("dave"))),
            "mobile login must leave a login_failed audit row, got: {logs:?}"
        );
        assert!(
            logs.iter().all(|l| !l
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("wrong-password")),
            "the submitted password must never be recorded"
        );
    }

    #[tokio::test]
    async fn mobile_login_rate_limited_is_audited() {
        let (db, _tmp) = setup_test_db().await;
        let mut config = AppConfig::default();
        config.rate_limit.login_max = 0;
        let state = AppState::new(db.clone(), config).await.unwrap();

        let result = mobile_login(
            State(state.clone()),
            conn(),
            HeaderMap::new(),
            Json(req("eve", "whatever")),
        )
        .await;
        assert!(result.is_err(), "must be rejected when rate-limited");

        let logs = audit_log::Entity::find().all(&db).await.unwrap();
        assert!(
            logs.iter().any(|l| l.action == "login_rate_limited"
                && l.detail.as_deref().is_some_and(|d| d.contains("eve"))),
            "mobile rate-limited login must be audited, got: {logs:?}"
        );
    }
}
