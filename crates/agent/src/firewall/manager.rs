//! Top-level firewall state machine: holds the desired blocklist mirror,
//! routes `ServerMessage::Blocklist*` to `nft`, and emits acks back via
//! the reporter.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use serverbee_common::firewall::{BlockEntry, BlocklistAckItem, BlocklistEntryState};
use serverbee_common::protocol::{AgentMessage, ServerMessage};
use tokio::sync::Mutex;

use crate::firewall::guardrail;
use crate::firewall::nft::{self, NftExecutor};

pub struct FirewallManager {
    /// Entries the agent has confirmed are in the kernel nft set.
    desired: Mutex<HashMap<String, BlockEntry>>,
    /// Resource-bootstrap state.
    nft_ready: Mutex<bool>,
    external_ip: Mutex<Option<IpAddr>>,
    executor: Arc<dyn NftExecutor>,
}

impl FirewallManager {
    pub fn new(executor: Arc<dyn NftExecutor>) -> Self {
        Self {
            desired: Mutex::new(HashMap::new()),
            nft_ready: Mutex::new(false),
            external_ip: Mutex::new(None),
            executor,
        }
    }

    pub async fn set_external_ip(&self, ip: Option<IpAddr>) {
        *self.external_ip.lock().await = ip;
    }

    /// Single entry point dispatched from the agent reporter loop.
    pub async fn handle(&self, msg: ServerMessage) -> Option<AgentMessage> {
        match msg {
            ServerMessage::BlocklistReset => Some(self.handle_reset().await),
            ServerMessage::BlocklistSync { entries } => Some(self.handle_sync(entries).await),
            ServerMessage::BlocklistAdd { entry } => Some(self.handle_add(entry).await),
            ServerMessage::BlocklistRemove { id } => Some(self.handle_remove(id).await),
            _ => None,
        }
    }

    async fn handle_reset(&self) -> AgentMessage {
        // Honored regardless of local capability — the kernel may still hold
        // stale rules from a previous capability=on window.
        match nft::unconditional_wipe(&*self.executor).await {
            Ok(()) => {
                self.desired.lock().await.clear();
                *self.nft_ready.lock().await = false;
                AgentMessage::BlocklistResetAck {
                    ok: true,
                    reason: None,
                }
            }
            Err(e) => AgentMessage::BlocklistResetAck {
                ok: false,
                reason: Some(e.to_string()),
            },
        }
    }

    async fn ensure_ready(&self) -> Result<(), String> {
        let mut g = self.nft_ready.lock().await;
        if *g {
            return Ok(());
        }
        nft::ensure_resources(&*self.executor)
            .await
            .map_err(|e| e.to_string())?;
        *g = true;
        Ok(())
    }

    async fn handle_sync(&self, entries: Vec<BlockEntry>) -> AgentMessage {
        if let Err(reason) = self.ensure_ready().await {
            // Whole pipeline broken — ack every entry as Failed.
            let results = entries
                .into_iter()
                .map(|e| BlocklistAckItem {
                    id: e.id,
                    state: BlocklistEntryState::Failed,
                    reason: Some(reason.clone()),
                })
                .collect();
            return AgentMessage::BlocklistAck { results };
        }

        let incoming: HashMap<String, BlockEntry> =
            entries.into_iter().map(|e| (e.id.clone(), e)).collect();

        let to_remove: Vec<BlockEntry> = {
            let g = self.desired.lock().await;
            g.values()
                .filter(|e| !incoming.contains_key(&e.id))
                .cloned()
                .collect()
        };

        let mut results = Vec::new();
        let own_ip = *self.external_ip.lock().await;
        let mut valid_adds: Vec<&BlockEntry> = Vec::with_capacity(incoming.len());

        for e in incoming.values() {
            if let Err(r) = guardrail::check(&e.target, own_ip) {
                self.desired.lock().await.remove(&e.id);
                results.push(BlocklistAckItem {
                    id: e.id.clone(),
                    state: BlocklistEntryState::Failed,
                    reason: Some(r),
                });
            } else {
                valid_adds.push(e);
            }
        }

        if self.executor.supports_batch() {
            match nft::replace_elements_batch(&*self.executor, &valid_adds).await {
                Ok(()) => {
                    let mut desired = self.desired.lock().await;
                    desired.clear();
                    for e in valid_adds {
                        desired.insert(e.id.clone(), e.clone());
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Present,
                            reason: None,
                        });
                    }
                    for e in &to_remove {
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Absent,
                            reason: None,
                        });
                    }
                    return AgentMessage::BlocklistAck { results };
                }
                Err(
                    err @ (nft::NftError::PermissionDenied
                    | nft::NftError::BinaryMissing
                    | nft::NftError::KernelMissing),
                ) => {
                    let reason = err.to_string();
                    for e in valid_adds {
                        self.desired.lock().await.remove(&e.id);
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Failed,
                            reason: Some(reason.clone()),
                        });
                    }
                    for e in &to_remove {
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Failed,
                            reason: Some(reason.clone()),
                        });
                    }
                    return AgentMessage::BlocklistAck { results };
                }
                Err(nft::NftError::Other(err)) => {
                    tracing::warn!(
                        error = %err,
                        "Atomic nft batch sync failed; falling back to per-entry reconciliation"
                    );
                }
            }
        }

        for e in valid_adds {
            match nft::add_element(&*self.executor, e).await {
                Ok(()) => {
                    self.desired.lock().await.insert(e.id.clone(), e.clone());
                    results.push(BlocklistAckItem {
                        id: e.id.clone(),
                        state: BlocklistEntryState::Present,
                        reason: None,
                    });
                }
                Err(err) => {
                    self.desired.lock().await.remove(&e.id);
                    results.push(BlocklistAckItem {
                        id: e.id.clone(),
                        state: BlocklistEntryState::Failed,
                        reason: Some(err.to_string()),
                    });
                }
            }
        }

        let remove_refs: Vec<&BlockEntry> = to_remove.iter().collect();
        let batch_delete_ok = self.executor.supports_batch()
            && remove_refs.len() > 1
            && nft::delete_elements_batch(&*self.executor, &remove_refs)
                .await
                .is_ok();

        if batch_delete_ok {
            let mut desired = self.desired.lock().await;
            for e in &to_remove {
                desired.remove(&e.id);
                results.push(BlocklistAckItem {
                    id: e.id.clone(),
                    state: BlocklistEntryState::Absent,
                    reason: None,
                });
            }
        } else {
            for e in &to_remove {
                match nft::delete_element(&*self.executor, e).await {
                    Ok(()) => {
                        self.desired.lock().await.remove(&e.id);
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Absent,
                            reason: None,
                        });
                    }
                    Err(err) => {
                        results.push(BlocklistAckItem {
                            id: e.id.clone(),
                            state: BlocklistEntryState::Failed,
                            reason: Some(err.to_string()),
                        });
                    }
                }
            }
        }

        AgentMessage::BlocklistAck { results }
    }

    async fn handle_add(&self, entry: BlockEntry) -> AgentMessage {
        if let Err(reason) = self.ensure_ready().await {
            return AgentMessage::BlocklistAck {
                results: vec![BlocklistAckItem {
                    id: entry.id,
                    state: BlocklistEntryState::Failed,
                    reason: Some(reason),
                }],
            };
        }
        let own_ip = *self.external_ip.lock().await;
        if let Err(r) = guardrail::check(&entry.target, own_ip) {
            return AgentMessage::BlocklistAck {
                results: vec![BlocklistAckItem {
                    id: entry.id,
                    state: BlocklistEntryState::Failed,
                    reason: Some(r),
                }],
            };
        }
        match nft::add_element(&*self.executor, &entry).await {
            Ok(()) => {
                let id = entry.id.clone();
                self.desired.lock().await.insert(entry.id.clone(), entry);
                AgentMessage::BlocklistAck {
                    results: vec![BlocklistAckItem {
                        id,
                        state: BlocklistEntryState::Present,
                        reason: None,
                    }],
                }
            }
            Err(e) => AgentMessage::BlocklistAck {
                results: vec![BlocklistAckItem {
                    id: entry.id,
                    state: BlocklistEntryState::Failed,
                    reason: Some(e.to_string()),
                }],
            },
        }
    }

    async fn handle_remove(&self, id: String) -> AgentMessage {
        let entry = self.desired.lock().await.get(&id).cloned();
        let Some(entry) = entry else {
            return AgentMessage::BlocklistAck {
                results: vec![BlocklistAckItem {
                    id,
                    state: BlocklistEntryState::Absent,
                    reason: None,
                }],
            };
        };
        match nft::delete_element(&*self.executor, &entry).await {
            Ok(()) => {
                self.desired.lock().await.remove(&id);
                AgentMessage::BlocklistAck {
                    results: vec![BlocklistAckItem {
                        id,
                        state: BlocklistEntryState::Absent,
                        reason: None,
                    }],
                }
            }
            Err(e) => AgentMessage::BlocklistAck {
                results: vec![BlocklistAckItem {
                    id,
                    state: BlocklistEntryState::Failed,
                    reason: Some(e.to_string()),
                }],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firewall::nft::{NftError, NftOp};
    use async_trait::async_trait;
    use std::sync::Arc;

    struct OkExec;
    #[async_trait]
    impl NftExecutor for OkExec {
        async fn run(&self, _: &[&str], _: NftOp) -> Result<(), NftError> {
            Ok(())
        }
        async fn list_json(&self, _: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[]}"#.into())
        }
    }

    fn entry(id: &str, target: &str, family: u8) -> BlockEntry {
        BlockEntry {
            id: id.into(),
            target: target.into(),
            family,
        }
    }

    #[tokio::test]
    async fn add_success_inserts_into_desired() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        let ack = mgr.handle_add(entry("b1", "1.2.3.4/32", 4)).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].state, BlocklistEntryState::Present);
            }
            _ => panic!("expected ack"),
        }
        assert!(mgr.desired.lock().await.contains_key("b1"));
    }

    #[tokio::test]
    async fn guardrail_blocks_loopback() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        let ack = mgr.handle_add(entry("b1", "127.0.0.1/32", 4)).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results[0].state, BlocklistEntryState::Failed);
                assert!(results[0].reason.as_ref().unwrap().contains("guardrail"));
            }
            _ => panic!(),
        }
    }

    // ----- additional executor mocks -----

    /// Fails on the first resource-bootstrap call (`add table`), so
    /// `ensure_resources` / `ensure_ready` returns Err for every caller.
    struct FailEnsure;
    #[async_trait]
    impl NftExecutor for FailEnsure {
        async fn run(&self, _args: &[&str], op: NftOp) -> Result<(), NftError> {
            if matches!(op, NftOp::AddTable) {
                Err(NftError::PermissionDenied)
            } else {
                Ok(())
            }
        }
        async fn list_json(&self, _: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[]}"#.into())
        }
    }

    /// Fails only on element deletion; everything else (bootstrap, add) is OK.
    struct FailDelete;
    #[async_trait]
    impl NftExecutor for FailDelete {
        async fn run(&self, _args: &[&str], op: NftOp) -> Result<(), NftError> {
            if matches!(op, NftOp::DeleteElement) {
                Err(NftError::KernelMissing)
            } else {
                Ok(())
            }
        }
        async fn list_json(&self, _: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[]}"#.into())
        }
    }

    // ----- handle() dispatch -----

    #[tokio::test]
    async fn handle_dispatches_add() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        let out = mgr
            .handle(ServerMessage::BlocklistAdd {
                entry: entry("d1", "1.2.3.4/32", 4),
            })
            .await;
        assert!(matches!(out, Some(AgentMessage::BlocklistAck { .. })));
    }

    #[tokio::test]
    async fn handle_dispatches_reset() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        let out = mgr.handle(ServerMessage::BlocklistReset).await;
        assert!(matches!(
            out,
            Some(AgentMessage::BlocklistResetAck { ok: true, .. })
        ));
    }

    // ----- reset failure path -----

    // ----- ensure_ready failure surfaces in add & sync -----

    #[tokio::test]
    async fn add_fails_when_resources_cannot_bootstrap() {
        let mgr = FirewallManager::new(Arc::new(FailEnsure));
        let ack = mgr.handle_add(entry("b1", "1.2.3.4/32", 4)).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results[0].state, BlocklistEntryState::Failed);
                assert!(results[0].reason.is_some());
            }
            _ => panic!(),
        }
        assert!(!*mgr.nft_ready.lock().await);
    }

    #[tokio::test]
    async fn sync_fails_all_entries_when_resources_cannot_bootstrap() {
        let mgr = FirewallManager::new(Arc::new(FailEnsure));
        let entries = vec![entry("a", "1.1.1.1/32", 4), entry("b", "2.2.2.2/32", 4)];
        let ack = mgr.handle_sync(entries).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results.len(), 2);
                assert!(
                    results
                        .iter()
                        .all(|r| r.state == BlocklistEntryState::Failed)
                );
            }
            _ => panic!(),
        }
    }

    // ----- handle_remove success + failure -----

    #[tokio::test]
    async fn remove_known_id_acks_absent_and_drops_desired() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        mgr.handle_add(entry("b1", "1.2.3.4/32", 4)).await;
        assert!(mgr.desired.lock().await.contains_key("b1"));
        let ack = mgr.handle_remove("b1".into()).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results[0].state, BlocklistEntryState::Absent);
            }
            _ => panic!(),
        }
        assert!(!mgr.desired.lock().await.contains_key("b1"));
    }

    // ----- sync: guardrail-blocked incoming entry -----

    #[tokio::test]
    async fn sync_marks_guardrail_blocked_entry_failed() {
        let mgr = FirewallManager::new(Arc::new(OkExec));
        let ack = mgr
            .handle_sync(vec![
                entry("ok", "1.1.1.1/32", 4),
                entry("bad", "127.0.0.1/32", 4),
            ])
            .await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                let bad = results.iter().find(|r| r.id == "bad").unwrap();
                assert_eq!(bad.state, BlocklistEntryState::Failed);
                assert!(bad.reason.as_ref().unwrap().contains("guardrail"));
                let ok = results.iter().find(|r| r.id == "ok").unwrap();
                assert_eq!(ok.state, BlocklistEntryState::Present);
            }
            _ => panic!(),
        }
        let g = mgr.desired.lock().await;
        assert!(!g.contains_key("bad"));
        assert!(g.contains_key("ok"));
    }

    // ----- sync: orphan deletion failure keeps desired -----

    #[tokio::test]
    async fn sync_orphan_delete_failure_keeps_desired_for_retry() {
        let mgr = FirewallManager::new(Arc::new(FailDelete));
        // Bootstrap succeeds (FailDelete only fails DeleteElement), so seed an
        // entry via desired directly, mark ready, then sync it away.
        *mgr.nft_ready.lock().await = true;
        mgr.desired
            .lock()
            .await
            .insert("orphan".into(), entry("orphan", "9.9.9.9/32", 4));
        let ack = mgr.handle_sync(vec![entry("new", "1.1.1.1/32", 4)]).await;
        match ack {
            AgentMessage::BlocklistAck { results } => {
                let orphan = results.iter().find(|r| r.id == "orphan").unwrap();
                assert_eq!(orphan.state, BlocklistEntryState::Failed);
            }
            _ => panic!(),
        }
        // Orphan kept because its kernel delete failed; new entry present.
        let g = mgr.desired.lock().await;
        assert!(g.contains_key("orphan"));
        assert!(g.contains_key("new"));
    }

    /// Stateful nft executor that mimics real nf_tables interval-set EEXIST
    /// semantics: `add element` fails with "File exists" if any element is
    /// already in the set unless `flush set` cleared it in the same batch.
    #[derive(Default)]
    struct StatefulEexistNftExec {
        v4: Mutex<std::collections::HashSet<String>>,
        v6: Mutex<std::collections::HashSet<String>>,
        batch_calls: Mutex<usize>,
        single_calls: Mutex<usize>,
    }

    #[async_trait]
    impl NftExecutor for StatefulEexistNftExec {
        async fn run(&self, _args: &[&str], _op: NftOp) -> Result<(), NftError> {
            *self.single_calls.lock().await += 1;
            Ok(())
        }
        async fn list_json(&self, _args: &[&str]) -> Result<String, NftError> {
            Ok(r#"{"nftables":[]}"#.into())
        }
        fn supports_batch(&self) -> bool {
            true
        }
        async fn run_batch(&self, script: &str, _op: NftOp) -> Result<(), NftError> {
            *self.batch_calls.lock().await += 1;
            let mut v4 = self.v4.lock().await.clone();
            let mut v6 = self.v6.lock().await.clone();
            for line in script.lines() {
                let line = line.trim();
                if line == "flush set inet serverbee block_v4" {
                    v4.clear();
                } else if line == "flush set inet serverbee block_v6" {
                    v6.clear();
                } else if let Some(rest) =
                    line.strip_prefix("add element inet serverbee block_v4 { ")
                    && let Some(items) = rest.strip_suffix(" }")
                {
                    for item in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !v4.insert(item.to_string()) {
                            return Err(NftError::Other(
                                "Error: Could not process rule: File exists".into(),
                            ));
                        }
                    }
                } else if let Some(rest) =
                    line.strip_prefix("add element inet serverbee block_v6 { ")
                    && let Some(items) = rest.strip_suffix(" }")
                {
                    for item in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !v6.insert(item.to_string()) {
                            return Err(NftError::Other(
                                "Error: Could not process rule: File exists".into(),
                            ));
                        }
                    }
                }
            }
            *self.v4.lock().await = v4;
            *self.v6.lock().await = v6;
            Ok(())
        }
    }

    #[tokio::test]
    async fn sync_is_idempotent_across_reconnects_with_500_existing_entries() {
        let exec = Arc::new(StatefulEexistNftExec::default());
        let mgr = FirewallManager::new(Arc::clone(&exec) as Arc<dyn NftExecutor>);

        let entries: Vec<BlockEntry> = (0..500)
            .map(|i| {
                entry(
                    &format!("blk-{i}"),
                    &format!("198.51.{}.{}/32", i / 250, (i % 250) + 1),
                    4,
                )
            })
            .collect();

        // First sync bootstraps resources (2 batch calls) + 1 replace batch.
        let ack1 = mgr.handle_sync(entries.clone()).await;
        match ack1 {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results.len(), 500);
                assert!(
                    results
                        .iter()
                        .all(|r| r.state == BlocklistEntryState::Present)
                );
            }
            other => panic!("expected BlocklistAck, got {other:?}"),
        }
        assert_eq!(*exec.single_calls.lock().await, 0);
        assert_eq!(exec.v4.lock().await.len(), 500);
        let calls_after_first = *exec.batch_calls.lock().await;

        // Second sync with the EXACT same 500 already-present entries must NOT
        // trigger EEXIST or fall back to 500 sequential `nft` calls — 1 batch!
        let ack2 = mgr.handle_sync(entries.clone()).await;
        match ack2 {
            AgentMessage::BlocklistAck { results } => {
                assert_eq!(results.len(), 500);
                assert!(
                    results
                        .iter()
                        .all(|r| r.state == BlocklistEntryState::Present)
                );
            }
            other => panic!("expected BlocklistAck, got {other:?}"),
        }
        assert_eq!(*exec.single_calls.lock().await, 0);
        assert_eq!(*exec.batch_calls.lock().await, calls_after_first + 1);

        // Third sync shrinking to 100 entries atomically removes 400 orphans in 1 batch.
        let ack3 = mgr.handle_sync(entries[..100].to_vec()).await;
        match ack3 {
            AgentMessage::BlocklistAck { results } => {
                let present = results
                    .iter()
                    .filter(|r| r.state == BlocklistEntryState::Present)
                    .count();
                let absent = results
                    .iter()
                    .filter(|r| r.state == BlocklistEntryState::Absent)
                    .count();
                assert_eq!(present, 100);
                assert_eq!(absent, 400);
            }
            other => panic!("expected BlocklistAck, got {other:?}"),
        }
        assert_eq!(*exec.single_calls.lock().await, 0);
        assert_eq!(exec.v4.lock().await.len(), 100);
        assert_eq!(*exec.batch_calls.lock().await, calls_after_first + 2);
    }

    // ----- set_external_ip drives the guardrail in add -----

    // ----- ipv6 add round-trips through manager -----
}
