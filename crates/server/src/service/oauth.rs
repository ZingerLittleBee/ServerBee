use std::time::Duration;

use chrono::Utc;
use oauth2::basic::BasicClient;
use oauth2::{AuthUrl, ClientId, ClientSecret, EndpointNotSet, EndpointSet, RedirectUrl, TokenUrl};
use sea_orm::*;
use uuid::Uuid;

use crate::config::OAuthConfig;
use crate::entity::{oauth_account, user};
use crate::error::AppError;
use crate::service::auth::AuthService;

/// Supported OAuth provider names.
pub const PROVIDER_GITHUB: &str = "github";
pub const PROVIDER_GOOGLE: &str = "google";
pub const PROVIDER_OIDC: &str = "oidc";

pub type OAuthClient =
    BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

/// User info fetched from the OAuth provider.
pub struct OAuthUserInfo {
    pub provider_user_id: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
}

pub struct OAuthService;

impl OAuthService {
    /// Build an oauth2 BasicClient for the given provider.
    pub fn build_client(provider: &str, config: &OAuthConfig) -> Result<OAuthClient, AppError> {
        let base_url = config.base_url.trim_end_matches('/');
        let redirect_url = format!("{base_url}/api/auth/oauth/{provider}/callback");

        match provider {
            PROVIDER_GITHUB => {
                let p = config.github.as_ref().ok_or_else(|| {
                    AppError::BadRequest("GitHub OAuth not configured".to_string())
                })?;
                build_basic_client_raw(
                    &p.client_id,
                    &p.client_secret,
                    "https://github.com/login/oauth/authorize",
                    "https://github.com/login/oauth/access_token",
                    &redirect_url,
                )
            }
            PROVIDER_GOOGLE => {
                let p = config.google.as_ref().ok_or_else(|| {
                    AppError::BadRequest("Google OAuth not configured".to_string())
                })?;
                build_basic_client_raw(
                    &p.client_id,
                    &p.client_secret,
                    "https://accounts.google.com/o/oauth2/v2/auth",
                    "https://oauth2.googleapis.com/token",
                    &redirect_url,
                )
            }
            PROVIDER_OIDC => {
                let p = config
                    .oidc
                    .as_ref()
                    .ok_or_else(|| AppError::BadRequest("OIDC OAuth not configured".to_string()))?;
                let auth_url = format!("{}/authorize", p.issuer_url.trim_end_matches('/'));
                let token_url = format!("{}/oauth/token", p.issuer_url.trim_end_matches('/'));
                build_basic_client_raw(
                    &p.client_id,
                    &p.client_secret,
                    &auth_url,
                    &token_url,
                    &redirect_url,
                )
            }
            _ => Err(AppError::BadRequest(format!(
                "Unknown OAuth provider: {provider}"
            ))),
        }
    }

    /// Check if a provider is configured.
    pub fn is_configured(provider: &str, config: &OAuthConfig) -> bool {
        match provider {
            PROVIDER_GITHUB => config.github.is_some(),
            PROVIDER_GOOGLE => config.google.is_some(),
            PROVIDER_OIDC => config.oidc.is_some(),
            _ => false,
        }
    }

    /// Fetch user info from the provider using the access token.
    pub async fn fetch_user_info(
        provider: &str,
        access_token: &str,
    ) -> Result<OAuthUserInfo, AppError> {
        let client = reqwest::Client::new();

        match provider {
            PROVIDER_GITHUB => {
                let resp: serde_json::Value = client
                    .get("https://api.github.com/user")
                    .header("Authorization", format!("Bearer {access_token}"))
                    .header("User-Agent", "ServerBee")
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("GitHub API error: {e}")))?
                    .error_for_status()
                    .map_err(|e| AppError::Internal(format!("GitHub API error: {e}")))?
                    .json()
                    .await
                    .map_err(|e| AppError::Internal(format!("GitHub API parse error: {e}")))?;

                parse_github_user_info(&resp)
            }
            PROVIDER_GOOGLE => {
                let resp: serde_json::Value = client
                    .get("https://www.googleapis.com/oauth2/v3/userinfo")
                    .header("Authorization", format!("Bearer {access_token}"))
                    .send()
                    .await
                    .map_err(|e| AppError::Internal(format!("Google API error: {e}")))?
                    .error_for_status()
                    .map_err(|e| AppError::Internal(format!("Google API error: {e}")))?
                    .json()
                    .await
                    .map_err(|e| AppError::Internal(format!("Google API parse error: {e}")))?;

                parse_google_user_info(&resp)
            }
            PROVIDER_OIDC => {
                // Generic: use Bearer token on a userinfo endpoint
                // The caller should configure the OIDC userinfo endpoint
                // For now, we try the standard endpoint pattern
                Err(AppError::Internal(
                    "Generic OIDC userinfo not yet implemented".to_string(),
                ))
            }
            _ => Err(AppError::BadRequest(format!(
                "Unknown provider: {provider}"
            ))),
        }
    }

    /// Find or create a user for the given OAuth identity.
    /// If an oauth_account with this provider+provider_user_id exists, return the linked user.
    /// Otherwise, create a new user (with a random password) and link the OAuth account.
    /// If `allow_registration` is false, only existing linked accounts are allowed.
    pub async fn find_or_create_user(
        db: &DatabaseConnection,
        provider: &str,
        info: &OAuthUserInfo,
        allow_registration: bool,
    ) -> Result<user::Model, AppError> {
        // Fast path: check if OAuth account already exists
        if let Some(user) = find_linked_user(db, provider, &info.provider_user_id).await? {
            return Ok(user);
        }

        // Reject new registrations if not allowed
        if !allow_registration {
            return Err(AppError::BadRequest(
                "OAuth registration is disabled. Ask an admin to link your account.".to_string(),
            ));
        }

        // Hash the generated password outside the transaction so we never hold
        // a database write lock across Argon2 work.
        let random_password = AuthService::generate_session_token();
        let password_hash = AuthService::hash_password_async(&random_password).await?;

        let mut attempt = 0usize;
        loop {
            let txn = db.begin().await?;

            // Re-check inside the transaction in case a concurrent login already
            // linked this provider identity while we were hashing the password
            // or retrying after a race.
            if let Some(user) = find_linked_user(&txn, provider, &info.provider_user_id).await? {
                let _ = txn.rollback().await;
                return Ok(user);
            }

            let username = generate_oauth_username(&txn, provider, info).await?;
            let now = Utc::now();
            let new_user = user::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                username: Set(username),
                password_hash: Set(password_hash.clone()),
                role: Set("member".to_string()),
                totp_secret: Set(None),
                must_change_password: Set(false),
                password_changed_at: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
            };
            let user = match new_user.insert(&txn).await {
                Ok(user) => user,
                Err(err) => {
                    let retryable = is_unique_constraint_err(&err) || is_transient_lock_err(&err);
                    let _ = txn.rollback().await;
                    if retryable {
                        if let Some(existing_user) =
                            find_linked_user(db, provider, &info.provider_user_id).await?
                        {
                            return Ok(existing_user);
                        }
                        if attempt + 1 < MAX_OAUTH_USER_CREATE_ATTEMPTS {
                            attempt += 1;
                            tokio::time::sleep(Duration::from_millis(10 * (attempt as u64).min(5)))
                                .await;
                            continue;
                        }
                    }
                    return Err(err.into());
                }
            };

            // Link OAuth account atomically in the same transaction so a failure
            // rolls back the newly inserted user instead of leaving an orphan row.
            let account = oauth_account::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                user_id: Set(user.id.clone()),
                provider: Set(provider.to_string()),
                provider_user_id: Set(info.provider_user_id.clone()),
                email: Set(info.email.clone()),
                display_name: Set(info.display_name.clone()),
                created_at: Set(now),
            };
            if let Err(err) = account.insert(&txn).await {
                let is_unique = is_unique_constraint_err(&err);
                let is_lock = is_transient_lock_err(&err);
                let _ = txn.rollback().await;
                if (is_unique || is_lock)
                    && let Some(existing_user) =
                        find_linked_user(db, provider, &info.provider_user_id).await?
                {
                    return Ok(existing_user);
                }
                if is_lock && attempt + 1 < MAX_OAUTH_USER_CREATE_ATTEMPTS {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(10 * (attempt as u64).min(5))).await;
                    continue;
                }
                return Err(err.into());
            }

            if let Err(err) = txn.commit().await {
                if is_transient_lock_err(&err) {
                    if let Some(existing_user) =
                        find_linked_user(db, provider, &info.provider_user_id).await?
                    {
                        return Ok(existing_user);
                    }
                    if attempt + 1 < MAX_OAUTH_USER_CREATE_ATTEMPTS {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(10 * (attempt as u64).min(5)))
                            .await;
                        continue;
                    }
                }
                return Err(err.into());
            }

            return Ok(user);
        }
    }

    /// List OAuth accounts for a user.
    pub async fn list_accounts(
        db: &DatabaseConnection,
        user_id: &str,
    ) -> Result<Vec<oauth_account::Model>, AppError> {
        Ok(oauth_account::Entity::find()
            .filter(oauth_account::Column::UserId.eq(user_id))
            .all(db)
            .await?)
    }

    /// Unlink an OAuth account.
    pub async fn unlink_account(
        db: &DatabaseConnection,
        id: &str,
        user_id: &str,
    ) -> Result<(), AppError> {
        let result = oauth_account::Entity::delete_many()
            .filter(oauth_account::Column::Id.eq(id))
            .filter(oauth_account::Column::UserId.eq(user_id))
            .exec(db)
            .await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound("OAuth account not found".to_string()));
        }
        Ok(())
    }
}

const MAX_OAUTH_USER_CREATE_ATTEMPTS: usize = 10;

fn is_unique_constraint_err(err: &DbErr) -> bool {
    matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(_)))
}

fn is_transient_lock_err(err: &DbErr) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("sqlite_busy")
        || lower.contains("sqlite_locked")
}

async fn find_linked_user<C: ConnectionTrait>(
    db: &C,
    provider: &str,
    provider_user_id: &str,
) -> Result<Option<user::Model>, AppError> {
    let existing = oauth_account::Entity::find()
        .filter(oauth_account::Column::Provider.eq(provider))
        .filter(oauth_account::Column::ProviderUserId.eq(provider_user_id))
        .one(db)
        .await?;

    let Some(account) = existing else {
        return Ok(None);
    };

    let user = user::Entity::find_by_id(&account.user_id)
        .one(db)
        .await?
        .ok_or_else(|| AppError::Internal("OAuth-linked user not found".to_string()))?;
    Ok(Some(user))
}

fn parse_github_user_info(resp: &serde_json::Value) -> Result<OAuthUserInfo, AppError> {
    let provider_user_id = resp["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Internal("GitHub userinfo missing valid id".to_string()))?
        .to_string();

    Ok(OAuthUserInfo {
        provider_user_id,
        email: resp["email"].as_str().map(str::to_string),
        display_name: resp["login"]
            .as_str()
            .or(resp["name"].as_str())
            .map(str::to_string),
    })
}

fn parse_google_user_info(resp: &serde_json::Value) -> Result<OAuthUserInfo, AppError> {
    let provider_user_id = resp["sub"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| AppError::Internal("Google userinfo missing valid sub".to_string()))?
        .to_string();

    Ok(OAuthUserInfo {
        provider_user_id,
        email: resp["email"].as_str().map(str::to_string),
        display_name: resp["name"].as_str().map(str::to_string),
    })
}

fn build_basic_client_raw(
    client_id: &str,
    client_secret: &str,
    auth_url: &str,
    token_url: &str,
    redirect_url: &str,
) -> Result<OAuthClient, AppError> {
    Ok(BasicClient::new(ClientId::new(client_id.to_string()))
        .set_client_secret(ClientSecret::new(client_secret.to_string()))
        .set_auth_uri(
            AuthUrl::new(auth_url.to_string())
                .map_err(|e| AppError::Internal(format!("Invalid auth URL: {e}")))?,
        )
        .set_token_uri(
            TokenUrl::new(token_url.to_string())
                .map_err(|e| AppError::Internal(format!("Invalid token URL: {e}")))?,
        )
        .set_redirect_uri(
            RedirectUrl::new(redirect_url.to_string())
                .map_err(|e| AppError::Internal(format!("Invalid redirect URL: {e}")))?,
        ))
}

/// Generate a unique username for an OAuth user.
async fn generate_oauth_username<C: ConnectionTrait>(
    db: &C,
    provider: &str,
    info: &OAuthUserInfo,
) -> Result<String, AppError> {
    // Try display_name first, then email prefix, then fallback "user"
    let base = info
        .display_name
        .as_deref()
        .or(info
            .email
            .as_deref()
            .map(|e| e.split('@').next().unwrap_or("user")))
        .unwrap_or("user");

    let candidate = format!("{provider}_{base}");

    // Check if exists, propagating DB errors instead of silently ignoring them
    let exists = user::Entity::find()
        .filter(user::Column::Username.eq(&candidate))
        .one(db)
        .await?;

    if exists.is_none() {
        return Ok(candidate);
    }

    // Append random suffix and verify uniqueness
    for _ in 0..8 {
        let suffixed = format!("{candidate}_{}", &Uuid::new_v4().to_string()[..6]);
        let taken = user::Entity::find()
            .filter(user::Column::Username.eq(&suffixed))
            .one(db)
            .await?;
        if taken.is_none() {
            return Ok(suffixed);
        }
    }

    Ok(format!("{candidate}_{}", Uuid::new_v4().simple()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{OAuthProviderConfig, OIDCProviderConfig};
    use crate::test_utils::setup_test_db;
    use oauth2::CsrfToken;

    // Build an OAuthConfig with the requested providers enabled.
    fn config_with(github: bool, google: bool, oidc: Option<&str>, base_url: &str) -> OAuthConfig {
        OAuthConfig {
            github: github.then(|| OAuthProviderConfig {
                client_id: "gh-client".to_string(),
                client_secret: "gh-secret".to_string(),
            }),
            google: google.then(|| OAuthProviderConfig {
                client_id: "goog-client".to_string(),
                client_secret: "goog-secret".to_string(),
            }),
            oidc: oidc.map(|issuer| OIDCProviderConfig {
                issuer_url: issuer.to_string(),
                client_id: "oidc-client".to_string(),
                client_secret: "oidc-secret".to_string(),
                scopes: vec!["openid".to_string()],
            }),
            base_url: base_url.to_string(),
            allow_registration: false,
        }
    }

    fn user_info(id: &str, email: Option<&str>, name: Option<&str>) -> OAuthUserInfo {
        OAuthUserInfo {
            provider_user_id: id.to_string(),
            email: email.map(|s| s.to_string()),
            display_name: name.map(|s| s.to_string()),
        }
    }

    #[test]
    fn github_userinfo_requires_positive_id() {
        assert!(parse_github_user_info(&serde_json::json!({ "login": "alice" })).is_err());
        assert!(parse_github_user_info(&serde_json::json!({ "id": 0, "login": "alice" })).is_err());
        let info = parse_github_user_info(&serde_json::json!({ "id": 42, "login": "alice" }))
            .expect("valid GitHub userinfo");
        assert_eq!(info.provider_user_id, "42");
    }

    // build_client(github): produces a client whose authorize URL and redirect URL
    // are derived from GitHub's endpoints and the configured base_url.
    #[test]
    fn build_client_github_authorize_and_redirect_urls() {
        let cfg = config_with(true, false, None, "https://example.com");
        let client = OAuthService::build_client(PROVIDER_GITHUB, &cfg).expect("github client");

        // Redirect URL is built from base_url + provider callback path.
        assert_eq!(
            client
                .redirect_uri()
                .expect("redirect url set")
                .url()
                .as_str(),
            "https://example.com/api/auth/oauth/github/callback"
        );

        // Authorize URL points at GitHub and carries the configured client_id + a CSRF state.
        let (auth_url, csrf) = client
            .authorize_url(|| CsrfToken::new("fixed-state".to_string()))
            .url();
        assert_eq!(auth_url.scheme(), "https");
        assert_eq!(auth_url.host_str(), Some("github.com"));
        assert_eq!(auth_url.path(), "/login/oauth/authorize");
        let q: std::collections::HashMap<_, _> = auth_url.query_pairs().into_owned().collect();
        assert_eq!(q.get("client_id").map(String::as_str), Some("gh-client"));
        assert_eq!(q.get("state").map(String::as_str), Some("fixed-state"));
        assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(csrf.secret(), "fixed-state");
    }

    // build_client trims a trailing slash on base_url before composing the callback URL.
    #[test]
    fn build_client_trims_trailing_slash_in_base_url() {
        let cfg = config_with(true, false, None, "https://example.com/");
        let client = OAuthService::build_client(PROVIDER_GITHUB, &cfg).expect("github client");
        assert_eq!(
            client
                .redirect_uri()
                .expect("redirect url set")
                .url()
                .as_str(),
            "https://example.com/api/auth/oauth/github/callback"
        );
    }

    // build_client(google): points the authorize URL at Google's accounts endpoint.
    #[test]
    fn build_client_google_uses_google_endpoints() {
        let cfg = config_with(false, true, None, "https://srv.test");
        let client = OAuthService::build_client(PROVIDER_GOOGLE, &cfg).expect("google client");
        let (auth_url, _) = client
            .authorize_url(|| CsrfToken::new("s".to_string()))
            .url();
        assert_eq!(auth_url.host_str(), Some("accounts.google.com"));
        assert_eq!(auth_url.path(), "/o/oauth2/v2/auth");
        assert_eq!(
            client
                .redirect_uri()
                .expect("redirect url set")
                .url()
                .as_str(),
            "https://srv.test/api/auth/oauth/google/callback"
        );
    }

    // build_client(oidc): derives authorize/token URLs from the issuer_url (trailing slash trimmed).
    #[test]
    fn build_client_oidc_derives_urls_from_issuer() {
        let cfg = config_with(false, false, Some("https://idp.test/"), "https://srv.test");
        let client = OAuthService::build_client(PROVIDER_OIDC, &cfg).expect("oidc client");
        let (auth_url, _) = client
            .authorize_url(|| CsrfToken::new("s".to_string()))
            .url();
        assert_eq!(auth_url.host_str(), Some("idp.test"));
        assert_eq!(auth_url.path(), "/authorize");
        let q: std::collections::HashMap<_, _> = auth_url.query_pairs().into_owned().collect();
        assert_eq!(q.get("client_id").map(String::as_str), Some("oidc-client"));
    }

    // build_client errors when google is requested but not configured.
    #[test]
    fn build_client_google_not_configured() {
        let cfg = config_with(false, false, None, "https://srv.test");
        let err = OAuthService::build_client(PROVIDER_GOOGLE, &cfg)
            .expect_err("should error when google unconfigured");
        match err {
            AppError::BadRequest(msg) => assert!(msg.contains("Google OAuth not configured")),
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // build_client errors when oidc is requested but not configured.
    #[test]
    fn build_client_oidc_not_configured() {
        let cfg = config_with(false, false, None, "https://srv.test");
        let err = OAuthService::build_client(PROVIDER_OIDC, &cfg)
            .expect_err("should error when oidc unconfigured");
        match err {
            AppError::BadRequest(msg) => assert!(msg.contains("OIDC OAuth not configured")),
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // build_client rejects an unknown provider name with a descriptive BadRequest.
    #[test]
    fn build_client_unknown_provider() {
        let cfg = config_with(true, true, Some("https://idp.test"), "https://srv.test");
        let err = OAuthService::build_client("facebook", &cfg)
            .expect_err("should error on unknown provider");
        match err {
            AppError::BadRequest(msg) => {
                assert!(msg.contains("Unknown OAuth provider: facebook"))
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // build_client surfaces an Internal error when the OIDC issuer yields an invalid auth URL.
    #[test]
    fn build_client_oidc_invalid_issuer_url() {
        let cfg = config_with(false, false, Some("not a url"), "https://srv.test");
        let err = OAuthService::build_client(PROVIDER_OIDC, &cfg)
            .expect_err("should error on invalid issuer URL");
        match err {
            AppError::Internal(msg) => assert!(msg.contains("Invalid auth URL")),
            other => panic!("expected Internal, got {other:?}"),
        }
    }

    // is_configured returns false for every provider when none is configured.
    #[test]
    fn is_configured_none_when_empty() {
        let cfg = OAuthConfig::default();
        assert!(!OAuthService::is_configured(PROVIDER_GITHUB, &cfg));
        assert!(!OAuthService::is_configured(PROVIDER_GOOGLE, &cfg));
        assert!(!OAuthService::is_configured(PROVIDER_OIDC, &cfg));
    }

    // fetch_user_info rejects an unknown provider with BadRequest, no network call.
    #[tokio::test]
    async fn fetch_user_info_unknown_provider() {
        let err = OAuthService::fetch_user_info("linkedin", "tok")
            .await
            .err()
            .expect("unknown provider should error");
        match err {
            AppError::BadRequest(msg) => assert!(msg.contains("Unknown provider: linkedin")),
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // find_or_create_user returns the already-linked user when an oauth_account exists.
    #[tokio::test]
    async fn find_or_create_user_returns_existing_linked_user() {
        let (db, _tmp) = setup_test_db().await;
        let existing = AuthService::create_user(&db, "alice", "password123", "member")
            .await
            .unwrap();
        // Pre-link an oauth account for github / external id 42.
        oauth_account::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(existing.id.clone()),
            provider: Set(PROVIDER_GITHUB.to_string()),
            provider_user_id: Set("42".to_string()),
            email: Set(None),
            display_name: Set(None),
            created_at: Set(Utc::now()),
        }
        .insert(&db)
        .await
        .unwrap();

        let info = user_info("42", Some("a@x.com"), Some("Alice"));
        // allow_registration=false but the account is already linked, so it succeeds.
        let user = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, false)
            .await
            .expect("linked user found");
        assert_eq!(user.id, existing.id);
        assert_eq!(user.username, "alice");
        // No new user was created.
        assert_eq!(user::Entity::find().count(&db).await.unwrap(), 1);
    }

    // find_or_create_user surfaces an Internal error when a linked account points at a missing user.
    #[tokio::test]
    async fn find_or_create_user_orphan_account_errors() {
        use sea_orm::ConnectionTrait;
        let (db, _tmp) = setup_test_db().await;
        // The FK on oauth_accounts.user_id is ON DELETE CASCADE, so a real
        // orphan cannot arise through normal operations — the branch under test
        // is defensive. Manufacture it: create a real linked account, then drop
        // the parent user with FK enforcement temporarily off so the cascade
        // does not also remove the account.
        let ghost = AuthService::create_user(&db, "ghost", "password123", "member")
            .await
            .unwrap();
        oauth_account::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(ghost.id.clone()),
            provider: Set(PROVIDER_GITHUB.to_string()),
            provider_user_id: Set("99".to_string()),
            email: Set(None),
            display_name: Set(None),
            created_at: Set(Utc::now()),
        }
        .insert(&db)
        .await
        .unwrap();
        db.execute_unprepared(&format!(
            "PRAGMA foreign_keys=OFF; DELETE FROM users WHERE id='{}'; PRAGMA foreign_keys=ON;",
            ghost.id
        ))
        .await
        .unwrap();

        let info = user_info("99", None, None);
        let err = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true)
            .await
            .expect_err("orphan account should error");
        match err {
            AppError::Internal(msg) => assert!(msg.contains("OAuth-linked user not found")),
            other => panic!("expected Internal, got {other:?}"),
        }
    }

    // find_or_create_user rejects an unlinked identity when registration is disabled.
    #[tokio::test]
    async fn find_or_create_user_registration_disabled() {
        let (db, _tmp) = setup_test_db().await;
        let info = user_info("123", Some("new@x.com"), Some("New"));
        let err = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, false)
            .await
            .expect_err("registration disabled should error");
        match err {
            AppError::BadRequest(msg) => assert!(msg.contains("OAuth registration is disabled")),
            other => panic!("expected BadRequest, got {other:?}"),
        }
        // No user or account was created.
        assert_eq!(user::Entity::find().count(&db).await.unwrap(), 0);
        assert_eq!(oauth_account::Entity::find().count(&db).await.unwrap(), 0);
    }

    // generate_oauth_username (via find_or_create_user) falls back to the email prefix
    // when display_name is absent.
    #[tokio::test]
    async fn new_user_username_uses_email_prefix_when_no_display_name() {
        let (db, _tmp) = setup_test_db().await;
        let info = user_info("777", Some("john.doe@example.com"), None);
        let user = OAuthService::find_or_create_user(&db, PROVIDER_GOOGLE, &info, true)
            .await
            .expect("new user created");
        assert_eq!(user.username, "google_john.doe");
    }

    // generate_oauth_username falls back to "user" when neither display_name nor email exist.
    #[tokio::test]
    async fn new_user_username_falls_back_to_user() {
        let (db, _tmp) = setup_test_db().await;
        let info = user_info("888", None, None);
        let user = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true)
            .await
            .expect("new user created");
        assert_eq!(user.username, "github_user");
    }

    // generate_oauth_username appends a random suffix when the base username collides.
    #[tokio::test]
    async fn new_user_username_appends_suffix_on_collision() {
        let (db, _tmp) = setup_test_db().await;
        // Pre-create a user occupying the would-be candidate username.
        AuthService::create_user(&db, "github_Dup", "password123", "member")
            .await
            .unwrap();

        let info = user_info("999", None, Some("Dup"));
        let user = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true)
            .await
            .expect("new user created");
        // Candidate "github_Dup" collides, so a 6-char hex suffix is appended.
        assert!(user.username.starts_with("github_Dup_"));
        assert_eq!(user.username.len(), "github_Dup_".len() + 6);
        assert_ne!(user.username, "github_Dup");
    }

    async fn seed_oauth_account(
        db: &DatabaseConnection,
        user_id: &str,
        provider: &str,
        provider_user_id: &str,
    ) -> oauth_account::Model {
        oauth_account::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_id.to_string()),
            provider: Set(provider.to_string()),
            provider_user_id: Set(provider_user_id.to_string()),
            email: Set(None),
            display_name: Set(None),
            created_at: Set(Utc::now()),
        }
        .insert(db)
        .await
        .unwrap()
    }

    // list_accounts returns an empty vec for a user with no linked accounts.
    #[tokio::test]
    async fn list_accounts_empty() {
        let (db, _tmp) = setup_test_db().await;
        let u = AuthService::create_user(&db, "dan", "password123", "member")
            .await
            .unwrap();
        let accounts = OAuthService::list_accounts(&db, &u.id).await.unwrap();
        assert!(accounts.is_empty());
    }

    // list_accounts returns only the requesting user's linked accounts.
    #[tokio::test]
    async fn list_accounts_returns_only_users_accounts() {
        let (db, _tmp) = setup_test_db().await;
        let u = AuthService::create_user(&db, "erin", "password123", "member")
            .await
            .unwrap();
        let other = AuthService::create_user(&db, "frank", "password123", "member")
            .await
            .unwrap();
        seed_oauth_account(&db, &u.id, PROVIDER_GITHUB, "a").await;
        seed_oauth_account(&db, &u.id, PROVIDER_GOOGLE, "b").await;
        // Account belonging to another user must not appear.
        seed_oauth_account(&db, &other.id, PROVIDER_OIDC, "c").await;

        let accounts = OAuthService::list_accounts(&db, &u.id).await.unwrap();
        assert_eq!(accounts.len(), 2);
        assert!(accounts.iter().all(|a| a.user_id == u.id));
    }

    // unlink_account deletes the matching account and reports success.
    #[tokio::test]
    async fn unlink_account_success() {
        let (db, _tmp) = setup_test_db().await;
        let u = AuthService::create_user(&db, "gwen", "password123", "member")
            .await
            .unwrap();
        let acc = seed_oauth_account(&db, &u.id, PROVIDER_GITHUB, "x").await;

        OAuthService::unlink_account(&db, &acc.id, &u.id)
            .await
            .expect("unlink succeeds");
        assert_eq!(oauth_account::Entity::find().count(&db).await.unwrap(), 0);
    }

    // unlink_account returns NotFound for a completely unknown id.
    #[tokio::test]
    async fn unlink_account_not_found_for_unknown_id() {
        let (db, _tmp) = setup_test_db().await;
        let u = AuthService::create_user(&db, "jane", "password123", "member")
            .await
            .unwrap();
        let err = OAuthService::unlink_account(&db, "nope", &u.id)
            .await
            .expect_err("unknown id should error");
        match err {
            AppError::NotFound(msg) => assert!(msg.contains("OAuth account not found")),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    // find_or_create_user rolls back the newly inserted user if linking oauth_accounts fails.
    #[tokio::test]
    async fn find_or_create_user_rolls_back_user_on_oauth_link_failure() {
        use sea_orm::ConnectionTrait;

        let (db, _tmp) = setup_test_db().await;
        db.execute_unprepared(
            "CREATE TRIGGER fail_oauth_link BEFORE INSERT ON oauth_accounts \
             BEGIN SELECT RAISE(ABORT, 'simulated link failure'); END;",
        )
        .await
        .unwrap();

        let info = user_info("fail-1", Some("orphan@example.com"), Some("Orphan"));
        let err = OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true)
            .await
            .expect_err("oauth link failure must return error");
        assert!(matches!(err, AppError::Internal(_)));

        // Transaction rollback must leave zero orphan users.
        assert_eq!(
            user::Entity::find().count(&db).await.unwrap(),
            0,
            "failed OAuth link must not leave an orphan user row"
        );
        assert_eq!(oauth_account::Entity::find().count(&db).await.unwrap(), 0);
    }

    // generate_oauth_username propagates DB errors instead of swallowing them.
    #[tokio::test]
    async fn generate_oauth_username_propagates_db_errors() {
        use sea_orm::ConnectionTrait;

        let (db, _tmp) = setup_test_db().await;
        db.execute_unprepared("DROP TABLE oauth_accounts; DROP TABLE users;")
            .await
            .unwrap();

        let info = user_info("err-1", None, Some("Alice"));
        let err = generate_oauth_username(&db, PROVIDER_GITHUB, &info)
            .await
            .expect_err("DB error must be propagated rather than swallowed");
        assert!(matches!(err, AppError::Internal(_)));
    }

    // Concurrent find_or_create_user calls for the same provider identity create one user.
    #[tokio::test]
    async fn find_or_create_user_concurrent_same_identity_creates_single_user() {
        let (db, _tmp) = setup_test_db().await;
        let info_a = user_info("race-42", Some("race@example.com"), Some("Racer"));
        let info_b = user_info("race-42", Some("race@example.com"), Some("Racer"));

        let (res_a, res_b) = tokio::join!(
            OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info_a, true),
            OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info_b, true),
        );
        let user_a = res_a.expect("first concurrent OAuth login should succeed");
        let user_b = res_b.expect("second concurrent OAuth login should resolve to same user");

        assert_eq!(user_a.id, user_b.id);
        assert_eq!(user::Entity::find().count(&db).await.unwrap(), 1);
        assert_eq!(oauth_account::Entity::find().count(&db).await.unwrap(), 1);
    }

    // Multiple parallel tasks logging in with the same (provider, provider_user_id)
    // across pooled SQLite connections must all resolve cleanly to a single user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn find_or_create_user_multi_task_same_identity_race_succeeds() {
        use std::sync::Arc;
        use tokio::sync::Barrier;

        let (db, _tmp) = setup_test_db().await;
        let concurrency = 4;
        let barrier = Arc::new(Barrier::new(concurrency));
        let mut handles = Vec::with_capacity(concurrency);

        for _ in 0..concurrency {
            let db = db.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                let info = user_info("race-multi-42", Some("multi@example.com"), Some("Multi"));
                barrier.wait().await;
                OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true).await
            }));
        }

        let mut user_ids = Vec::with_capacity(concurrency);
        for handle in handles {
            let user = handle
                .await
                .expect("spawned task should not panic")
                .expect("concurrent OAuth login for same identity must succeed");
            user_ids.push(user.id);
        }

        let first_id = &user_ids[0];
        assert!(
            user_ids.iter().all(|id| id == first_id),
            "all concurrent logins must resolve to the same user id: {user_ids:?}"
        );
        assert_eq!(user::Entity::find().count(&db).await.unwrap(), 1);
        assert_eq!(oauth_account::Entity::find().count(&db).await.unwrap(), 1);
    }

    // Multiple parallel first-time logins for distinct provider accounts that share
    // the same display_name must retry past SQLite lock / username UNIQUE collisions
    // and each create a distinct user and linked OAuth account.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn find_or_create_user_concurrent_colliding_usernames_succeeds() {
        use std::collections::HashSet;
        use std::sync::Arc;
        use tokio::sync::Barrier;

        let (db, _tmp) = setup_test_db().await;
        let concurrency = 4;
        let barrier = Arc::new(Barrier::new(concurrency));
        let mut handles = Vec::with_capacity(concurrency);

        for idx in 0..concurrency {
            let db = db.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                let info = user_info(
                    &format!("collide-{idx}"),
                    Some(&format!("user{idx}@example.com")),
                    Some("SharedName"),
                );
                barrier.wait().await;
                OAuthService::find_or_create_user(&db, PROVIDER_GITHUB, &info, true).await
            }));
        }

        let mut user_ids = HashSet::with_capacity(concurrency);
        let mut usernames = HashSet::with_capacity(concurrency);
        for handle in handles {
            let user = handle
                .await
                .expect("spawned task should not panic")
                .expect("concurrent OAuth login with colliding username must succeed");
            user_ids.insert(user.id);
            usernames.insert(user.username);
        }

        assert_eq!(user_ids.len(), concurrency);
        assert_eq!(usernames.len(), concurrency);
        assert_eq!(
            user::Entity::find().count(&db).await.unwrap(),
            concurrency as u64
        );
        assert_eq!(
            oauth_account::Entity::find().count(&db).await.unwrap(),
            concurrency as u64
        );
    }

    #[test]
    fn transient_lock_error_classifier_matches_sqlite_busy_and_locked() {
        assert!(is_transient_lock_err(&DbErr::Custom(
            "error returned from database: (code: 5) database is locked".to_string()
        )));
        assert!(is_transient_lock_err(&DbErr::Custom(
            "SQLITE_BUSY: database is locked".to_string()
        )));
        assert!(is_transient_lock_err(&DbErr::Custom(
            "database table is locked".to_string()
        )));
        assert!(!is_transient_lock_err(&DbErr::Custom(
            "simulated link failure".to_string()
        )));
    }
}
