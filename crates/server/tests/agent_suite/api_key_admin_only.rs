/// Regression test: minting an API key is admin-only.
///
/// An API key is a permanent, non-expiring credential bound to the caller's
/// role. Allowing any authenticated user (incl. a leaked short-lived mobile
/// Bearer token) to mint one turns a transient credential into standing
/// persistence. `POST /api/auth/api-keys` therefore lives behind `require_admin`;
/// a member must be rejected with 403 while an admin still succeeds.
use std::time::Duration;

use serde_json::json;
use serverbee_server::service::auth::AuthService;

async fn start_test_server() -> (String, tempfile::TempDir) {
    let (base_url, tmp, state) = crate::common::start_test_server_with_state().await;
    AuthService::create_user(&state.db, "member", "memberpass", "member")
        .await
        .expect("Failed to seed member");
    (base_url, tmp)
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(10))
        .build()
        .expect("Failed to build HTTP client")
}

async fn login(client: &reqwest::Client, base_url: &str, username: &str, password: &str) {
    let resp = client
        .post(format!("{}/api/auth/login", base_url))
        .json(&json!({ "username": username, "password": password }))
        .send()
        .await
        .expect("Login request failed");
    assert_eq!(resp.status(), 200, "{username} login should succeed");
}

/// A member must NOT be able to mint an API key.
#[tokio::test]
async fn member_cannot_create_api_key() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login(&client, &base_url, "member", "memberpass").await;

    let resp = client
        .post(format!("{}/api/auth/api-keys", base_url))
        .json(&json!({ "name": "member-attempt" }))
        .send()
        .await
        .expect("POST /api/auth/api-keys failed");

    assert_eq!(
        resp.status(),
        403,
        "a member must be forbidden from minting an API key"
    );
}

/// An admin must still be able to mint an API key.
#[tokio::test]
async fn admin_can_create_api_key() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login(&client, &base_url, "admin", "testpass").await;

    let resp = client
        .post(format!("{}/api/auth/api-keys", base_url))
        .json(&json!({ "name": "admin-key" }))
        .send()
        .await
        .expect("POST /api/auth/api-keys failed");

    assert_eq!(resp.status(), 200, "admin API key creation should succeed");
    let body: serde_json::Value = resp.json().await.expect("parse api key response");
    assert!(
        body["data"]["key"].as_str().is_some_and(|k| !k.is_empty()),
        "response must carry the plaintext key"
    );
}
