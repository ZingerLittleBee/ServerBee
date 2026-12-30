//! `nft` CLI driver. The trait lets tests mock subprocess invocations.

use async_trait::async_trait;
use serverbee_common::firewall::BlockEntry;
use tokio::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum NftError {
    #[error("permission denied — needs root or CAP_NET_ADMIN")]
    PermissionDenied,
    #[error("nft kernel module unavailable")]
    KernelMissing,
    #[error("nft cli not found in PATH")]
    BinaryMissing,
    #[error("{0}")]
    Other(String),
}

#[derive(Copy, Clone, Debug)]
pub enum NftOp {
    AddTable,
    AddSet,
    AddChain,
    AddRule,
    AddElement,
    DeleteElement,
    FlushSet,
    DeleteTable,
}

/// Returns true when stderr indicates the kernel/library considers the
/// requested element to already be in the desired state (EEXIST on add,
/// ENOENT on delete/flush). These are mapped to success by the manager.
pub fn is_idempotent_signal(stderr: &str, op: NftOp) -> bool {
    match op {
        NftOp::AddElement | NftOp::AddTable | NftOp::AddSet | NftOp::AddChain | NftOp::AddRule => {
            stderr.contains("File exists")
        }
        NftOp::DeleteElement | NftOp::FlushSet | NftOp::DeleteTable => {
            stderr.contains("No such file or directory")
        }
    }
}

#[async_trait]
pub trait NftExecutor: Send + Sync {
    async fn run(&self, args: &[&str], op: NftOp) -> Result<(), NftError>;
    async fn list_json(&self, args: &[&str]) -> Result<String, NftError>;
    fn supports_batch(&self) -> bool {
        false
    }
    async fn run_batch(&self, _script: &str, _op: NftOp) -> Result<(), NftError> {
        Err(NftError::Other("batch execution unsupported".to_string()))
    }
}

pub struct CliNftExecutor;

fn classify_nft_output(
    status: std::process::ExitStatus,
    stderr_bytes: &[u8],
    op: NftOp,
) -> Result<(), NftError> {
    if status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(stderr_bytes).to_string();
    if is_idempotent_signal(&stderr, op) {
        return Ok(());
    }
    if stderr.contains("Operation not permitted") {
        return Err(NftError::PermissionDenied);
    }
    if stderr.contains("No such file or directory") {
        return Err(NftError::KernelMissing);
    }
    Err(NftError::Other(
        stderr.lines().next().unwrap_or("nft failed").to_string(),
    ))
}

fn map_spawn_err(e: std::io::Error) -> NftError {
    if matches!(e.kind(), std::io::ErrorKind::NotFound) {
        NftError::BinaryMissing
    } else {
        NftError::Other(e.to_string())
    }
}

#[async_trait]
impl NftExecutor for CliNftExecutor {
    async fn run(&self, args: &[&str], op: NftOp) -> Result<(), NftError> {
        let out = Command::new("nft")
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(map_spawn_err)?;
        classify_nft_output(out.status, &out.stderr, op)
    }

    async fn list_json(&self, args: &[&str]) -> Result<String, NftError> {
        let mut full = vec!["-j", "list"];
        full.extend_from_slice(args);
        let out = Command::new("nft")
            .args(&full)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(map_spawn_err)?;
        if !out.status.success() {
            return Err(NftError::Other(
                String::from_utf8_lossy(&out.stderr).to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    fn supports_batch(&self) -> bool {
        true
    }

    async fn run_batch(&self, script: &str, _op: NftOp) -> Result<(), NftError> {
        use tokio::io::AsyncWriteExt;

        let mut child = Command::new("nft")
            .args(["-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(map_spawn_err)?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(script.as_bytes())
                .await
                .map_err(|e| NftError::Other(e.to_string()))?;
            stdin
                .shutdown()
                .await
                .map_err(|e| NftError::Other(e.to_string()))?;
        }

        let out = child
            .wait_with_output()
            .await
            .map_err(|e| NftError::Other(e.to_string()))?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        if stderr.contains("Operation not permitted") {
            return Err(NftError::PermissionDenied);
        }
        if stderr.contains("No such file or directory") {
            return Err(NftError::KernelMissing);
        }
        Err(NftError::Other(
            stderr
                .lines()
                .next()
                .unwrap_or("nft batch failed")
                .to_string(),
        ))
    }
}

const ENSURE_OBJECTS_BATCH_SCRIPT: &str = "\
add table inet serverbee
add set inet serverbee block_v4 { type ipv4_addr; flags interval; }
add set inet serverbee block_v6 { type ipv6_addr; flags interval; }
add chain inet serverbee input { type filter hook input priority -10; }
";

/// High-level operations the manager calls. Implemented as free functions
/// taking `&dyn NftExecutor` so tests can swap.
pub async fn ensure_resources(exec: &dyn NftExecutor) -> Result<(), NftError> {
    let mut batched_objects = false;
    if exec.supports_batch() {
        match exec
            .run_batch(ENSURE_OBJECTS_BATCH_SCRIPT, NftOp::AddTable)
            .await
        {
            Ok(()) => batched_objects = true,
            Err(
                err @ (NftError::PermissionDenied
                | NftError::BinaryMissing
                | NftError::KernelMissing),
            ) => return Err(err),
            Err(NftError::Other(_)) => {}
        }
    }

    if !batched_objects {
        exec.run(&["add", "table", "inet", "serverbee"], NftOp::AddTable)
            .await?;
        exec.run(
            &[
                "add",
                "set",
                "inet",
                "serverbee",
                "block_v4",
                "{ type ipv4_addr; flags interval; }",
            ],
            NftOp::AddSet,
        )
        .await?;
        exec.run(
            &[
                "add",
                "set",
                "inet",
                "serverbee",
                "block_v6",
                "{ type ipv6_addr; flags interval; }",
            ],
            NftOp::AddSet,
        )
        .await?;
        exec.run(
            &[
                "add",
                "chain",
                "inet",
                "serverbee",
                "input",
                "{ type filter hook input priority -10; }",
            ],
            NftOp::AddChain,
        )
        .await?;
    }

    // Add the two drop rules; `nft add rule` is not idempotent natively, so
    // detect them in the existing ruleset first.
    let listing = exec
        .list_json(&["chain", "inet", "serverbee", "input"])
        .await?;
    let need_v4 = !chain_has_set_drop_rule(&listing, "block_v4");
    let need_v6 = !chain_has_set_drop_rule(&listing, "block_v6");

    if (need_v4 || need_v6) && exec.supports_batch() {
        let mut script = String::new();
        if need_v4 {
            script.push_str("add rule inet serverbee input ip saddr @block_v4 drop\n");
        }
        if need_v6 {
            script.push_str("add rule inet serverbee input ip6 saddr @block_v6 drop\n");
        }
        match exec.run_batch(&script, NftOp::AddRule).await {
            Ok(()) => return Ok(()),
            Err(
                err @ (NftError::PermissionDenied
                | NftError::BinaryMissing
                | NftError::KernelMissing),
            ) => return Err(err),
            Err(NftError::Other(_)) => {}
        }
    }

    if need_v4 {
        exec.run(
            &[
                "add",
                "rule",
                "inet",
                "serverbee",
                "input",
                "ip",
                "saddr",
                "@block_v4",
                "drop",
            ],
            NftOp::AddRule,
        )
        .await?;
    }
    if need_v6 {
        exec.run(
            &[
                "add",
                "rule",
                "inet",
                "serverbee",
                "input",
                "ip6",
                "saddr",
                "@block_v6",
                "drop",
            ],
            NftOp::AddRule,
        )
        .await?;
    }
    Ok(())
}

/// Returns true when the `nft -j list chain ...` output contains a drop rule
/// matching against the named set. Per `libnftables-json(5)`, named set
/// references serialize as JSON string `"right": "@<set_name>"` alongside a
/// `{"drop": null}` verdict statement in the same rule's `expr` array.
/// Parsed structurally instead of via substring matching so reformatted JSON
/// or unrelated string occurrences can't false-positive or false-negative.
fn chain_has_set_drop_rule(listing: &str, set_name: &str) -> bool {
    let v: serde_json::Value = match serde_json::from_str(listing) {
        Ok(v) => v,
        Err(_) => return false, // treat malformed listing as "rule missing" → safe to add
    };
    let Some(items) = v.get("nftables").and_then(|n| n.as_array()) else {
        return false;
    };
    for item in items {
        let Some(rule) = item.get("rule") else {
            continue;
        };
        let Some(expr) = rule.get("expr").and_then(|e| e.as_array()) else {
            continue;
        };
        let mut matches_set = false;
        let mut has_drop = false;
        for stmt in expr {
            if let Some(m) = stmt.get("match") {
                let op_ok = m
                    .get("op")
                    .and_then(|o| o.as_str())
                    .is_none_or(|op| op == "==" || op == "in");
                let right_matches = m
                    .get("right")
                    .and_then(|r| r.as_str())
                    .and_then(|s| s.strip_prefix('@'))
                    == Some(set_name);
                if op_ok && right_matches {
                    matches_set = true;
                }
            }
            if stmt.get("drop").is_some() {
                has_drop = true;
            }
        }
        if matches_set && has_drop {
            return true;
        }
    }
    false
}

pub async fn add_element(exec: &dyn NftExecutor, entry: &BlockEntry) -> Result<(), NftError> {
    let set = if entry.family == 4 {
        "block_v4"
    } else {
        "block_v6"
    };
    let arg = format!("{{ {} }}", entry.target);
    exec.run(
        &["add", "element", "inet", "serverbee", set, &arg],
        NftOp::AddElement,
    )
    .await
}

pub async fn delete_element(exec: &dyn NftExecutor, entry: &BlockEntry) -> Result<(), NftError> {
    let set = if entry.family == 4 {
        "block_v4"
    } else {
        "block_v6"
    };
    let arg = format!("{{ {} }}", entry.target);
    exec.run(
        &["delete", "element", "inet", "serverbee", set, &arg],
        NftOp::DeleteElement,
    )
    .await
}

fn partition_unique_targets<'a>(entries: &[&'a BlockEntry]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut seen_v4 = std::collections::HashSet::new();
    let mut seen_v6 = std::collections::HashSet::new();
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for entry in entries {
        let target = entry.target.as_str();
        if entry.family == 4 {
            if seen_v4.insert(target) {
                v4.push(target);
            }
        } else if seen_v6.insert(target) {
            v6.push(target);
        }
    }
    (v4, v6)
}

fn build_element_batch_script(verb: &str, entries: &[&BlockEntry]) -> String {
    let (v4, v6) = partition_unique_targets(entries);
    let mut script = String::new();
    if !v4.is_empty() {
        script.push_str(verb);
        script.push_str(" element inet serverbee block_v4 { ");
        script.push_str(&v4.join(", "));
        script.push_str(" }\n");
    }
    if !v6.is_empty() {
        script.push_str(verb);
        script.push_str(" element inet serverbee block_v6 { ");
        script.push_str(&v6.join(", "));
        script.push_str(" }\n");
    }
    script
}

/// Build an atomic, idempotent `nft -f -` script that replaces the full
/// contents of both `block_v4` and `block_v6` sets.
///
/// Running `flush set` followed by `add element` inside a single `nft -f -`
/// transaction is committed atomically by nf_tables: there is no unprotected
/// window, already-present elements never trigger `EEXIST`, stale/orphan
/// elements are removed in the same transaction, and any error rolls back the
/// flush automatically.
fn build_replace_elements_batch_script(entries: &[&BlockEntry]) -> String {
    let (v4, v6) = partition_unique_targets(entries);
    let mut script =
        String::from("flush set inet serverbee block_v4\nflush set inet serverbee block_v6\n");
    if !v4.is_empty() {
        script.push_str("add element inet serverbee block_v4 { ");
        script.push_str(&v4.join(", "));
        script.push_str(" }\n");
    }
    if !v6.is_empty() {
        script.push_str("add element inet serverbee block_v6 { ");
        script.push_str(&v6.join(", "));
        script.push_str(" }\n");
    }
    script
}

pub async fn replace_elements_batch(
    exec: &dyn NftExecutor,
    entries: &[&BlockEntry],
) -> Result<(), NftError> {
    let script = build_replace_elements_batch_script(entries);
    exec.run_batch(&script, NftOp::AddElement).await
}

pub async fn delete_elements_batch(
    exec: &dyn NftExecutor,
    entries: &[&BlockEntry],
) -> Result<(), NftError> {
    if entries.is_empty() {
        return Ok(());
    }
    let script = build_element_batch_script("delete", entries);
    exec.run_batch(&script, NftOp::DeleteElement).await
}

pub async fn unconditional_wipe(exec: &dyn NftExecutor) -> Result<(), NftError> {
    let _ = exec
        .run(
            &["flush", "set", "inet", "serverbee", "block_v4"],
            NftOp::FlushSet,
        )
        .await;
    let _ = exec
        .run(
            &["flush", "set", "inet", "serverbee", "block_v6"],
            NftOp::FlushSet,
        )
        .await;
    // Delete the whole table so a fresh resource bootstrap happens next time.
    exec.run(
        &["delete", "table", "inet", "serverbee"],
        NftOp::DeleteTable,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct MockExec {
        calls: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl NftExecutor for MockExec {
        async fn run(&self, args: &[&str], _op: NftOp) -> Result<(), NftError> {
            self.calls
                .lock()
                .await
                .push(args.iter().map(|s| s.to_string()).collect());
            Ok(())
        }
        async fn list_json(&self, _args: &[&str]) -> Result<String, NftError> {
            // Pretend the chain has no rules yet (real nft shape).
            Ok(r#"{"nftables":[]}"#.into())
        }
    }

    #[tokio::test]
    async fn ensure_resources_runs_all_steps() {
        let exec = MockExec::default();
        ensure_resources(&exec).await.unwrap();
        let calls = exec.calls.lock().await;
        let has = |needle: &str| calls.iter().any(|c| c.join(" ").contains(needle));
        assert!(has("add table inet serverbee"));
        assert!(has("add set inet serverbee block_v4"));
        assert!(has("add chain inet serverbee input"));
        assert!(has("add rule inet serverbee input ip saddr @block_v4 drop"));
    }

    #[tokio::test]
    async fn add_element_v4_uses_v4_set() {
        let exec = MockExec::default();
        let entry = BlockEntry {
            id: "x".into(),
            target: "1.2.3.4/32".into(),
            family: 4,
        };
        add_element(&exec, &entry).await.unwrap();
        let calls = exec.calls.lock().await;
        let joined = calls[0].join(" ");
        assert!(joined.contains("block_v4"));
        assert!(joined.contains("1.2.3.4/32"));
    }

    #[test]
    fn eexist_classified_as_idempotent_add() {
        assert!(is_idempotent_signal(
            "Error: File exists",
            NftOp::AddElement
        ));
    }

    #[test]
    fn enoent_classified_as_idempotent_delete() {
        assert!(is_idempotent_signal(
            "Error: No such file or directory",
            NftOp::DeleteElement
        ));
    }

    #[test]
    fn chain_has_set_drop_rule_detects_rule() {
        let listing = r#"{"nftables":[
            {"metainfo":{"version":"1.0.9","json_schema_version":1}},
            {"chain":{"family":"inet","table":"serverbee","name":"input","handle":1,"type":"filter","hook":"input","prio":-10,"policy":"accept"}},
            {"rule":{"family":"inet","table":"serverbee","chain":"input","handle":4,"expr":[
                {"match":{"op":"==","left":{"payload":{"protocol":"ip","field":"saddr"}},"right":"@block_v4"}},
                {"drop":null}
            ]}}
        ]}"#;
        assert!(super::chain_has_set_drop_rule(listing, "block_v4"));
        assert!(!super::chain_has_set_drop_rule(listing, "block_v6"));
    }

    #[test]
    fn chain_has_set_drop_rule_handles_empty() {
        assert!(!super::chain_has_set_drop_rule(
            r#"{"nftables":[]}"#,
            "block_v4"
        ));
    }

    #[test]
    fn chain_has_set_drop_rule_handles_malformed() {
        assert!(!super::chain_has_set_drop_rule("not json", "block_v4"));
    }

    // ----- is_idempotent_signal branch coverage -----

    #[test]
    fn add_op_without_file_exists_is_not_idempotent() {
        // Add op but stderr is some other failure → must NOT be treated as
        // already-in-desired-state.
        assert!(!is_idempotent_signal(
            "Error: Operation not permitted",
            NftOp::AddElement
        ));
    }

    #[test]
    fn delete_op_with_enoent_is_idempotent_for_all_delete_variants() {
        assert!(is_idempotent_signal(
            "Error: No such file or directory",
            NftOp::FlushSet
        ));
        assert!(is_idempotent_signal(
            "Error: No such file or directory",
            NftOp::DeleteTable
        ));
    }

    #[test]
    fn delete_op_with_file_exists_is_not_idempotent() {
        // ENOENT is the only idempotent signal for delete ops; a stray
        // "File exists" must not be mistaken for one.
        assert!(!is_idempotent_signal(
            "Error: File exists",
            NftOp::DeleteElement
        ));
    }

    #[test]
    fn add_table_set_chain_rule_share_eexist_signal() {
        assert!(is_idempotent_signal("File exists", NftOp::AddTable));
        assert!(is_idempotent_signal("File exists", NftOp::AddSet));
        assert!(is_idempotent_signal("File exists", NftOp::AddChain));
        assert!(is_idempotent_signal("File exists", NftOp::AddRule));
    }

    // ----- element op family selection -----

    #[tokio::test]
    async fn add_element_v6_uses_v6_set() {
        let exec = MockExec::default();
        let entry = BlockEntry {
            id: "y".into(),
            target: "2001:db8::/32".into(),
            family: 6,
        };
        add_element(&exec, &entry).await.unwrap();
        let calls = exec.calls.lock().await;
        let joined = calls[0].join(" ");
        assert!(joined.contains("block_v6"));
        assert!(joined.contains("2001:db8::/32"));
        assert!(joined.contains("add element inet serverbee"));
    }

    #[tokio::test]
    async fn delete_element_v4_uses_v4_set() {
        let exec = MockExec::default();
        let entry = BlockEntry {
            id: "z".into(),
            target: "5.6.7.8/32".into(),
            family: 4,
        };
        delete_element(&exec, &entry).await.unwrap();
        let calls = exec.calls.lock().await;
        let joined = calls[0].join(" ");
        assert!(joined.contains("delete element inet serverbee block_v4"));
        assert!(joined.contains("5.6.7.8/32"));
    }

    #[tokio::test]
    async fn delete_element_v6_uses_v6_set() {
        let exec = MockExec::default();
        let entry = BlockEntry {
            id: "z".into(),
            target: "2001:db8::1/128".into(),
            family: 6,
        };
        delete_element(&exec, &entry).await.unwrap();
        let calls = exec.calls.lock().await;
        let joined = calls[0].join(" ");
        assert!(joined.contains("delete element inet serverbee block_v6"));
    }

    // ----- unconditional_wipe -----

    #[tokio::test]
    async fn unconditional_wipe_flushes_both_sets_then_deletes_table() {
        let exec = MockExec::default();
        unconditional_wipe(&exec).await.unwrap();
        let calls = exec.calls.lock().await;
        let has = |needle: &str| calls.iter().any(|c| c.join(" ").contains(needle));
        assert!(has("flush set inet serverbee block_v4"));
        assert!(has("flush set inet serverbee block_v6"));
        assert!(has("delete table inet serverbee"));
        // delete table must be the final call.
        assert!(calls.last().unwrap().join(" ").contains("delete table"));
    }

    // ----- ensure_resources when drop rules already exist -----

    /// Mock whose `list_json` reports both drop rules already present using the
    /// real `libnftables-json(5)` schema, so `ensure_resources` must SKIP both
    /// `add rule` invocations.
    #[derive(Default)]
    struct RulesPresentExec {
        calls: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl NftExecutor for RulesPresentExec {
        async fn run(&self, args: &[&str], _op: NftOp) -> Result<(), NftError> {
            self.calls
                .lock()
                .await
                .push(args.iter().map(|s| s.to_string()).collect());
            Ok(())
        }
        async fn list_json(&self, _args: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[
                {"metainfo":{"version":"1.0.9","json_schema_version":1}},
                {"chain":{"family":"inet","table":"serverbee","name":"input","handle":1}},
                {"rule":{"expr":[{"match":{"op":"==","left":{"payload":{"protocol":"ip","field":"saddr"}},"right":"@block_v4"}},{"drop":null}]}},
                {"rule":{"expr":[{"match":{"op":"==","left":{"payload":{"protocol":"ip6","field":"saddr"}},"right":"@block_v6"}},{"drop":null}]}}
            ]}"#
            .into())
        }
    }

    #[tokio::test]
    async fn ensure_resources_skips_existing_drop_rules() {
        let exec = RulesPresentExec::default();
        ensure_resources(&exec).await.unwrap();
        let calls = exec.calls.lock().await;
        let added_rule = calls.iter().any(|c| c.join(" ").contains("add rule"));
        assert!(
            !added_rule,
            "drop rules already present must not be re-added"
        );
        // Table/set/chain bootstrap still happens.
        assert!(
            calls
                .iter()
                .any(|c| c.join(" ").contains("add table inet serverbee"))
        );
    }

    // ----- chain_has_set_drop_rule structural parsing edge cases -----

    #[test]
    fn chain_has_set_drop_rule_item_without_rule_is_skipped() {
        // First item has no "rule" key (e.g. a "table"/"chain" metadata item),
        // second carries the matching drop rule.
        let listing = r#"{"nftables":[
            {"table":{"name":"serverbee"}},
            {"rule":{"expr":[{"match":{"op":"==","right":"@block_v4"}},{"drop":null}]}}
        ]}"#;
        assert!(super::chain_has_set_drop_rule(listing, "block_v4"));
    }

    #[test]
    fn chain_has_set_drop_rule_requires_drop_verdict() {
        // A rule matching @block_v4 with accept or log (no drop) must not count.
        let accept_rule = r#"{"nftables":[{"rule":{"expr":[{"match":{"op":"==","right":"@block_v4"}},{"accept":null}]}}]}"#;
        assert!(!super::chain_has_set_drop_rule(accept_rule, "block_v4"));

        let log_only = r#"{"nftables":[{"rule":{"expr":[{"match":{"op":"==","right":"@block_v4"}},{"log":{"prefix":"sb"}}]}}]}"#;
        assert!(!super::chain_has_set_drop_rule(log_only, "block_v4"));
    }

    #[test]
    fn chain_has_set_drop_rule_requires_match_and_drop_in_same_rule() {
        let split_rules = r#"{"nftables":[
            {"rule":{"expr":[{"match":{"op":"==","right":"@block_v4"}},{"log":{"prefix":"sb"}}]}},
            {"rule":{"expr":[{"drop":null}]}}
        ]}"#;
        assert!(!super::chain_has_set_drop_rule(split_rules, "block_v4"));
    }

    #[test]
    fn chain_has_set_drop_rule_rejects_negated_match_and_legacy_object_shape() {
        let negated = r#"{"nftables":[{"rule":{"expr":[{"match":{"op":"!=","right":"@block_v4"}},{"drop":null}]}}]}"#;
        assert!(!super::chain_has_set_drop_rule(negated, "block_v4"));

        // Anonymous set JSON object is not how libnftables serializes named sets.
        let wrong_schema = r#"{"nftables":[{"rule":{"expr":[{"match":{"op":"==","right":{"set":"block_v4"}}},{"drop":null}]}}]}"#;
        assert!(!super::chain_has_set_drop_rule(wrong_schema, "block_v4"));
    }

    #[test]
    fn chain_has_set_drop_rule_allows_counter_before_drop() {
        let with_counter = r#"{"nftables":[{"rule":{"expr":[
            {"match":{"op":"==","left":{"payload":{"protocol":"ip","field":"saddr"}},"right":"@block_v4"}},
            {"counter":{"packets":3,"bytes":180}},
            {"drop":null}
        ]}}]}"#;
        assert!(super::chain_has_set_drop_rule(with_counter, "block_v4"));
    }

    #[test]
    fn replace_elements_batch_script_flushes_sets_and_deduplicates_targets() {
        let e1 = BlockEntry {
            id: "1".into(),
            target: "198.51.100.1/32".into(),
            family: 4,
        };
        let e2 = BlockEntry {
            id: "2".into(),
            target: "198.51.100.1/32".into(),
            family: 4,
        };
        let e3 = BlockEntry {
            id: "3".into(),
            target: "2001:db8::1/128".into(),
            family: 6,
        };
        let script = build_replace_elements_batch_script(&[&e1, &e2, &e3]);
        assert_eq!(
            script,
            "flush set inet serverbee block_v4\n\
             flush set inet serverbee block_v6\n\
             add element inet serverbee block_v4 { 198.51.100.1/32 }\n\
             add element inet serverbee block_v6 { 2001:db8::1/128 }\n"
        );

        let empty_script = build_replace_elements_batch_script(&[]);
        assert_eq!(
            empty_script,
            "flush set inet serverbee block_v4\nflush set inet serverbee block_v6\n"
        );
    }

    #[derive(Default)]
    struct BatchMockExec {
        batches: Mutex<Vec<String>>,
        runs: Mutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl NftExecutor for BatchMockExec {
        async fn run(&self, args: &[&str], _op: NftOp) -> Result<(), NftError> {
            self.runs
                .lock()
                .await
                .push(args.iter().map(|s| s.to_string()).collect());
            Ok(())
        }
        async fn list_json(&self, _args: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[]}"#.into())
        }
        fn supports_batch(&self) -> bool {
            true
        }
        async fn run_batch(&self, script: &str, _op: NftOp) -> Result<(), NftError> {
            self.batches.lock().await.push(script.to_string());
            Ok(())
        }
    }

    #[tokio::test]
    async fn ensure_resources_batches_objects_and_drop_rules_when_supported() {
        let exec = BatchMockExec::default();
        ensure_resources(&exec).await.unwrap();
        let batches = exec.batches.lock().await;
        let runs = exec.runs.lock().await;
        assert!(
            runs.is_empty(),
            "batch executor should avoid individual nft forks"
        );
        assert_eq!(batches.len(), 2);
        assert!(batches[0].contains("add table inet serverbee"));
        assert!(batches[0].contains("add set inet serverbee block_v4"));
        assert!(batches[0].contains("add set inet serverbee block_v6"));
        assert!(batches[0].contains("add chain inet serverbee input"));
        assert!(batches[1].contains("add rule inet serverbee input ip saddr @block_v4 drop"));
        assert!(batches[1].contains("add rule inet serverbee input ip6 saddr @block_v6 drop"));
    }
}
