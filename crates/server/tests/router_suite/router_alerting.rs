//! Router-level integration tests for the alerting surface:
//! alert rules, alert events, notifications + groups, incidents, maintenances.
//!
//! Status-code expectations follow `crate::error::AppError`'s `IntoResponse`
//! mapping: Validation → 422, BadRequest → 400, NotFound → 404,
//! Unauthorized → 401, Forbidden → 403. Axum's `Json` extractor also returns
//! 422 when a syntactically-valid body fails to deserialize into the DTO.
use crate::common;

use common::{create_server, http_client, login_admin, login_as_new_user, start_test_server};
use serde_json::{Value, json};

// ───────────────────────── Alert Rules (admin-only) ─────────────────────────

// Happy path: admin creates an alert rule, then reads it back by id.
#[tokio::test]
async fn create_and_get_alert_rule() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let resp = client
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({
            "name": "high-cpu",
            "rules": [{ "rule_type": "cpu", "min": 90.0 }],
            "trigger_mode": "always",
            "cover_type": "all",
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "admin should create alert rule");
    let body: Value = resp.json().await.unwrap();
    let id = body["data"]["id"].as_str().expect("rule id").to_string();
    assert_eq!(body["data"]["name"].as_str(), Some("high-cpu"));

    // GET by id returns the same rule.
    let got = client
        .get(format!("{}/api/alert-rules/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    let got_body: Value = got.json().await.unwrap();
    assert_eq!(got_body["data"]["id"].as_str(), Some(id.as_str()));
}

// Full lifecycle: list, update, delete an alert rule (admin).
#[tokio::test]
async fn update_and_delete_alert_rule() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let created: Value = client
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({ "name": "mem", "rules": [{ "rule_type": "memory", "min": 1.0 }] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["data"]["id"].as_str().unwrap().to_string();

    // List contains the new rule.
    let list: Value = client
        .get(format!("{}/api/alert-rules", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["data"].as_array().unwrap().iter().any(|r| r["id"] == id));

    // Update renames + disables it.
    let updated = client
        .put(format!("{}/api/alert-rules/{}", base_url, id))
        .json(&json!({ "name": "mem-renamed", "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["name"].as_str(), Some("mem-renamed"));
    assert_eq!(updated_body["data"]["enabled"].as_bool(), Some(false));

    // Delete succeeds, then the rule is gone (404 on subsequent GET).
    let del = client
        .delete(format!("{}/api/alert-rules/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    let gone = client
        .get(format!("{}/api/alert-rules/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404, "deleted rule should be 404");
}

// AuthZ: a member cannot create an alert rule (admin-only write) → 403.
#[tokio::test]
async fn member_cannot_create_alert_rule() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "alert-member", "member").await;

    let resp = member
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({ "name": "x", "rules": [{ "rule_type": "cpu", "min": 1.0 }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "member must not create alert rules");
}

// ───────────────────────── Alert Events (read-only) ─────────────────────────

// Read route: alert-events list works for members (authenticated, non-admin).
#[tokio::test]
async fn member_can_list_alert_events() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "events-member", "member").await;

    let resp = member
        .get(format!("{}/api/alert-events", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "members may read alert events");
    let body: Value = resp.json().await.unwrap();
    assert!(body["data"].as_array().unwrap().is_empty(), "no events yet");
}

// ───────────────────────── Notifications (admin-only) ─────────────────────────

// Happy path: admin creates, reads, updates, and deletes a webhook notification.
#[tokio::test]
async fn notification_crud_lifecycle() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    // Create a valid webhook channel.
    let created = client
        .post(format!("{}/api/notifications", base_url))
        .json(&json!({
            "name": "ops-hook",
            "notify_type": "webhook",
            "config_json": { "url": "https://example.com/hook", "method": "POST" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let created_body: Value = created.json().await.unwrap();
    let id = created_body["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(created_body["data"]["notify_type"].as_str(), Some("webhook"));

    // Get by id.
    let got = client
        .get(format!("{}/api/notifications/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);

    // Update: rename + disable.
    let updated = client
        .put(format!("{}/api/notifications/{}", base_url, id))
        .json(&json!({ "name": "ops-hook-2", "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["name"].as_str(), Some("ops-hook-2"));
    assert_eq!(updated_body["data"]["enabled"].as_bool(), Some(false));

    // Delete, then 404 on subsequent get.
    let del = client
        .delete(format!("{}/api/notifications/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    let gone = client
        .get(format!("{}/api/notifications/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
}

// AuthZ: a member cannot create a notification → 403.
#[tokio::test]
async fn member_cannot_create_notification() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "notif-member", "member").await;

    let resp = member
        .post(format!("{}/api/notifications", base_url))
        .json(&json!({
            "name": "x",
            "notify_type": "webhook",
            "config_json": { "url": "https://example.com" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

// ─────────────────────── Notification Groups (admin-only) ───────────────────────

// Happy path: create, get, update, delete a notification group.
#[tokio::test]
async fn notification_group_crud_lifecycle() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    // Create a channel first so the group can reference it.
    let channel: Value = client
        .post(format!("{}/api/notifications", base_url))
        .json(&json!({
            "name": "grp-hook",
            "notify_type": "webhook",
            "config_json": { "url": "https://example.com/hook" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let channel_id = channel["data"]["id"].as_str().unwrap().to_string();

    let created = client
        .post(format!("{}/api/notification-groups", base_url))
        .json(&json!({ "name": "critical", "notification_ids": [channel_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let created_body: Value = created.json().await.unwrap();
    let group_id = created_body["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(created_body["data"]["name"].as_str(), Some("critical"));

    // Get by id.
    let got = client
        .get(format!("{}/api/notification-groups/{}", base_url, group_id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);

    // Update name + ids.
    let updated = client
        .put(format!("{}/api/notification-groups/{}", base_url, group_id))
        .json(&json!({ "name": "critical-2", "notification_ids": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["name"].as_str(), Some("critical-2"));

    // Delete, then 404.
    let del = client
        .delete(format!("{}/api/notification-groups/{}", base_url, group_id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    let gone = client
        .get(format!("{}/api/notification-groups/{}", base_url, group_id))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
}

// AuthZ: a member cannot create a notification group → 403.
#[tokio::test]
async fn member_cannot_create_notification_group() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "grp-member", "member").await;

    let resp = member
        .post(format!("{}/api/notification-groups", base_url))
        .json(&json!({ "name": "x", "notification_ids": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

// ───────────────────────── Incidents (admin-only) ─────────────────────────

// Happy path: create an incident, update it, add an update, then delete it.
#[tokio::test]
async fn incident_crud_lifecycle() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;
    // A real server id makes the incident's server scoping realistic.
    let server_id = create_server(&client, &base_url, "incident-srv").await;

    let created = client
        .post(format!("{}/api/incidents", base_url))
        .json(&json!({
            "title": "API outage",
            "status": "investigating",
            "severity": "major",
            "server_ids_json": [server_id],
            "is_public": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let created_body: Value = created.json().await.unwrap();
    let id = created_body["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(created_body["data"]["status"].as_str(), Some("investigating"));

    // List filtered by status returns the created incident.
    let list: Value = client
        .get(format!("{}/api/incidents?status=investigating", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["data"].as_array().unwrap().iter().any(|i| i["id"] == id));

    // Update the incident severity.
    let updated = client
        .put(format!("{}/api/incidents/{}", base_url, id))
        .json(&json!({ "severity": "critical" }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["severity"].as_str(), Some("critical"));

    // Add an update; the incident status should sync to "identified".
    let upd = client
        .post(format!("{}/api/incidents/{}/updates", base_url, id))
        .json(&json!({ "status": "identified", "message": "root cause found" }))
        .send()
        .await
        .unwrap();
    assert_eq!(upd.status(), 200);
    let upd_body: Value = upd.json().await.unwrap();
    assert_eq!(upd_body["data"]["status"].as_str(), Some("identified"));
    assert_eq!(upd_body["data"]["incident_id"].as_str(), Some(id.as_str()));

    // Delete the incident.
    let del = client
        .delete(format!("{}/api/incidents/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
}

// AuthZ: a member cannot create an incident → 403.
#[tokio::test]
async fn member_cannot_create_incident() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "incident-member", "member").await;

    let resp = member
        .post(format!("{}/api/incidents", base_url))
        .json(&json!({ "title": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

// ───────────────────────── Maintenances (admin-only) ─────────────────────────

// Happy path: create a maintenance window, list it, update it, then delete it.
#[tokio::test]
async fn maintenance_crud_lifecycle() {
    let (base_url, _tmp) = start_test_server().await;
    let client = http_client();
    login_admin(&client, &base_url).await;

    let created = client
        .post(format!("{}/api/maintenances", base_url))
        .json(&json!({
            "title": "DB upgrade",
            "description": "rolling restart",
            "start_at": "2026-01-01T00:00:00Z",
            "end_at": "2026-01-01T02:00:00Z",
            "is_public": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let created_body: Value = created.json().await.unwrap();
    let id = created_body["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(created_body["data"]["title"].as_str(), Some("DB upgrade"));
    assert_eq!(created_body["data"]["active"].as_bool(), Some(true));

    // List contains the new window.
    let list: Value = client
        .get(format!("{}/api/maintenances", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list["data"].as_array().unwrap().iter().any(|m| m["id"] == id));

    // Update: rename + deactivate.
    let updated = client
        .put(format!("{}/api/maintenances/{}", base_url, id))
        .json(&json!({ "title": "DB upgrade v2", "active": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated_body: Value = updated.json().await.unwrap();
    assert_eq!(updated_body["data"]["title"].as_str(), Some("DB upgrade v2"));
    assert_eq!(updated_body["data"]["active"].as_bool(), Some(false));

    // Delete, then 404 on update of the gone id.
    let del = client
        .delete(format!("{}/api/maintenances/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    let gone = client
        .put(format!("{}/api/maintenances/{}", base_url, id))
        .json(&json!({ "title": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);
}

// AuthZ: a member cannot create a maintenance window → 403.
#[tokio::test]
async fn member_cannot_create_maintenance() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let member = login_as_new_user(&admin, &base_url, "maint-member", "member").await;

    let resp = member
        .post(format!("{}/api/maintenances", base_url))
        .json(&json!({
            "title": "x",
            "start_at": "2026-01-01T00:00:00Z",
            "end_at": "2026-01-01T01:00:00Z"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

