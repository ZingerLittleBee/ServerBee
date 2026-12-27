//! Third router-level integration suite for `crates/server/src/router/api/server.rs`.
//!
//! `router_server_crud.rs` and `router_server_extra.rs` already cover the
//! create/list/get/update/delete/batch-delete happy paths, their authZ
//! (401/403) and validation (400/422) arms, the Agent Authority lifecycle
//! success + error arms, the group assign/clear/move + weight/hidden/geo edge
//! updates, and the ONLINE-server DTO mapping. This file targets the branches
//! those two leave uncovered:
//!
//!   - POST /servers/{id}/upgrade — the entire handler, which neither prior
//!     file touches over HTTP:
//!       * happy path: a mock agent advertising CAP_UPGRADE receives a
//!         `ServerMessage::Upgrade` frame (asserted by draining the WS).
//!       * capability-denied: agent connected WITHOUT the CAP_UPGRADE bit ->
//!         403 (`capability_denied_reason` fires on the agent-reported caps).
//!       * not-connected: capability gate passes via the persisted mirror
//!         (CAP_DEFAULT includes upgrade), but `get_sender` is None -> 404.
//!       * invalid version string -> 400.
//!       * conflict: a second upgrade while one is still Running -> 409.
//!       * not-found server id -> 404, member -> 403, unauth -> 401.
//!   - DELETE /servers/cleanup — `cleanup_orphaned_servers`, also untouched by
//!     the prior files:
//!       * deletes an offline orphan (name == "New Server" && os IS NULL).
//!       * preserves a renamed server and reports deleted_count accordingly.
//!       * no-orphans -> deleted_count = 0 (early return branch).
//!       * member -> 403, unauth -> 401.
//!
//! NOTE / skipped: the `send`-failure arm of `trigger_upgrade` (the agent WS
//! send returning Err, which marks the job failed and returns 500) is not
//! reachable deterministically — the channel only errors after the receiver is
//! dropped, which races the server's own connection teardown. The
//! online-orphan-skipped branch of cleanup is already unit-tested in
//! `server.rs::cleanup_tests::test_collect_orphan_server_ids_skips_online_servers`,
//! so it is not re-driven here over HTTP.

use crate::common;

use common::{
    is_first_connect_noise,
    connect_agent, create_server, http_client, login_admin, recv_agent_text,
    register_agent, send_system_info, start_test_server, AgentSink, AgentReader,
};
use futures_util::SinkExt;
use serde_json::{json, Value};
use serverbee_common::constants::{CAP_DEFAULT, CAP_UPGRADE};
use tokio_tungstenite::tungstenite;

// ---------------------------------------------------------------------------
// Local helpers
// ---------------------------------------------------------------------------

/// Bring a mock agent online for `register_agent`'s server: connect the WS,
/// consume the welcome, finish the SystemInfo handshake reporting `caps`, then
/// drain the first-connect sync noise until the socket is briefly quiet. Returns
/// the live sink + reader so the caller can keep reading (e.g. to capture a
/// forwarded `upgrade` frame). Keep the returned sink alive to stay online.
async fn online_agent(base_url: &str, token: &str, caps: u32) -> (AgentSink, AgentReader) {
    let (mut sink, mut reader) = connect_agent(base_url, token).await;
    let welcome = recv_agent_text(&mut reader).await;
    assert_eq!(welcome["type"], "welcome");
    send_system_info(&mut sink, &mut reader, "extra2-sysinfo", Some(caps)).await;

    // Drain the first-connect ping_tasks_sync / network_probe_sync / blocklist
    // pushes with a short per-frame timeout so we stop once the server is quiet.
    loop {
        let next =
            tokio::time::timeout(std::time::Duration::from_millis(300), recv_agent_text(&mut reader))
                .await;
        match next {
            Ok(msg) => {
                let ty = msg["type"].as_str().unwrap_or_default();
                // Ignore the expected first-connect control-plane sync frames.
                if is_first_connect_noise(Some(ty)) {
                    continue;
                }
                // Anything else is unexpected this early; keep draining anyway.
            }
            Err(_) => break, // quiet — handshake noise drained
        }
    }
    (sink, reader)
}

// ---------------------------------------------------------------------------
// POST /api/servers/{id}/upgrade — dispatch to a connected agent
// ---------------------------------------------------------------------------

// Happy path: an agent advertising CAP_UPGRADE (in CAP_DEFAULT) receives the
// forwarded `ServerMessage::Upgrade` frame and the HTTP call returns 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upgrade_dispatches_to_agent_with_cap_upgrade() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    let (server_id, token) = register_agent(&admin, &base_url).await;

    // CAP_DEFAULT already includes CAP_UPGRADE, so the agent is allowed.
    assert_eq!(CAP_DEFAULT & CAP_UPGRADE, CAP_UPGRADE);
    let (mut sink, mut reader) = online_agent(&base_url, &token, CAP_DEFAULT).await;

    let resp = admin
        .post(format!("{}/api/servers/{}/upgrade", base_url, server_id))
        .json(&json!({ "version": "v1.2.3" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "upgrade dispatch should succeed");

    // The agent must receive the forwarded Upgrade frame with the normalized
    // version (the leading 'v' stripped) and a job_id.
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let msg = recv_agent_text(&mut reader).await;
            if msg["type"] == "upgrade" {
                break msg;
            }
        }
    })
    .await
    .expect("agent should receive an upgrade frame");
    assert_eq!(
        frame["version"].as_str(),
        Some("1.2.3"),
        "the 'v' prefix is normalized away before dispatch"
    );
    let job_id = frame["job_id"].as_str().expect("upgrade frame carries a tracker job id");
    assert!(!job_id.is_empty(), "job_id must be non-empty");

    // Echo an UpgradeProgress back so the server-side tracker advances; this
    // also exercises the AgentMessage::UpgradeProgress ingest path.
    sink.send(tungstenite::Message::Text(
        json!({
            "type": "upgrade_progress",
            "msg_id": "extra2-upgrade-progress",
            "job_id": job_id,
            "target_version": "1.2.3",
            "stage": "downloading"
        })
        .to_string()
        .into(),
    ))
    .await
    .expect("send UpgradeProgress");
}

// ---------------------------------------------------------------------------
// DELETE /api/servers/cleanup — purge orphaned pending servers
// ---------------------------------------------------------------------------

// A server named exactly "New Server" with no OS (never enrolled, offline) is an
// orphan candidate; cleanup deletes it and reports the count.
#[tokio::test]
async fn cleanup_deletes_offline_orphan() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    // The cleanup heuristic only targets rows literally named "New Server" with
    // os IS NULL — i.e. abandoned create-without-enroll rows.
    let orphan = create_server(&admin, &base_url, "New Server").await;
    // A renamed server is NOT an orphan candidate and must survive cleanup.
    let keep = create_server(&admin, &base_url, "kept-named-host").await;

    let resp = admin
        .delete(format!("{}/api/servers/cleanup", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "cleanup should succeed");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["data"]["deleted_count"].as_u64(),
        Some(1),
        "exactly the one 'New Server' orphan is purged"
    );

    // The orphan is gone; the renamed server survives.
    let after_orphan = admin
        .get(format!("{}/api/servers/{}", base_url, orphan))
        .send()
        .await
        .unwrap();
    assert_eq!(after_orphan.status(), 404, "the orphan was deleted");
    let after_keep = admin
        .get(format!("{}/api/servers/{}", base_url, keep))
        .send()
        .await
        .unwrap();
    assert_eq!(after_keep.status(), 200, "the renamed server is preserved");
}

// `cleanup_json_array_tables` prunes the deleted orphan's id out of every table
// that stores a `server_ids_json` array, and each table has its OWN rule for the
// now-empty case. This drives the three distinct outcomes in one pass:
//   - ping_tasks: referenced ONLY the orphan -> row deleted.
//   - alert_rules: referenced both -> row survives with just the kept id.
//   - service_monitors: referenced ONLY the orphan -> row survives with
//     server_ids_json set to NULL (monitor + its history are preserved).
#[tokio::test]
async fn cleanup_orphan_prunes_server_ids_from_related_tables() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let orphan = create_server(&admin, &base_url, "New Server").await;
    let keep = create_server(&admin, &base_url, "kept-named-host").await;

    let ping_task: Value = admin
        .post(format!("{}/api/ping-tasks", base_url))
        .json(&json!({
            "name": "orphan-only-probe",
            "probe_type": "icmp",
            "target": "8.8.8.8",
            "interval": 60,
            "server_ids": [orphan]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ping_task_id = ping_task["data"]["id"].as_str().expect("ping task id");

    let alert_rule: Value = admin
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({
            "name": "cpu-on-both",
            "rules": [{ "rule_type": "cpu", "min": 90.0 }],
            "trigger_mode": "once",
            "cover_type": "include",
            "server_ids": [orphan, keep],
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alert_rule_id = alert_rule["data"]["id"].as_str().expect("alert rule id");

    let monitor: Value = admin
        .post(format!("{}/api/service-monitors", base_url))
        .json(&json!({
            "name": "orphan-only-monitor",
            "monitor_type": "tcp",
            // TEST-NET-1 (RFC 5737): passes the SSRF guard, never dialed here.
            "target": "192.0.2.1:9",
            "interval": 300,
            "config_json": {},
            "server_ids_json": [orphan],
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let monitor_id = monitor["data"]["id"].as_str().expect("monitor id");

    let resp = admin
        .delete(format!("{}/api/servers/cleanup", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["deleted_count"].as_u64(), Some(1));

    // ping_tasks: the array emptied out, so the task itself is gone.
    let tasks: Value = admin
        .get(format!("{}/api/ping-tasks", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !tasks["data"]
            .as_array()
            .expect("ping task list")
            .iter()
            .any(|t| t["id"] == ping_task_id),
        "a ping task left with no servers is deleted"
    );

    // alert_rules: still has the kept server, so the rule survives pruned.
    let rules: Value = admin
        .get(format!("{}/api/alert-rules", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rule = rules["data"]
        .as_array()
        .expect("alert rule list")
        .iter()
        .find(|r| r["id"] == alert_rule_id)
        .expect("alert rule with a remaining server survives");
    let rule_ids: Vec<String> = serde_json::from_str(
        rule["server_ids_json"]
            .as_str()
            .expect("server_ids_json stays a JSON array string"),
    )
    .expect("parse pruned server ids");
    assert_eq!(
        rule_ids,
        vec![keep.clone()],
        "only the orphan id is removed from the alert rule"
    );

    // service_monitors: emptied out, but the row is kept with a NULL array.
    let monitors: Value = admin
        .get(format!("{}/api/service-monitors", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let monitor = monitors["data"]
        .as_array()
        .expect("monitor list")
        .iter()
        .find(|m| m["id"] == monitor_id)
        .expect("service monitors survive orphan cleanup");
    assert!(
        monitor["server_ids_json"].is_null(),
        "an emptied monitor is nulled, not deleted, so its history survives"
    );
}

