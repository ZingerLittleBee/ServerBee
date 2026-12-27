//! Router-level integration tests covering branches the existing router_*
//! suites leave uncovered: network-probe write paths that dispatch a
//! `NetworkProbeSync` to a live (mock) agent, the traceroute trigger →
//! result → snapshot round-trip via a mock agent, additional alert-rule
//! update/delete/validation arms, firewall block add/remove that forward a
//! `blocklist_add` / `blocklist_remove` command to a covered agent, and the
//! geoip/asn status envelopes.
//!
//! Status-code expectations follow `crate::error::AppError`'s `IntoResponse`
//! mapping: BadRequest → 400, Validation → 422, Unauthorized → 401,
//! Forbidden → 403, NotFound → 404, Conflict → 409.
use crate::common;

use common::{
    is_first_connect_noise,
    AgentReader, AgentSink, connect_agent, http_client, login_admin, recv_agent_text, register_agent, send_system_info, start_test_server,
};
use futures_util::SinkExt;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite;

// ───────────────────────────── helpers ─────────────────────────────

/// Bring a mock agent fully online: connect, drain the `welcome` frame, and
/// complete the SystemInfo handshake with the supplied capability bitmask
/// (`None` → server default, which includes CAP_FIREWALL_BLOCK).
async fn online_agent(base_url: &str, token: &str, caps: Option<u32>) -> (AgentSink, AgentReader) {
    let (mut sink, mut reader) = connect_agent(base_url, token).await;
    let welcome = recv_agent_text(&mut reader).await;
    assert_eq!(welcome["type"], "welcome", "first agent frame is welcome");
    send_system_info(&mut sink, &mut reader, "sysinfo-probes-extra", caps).await;
    (sink, reader)
}

/// Wait until the agent receives a frame whose `type` is `expected`, ignoring
/// the first-connect noise (ping/network-probe sync + blocklist reset/sync).
/// Returns the matched frame, or panics on timeout / an unexpected control frame.
async fn recv_until(reader: &mut AgentReader, expected: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(remaining, recv_agent_text(reader))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for agent frame `{expected}`"));
        let ty = frame["type"].as_str().unwrap_or("");
        if ty == expected {
            return frame;
        }
        match ty {
            // First-connect noise a default agent always receives; unrelated to
            // the request under test, so it is ignored.
            noise if is_first_connect_noise(Some(noise)) => {}
            other => panic!("unexpected agent command while awaiting `{expected}`: {other}"),
        }
    }
}

/// Drain any first-connect noise the agent has already queued, so a later
/// assertion about a freshly-pushed command is not confused by it.
async fn drain_initial_noise(reader: &mut AgentReader) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        match tokio::time::timeout(remaining, recv_agent_text(reader)).await {
            Ok(_frame) => {}
            Err(_) => return,
        }
    }
}

// ───────────────────── network-probes: agent dispatch ─────────────────────

// Updating the global setting pushes a `NetworkProbeSync` carrying the new
// interval/packet_count to every online agent. Asserts the 200 envelope AND
// the forwarded sync command (happy dispatch path, not covered elsewhere).
#[tokio::test]
async fn network_probe_setting_update_pushes_sync_to_online_agent() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (_server_id, token) = register_agent(&admin, &base_url).await;
    let (_sink, mut reader) = online_agent(&base_url, &token, None).await;
    drain_initial_noise(&mut reader).await;

    let resp = admin
        .put(format!("{}/api/network-probes/setting", base_url))
        .json(&json!({ "interval": 90, "packet_count": 7, "default_target_ids": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "setting update succeeds");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["interval"].as_u64(), Some(90));

    // The online agent must receive the refreshed config.
    let sync = recv_until(&mut reader, "network_probe_sync").await;
    assert_eq!(sync["interval"].as_u64(), Some(90));
    assert_eq!(sync["packet_count"].as_u64(), Some(7));
}

// Deleting a custom target that is assigned to an online server notifies that
// agent with a fresh `NetworkProbeSync` (now without the deleted target).
#[tokio::test]
async fn network_probe_delete_assigned_target_pushes_sync() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (server_id, token) = register_agent(&admin, &base_url).await;
    let (_sink, mut reader) = online_agent(&base_url, &token, None).await;

    // Create a custom target, then assign it to this server.
    let target_id = {
        let body: Value = admin
            .post(format!("{}/api/network-probes/targets", base_url))
            .json(&json!({
                "name": "del-sync", "provider": "P", "location": "L",
                "target": "9.9.9.9", "probe_type": "icmp"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    let assign = admin
        .put(format!(
            "{}/api/servers/{}/network-probes/targets",
            base_url, server_id
        ))
        .json(&json!({ "target_ids": [target_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(assign.status(), 200, "assigning targets succeeds");

    drain_initial_noise(&mut reader).await;

    // Deleting the assigned target triggers a per-server NetworkProbeSync.
    let del = admin
        .delete(format!(
            "{}/api/network-probes/targets/{}",
            base_url, target_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200, "delete succeeds");

    let sync = recv_until(&mut reader, "network_probe_sync").await;
    // The deleted target must no longer be present in the synced target list.
    let targets = sync["targets"].as_array().cloned().unwrap_or_default();
    assert!(
        !targets
            .iter()
            .any(|t| t["target_id"].as_str() == Some(target_id.as_str())),
        "deleted target must be absent from the refreshed sync"
    );
}

// Updating an assigned custom target must replace the agent's live projection.
// This is the regression that the old router-local fan-out missed entirely.
#[tokio::test]
async fn network_probe_update_assigned_target_pushes_latest_sync() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (server_id, token) = register_agent(&admin, &base_url).await;
    let (_sink, mut reader) = online_agent(&base_url, &token, None).await;

    let created: Value = admin
        .post(format!("{}/api/network-probes/targets", base_url))
        .json(&json!({
            "name": "before-update", "provider": "P", "location": "L",
            "target": "9.9.9.9", "probe_type": "icmp"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = created["data"]["id"].as_str().unwrap().to_string();

    let assigned = admin
        .put(format!(
            "{}/api/servers/{}/network-probes/targets",
            base_url, server_id
        ))
        .json(&json!({ "target_ids": [target_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(assigned.status(), 200, "assigning targets succeeds");
    drain_initial_noise(&mut reader).await;

    let updated = admin
        .put(format!(
            "{}/api/network-probes/targets/{}",
            base_url, target_id
        ))
        .json(&json!({
            "name": "after-update",
            "target": "8.8.8.8",
            "probe_type": "tcp"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200, "updating a custom target succeeds");

    let sync = recv_until(&mut reader, "network_probe_sync").await;
    let target = sync["targets"]
        .as_array()
        .and_then(|targets| {
            targets
                .iter()
                .find(|target| target["target_id"].as_str() == Some(target_id.as_str()))
        })
        .expect("updated target should remain assigned");
    assert_eq!(target["name"], "after-update");
    assert_eq!(target["target"], "8.8.8.8");
    assert_eq!(target["probe_type"], "tcp");
}

// ───────────────────── traceroute: trigger → result → snapshot ─────────────────────

// Full round-trip: with a connected agent, triggering a traceroute returns 200
// and the agent receives a `traceroute` command. The mock agent replies with a
// completed `traceroute_result`; a subsequent GET snapshot then resolves from
// the in-memory cache (and, since completed, also persists a DB row).
#[tokio::test]
async fn traceroute_trigger_result_snapshot_roundtrip() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (server_id, token) = register_agent(&admin, &base_url).await;
    let (mut sink, mut reader) = online_agent(&base_url, &token, None).await;
    drain_initial_noise(&mut reader).await;

    // Trigger — dispatches a `traceroute` command to the online agent.
    let trigger = admin
        .post(format!("{}/api/servers/{}/traceroute", base_url, server_id))
        .json(&json!({ "target": "1.1.1.1", "protocol": "icmp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(trigger.status(), 200, "valid target + online agent → 200");
    let tbody: Value = trigger.json().await.unwrap();
    let request_id = tbody["data"]["request_id"]
        .as_str()
        .expect("request_id returned")
        .to_string();

    // Agent receives the traceroute command echoing our request_id.
    let cmd = recv_until(&mut reader, "traceroute").await;
    assert_eq!(cmd["request_id"].as_str(), Some(request_id.as_str()));
    assert_eq!(cmd["target"].as_str(), Some("1.1.1.1"));

    // Agent replies with a completed legacy TracerouteResult.
    let result = json!({
        "type": "traceroute_result",
        "request_id": request_id,
        "target": "1.1.1.1",
        "completed": true,
        "error": null,
        "hops": [
            { "hop": 1, "ip": "192.0.2.1", "hostname": null, "asn": null,
              "rtt1": 1.2, "rtt2": 1.3, "rtt3": 1.4 },
            { "hop": 2, "ip": "1.1.1.1", "hostname": "one.one.one.one", "asn": "AS13335",
              "rtt1": 9.0, "rtt2": 9.1, "rtt3": 9.2 }
        ]
    });
    sink.send(tungstenite::Message::Text(result.to_string().into()))
        .await
        .expect("send traceroute_result");

    // Poll the snapshot endpoint until the async result lands in the cache/DB.
    // The trigger seeds a *pending* entry (completed=false) that already answers
    // 200, so poll for `completed=true` rather than merely a 200 status.
    let mut snapshot: Option<Value> = None;
    for _ in 0..40 {
        let resp = admin
            .get(format!(
                "{}/api/servers/{}/traceroute/{}",
                base_url, server_id, request_id
            ))
            .send()
            .await
            .unwrap();
        if resp.status() == 200 {
            let body: Value = resp.json().await.unwrap();
            if body["data"]["completed"].as_bool() == Some(true) {
                snapshot = Some(body);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let snap = snapshot.expect("snapshot should resolve to completed after the agent result");
    assert_eq!(snap["data"]["request_id"].as_str(), Some(request_id.as_str()));
    assert_eq!(snap["data"]["target"].as_str(), Some("1.1.1.1"));
    assert_eq!(snap["data"]["completed"].as_bool(), Some(true));
    assert_eq!(
        snap["data"]["hops"].as_array().map(|h| h.len()),
        Some(2),
        "both hops are present in the persisted snapshot"
    );

    // The completed run is persisted asynchronously to the server's traceroute
    // history (DB) after the in-memory snapshot flips to completed=true; poll
    // until the DB row is visible.
    let mut in_history = false;
    for _ in 0..40 {
        let list: Value = admin
            .get(format!("{}/api/servers/{}/traceroute", base_url, server_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["request_id"].as_str() == Some(request_id.as_str()))
        {
            in_history = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(in_history, "completed traceroute appears in history");
}

// ─────────────────────── alert-rules: extra branches ───────────────────────

// A valid `block_source_ip` action on an ssh_brute_force_detected rule is
// accepted and persisted (the happy validate_actions branch).
#[tokio::test]
async fn alert_rule_create_block_action_on_security_rule_ok() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({
            "name": "ssh-autoblock",
            "rules": [{ "rule_type": "ssh_brute_force_detected" }],
            "actions": [{ "type": "block_source_ip", "cover_type": "all" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "valid security rule + block action → 200");
    let body: Value = resp.json().await.unwrap();
    let id = body["data"]["id"].as_str().expect("rule id").to_string();

    // The persisted rule round-trips its actions_json (read back via GET).
    let got: Value = admin
        .get(format!("{}/api/alert-rules/{}", base_url, id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        got["data"]["actions_json"]
            .as_str()
            .unwrap_or("")
            .contains("block_source_ip"),
        "the block_source_ip action is persisted"
    );
}

// ─────────────────────── firewall: agent dispatch + CRUD ───────────────────────

// Creating a manual block returns 200, persists the canonicalized CIDR, and
// pushes a `blocklist_add` to the connected, covered, capable agent.
#[tokio::test]
async fn firewall_create_block_pushes_add_to_agent() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (_server_id, token) = register_agent(&admin, &base_url).await;
    let (_sink, mut reader) = online_agent(&base_url, &token, None).await;
    drain_initial_noise(&mut reader).await;

    let resp = admin
        .post(format!("{}/api/firewall/blocks", base_url))
        .json(&json!({ "target": "203.0.113.10", "comment": "manual test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "manual block create succeeds");
    let body: Value = resp.json().await.unwrap();
    // Bare IP is canonicalized to a /32.
    assert_eq!(body["data"]["target"].as_str(), Some("203.0.113.10/32"));
    assert_eq!(body["data"]["origin"].as_str(), Some("manual"));
    let block_id = body["data"]["id"].as_str().unwrap().to_string();

    // The covered agent receives the add command for this entry.
    let add = recv_until(&mut reader, "blocklist_add").await;
    assert_eq!(add["entry"]["id"].as_str(), Some(block_id.as_str()));
    assert_eq!(add["entry"]["target"].as_str(), Some("203.0.113.10/32"));
}

// Deleting a manual block returns 200 and pushes a `blocklist_remove` carrying
// the block id to the covered agent.
#[tokio::test]
async fn firewall_delete_block_pushes_remove_to_agent() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let (_server_id, token) = register_agent(&admin, &base_url).await;
    let (_sink, mut reader) = online_agent(&base_url, &token, None).await;

    let block_id = {
        let body: Value = admin
            .post(format!("{}/api/firewall/blocks", base_url))
            .json(&json!({ "target": "203.0.113.20" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["data"]["id"].as_str().unwrap().to_string()
    };

    // Drain the add we just triggered (plus first-connect noise).
    drain_initial_noise(&mut reader).await;

    let del = admin
        .delete(format!("{}/api/firewall/blocks/{}", base_url, block_id))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200, "delete block succeeds");

    let remove = recv_until(&mut reader, "blocklist_remove").await;
    assert_eq!(remove["id"].as_str(), Some(block_id.as_str()));
}

// Blocking a protected (hard-coded guardrail) target is refused → 409 Conflict.
#[tokio::test]
async fn firewall_create_block_protected_target_409() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/firewall/blocks", base_url))
        // Loopback is a tier-1 hard-coded guardrail.
        .json(&json!({ "target": "127.0.0.1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409, "guardrail-protected target → Conflict/409");
}

// Blocking the same canonical target twice → unique-violation → 409 Conflict.
#[tokio::test]
async fn firewall_create_duplicate_block_409() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let first = admin
        .post(format!("{}/api/firewall/blocks", base_url))
        .json(&json!({ "target": "198.51.100.5" }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);

    let dup = admin
        .post(format!("{}/api/firewall/blocks", base_url))
        .json(&json!({ "target": "198.51.100.5" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409, "duplicate target → Conflict/409");
}

// The stats endpoint aggregates total / auto / manual / v4 / v6 counts; after
// two manual IPv4 blocks they reflect total=2, manual=2, auto=0, v4=2, v6=0.
#[tokio::test]
async fn firewall_stats_reflects_created_blocks() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    for ip in ["198.51.100.40", "198.51.100.41"] {
        let resp = admin
            .post(format!("{}/api/firewall/blocks", base_url))
            .json(&json!({ "target": ip }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    let stats: Value = admin
        .get(format!("{}/api/firewall/stats", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats["data"]["total"].as_i64(), Some(2));
    assert_eq!(stats["data"]["manual"].as_i64(), Some(2));
    assert_eq!(stats["data"]["auto"].as_i64(), Some(0));
    assert_eq!(stats["data"]["v4"].as_i64(), Some(2));
    assert_eq!(stats["data"]["v6"].as_i64(), Some(0));
}

// ─────────────────────── geoip / asn: status fields ───────────────────────

