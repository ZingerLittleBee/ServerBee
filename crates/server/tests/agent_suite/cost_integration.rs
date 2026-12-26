use std::time::Duration;

use serde_json::{Value, json};


async fn start_test_server() -> (String, tempfile::TempDir) {
    crate::common::start_test_server().await
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(10))
        .build()
        .expect("Failed to build HTTP client")
}

async fn login_admin(client: &reqwest::Client, base_url: &str) {
    let resp = client
        .post(format!("{}/api/auth/login", base_url))
        .json(&json!({
            "username": "admin",
            "password": "testpass"
        }))
        .send()
        .await
        .expect("Login request failed");

    assert_eq!(resp.status(), 200, "Login should succeed");
}

async fn create_pending_server(client: &reqwest::Client, base_url: &str) -> (String, String) {
    login_admin(client, base_url).await;
    let resp = client
        .post(format!("{}/api/servers", base_url))
        .json(&json!({
            "onboarding_request_id": uuid::Uuid::new_v4().to_string(),
            "name": "cost-integration-test"
        }))
        .send()
        .await
        .expect("Create server request failed");
    assert_eq!(resp.status(), 200, "Create server should succeed");
    let body: Value = resp
        .json()
        .await
        .expect("Failed to parse create-server response");
    let server_id = body["data"]["server_id"]
        .as_str()
        .expect("server_id missing")
        .to_string();
    let code = body["data"]["enrollment"]["code"]
        .as_str()
        .expect("enrollment code missing")
        .to_string();
    (server_id, code)
}

async fn register_agent(client: &reqwest::Client, base_url: &str) -> String {
    let (server_id, code) = create_pending_server(client, base_url).await;
    let register_resp = client
        .post(format!("{}/api/agent/register", base_url))
        .header("Authorization", format!("Bearer {code}"))
        .json(&json!({
            "proposed_run_token": format!("cost-token-{}", uuid::Uuid::new_v4())
        }))
        .send()
        .await
        .expect("Register request failed");

    assert_eq!(
        register_resp.status(),
        200,
        "Agent registration should succeed"
    );
    let register_body: Value = register_resp
        .json()
        .await
        .expect("Failed to parse register response");

    let returned_id = register_body["data"]["server_id"]
        .as_str()
        .expect("server_id missing")
        .to_string();
    assert_eq!(returned_id, server_id, "register must bind to pending row");
    server_id
}

async fn configure_server_cost(client: &reqwest::Client, base_url: &str, server_id: &str) {
    let update_resp = client
        .put(format!("{}/api/servers/{}", base_url, server_id))
        .json(&json!({
            "price": 5.0,
            "billing_cycle": "monthly",
            "currency": "USD",
            "billing_start_day": 1,
            "traffic_limit": 1_099_511_627_776_i64,
            "traffic_limit_type": "sum"
        }))
        .send()
        .await
        .expect("Update server failed");

    assert_eq!(update_resp.status(), 200, "Server update should succeed");
}

fn data_object(body: &Value) -> &serde_json::Map<String, Value> {
    body["data"].as_object().expect("data should be an object")
}

#[tokio::test]
async fn cost_overview_requires_auth_and_returns_configured_servers() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();

    let unauth = client
        .get(format!("{}/api/cost/overview", base_url))
        .send()
        .await
        .expect("GET /api/cost/overview failed");
    assert_eq!(unauth.status(), 401);

    login_admin(&client, &base_url).await;
    let server_id = register_agent(&client, &base_url).await;
    configure_server_cost(&client, &base_url, &server_id).await;

    let resp = client
        .get(format!("{}/api/cost/overview", base_url))
        .send()
        .await
        .expect("GET /api/cost/overview failed");

    assert_eq!(resp.status(), 200);
    let body: Value = resp
        .json()
        .await
        .expect("Failed to parse overview response");
    let data = data_object(&body);
    let servers = data["servers"]
        .as_array()
        .expect("servers should be an array");
    let configured = servers
        .iter()
        .find(|server| server["server_id"] == server_id)
        .expect("configured server missing from cost overview");

    assert_eq!(configured["configured"], true);
    assert_eq!(configured["invalid_reason"], Value::Null);
    assert_eq!(configured["currency"], "USD");
    assert_eq!(configured["billing_cycle"], "monthly");
    assert!(configured["cost_per_day"].is_number());
    assert!(configured["cost_per_month_equivalent"].is_number());
    assert!(configured["cycle_cost_elapsed"].is_number());
    assert!(configured["advisories"].is_array());
}

#[tokio::test]
async fn server_cost_insights_returns_unconfigured_price_without_error() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;
    let server_id = register_agent(&client, &base_url).await;

    let resp = client
        .get(format!(
            "{}/api/servers/{}/cost-insights",
            base_url, server_id
        ))
        .send()
        .await
        .expect("GET /api/servers/{id}/cost-insights failed");

    assert_eq!(resp.status(), 200);
    let body: Value = resp
        .json()
        .await
        .expect("Failed to parse insights response");
    let data = data_object(&body);

    assert_eq!(data["server_id"], server_id);
    assert_eq!(data["configured"], false);
    assert_eq!(data["invalid_reason"], "missing_price");
    assert_eq!(data["price"], Value::Null);
    assert!(!data.contains_key("token_hash"));
    assert!(!data.contains_key("token_prefix"));
}

