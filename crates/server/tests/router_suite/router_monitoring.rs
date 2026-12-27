//! Router-level integration tests for the monitoring API surface:
//! ping tasks, network probes, traceroute, and service monitors.
//!
//! Probe/traceroute *execution* dispatches to a live agent over WebSocket; no
//! agent is connected here, so those control-plane paths only cover auth,
//! validation, and not-found outcomes (see `// NOTE` comments).
use crate::common;

use common::{create_server, http_client, login_admin, start_test_server};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// ping-tasks
// ---------------------------------------------------------------------------

// Admin can create a ping task, then list/get it; the wrapped data is returned.
#[tokio::test]
async fn ping_task_create_list_get_happy_path() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/ping-tasks", base_url))
        .json(&json!({ "name": "cf-icmp", "probe_type": "icmp", "target": "1.1.1.1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "admin should create a ping task");
    let body: Value = resp.json().await.unwrap();
    let id = body["data"]["id"].as_str().expect("created id").to_string();
    assert_eq!(body["data"]["probe_type"].as_str(), Some("icmp"));

    // List includes the created task.
    let list: Value = admin
        .get(format!("{}/api/ping-tasks", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"].as_str() == Some(id.as_str()))
    );

    // Get by id returns the same record.
    let got = admin
        .get(format!("{}/api/ping-tasks/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    let got_body: Value = got.json().await.unwrap();
    assert_eq!(got_body["data"]["target"].as_str(), Some("1.1.1.1"));
}

// Admin can update then delete a ping task; deleting the same id twice 404s.
#[tokio::test]
async fn ping_task_update_and_delete() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let id = {
        let body: Value = admin
            .post(format!("{}/api/ping-tasks", base_url))
            .json(&json!({ "name": "to-edit", "probe_type": "tcp", "target": "1.1.1.1:53" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    let updated = admin
        .put(format!("{}/api/ping-tasks/{}", base_url, id))
        .json(&json!({ "name": "renamed", "interval": 120 }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let ubody: Value = updated.json().await.unwrap();
    assert_eq!(ubody["data"]["name"].as_str(), Some("renamed"));
    assert_eq!(ubody["data"]["interval"].as_i64(), Some(120));

    let del = admin
        .delete(format!("{}/api/ping-tasks/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);

    // Second delete on a now-missing id is 404.
    let del2 = admin
        .delete(format!("{}/api/ping-tasks/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), 404);
}

// With a valid time range and no data, records returns an empty array (200).
#[tokio::test]
async fn ping_task_records_empty_with_valid_range() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .get(format!(
            "{}/api/ping-tasks/some-id/records?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z",
            base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"].as_array().map(|a| a.len()), Some(0));
}

// ---------------------------------------------------------------------------
// network-probes
// ---------------------------------------------------------------------------

// Admin can create a custom probe target and read it back via the list.
#[tokio::test]
async fn network_probe_target_create_and_list() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/network-probes/targets", base_url))
        .json(&json!({
            "name": "custom-dns",
            "provider": "Cloudflare",
            "location": "Global",
            "target": "1.1.1.1",
            "probe_type": "icmp"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let id = body["data"]["id"].as_str().unwrap().to_string();

    let list: Value = admin
        .get(format!("{}/api/network-probes/targets", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"].as_str() == Some(id.as_str())),
        "created custom target appears in the merged preset+custom list"
    );
}

// Admin can update then delete a custom probe target.
#[tokio::test]
async fn network_probe_target_update_and_delete() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let id = {
        let body: Value = admin
            .post(format!("{}/api/network-probes/targets", base_url))
            .json(&json!({
                "name": "edit-me", "provider": "P", "location": "L",
                "target": "8.8.8.8", "probe_type": "tcp"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    let updated = admin
        .put(format!("{}/api/network-probes/targets/{}", base_url, id))
        .json(&json!({ "name": "edited" }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let ubody: Value = updated.json().await.unwrap();
    assert_eq!(ubody["data"]["name"].as_str(), Some("edited"));

    let del = admin
        .delete(format!("{}/api/network-probes/targets/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
}

// The global setting endpoint returns the defaults when nothing is configured.
#[tokio::test]
async fn network_probe_setting_get_defaults() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .get(format!("{}/api/network-probes/setting", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["interval"].as_u64(), Some(60));
    assert_eq!(body["data"]["packet_count"].as_u64(), Some(10));
}

// Admin can update the global setting with valid values.
#[tokio::test]
async fn network_probe_setting_update_valid() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .put(format!("{}/api/network-probes/setting", base_url))
        .json(&json!({ "interval": 120, "packet_count": 8, "default_target_ids": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["interval"].as_u64(), Some(120));
}

// The overview endpoint returns an array; with a seeded (offline) server present.
#[tokio::test]
async fn network_probe_overview_includes_seeded_server() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "np-overview-srv").await;

    let resp = admin
        .get(format!("{}/api/network-probes/overview", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let arr = body["data"].as_array().unwrap();
    assert!(
        arr.iter().any(|o| o["server_id"].as_str() == Some(server_id.as_str())),
        "overview lists all servers including the offline seeded one"
    );
}

// Per-server probe summary resolves the server row and returns its name (offline).
#[tokio::test]
async fn network_probe_server_summary_ok() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "np-summary-srv").await;

    let resp = admin
        .get(format!(
            "{}/api/servers/{}/network-probes/summary",
            base_url, server_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["server_id"].as_str(), Some(server_id.as_str()));
    assert_eq!(body["data"]["online"].as_bool(), Some(false));
}

// ---------------------------------------------------------------------------
// traceroute
// ---------------------------------------------------------------------------

// Clearing history on a server with no records reports zero deleted (200).
#[tokio::test]
async fn traceroute_clear_history_zero_deleted() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;
    let server_id = create_server(&admin, &base_url, "tr-clear-srv").await;

    let resp = admin
        .delete(format!("{}/api/servers/{}/traceroute", base_url, server_id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["deleted"].as_u64(), Some(0));
}

// ---------------------------------------------------------------------------
// service-monitors
// ---------------------------------------------------------------------------

// Admin can create an SSL monitor, then list and get it.
#[tokio::test]
async fn service_monitor_create_list_get() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/service-monitors", base_url))
        .json(&json!({ "name": "ssl-mon", "monitor_type": "ssl", "target": "example.com" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let id = body["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["data"]["monitor_type"].as_str(), Some("ssl"));

    let list: Value = admin
        .get(format!("{}/api/service-monitors", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"].as_str() == Some(id.as_str()))
    );

    // Get returns the monitor flattened with its (null) latest record.
    let got = admin
        .get(format!("{}/api/service-monitors/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(got.status(), 200);
    let got_body: Value = got.json().await.unwrap();
    assert_eq!(got_body["data"]["target"].as_str(), Some("example.com"));
    assert!(got_body["data"]["latest_record"].is_null());
}

// Admin can update then delete a service monitor.
#[tokio::test]
async fn service_monitor_update_and_delete() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let id = {
        let body: Value = admin
            .post(format!("{}/api/service-monitors", base_url))
            .json(&json!({ "name": "tcp-mon", "monitor_type": "tcp", "target": "8.8.8.8:53" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    let updated = admin
        .put(format!("{}/api/service-monitors/{}", base_url, id))
        .json(&json!({ "name": "tcp-renamed", "interval": 600, "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let ubody: Value = updated.json().await.unwrap();
    assert_eq!(ubody["data"]["name"].as_str(), Some("tcp-renamed"));
    assert_eq!(ubody["data"]["interval"].as_i64(), Some(600));
    assert_eq!(ubody["data"]["enabled"].as_bool(), Some(false));

    let del = admin
        .delete(format!("{}/api/service-monitors/{}", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
}

// Triggering a check runs the server-side checker (no agent needed) and persists
// a record. The DNS check against a public hostname succeeds, so this asserts a
// 200 with a record id; the check outcome itself is environment-dependent so we
// only assert the record was created and stored.
#[tokio::test]
async fn service_monitor_trigger_check_creates_record() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let id = {
        let body: Value = admin
            .post(format!("{}/api/service-monitors", base_url))
            .json(&json!({
                "name": "dns-mon",
                "monitor_type": "dns",
                "target": "example.com",
                "config_json": { "record_type": "A" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    let resp = admin
        .post(format!("{}/api/service-monitors/{}/check", base_url, id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "server-side check runs without an agent");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["monitor_id"].as_str(), Some(id.as_str()));

    // The check result is now retrievable as the latest record.
    let records = admin
        .get(format!("{}/api/service-monitors/{}/records", base_url, id))
        .send()
        .await
        .unwrap();
    let rbody: Value = records.json().await.unwrap();
    assert_eq!(rbody["data"].as_array().map(|a| a.len()), Some(1));
}

