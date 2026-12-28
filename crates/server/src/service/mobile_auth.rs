use argon2::password_hash::SaltString;
use argon2::password_hash::rand_core::OsRng;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use rand::RngCore;
use sea_orm::sea_query::Expr;
use sea_orm::*;
use serde::Serialize;
use uuid::Uuid;

use crate::config::MobileConfig;
use crate::entity::{
    device_token, mobile_push_registration, mobile_session, mobile_session_revocation_proof,
    session, user,
};
use crate::error::AppError;
use crate::service::auth::{
    AuthInvalidationEvent, AuthService, notify_auth_invalidated, run_argon2_blocking,
};

/// Parameters for mobile login.
pub struct MobileLoginParams<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub totp_code: Option<&'a str>,
    pub installation_id: &'a str,
    pub device_name: &'a str,
    pub ip: &'a str,
    pub user_agent: &'a str,
}

/// Token pair returned after successful login or refresh.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MobileTokenResponse {
    /// Stable identity shared by every token rotation of this login.
    pub mobile_session_id: String,
    pub access_token: String,
    pub access_expires_in_secs: i64,
    pub refresh_token: String,
    pub refresh_expires_in_secs: i64,
    pub token_type: String,
    /// Deletion-only credential issued at login, or accepted from a refresh proposal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation_token: Option<String>,
    pub user: MobileUserResponse,
}

/// Minimal user info returned alongside tokens.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MobileUserResponse {
    pub id: String,
    pub username: String,
    pub role: String,
}

/// Summary of an active mobile device session.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MobileDeviceInfo {
    pub id: String,
    pub device_name: String,
    pub installation_id: String,
    pub created_at: chrono::DateTime<Utc>,
    pub last_used_at: chrono::DateTime<Utc>,
}

pub struct MobileAuthService;

impl MobileAuthService {
    // ── Token generation ─────────────────────────────────────────────────

    /// Generate a cryptographically random refresh token (32 bytes, base64url-no-pad).
    pub fn generate_refresh_token() -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        URL_SAFE_NO_PAD.encode(bytes)
    }

    pub fn hash_refresh_token(token: &str) -> Result<String, AppError> {
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        let hash = argon2
            .hash_password(token.as_bytes(), &salt)
            .map_err(|e| AppError::Internal(format!("Refresh token hashing failed: {e}")))?;
        Ok(hash.to_string())
    }

    pub fn verify_refresh_token(token: &str, hash: &str) -> Result<bool, AppError> {
        let parsed_hash = PasswordHash::new(hash)
            .map_err(|e| AppError::Internal(format!("Invalid refresh token hash: {e}")))?;
        Ok(Argon2::default()
            .verify_password(token.as_bytes(), &parsed_hash)
            .is_ok())
    }

    pub async fn hash_refresh_token_async(token: &str) -> Result<String, AppError> {
        let token = token.to_string();
        run_argon2_blocking(move || Self::hash_refresh_token(&token)).await
    }

    pub async fn verify_refresh_token_async(token: &str, hash: &str) -> Result<bool, AppError> {
        let token = token.to_string();
        let hash = hash.to_string();
        run_argon2_blocking(move || Self::verify_refresh_token(&token, &hash)).await
    }

    /// Client proposals use a disjoint namespace from access/refresh secrets.
    fn validate_revocation_proof(proof: &str) -> Result<(), AppError> {
        let valid = proof
            .strip_prefix("sb-revoke-v1.")
            .filter(|encoded| encoded.len() == 43)
            .and_then(|encoded| {
                URL_SAFE_NO_PAD
                    .decode(encoded)
                    .ok()
                    .filter(|bytes| bytes.len() == 32 && URL_SAFE_NO_PAD.encode(bytes) == encoded)
            })
            .is_some();
        if !valid {
            return Err(AppError::Validation("Invalid revocation_proof".to_string()));
        }
        Ok(())
    }

    // ── Login ────────────────────────────────────────────────────────────

    /// Authenticate via username/password (+ optional TOTP), create a mobile session,
    /// and return a token pair.
    pub async fn login(
        db: &DatabaseConnection,
        config: &MobileConfig,
        params: MobileLoginParams<'_>,
    ) -> Result<MobileTokenResponse, AppError> {
        // Validate credentials using AuthService
        let user_model =
            Self::validate_credentials(db, params.username, params.password, params.totp_code)
                .await?;

        if user_model.must_change_password {
            return Err(AppError::Forbidden(
                "MUST_CHANGE_PASSWORD: complete onboarding via the web UI before using mobile"
                    .to_string(),
            ));
        }

        Self::login_for_user(
            db,
            config,
            &user_model,
            params.installation_id,
            params.device_name,
            params.ip,
            params.user_agent,
        )
        .await
    }

    /// Issue tokens for an already-authenticated user (e.g. QR pairing).
    pub async fn login_for_user(
        db: &DatabaseConnection,
        config: &MobileConfig,
        user_model: &user::Model,
        installation_id: &str,
        device_name: &str,
        ip: &str,
        user_agent: &str,
    ) -> Result<MobileTokenResponse, AppError> {
        let now = Utc::now();

        let access_token = AuthService::generate_session_token();
        let refresh_token = Self::generate_refresh_token();
        let refresh_token_hash = Self::hash_refresh_token_async(&refresh_token).await?;

        let revocation_token = Self::generate_refresh_token();
        let mobile_session_id = Uuid::new_v4().to_string();
        let refresh_expires_at = now + chrono::Duration::seconds(config.refresh_ttl);
        let access_expires_at = now + chrono::Duration::seconds(config.access_ttl);

        // Create mobile_session row
        let new_mobile_session = mobile_session::ActiveModel {
            id: Set(mobile_session_id.clone()),
            user_id: Set(user_model.id.clone()),
            refresh_token_hash: Set(refresh_token_hash),
            revocation_token_hash: Set(Some(AuthService::hash_session_token(&revocation_token))),
            installation_id: Set(installation_id.to_string()),
            device_name: Set(device_name.to_string()),
            created_at: Set(now),
            expires_at: Set(refresh_expires_at),
            last_used_at: Set(now),
        };
        new_mobile_session.insert(db).await?;

        // Create session row (source = "mobile", linked to mobile_session).
        // Store only the hash; the plaintext access token is returned to the
        // client and validated by hashing on each request.
        let new_session = session::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_model.id.clone()),
            token: Set(AuthService::hash_session_token(&access_token)),
            ip: Set(ip.to_string()),
            user_agent: Set(user_agent.to_string()),
            expires_at: Set(access_expires_at),
            created_at: Set(now),
            source: Set("mobile".to_string()),
            mobile_session_id: Set(Some(mobile_session_id.clone())),
        };
        new_session.insert(db).await?;

        Ok(MobileTokenResponse {
            mobile_session_id,
            access_token,
            access_expires_in_secs: config.access_ttl,
            refresh_token,
            refresh_expires_in_secs: config.refresh_ttl,
            token_type: "Bearer".to_string(),
            revocation_token: Some(revocation_token),
            user: MobileUserResponse {
                id: user_model.id.clone(),
                username: user_model.username.clone(),
                role: user_model.role.clone(),
            },
        })
    }

    // ── Refresh ──────────────────────────────────────────────────────────

    /// Atomically accept a client-persisted deletion proof only when this exact
    /// refresh secret successfully rotates its original session.
    pub async fn refresh_with_revocation_proof(
        db: &DatabaseConnection,
        config: &MobileConfig,
        refresh_token: &str,
        installation_id: &str,
        ip: &str,
        user_agent: &str,
        revocation_proof: Option<&str>,
    ) -> Result<MobileTokenResponse, AppError> {
        if let Some(proof) = revocation_proof {
            Self::validate_revocation_proof(proof)?;
        }
        // Find all non-expired mobile sessions with the given installation_id
        let candidates = mobile_session::Entity::find()
            .filter(mobile_session::Column::InstallationId.eq(installation_id))
            .filter(mobile_session::Column::ExpiresAt.gt(Utc::now()))
            .all(db)
            .await?;

        let mut matched_session: Option<mobile_session::Model> = None;
        for candidate in candidates {
            if Self::verify_refresh_token_async(refresh_token, &candidate.refresh_token_hash)
                .await?
            {
                matched_session = Some(candidate);
                break;
            }
        }

        let old_session = matched_session.ok_or(AppError::Unauthorized)?;
        let access_token = AuthService::generate_session_token();
        let new_refresh_token = Self::generate_refresh_token();
        let new_refresh_hash = Self::hash_refresh_token_async(&new_refresh_token).await?;
        let now = Utc::now();
        let txn = db.begin().await?;

        // Consume the verified refresh secret with one conditional write. This
        // is the first statement in the transaction so SQLite serializes it
        // with refresh, logout and credential revocation before we read policy.
        // A stale verifier cannot recreate a deleted or already-rotated row.
        let rotated = mobile_session::Entity::update_many()
            .col_expr(
                mobile_session::Column::RefreshTokenHash,
                Expr::value(new_refresh_hash),
            )
            .col_expr(
                mobile_session::Column::ExpiresAt,
                Expr::value(now + chrono::Duration::seconds(config.refresh_ttl)),
            )
            .col_expr(mobile_session::Column::LastUsedAt, Expr::value(now))
            .filter(mobile_session::Column::Id.eq(&old_session.id))
            .filter(mobile_session::Column::UserId.eq(&old_session.user_id))
            .filter(mobile_session::Column::InstallationId.eq(installation_id))
            .filter(mobile_session::Column::RefreshTokenHash.eq(&old_session.refresh_token_hash))
            .filter(mobile_session::Column::ExpiresAt.gt(now))
            .exec(&txn)
            .await?;
        if rotated.rows_affected != 1 {
            return Err(AppError::Unauthorized);
        }

        let mut current_session = mobile_session::Entity::find_by_id(&old_session.id)
            .one(&txn)
            .await?
            .ok_or(AppError::Unauthorized)?;
        // Upgrade an existing login atomically on its first rotation. The
        // client retains the pre-rotation refresh secret only for revocation;
        // it still cannot refresh or authenticate after consumption.
        if current_session.revocation_token_hash.is_none() {
            let mut active: mobile_session::ActiveModel = current_session.into();
            active.revocation_token_hash =
                Set(Some(AuthService::hash_session_token(refresh_token)));
            current_session = active.update(&txn).await?;
        }
        let user_model = user::Entity::find_by_id(&current_session.user_id)
            .one(&txn)
            .await?
            .ok_or(AppError::Unauthorized)?;
        if user_model.must_change_password {
            return Err(AppError::Forbidden(
                "MUST_CHANGE_PASSWORD: complete onboarding via the web UI before using mobile"
                    .to_string(),
            ));
        }
        if let Some(changed_at) = user_model.password_changed_at
            && current_session.created_at < changed_at
        {
            return Err(AppError::Unauthorized);
        }

        if let Some(proof) = revocation_proof {
            let hash = AuthService::hash_session_token(proof);
            // This transaction already owns the SQLite writer lock. A proposal
            // can never transfer a stable or consumed proof from
            // another original session, including an expired session.
            let stable_owner = mobile_session::Entity::find()
                .filter(mobile_session::Column::RevocationTokenHash.eq(&hash))
                .filter(mobile_session::Column::Id.ne(&current_session.id))
                .one(&txn)
                .await?;
            let history_owner = mobile_session_revocation_proof::Entity::find()
                .filter(mobile_session_revocation_proof::Column::TokenHash.eq(&hash))
                .filter(
                    mobile_session_revocation_proof::Column::MobileSessionId
                        .ne(&current_session.id),
                )
                .one(&txn)
                .await?;
            if stable_owner.is_some() || history_owner.is_some() {
                return Err(AppError::Unauthorized);
            }
            let already_bound = mobile_session_revocation_proof::Entity::find()
                .filter(
                    mobile_session_revocation_proof::Column::MobileSessionId
                        .eq(&current_session.id),
                )
                .filter(mobile_session_revocation_proof::Column::TokenHash.eq(&hash))
                .one(&txn)
                .await?
                .is_some();
            if !already_bound {
                mobile_session_revocation_proof::ActiveModel {
                    id: Set(Uuid::new_v4().to_string()),
                    mobile_session_id: Set(current_session.id.clone()),
                    token_hash: Set(hash),
                }
                .insert(&txn)
                .await?;
            }
        }

        // An older client may discard the login proof or an earlier refresh
        // secret before upgrading. Retain each consumed secret's hash as a
        // deletion-only proof for this session, atomically with its rotation.
        // Neither ordinary authentication nor refresh consults this table.
        // The FK removes these proofs when the original session is deleted.
        mobile_session_revocation_proof::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            mobile_session_id: Set(current_session.id.clone()),
            token_hash: Set(AuthService::hash_session_token(refresh_token)),
        }
        .insert(&txn)
        .await?;

        // Keep the mobile session identity (and hence the registration FK),
        // but remove every old access credential before inserting its successor.
        session::Entity::delete_many()
            .filter(session::Column::MobileSessionId.eq(&current_session.id))
            .exec(&txn)
            .await?;
        session::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_model.id.clone()),
            token: Set(AuthService::hash_session_token(&access_token)),
            ip: Set(ip.to_string()),
            user_agent: Set(user_agent.to_string()),
            expires_at: Set(now + chrono::Duration::seconds(config.access_ttl)),
            created_at: Set(now),
            source: Set("mobile".to_string()),
            mobile_session_id: Set(Some(current_session.id.clone())),
        }
        .insert(&txn)
        .await?;
        txn.commit().await?;
        notify_auth_invalidated(AuthInvalidationEvent::UserId(user_model.id.clone()));

        Ok(MobileTokenResponse {
            mobile_session_id: current_session.id,
            access_token,
            access_expires_in_secs: config.access_ttl,
            refresh_token: new_refresh_token,
            refresh_expires_in_secs: config.refresh_ttl,
            token_type: "Bearer".to_string(),
            revocation_token: revocation_proof.map(str::to_owned),
            user: MobileUserResponse {
                id: user_model.id,
                username: user_model.username,
                role: user_model.role,
            },
        })
    }

    // ── Logout ───────────────────────────────────────────────────────────

    /// Delete a mobile session and all associated sessions and device tokens.
    /// This is called when the mobile client explicitly logs out.
    pub async fn logout(db: &DatabaseConnection, mobile_session_id: &str) -> Result<(), AppError> {
        Self::delete_mobile_session_cascade(db, mobile_session_id).await
    }

    /// Durable callers fence deletion and acknowledgement to the persisted
    /// original session ID. A mismatch must never fall back to another login.
    /// Returns `already_absent` only for a validated identity with no remaining
    /// authority/registration; that outcome never authenticates the caller.
    pub async fn revoke_with_credential_for_session(
        db: &DatabaseConnection,
        installation_id: &str,
        revocation_token: &str,
        expected_session_id: Option<&str>,
    ) -> Result<&'static str, AppError> {
        let expected_session_id = expected_session_id
            .map(|id| {
                Uuid::parse_str(id)
                    .map(|id| id.to_string())
                    .map_err(|_| AppError::Validation("Invalid expected_session_id".to_string()))
            })
            .transpose()?;
        let hash = AuthService::hash_session_token(revocation_token);
        let credential_matches = || {
            Condition::any()
                .add(mobile_session::Column::RevocationTokenHash.eq(&hash))
                .add(
                    mobile_session::Column::Id.in_subquery(
                        mobile_session_revocation_proof::Entity::find()
                            .select_only()
                            .column(mobile_session_revocation_proof::Column::MobileSessionId)
                            .filter(mobile_session_revocation_proof::Column::TokenHash.eq(&hash))
                            .into_query(),
                    ),
                )
        };
        let mut verified_current = None;
        let mut checked_legacy = false;
        loop {
            let txn = db.begin().await?;
            // A no-row write acquires SQLite's writer lock without touching a
            // replacement login. Every target/absence decision is made below
            // under this same lock, including after legacy Argon2 verification.
            txn.execute_unprepared("UPDATE mobile_sessions SET id = id WHERE 0")
                .await?;
            if let Some(expected) = expected_session_id.as_deref() {
                // Look up the identity alone. Wrong installation/proof cannot
                // disguise an existing target as absent or choose another row.
                let original = mobile_session::Entity::find_by_id(expected)
                    .one(&txn)
                    .await?;
                if let Some(original) = original {
                    if original.installation_id != installation_id {
                        return Err(AppError::Unauthorized);
                    }
                } else {
                    // Absence is an acknowledgement of no remaining authority,
                    // not proof of authentication. Never clean up orphan state
                    // without an existing, authenticated original session.
                    if Self::has_operational_mobile_state(&txn, expected).await? {
                        return Err(AppError::Unauthorized);
                    }
                    txn.commit().await?;
                    return Ok("already_absent");
                }
            }
            let mut target_query = mobile_session::Entity::find()
                .filter(mobile_session::Column::InstallationId.eq(installation_id))
                .filter(credential_matches());
            if let Some(expected) = expected_session_id.as_deref() {
                target_query = target_query.filter(mobile_session::Column::Id.eq(expected));
            }
            let mut target = target_query.one(&txn).await?;
            if target.is_none() && !revocation_token.starts_with("sb-revoke-v1.") {
                if !checked_legacy {
                    // Release the lock for legacy Argon2 work. Re-enter through
                    // the scoped absence and exact-row/hash checks before authorization;
                    // concurrent refresh/revoke cannot change the target identity.
                    txn.commit().await?;
                    let mut candidates_query = mobile_session::Entity::find()
                        .filter(mobile_session::Column::InstallationId.eq(installation_id));
                    if let Some(expected) = expected_session_id.as_deref() {
                        candidates_query =
                            candidates_query.filter(mobile_session::Column::Id.eq(expected));
                    }
                    let candidates = candidates_query.all(db).await?;
                    for candidate in candidates {
                        if Self::verify_refresh_token_async(
                            revocation_token,
                            &candidate.refresh_token_hash,
                        )
                        .await?
                        {
                            verified_current = Some(candidate);
                            break;
                        }
                    }
                    checked_legacy = true;
                    continue;
                }
                if let Some(verified) = verified_current.take() {
                    target = mobile_session::Entity::find_by_id(&verified.id)
                        .filter(mobile_session::Column::InstallationId.eq(installation_id))
                        .filter(
                            mobile_session::Column::RefreshTokenHash
                                .eq(verified.refresh_token_hash),
                        )
                        .one(&txn)
                        .await?;
                }
            }
            let target = target.ok_or(AppError::Unauthorized)?;
            if expected_session_id
                .as_deref()
                .is_some_and(|expected| expected != target.id)
            {
                return Err(AppError::Unauthorized);
            }
            device_token::Entity::delete_many()
                .filter(device_token::Column::MobileSessionId.eq(&target.id))
                .exec(&txn)
                .await?;
            session::Entity::delete_many()
                .filter(session::Column::MobileSessionId.eq(&target.id))
                .exec(&txn)
                .await?;
            let revoked = mobile_session::Entity::delete_by_id(&target.id)
                .exec(&txn)
                .await?;
            if revoked.rows_affected != 1 {
                return Err(AppError::Unauthorized);
            }
            txn.commit().await?;
            notify_auth_invalidated(AuthInvalidationEvent::UserId(target.user_id));
            return Ok("ok");
        }
    }

    /// Authentication/registration artifacts are fail-closed if damaged storage
    /// bypassed their FKs. Outbox/history is not authority: delivery eligibility
    /// independently requires the original live session and registration.
    pub(crate) async fn has_operational_mobile_state(
        txn: &DatabaseTransaction,
        mobile_session_id: &str,
    ) -> Result<bool, AppError> {
        Ok(session::Entity::find()
            .filter(session::Column::MobileSessionId.eq(mobile_session_id))
            .one(txn)
            .await?
            .is_some()
            || device_token::Entity::find()
                .filter(device_token::Column::MobileSessionId.eq(mobile_session_id))
                .one(txn)
                .await?
                .is_some()
            || mobile_push_registration::Entity::find()
                .filter(mobile_push_registration::Column::MobileSessionId.eq(mobile_session_id))
                .one(txn)
                .await?
                .is_some()
            || mobile_session_revocation_proof::Entity::find()
                .filter(
                    mobile_session_revocation_proof::Column::MobileSessionId.eq(mobile_session_id),
                )
                .one(txn)
                .await?
                .is_some())
    }

    // ── Device listing / revocation ──────────────────────────────────────

    /// List active (non-expired) mobile sessions for a user.
    pub async fn list_devices(
        db: &DatabaseConnection,
        user_id: &str,
    ) -> Result<Vec<MobileDeviceInfo>, AppError> {
        let sessions = mobile_session::Entity::find()
            .filter(mobile_session::Column::UserId.eq(user_id))
            .filter(mobile_session::Column::ExpiresAt.gt(Utc::now()))
            .order_by_desc(mobile_session::Column::LastUsedAt)
            .all(db)
            .await?;

        let devices = sessions
            .into_iter()
            .map(|s| MobileDeviceInfo {
                id: s.id,
                device_name: s.device_name,
                installation_id: s.installation_id,
                created_at: s.created_at,
                last_used_at: s.last_used_at,
            })
            .collect();

        Ok(devices)
    }

    /// Revoke a mobile session by ID. The caller must own the session (ownership check).
    pub async fn revoke_device(
        db: &DatabaseConnection,
        mobile_session_id: &str,
        user_id: &str,
    ) -> Result<(), AppError> {
        // Verify ownership
        let ms = mobile_session::Entity::find_by_id(mobile_session_id)
            .one(db)
            .await?
            .ok_or(AppError::NotFound("Mobile session not found".to_string()))?;

        if ms.user_id != user_id {
            return Err(AppError::Forbidden(
                "Cannot revoke another user's device".to_string(),
            ));
        }

        Self::delete_mobile_session_cascade(db, mobile_session_id).await
    }

    // ── Helpers ──────────────────────────────────────────────────────────

    /// Valid Argon2id PHC string matching `Argon2::default()` parameters
    /// (`m=19456, t=2, p=1`), used to equalize verification timing when a
    /// username does not exist.
    const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2VydmVyYmVlZHVtbXlzYWx0$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    /// Validate user credentials (username + password + optional TOTP).
    pub(crate) async fn validate_credentials(
        db: &DatabaseConnection,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
    ) -> Result<user::Model, AppError> {
        let user_model = user::Entity::find()
            .filter(user::Column::Username.eq(username))
            .one(db)
            .await?;

        let Some(user_model) = user_model else {
            let _ = AuthService::verify_password_async(password, Self::DUMMY_PASSWORD_HASH).await;
            return Err(AppError::Unauthorized);
        };

        let valid = AuthService::verify_password_async(password, &user_model.password_hash).await?;
        if !valid {
            return Err(AppError::Unauthorized);
        }

        // Check 2FA
        if let Some(ref secret) = user_model.totp_secret {
            match totp_code {
                Some(code) => {
                    if !AuthService::verify_totp(secret, code)? {
                        return Err(AppError::Unauthorized);
                    }
                }
                None => {
                    return Err(AppError::Validation("2fa_required".to_string()));
                }
            }
        }

        Ok(user_model)
    }

    async fn delete_mobile_session_cascade(
        db: &DatabaseConnection,
        mobile_session_id: &str,
    ) -> Result<(), AppError> {
        let txn = db.begin().await?;

        session::Entity::delete_many()
            .filter(session::Column::MobileSessionId.eq(mobile_session_id))
            .exec(&txn)
            .await?;

        device_token::Entity::delete_many()
            .filter(device_token::Column::MobileSessionId.eq(mobile_session_id))
            .exec(&txn)
            .await?;

        let user_id = mobile_session::Entity::find_by_id(mobile_session_id)
            .one(&txn)
            .await?
            .map(|ms| ms.user_id);

        mobile_session::Entity::delete_by_id(mobile_session_id)
            .exec(&txn)
            .await?;

        txn.commit().await?;

        if let Some(user_id) = user_id {
            notify_auth_invalidated(AuthInvalidationEvent::UserId(user_id));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_refresh_token_hash_roundtrip() {
        let token = MobileAuthService::generate_refresh_token();
        let hash = MobileAuthService::hash_refresh_token(&token).unwrap();
        assert!(MobileAuthService::verify_refresh_token(&token, &hash).unwrap());
        assert!(!MobileAuthService::verify_refresh_token("wrong_token", &hash).unwrap());
    }

    #[test]
    fn test_generate_refresh_token_format() {
        let token = MobileAuthService::generate_refresh_token();
        assert!(!token.is_empty(), "refresh token must not be empty");
        // 32 bytes base64url-encoded (no padding) => 43 characters
        assert_eq!(
            token.len(),
            43,
            "32-byte base64url-no-pad token should be 43 chars, got {}",
            token.len()
        );
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "token must only contain base64url characters"
        );
    }

    #[test]
    fn test_generate_refresh_token_uniqueness() {
        let t1 = MobileAuthService::generate_refresh_token();
        let t2 = MobileAuthService::generate_refresh_token();
        assert_ne!(t1, t2, "two generated tokens must be different");
    }

    #[test]
    fn test_hash_refresh_token_produces_argon2() {
        let token = MobileAuthService::generate_refresh_token();
        let hash = MobileAuthService::hash_refresh_token(&token).unwrap();
        assert!(
            hash.starts_with("$argon2"),
            "hash should be in argon2 PHC format, got: {hash}"
        );
    }

    #[test]
    fn test_verify_refresh_token_invalid_hash() {
        let result = MobileAuthService::verify_refresh_token("some_token", "not_a_valid_hash");
        assert!(
            result.is_err(),
            "verifying against an invalid hash format should return an error"
        );
    }

    // ── DB integration tests ──────────────────────────────────────────────────

    use crate::config::MobileConfig;
    use crate::service::auth::AuthService;
    use crate::test_utils::setup_test_db;

    fn default_mobile_config() -> MobileConfig {
        MobileConfig {
            access_ttl: 900,
            refresh_ttl: 2_592_000,
        }
    }

    #[tokio::test]
    async fn test_login_success() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        AuthService::create_user(&db, "alice", "pass123", "admin")
            .await
            .expect("create_user should succeed");

        let result = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "alice",
                password: "pass123",
                totp_code: None,
                installation_id: "inst-001",
                device_name: "Alice's iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        assert!(!result.access_token.is_empty());
        assert!(!result.refresh_token.is_empty());
        assert_eq!(result.token_type, "Bearer");
        assert_eq!(result.user.username, "alice");
        assert_eq!(result.user.role, "admin");
        assert_eq!(result.access_expires_in_secs, 900);
        assert_eq!(result.refresh_expires_in_secs, 2_592_000);
    }

    #[tokio::test]
    async fn test_login_wrong_password() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        AuthService::create_user(&db, "bob", "correct_pass", "member")
            .await
            .expect("create_user should succeed");

        let result = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "bob",
                password: "wrong_pass",
                totp_code: None,
                installation_id: "inst-002",
                device_name: "Bob's Android",
                ip: "127.0.0.1",
                user_agent: "ServerBee-Android/1.0",
            },
        )
        .await;

        assert!(result.is_err(), "wrong password should return an error");
    }

    #[tokio::test]
    async fn test_refresh_success() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        AuthService::create_user(&db, "carol", "pass456", "member")
            .await
            .expect("create_user should succeed");

        let first = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "carol",
                password: "pass456",
                totp_code: None,
                installation_id: "inst-003",
                device_name: "Carol's Phone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        let refreshed = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &first.refresh_token,
            "inst-003",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await
        .expect("refresh should succeed");

        // New tokens should differ from old ones
        assert_ne!(refreshed.access_token, first.access_token);
        assert_ne!(refreshed.refresh_token, first.refresh_token);
        assert_eq!(refreshed.user.username, "carol");
    }

    #[tokio::test]
    async fn test_refresh_succeeds_after_push_register() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        AuthService::create_user(&db, "dave", "pass789", "member")
            .await
            .expect("create_user should succeed");

        let first = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "dave",
                password: "pass789",
                totp_code: None,
                installation_id: "inst-push",
                device_name: "Dave's Phone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        // Look up the mobile_session created by login.
        let ms = mobile_session::Entity::find()
            .filter(mobile_session::Column::InstallationId.eq("inst-push"))
            .one(&db)
            .await
            .unwrap()
            .expect("mobile_session should exist after login");

        // Mimic push_register: a device_token now references this mobile_session.
        device_token::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(ms.user_id.clone()),
            mobile_session_id: Set(ms.id.clone()),
            installation_id: Set("inst-push".to_string()),
            token: Set("apns-token".to_string()),
            created_at: Set(Utc::now()),
            updated_at: Set(Utc::now()),
        }
        .insert(&db)
        .await
        .expect("seed device_token");

        // Refresh must not fail the foreign key on the dangling device_token.
        let refreshed = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &first.refresh_token,
            "inst-push",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await
        .expect("refresh should succeed even after push_register");
        assert_ne!(refreshed.access_token, first.access_token);

        // Refresh preserves the registration on the same installation session.
        let old_dt = device_token::Entity::find()
            .filter(device_token::Column::MobileSessionId.eq(&ms.id))
            .one(&db)
            .await
            .unwrap();
        assert!(
            old_dt.is_some(),
            "device_token for the rotated credentials must be preserved"
        );
    }

    #[tokio::test]
    async fn test_refresh_wrong_installation_id() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        AuthService::create_user(&db, "dave", "pass789", "member")
            .await
            .expect("create_user should succeed");

        let first = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "dave",
                password: "pass789",
                totp_code: None,
                installation_id: "inst-004",
                device_name: "Dave's Phone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-Android/1.0",
            },
        )
        .await
        .expect("login should succeed");

        let result = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &first.refresh_token,
            "wrong-installation-id",
            "127.0.0.1",
            "ServerBee-Android/1.0",
            None,
        )
        .await;

        assert!(
            result.is_err(),
            "refresh with wrong installation_id should fail"
        );
    }

    #[tokio::test]
    async fn test_list_devices() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "eve", "passABC", "admin")
            .await
            .expect("create_user should succeed");

        // Login from two devices
        MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "eve",
                password: "passABC",
                totp_code: None,
                installation_id: "inst-A",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("first login should succeed");

        MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "eve",
                password: "passABC",
                totp_code: None,
                installation_id: "inst-B",
                device_name: "Android",
                ip: "127.0.0.1",
                user_agent: "ServerBee-Android/1.0",
            },
        )
        .await
        .expect("second login should succeed");

        let devices = MobileAuthService::list_devices(&db, &user.id)
            .await
            .expect("list_devices should succeed");

        assert_eq!(devices.len(), 2);
    }

    #[tokio::test]
    async fn test_revoke_device() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "frank", "passXYZ", "admin")
            .await
            .expect("create_user should succeed");

        MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "frank",
                password: "passXYZ",
                totp_code: None,
                installation_id: "inst-F",
                device_name: "Frank's Phone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        let devices = MobileAuthService::list_devices(&db, &user.id)
            .await
            .expect("list_devices should succeed");
        assert_eq!(devices.len(), 1);

        MobileAuthService::revoke_device(&db, &devices[0].id, &user.id)
            .await
            .expect("revoke_device should succeed");

        let devices_after = MobileAuthService::list_devices(&db, &user.id)
            .await
            .expect("list_devices should succeed");
        assert_eq!(devices_after.len(), 0);
    }

    #[tokio::test]
    async fn test_revoke_device_wrong_user() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user_a = AuthService::create_user(&db, "userA", "passA", "admin")
            .await
            .expect("create userA should succeed");
        let user_b = AuthService::create_user(&db, "userB", "passB", "member")
            .await
            .expect("create userB should succeed");

        MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "userA",
                password: "passA",
                totp_code: None,
                installation_id: "inst-A",
                device_name: "Phone A",
                ip: "127.0.0.1",
                user_agent: "ServerBee/1.0",
            },
        )
        .await
        .expect("login should succeed");

        let devices = MobileAuthService::list_devices(&db, &user_a.id)
            .await
            .expect("list_devices should succeed");
        assert_eq!(devices.len(), 1);

        // userB tries to revoke userA's device
        let result = MobileAuthService::revoke_device(&db, &devices[0].id, &user_b.id).await;
        assert!(
            result.is_err(),
            "revoking another user's device should fail"
        );
    }

    #[tokio::test]
    async fn test_logout_cleans_up() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "grace", "passG", "member")
            .await
            .expect("create_user should succeed");

        MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "grace",
                password: "passG",
                totp_code: None,
                installation_id: "inst-G",
                device_name: "Grace's Phone",
                ip: "127.0.0.1",
                user_agent: "ServerBee/1.0",
            },
        )
        .await
        .expect("login should succeed");

        let devices = MobileAuthService::list_devices(&db, &user.id)
            .await
            .expect("list_devices should succeed");
        assert_eq!(devices.len(), 1);

        MobileAuthService::logout(&db, &devices[0].id)
            .await
            .expect("logout should succeed");

        let devices_after = MobileAuthService::list_devices(&db, &user.id)
            .await
            .expect("list_devices should succeed");
        assert_eq!(devices_after.len(), 0);

        // Associated session rows should also be gone
        let sessions = session::Entity::find()
            .filter(session::Column::UserId.eq(&user.id))
            .filter(session::Column::Source.eq("mobile"))
            .all(&db)
            .await
            .expect("query sessions");
        assert_eq!(sessions.len(), 0, "mobile sessions should be cleaned up");
    }

    #[tokio::test]
    async fn change_password_revokes_mobile_refresh_tokens() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "heidi", "old-password-123", "member")
            .await
            .expect("create_user should succeed");

        let tokens = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "heidi",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-H",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        // Web password change: the caller has no mobile session to preserve.
        AuthService::change_password(&db, &user.id, "old-password-123", "new-password-456", None)
            .await
            .expect("change_password should succeed");

        // The captured refresh token must no longer mint a fresh session.
        let result = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &tokens.refresh_token,
            "inst-H",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            matches!(result, Err(AppError::Unauthorized)),
            "refresh after password change must be rejected, got {result:?}"
        );

        let remaining = mobile_session::Entity::find()
            .filter(mobile_session::Column::UserId.eq(&user.id))
            .count(&db)
            .await
            .unwrap();
        assert_eq!(
            remaining, 0,
            "mobile sessions must be revoked on password change"
        );
    }

    #[tokio::test]
    async fn change_password_keeps_callers_own_mobile_session() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "ivan", "old-password-123", "member")
            .await
            .expect("create_user should succeed");

        let device_a = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "ivan",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-A",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("device A login should succeed");

        let device_b = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "ivan",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-B",
                device_name: "iPad",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("device B login should succeed");

        // Device A initiates the change, keeping its own access-token session.
        AuthService::change_password(
            &db,
            &user.id,
            "old-password-123",
            "new-password-456",
            Some(&device_a.access_token),
        )
        .await
        .expect("change_password should succeed");

        // Device A's own mobile session survives, so its refresh still works.
        let refreshed_a = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &device_a.refresh_token,
            "inst-A",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            refreshed_a.is_ok(),
            "caller's own mobile session must be preserved, got {refreshed_a:?}"
        );

        // Device B's mobile session is revoked.
        let refreshed_b = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &device_b.refresh_token,
            "inst-B",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            matches!(refreshed_b, Err(AppError::Unauthorized)),
            "other devices' mobile sessions must be revoked, got {refreshed_b:?}"
        );
    }

    #[tokio::test]
    async fn admin_password_reset_revokes_mobile_refresh_tokens() {
        use crate::service::user::{UpdateUserInput, UserService};

        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "judy", "old-password-123", "member")
            .await
            .expect("create_user should succeed");

        let tokens = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "judy",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-J",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        UserService::update_user(
            &db,
            &user.id,
            UpdateUserInput {
                role: None,
                password: Some("new-password-456".to_string()),
            },
        )
        .await
        .expect("update_user should succeed");

        let result = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &tokens.refresh_token,
            "inst-J",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            matches!(result, Err(AppError::Unauthorized)),
            "refresh after admin password reset must be rejected, got {result:?}"
        );

        let remaining = mobile_session::Entity::find()
            .filter(mobile_session::Column::UserId.eq(&user.id))
            .count(&db)
            .await
            .unwrap();
        assert_eq!(
            remaining, 0,
            "mobile sessions must be revoked on admin password reset"
        );
    }

    #[tokio::test]
    async fn change_password_deletes_device_tokens_in_fk_safe_order() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();

        let user = AuthService::create_user(&db, "peggy", "old-password-123", "member")
            .await
            .expect("create_user should succeed");

        let tokens = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "peggy",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-P",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        // Attach a device_token to the mobile session login created, as
        // push_register would. device_token.mobile_session_id is an FK with NO
        // ON DELETE cascade, so revocation MUST delete the device_token before
        // the mobile_session — otherwise the final delete fails the FK.
        let ms = mobile_session::Entity::find()
            .filter(mobile_session::Column::UserId.eq(&user.id))
            .one(&db)
            .await
            .unwrap()
            .expect("login should have created a mobile session");
        let now = Utc::now();
        device_token::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user.id.clone()),
            mobile_session_id: Set(ms.id.clone()),
            installation_id: Set("inst-P".to_string()),
            token: Set("apns-token-xyz".to_string()),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .expect("seeding a device_token should succeed");

        // If revoke deleted mobile_session before device_token, this would fail
        // with an FK violation. It must succeed and tear the token down too.
        AuthService::change_password(&db, &user.id, "old-password-123", "new-password-456", None)
            .await
            .expect("change_password must succeed and revoke device tokens first");

        let remaining_tokens = device_token::Entity::find()
            .filter(device_token::Column::UserId.eq(&user.id))
            .count(&db)
            .await
            .unwrap();
        assert_eq!(
            remaining_tokens, 0,
            "device tokens must be revoked alongside the mobile session"
        );

        let result = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &tokens.refresh_token,
            "inst-P",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            matches!(result, Err(AppError::Unauthorized)),
            "refresh after password change must be rejected, got {result:?}"
        );
    }

    #[tokio::test]
    async fn refresh_rejected_when_session_predates_password_change() {
        let (db, _tmp) = setup_test_db().await;
        let config = default_mobile_config();
        let user = AuthService::create_user(&db, "trent", "old-password-123", "member")
            .await
            .expect("create_user should succeed");
        let tokens = MobileAuthService::login(
            &db,
            &config,
            MobileLoginParams {
                username: "trent",
                password: "old-password-123",
                totp_code: None,
                installation_id: "inst-T",
                device_name: "iPhone",
                ip: "127.0.0.1",
                user_agent: "ServerBee-iOS/1.0",
            },
        )
        .await
        .expect("login should succeed");

        // Simulate a revocation race: the mobile_session SURVIVES, but the
        // user's password was changed AFTER it was issued. Token versioning must
        // reject the refresh regardless of the row still existing — this is the
        // guard that stops a stolen refresh token from being rotated back to
        // life if it dodges the (best-effort) row deletion.
        let ms = mobile_session::Entity::find()
            .filter(mobile_session::Column::UserId.eq(&user.id))
            .one(&db)
            .await
            .unwrap()
            .expect("login should have created a mobile session");
        let mut au: user::ActiveModel = user.clone().into();
        au.password_changed_at = Set(Some(ms.created_at + chrono::Duration::seconds(1)));
        au.update(&db).await.unwrap();

        let result = MobileAuthService::refresh_with_revocation_proof(
            &db,
            &config,
            &tokens.refresh_token,
            "inst-T",
            "127.0.0.1",
            "ServerBee-iOS/1.0",
            None,
        )
        .await;
        assert!(
            matches!(result, Err(AppError::Unauthorized)),
            "a refresh token issued before the last password change must be rejected, got {result:?}"
        );
    }

    #[test]
    fn dummy_password_hash_is_valid_and_matches_default_argon2_params() {
        let dummy = PasswordHash::new(MobileAuthService::DUMMY_PASSWORD_HASH)
            .expect("DUMMY_PASSWORD_HASH must be a valid PHC string");
        let real_hash = AuthService::hash_password("probe-password").unwrap();
        let real = PasswordHash::new(&real_hash).unwrap();

        assert_eq!(dummy.algorithm, real.algorithm);
        assert_eq!(dummy.version, real.version);
        assert_eq!(dummy.params, real.params);

        // Must execute Argon2 verification cleanly and return Ok(false).
        assert!(
            !AuthService::verify_password("any-password", MobileAuthService::DUMMY_PASSWORD_HASH)
                .expect("dummy verification must not fail to parse")
        );
    }

    #[tokio::test]
    async fn validate_credentials_unknown_user_performs_argon2_work_and_returns_unauthorized() {
        let (db, _tmp) = setup_test_db().await;

        let start = std::time::Instant::now();
        let err = MobileAuthService::validate_credentials(&db, "nonexistent-user", "secret", None)
            .await
            .expect_err("unknown username must fail with Unauthorized");
        let elapsed = start.elapsed();

        assert!(matches!(err, AppError::Unauthorized));
        // Argon2id (m=19456, t=2, p=1) always takes multiple milliseconds, whereas
        // an immediate SQLite miss without dummy hashing returns in <1ms.
        assert!(
            elapsed >= std::time::Duration::from_millis(5),
            "expected Argon2 work on unknown username, but completed in {elapsed:?}"
        );
    }
}
