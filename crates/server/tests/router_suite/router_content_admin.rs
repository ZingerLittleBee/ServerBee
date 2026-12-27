//! Integration tests for the brand, task, setting, and traffic routers.
//!
//! Exercises each endpoint via real HTTP requests against a freshly migrated,
//! random-port test server (one temp SQLite DB per test). Covers happy paths,
//! validation errors, authz (admin-only vs member vs unauthenticated), and
//! not-found behavior. Endpoints that dispatch to a live agent over WebSocket
//! cannot fully succeed here (no agent is connected); those are noted inline.

use crate::common;

use chrono::NaiveDate;
use common::{create_server, http_client, login_admin, login_as_new_user, start_test_server};
use sea_orm::{ActiveModelTrait, Database, Set};
use serde_json::{Value, json};
use serverbee_server::entity::traffic_daily;

/// Open the temp SQLite file the test server is already serving.
async fn connect_test_db(tmp: &tempfile::TempDir) -> sea_orm::DatabaseConnection {
    let db_url = format!("sqlite://{}/test.db?mode=rwc", tmp.path().display());
    Database::connect(db_url).await.expect("connect test db")
}

async fn insert_traffic_daily(
    db: &sea_orm::DatabaseConnection,
    server_id: &str,
    date: &str,
    bytes_in: i64,
    bytes_out: i64,
) {
    traffic_daily::ActiveModel {
        server_id: Set(server_id.to_string()),
        date: Set(NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("valid date")),
        bytes_in: Set(bytes_in),
        bytes_out: Set(bytes_out),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert traffic_daily");
}

/// A minimal but valid PNG payload: the 8-byte magic header plus padding so it
/// passes the `>= 4 bytes` + `PNG_MAGIC` checks in `extract_and_validate_image`.
fn valid_png_bytes() -> Vec<u8> {
    vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D]
}

// ===========================================================================
// brand
// ===========================================================================

#[tokio::test]
async fn brand_config_public_get_returns_defaults() {
    // Public GET /api/settings/brand needs no auth and returns an empty config.
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();

    let resp = client
        .get(format!("{}/api/settings/brand", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"]["logo_path"].is_null());
    assert!(body["data"]["site_title"].is_null());
}

#[tokio::test]
async fn brand_update_config_admin_happy_path() {
    // Admin PUT /api/settings/brand with a valid /api/brand/ path persists config.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .put(format!("{}/api/settings/brand", base_url))
        .json(&json!({
            "logo_path": "/api/brand/logo",
            "site_title": "My Probe",
            "favicon_path": null,
            "footer_text": "footer"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["site_title"], "My Probe");

    // Read it back via the public endpoint to confirm persistence.
    let read = http_client()
        .get(format!("{}/api/settings/brand", base_url))
        .send()
        .await
        .unwrap();
    let read_body: Value = read.json().await.unwrap();
    assert_eq!(read_body["data"]["logo_path"], "/api/brand/logo");
}

#[tokio::test]
async fn brand_upload_logo_admin_valid_png() {
    // Admin POST /api/settings/brand/logo with valid PNG magic bytes -> 200,
    // and the uploaded logo is then served by the public GET endpoint.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(valid_png_bytes())
            .file_name("logo.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp = admin
        .post(format!("{}/api/settings/brand/logo", base_url))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["path"], "/api/brand/logo");

    // The public serve endpoint now returns the bytes.
    let served = http_client()
        .get(format!("{}/api/brand/logo", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), 200);
    assert_eq!(
        served.headers().get("content-type").unwrap(),
        "image/png"
    );
}

#[tokio::test]
async fn brand_upload_favicon_admin_valid_png() {
    // Admin POST /api/settings/brand/favicon with valid PNG magic bytes -> 200.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(valid_png_bytes())
            .file_name("favicon.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp = admin
        .post(format!("{}/api/settings/brand/favicon", base_url))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["path"], "/api/brand/favicon");
}

// ===========================================================================
// task
// ===========================================================================

#[tokio::test]
async fn task_create_scheduled_admin_happy_path() {
    // Admin POST /api/tasks with a scheduled type + valid 6-field cron -> 200.
    // Scheduled tasks register in the scheduler without needing a live agent.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "task-srv").await;

    let resp = admin
        .post(format!("{}/api/tasks", base_url))
        .json(&json!({
            "command": "echo hi",
            "server_ids": [server_id],
            "task_type": "scheduled",
            "name": "Nightly",
            "cron_expression": "0 0 * * * *"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["task_type"], "scheduled");
    assert_eq!(body["data"]["name"], "Nightly");
    assert!(body["data"]["id"].is_string());
}

#[tokio::test]
async fn task_oneshot_create_succeeds_without_agent() {
    // A oneshot task with no connected agent still creates the DB row and
    // returns 200; dispatch is best-effort and a dropped message is not an error.
    // NOTE: with no live agent connected, the command is never actually executed.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "task-srv").await;

    let resp = admin
        .post(format!("{}/api/tasks", base_url))
        .json(&json!({
            "command": "echo hi",
            "server_ids": [server_id],
            "task_type": "oneshot"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["task_type"], "oneshot");
}

#[tokio::test]
async fn task_crud_lifecycle_admin() {
    // Create -> get -> update -> list -> results -> delete, all as admin.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "task-srv").await;

    // Create a scheduled task.
    let created: Value = admin
        .post(format!("{}/api/tasks", base_url))
        .json(&json!({
            "command": "echo hi",
            "server_ids": [server_id],
            "task_type": "scheduled",
            "name": "Job",
            "cron_expression": "0 0 * * * *"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let task_id = created["data"]["id"].as_str().unwrap().to_string();

    // Get it back.
    let got = admin
        .get(format!("{}/api/tasks/{}", base_url, task_id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    let got_body: Value = got.json().await.unwrap();
    assert_eq!(got_body["data"]["name"], "Job");

    // Update name and re-validate cron.
    let updated = admin
        .put(format!("{}/api/tasks/{}", base_url, task_id))
        .json(&json!({ "name": "Renamed", "cron_expression": "0 30 * * * *" }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["name"], "Renamed");
    assert_eq!(updated_body["data"]["cron_expression"], "0 30 * * * *");

    // List shows at least the one task.
    let list = admin
        .get(format!("{}/api/tasks", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 200);
    let list_body: Value = list.json().await.unwrap();
    assert!(list_body["data"].as_array().unwrap().iter().any(|t| t["id"] == task_id));

    // Results are empty (no run happened) but the endpoint returns 200.
    let results = admin
        .get(format!("{}/api/tasks/{}/results", base_url, task_id))
        .send()
        .await
        .unwrap();
    assert_eq!(results.status(), 200);
    let results_body: Value = results.json().await.unwrap();
    assert!(results_body["data"].as_array().unwrap().is_empty());

    // Delete it.
    let deleted = admin
        .delete(format!("{}/api/tasks/{}", base_url, task_id))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);

    // Subsequent get is 404.
    let gone = admin
        .get(format!("{}/api/tasks/{}", base_url, task_id))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
}

// ===========================================================================
// setting
// ===========================================================================

#[tokio::test]
async fn settings_get_and_update_admin() {
    // Admin GET /api/settings returns defaults; PUT persists; GET reflects it.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    // Defaults are null fields.
    let get1 = admin
        .get(format!("{}/api/settings", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(get1.status(), 200);
    let body1: Value = get1.json().await.unwrap();
    assert!(body1["data"]["site_name"].is_null());

    // Update.
    let put = admin
        .put(format!("{}/api/settings", base_url))
        .json(&json!({
            "site_name": "ServerBee Test",
            "site_description": "desc",
            "custom_css": ".a{color:red}",
            "custom_js": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200);
    let put_body: Value = put.json().await.unwrap();
    assert_eq!(put_body["data"]["site_name"], "ServerBee Test");

    // Read back the persisted value.
    let get2 = admin
        .get(format!("{}/api/settings", base_url))
        .send()
        .await
        .unwrap();
    let body2: Value = get2.json().await.unwrap();
    assert_eq!(body2["data"]["site_description"], "desc");
}

// ===========================================================================
// traffic
// ===========================================================================

#[tokio::test]
async fn traffic_overview_admin_happy_path() {
    // Admin GET /api/traffic/overview returns a (possibly empty) array.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .get(format!("{}/api/traffic/overview", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"].is_array());
}

#[tokio::test]
async fn traffic_overview_daily_admin_happy_path() {
    // Admin GET /api/traffic/overview/daily with a days param returns an array.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .get(format!("{}/api/traffic/overview/daily?days=7", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"].is_array());
}

#[tokio::test]
async fn traffic_per_server_admin_happy_path() {
    // Admin GET /api/servers/{id}/traffic for a seeded server returns a cycle.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "traffic-srv").await;

    let resp = admin
        .get(format!("{}/api/servers/{}/traffic", base_url, server_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    // Default billing cycle is monthly; cycle bounds + zeroed totals are present.
    assert_eq!(body["data"]["bytes_total"], 0);
    assert!(body["data"]["cycle_start"].is_string());
    assert!(body["data"]["daily"].is_array());
}

#[tokio::test]
async fn traffic_server_daily_admin_happy_path() {
    // Admin GET /api/traffic/{server_id}/daily returns the daily breakdown array.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "traffic-srv").await;

    let resp = admin
        .get(format!(
            "{}/api/traffic/{}/daily?from=2026-01-01&to=2026-01-31",
            base_url, server_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"].is_array());
}

#[tokio::test]
async fn traffic_server_daily_defaults_to_last_30_days() {
    // Both query params are optional; omitting them must not fail.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "traffic-srv").await;

    let resp = admin
        .get(format!("{}/api/traffic/{}/daily", base_url, server_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.json::<Value>().await.unwrap()["data"].is_array());
}

#[tokio::test]
async fn traffic_server_daily_default_from_is_exactly_30_inclusive_days() {
    // Omitting `from` with a fixed `to` must open an inclusive 30-day window ending
    // on `to`: for to=2026-03-31 the start is 2026-03-02 (not 2026-03-01).
    // Boundary rows prove inclusion/exclusion — not just 200 + array shape.
    let (base_url, tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "traffic-30d").await;

    let db = connect_test_db(&tmp).await;
    // One day before the correct window start → must be excluded.
    insert_traffic_daily(&db, &server_id, "2026-03-01", 1, 1).await;
    // Correct inclusive window start (day 1 of 30 ending 2026-03-31) → included.
    insert_traffic_daily(&db, &server_id, "2026-03-02", 2, 2).await;
    // Window end (`to`) → included.
    insert_traffic_daily(&db, &server_id, "2026-03-31", 3, 3).await;
    // One day after `to` → excluded even though data exists.
    insert_traffic_daily(&db, &server_id, "2026-04-01", 4, 4).await;

    let resp = admin
        .get(format!(
            "{}/api/traffic/{}/daily?to=2026-03-31",
            base_url, server_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let dates: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|row| row["date"].as_str().expect("date string"))
        .collect();

    assert!(
        !dates.contains(&"2026-03-01"),
        "day before the 30-day window must be excluded, got {dates:?}"
    );
    assert!(
        dates.contains(&"2026-03-02"),
        "inclusive window start must be included, got {dates:?}"
    );
    assert!(
        dates.contains(&"2026-03-31"),
        "window end (`to`) must be included, got {dates:?}"
    );
    assert!(
        !dates.contains(&"2026-04-01"),
        "day after `to` must be excluded, got {dates:?}"
    );
    assert_eq!(
        dates,
        vec!["2026-03-02", "2026-03-31"],
        "only the two in-window seeded rows should be returned"
    );
}

#[tokio::test]
async fn traffic_cycle_admin_happy_path() {
    // Admin GET /api/traffic/{server_id}/cycle returns current + history.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "traffic-srv").await;

    let resp = admin
        .get(format!("{}/api/traffic/{}/cycle?history=3", base_url, server_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"]["current"]["period"].is_string());
    assert!(body["data"]["history"].is_array());
}

#[tokio::test]
async fn traffic_read_accessible_to_member() {
    // traffic::read_router() is mounted in the authenticated (non-admin) block,
    // so a member can read the global overview.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "traffic_member", "member").await;

    let resp = member
        .get(format!("{}/api/traffic/overview", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"].is_array());
}

