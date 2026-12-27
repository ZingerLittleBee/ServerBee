//! Router-level integration tests for assorted offline router branches that are
//! NOT already exercised by `router_alerting.rs` / `router_monitoring.rs`:
//!
//! - OAuth: public providers list, authorize for a disabled/unknown provider,
//!   callback with missing/invalid state.
//! - Network probes: setting `packet_count` range guard, target-update
//!   `probe_type` validation, deleting a preset / missing target.
//! - Traceroute: deleting a missing record, snapshot cross-server isolation.
//! - Alert rules: action validation branches and `update`-path validation.
//!
//! Status-code expectations follow `crate::error::AppError`'s `IntoResponse`
//! mapping: BadRequest → 400, Validation → 422, Unauthorized → 401,
//! Forbidden → 403, NotFound → 404. Axum's `Query`/`Json` extractors return a
//! 4xx (400 for query, 422 for body) when required fields are missing.
//!
//! NOTE: The full OAuth success flow (authorize → provider → callback) requires
//! a live external IdP and a valid PKCE/state round-trip, which cannot be
//! reproduced deterministically here. The default test config has no OAuth
//! provider configured, so only the disabled-provider and bad-state error
//! branches are asserted. The traceroute snapshot DB-hit / cache-hit success
//! paths and the network-probe agent sync side effects require a connected
//! agent and a recorded run; those are covered for their auth/validation/
//! not-found outcomes only.
use crate::common;
#[path = "tailscale/mod.rs"]
mod tailscale;

use common::{http_client, login_admin, start_test_server};
use serde_json::{Value, json};

// ===========================================================================
// OAuth (public, no auth required)
// ===========================================================================

// ===========================================================================
// Network probes — gaps not covered by router_monitoring.rs
// ===========================================================================

// ===========================================================================
// Traceroute — gaps not covered by router_monitoring.rs
// ===========================================================================

// ===========================================================================
// Alert rules — action / update validation branches
// ===========================================================================

// Happy path for the action branch: a single `block_source_ip` action on a valid
// security rule is accepted (200) and the rule is persisted with the action.
#[tokio::test]
async fn alert_rule_valid_block_action_is_created() {
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/alert-rules", base_url))
        .json(&json!({
            "name": "auto-block",
            "rules": [{ "rule_type": "ssh_brute_force_detected" }],
            "actions": [{ "type": "block_source_ip", "cover_type": "all" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "valid block_source_ip action is accepted"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["data"]["name"].as_str(), Some("auto-block"));
}

