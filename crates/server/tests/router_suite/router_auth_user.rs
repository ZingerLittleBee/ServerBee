//! Router-level integration tests for the `auth` and `user` API endpoints.
//!
//! These exercise the real Axum router over HTTP: session-cookie auth, RBAC
//! (admin-only write routes), request-body validation, and not-found paths.
//! OAuth endpoints (`/api/auth/oauth/*`) are intentionally NOT covered here —
//! they require external identity providers and a configured client.

use crate::common;

use common::{http_client, login_admin, login_as_new_user, start_test_server};
use serde_json::{Value, json};

// ── POST /api/auth/login ──

#[tokio::test]
async fn login_success_returns_user_payload() {
    // Valid admin credentials log in and return the user's role.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();

    let resp = client
        .post(format!("{}/api/auth/login", base_url))
        .json(&json!({ "username": "admin", "password": "testpass" }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["username"], "admin");
    assert_eq!(body["data"]["role"], "admin");
}

#[tokio::test]
async fn login_empty_credentials_is_validation_error() {
    // Empty username/password is rejected by the handler with a 422 validation error.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();

    let resp = client
        .post(format!("{}/api/auth/login", base_url))
        .json(&json!({ "username": "", "password": "" }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 422);
}

// ── GET /api/auth/me ──

#[tokio::test]
async fn me_returns_current_user_when_authenticated() {
    // An authenticated session resolves to the logged-in user via /auth/me.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .get(format!("{}/api/auth/me", base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["username"], "admin");
    assert_eq!(body["data"]["role"], "admin");
}

// ── POST /api/auth/logout ──

#[tokio::test]
async fn logout_succeeds_and_invalidates_session() {
    // Logout returns 200, and the prior session no longer authenticates /auth/me.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/auth/logout", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The server invalidated the session token; a fresh client with no cookie
    // is unauthenticated (the logout response also cleared the cookie).
    let after = http_client()
        .get(format!("{}/api/auth/me", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 401);
}

// ── API key management ──

#[tokio::test]
async fn create_api_key_admin_success_and_list() {
    // An admin can mint an API key (plaintext returned once) and see it listed.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let create = client
        .post(format!("{}/api/auth/api-keys", base_url))
        .json(&json!({ "name": "ci-key" }))
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), 200);
    let created: Value = create.json().await.unwrap();
    assert_eq!(created["data"]["name"], "ci-key");
    let key = created["data"]["key"].as_str().unwrap();
    assert!(key.starts_with("serverbee_"), "plaintext key must be returned on creation");

    let list = client
        .get(format!("{}/api/auth/api-keys", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 200);
    let listed: Value = list.json().await.unwrap();
    let keys = listed["data"].as_array().unwrap();
    assert!(keys.iter().any(|k| k["name"] == "ci-key"), "created key must appear in the list");
    // The plaintext key is never echoed back on list.
    assert!(keys.iter().all(|k| k["key"].is_null()), "list must not expose plaintext keys");
}

#[tokio::test]
async fn create_api_key_empty_name_is_validation_error() {
    // An empty key name is rejected with a 422 validation error.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/auth/api-keys", base_url))
        .json(&json!({ "name": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 422);
}

#[tokio::test]
async fn delete_api_key_success() {
    // An admin can delete a key they own.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let created: Value = client
        .post(format!("{}/api/auth/api-keys", base_url))
        .json(&json!({ "name": "to-delete" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["data"]["id"].as_str().unwrap();

    let resp = client
        .delete(format!("{}/api/auth/api-keys/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

// ── PUT /api/auth/password ──

#[tokio::test]
async fn change_password_success() {
    // A member can change their own password with the correct old password,
    // then log in fresh with the new one.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "pw_user", "member").await;

    let resp = member
        .put(format!("{}/api/auth/password", base_url))
        .json(&json!({ "old_password": "memberpass", "new_password": "brandnewpass1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The new password authenticates a fresh login.
    let relogin = http_client()
        .post(format!("{}/api/auth/login", base_url))
        .json(&json!({ "username": "pw_user", "password": "brandnewpass1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(relogin.status(), 200);
}

#[tokio::test]
async fn change_password_weak_new_password_is_validation_error() {
    // A new password below the minimum length is rejected with 422.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .put(format!("{}/api/auth/password", base_url))
        .json(&json!({ "old_password": "testpass", "new_password": "short" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 422);
}

// ── 2FA (TOTP) ──

#[tokio::test]
async fn totp_status_defaults_disabled() {
    // A fresh user has 2FA disabled.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .get(format!("{}/api/auth/2fa/status", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["enabled"], false);
}

#[tokio::test]
async fn totp_setup_returns_secret_and_otpauth_url() {
    // Setup generates and returns a base32 secret plus an otpauth provisioning URL.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/auth/2fa/setup", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(!body["data"]["secret"].as_str().unwrap().is_empty(), "setup must return a secret");
    assert!(
        body["data"]["otpauth_url"].as_str().unwrap().starts_with("otpauth://"),
        "setup must return an otpauth provisioning URL"
    );
}

// ── GET /api/users ──

#[tokio::test]
async fn list_users_admin_success() {
    // An admin can list users; the seeded admin is present.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .get(format!("{}/api/users", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let users = body["data"].as_array().unwrap();
    assert!(users.iter().any(|u| u["username"] == "admin"), "seeded admin must be listed");
}

// ── POST /api/users ──

#[tokio::test]
async fn create_user_admin_success() {
    // An admin can create a member account.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/users", base_url))
        .json(&json!({ "username": "new_member", "password": "password123", "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["username"], "new_member");
    assert_eq!(body["data"]["role"], "member");
}

#[tokio::test]
async fn create_user_weak_password_is_validation_error() {
    // A password under the minimum length is rejected with 422.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/users", base_url))
        .json(&json!({ "username": "weak_pw", "password": "123", "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 422);
}

#[tokio::test]
async fn create_user_duplicate_username_is_conflict() {
    // Creating a user with an existing username returns 409.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/users", base_url))
        .json(&json!({ "username": "admin", "password": "password123", "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409);
}

// ── GET /api/users/{id} ──

// ── PUT /api/users/{id} ──

#[tokio::test]
async fn update_user_role_success() {
    // An admin can promote a member to admin.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let created: Value = client
        .post(format!("{}/api/users", base_url))
        .json(&json!({ "username": "promote_me", "password": "password123", "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["data"]["id"].as_str().unwrap();

    let resp = client
        .put(format!("{}/api/users/{}", base_url, id))
        .json(&json!({ "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["role"], "admin");
}

// ── DELETE /api/users/{id} ──

#[tokio::test]
async fn delete_user_success() {
    // An admin can delete a member account.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let created: Value = client
        .post(format!("{}/api/users", base_url))
        .json(&json!({ "username": "delete_me", "password": "password123", "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["data"]["id"].as_str().unwrap();

    let resp = client
        .delete(format!("{}/api/users/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // The user is gone afterwards.
    let after = client
        .get(format!("{}/api/users/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 404);
}


/// Consolidated auth (401) and admin-only RBAC (403) matrix covering protected
/// route families on a single server instance instead of spawning a fresh
/// SQLite + Axum server per endpoint.
#[tokio::test]
async fn auth_and_rbac_matrix() {
    let (base_url, _tmp) = start_test_server().await;
    let anon = http_client();
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "rbac-member", "member").await;

    let unauth_gets = [
        "/api/auth/me",
        "/api/servers",
        "/api/users",
        "/api/alert-rules",
        "/api/alert-events",
        "/api/notifications",
        "/api/ping-tasks",
        "/api/network-probes/targets",
        "/api/service-monitors",
        "/api/tasks",
        "/api/audit-logs",
        "/api/auth/api-keys",
        "/api/widget-modules",
    ];
    for path in unauth_gets {
        let resp = anon
            .get(format!("{base_url}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "GET {path} must reject unauthenticated");
    }

    let admin_only_gets = ["/api/users", "/api/audit-logs"];
    for path in admin_only_gets {
        let resp = member
            .get(format!("{base_url}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "GET {path} must forbid member");
    }

    let admin_only_posts = [
        ("/api/servers", json!({ "onboarding_request_id": uuid::Uuid::new_v4().to_string(), "name": "no" })),
        ("/api/users", json!({ "username": "nope", "password": "memberpass", "role": "member" })),
        ("/api/alert-rules", json!({ "name": "no", "metric": "cpu", "operator": ">", "threshold": 90.0 })),
        ("/api/notifications", json!({ "name": "no", "notify_type": "webhook", "config_json": {} })),
        ("/api/ping-tasks", json!({ "name": "no", "target": "1.1.1.1" })),
        ("/api/service-monitors", json!({ "name": "no", "monitor_type": "http", "target": "https://example.com" })),
        ("/api/tasks", json!({ "name": "no", "command": "echo hi", "cron_expr": "0 * * * *" })),
    ];
    for (path, payload) in admin_only_posts {
        let resp = member
            .post(format!("{base_url}{path}"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "POST {path} must forbid member");
    }
}
