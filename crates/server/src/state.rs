use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use axum::extract::ws::Utf8Bytes;
use dashmap::DashMap;
use sea_orm::DatabaseConnection;
use serverbee_common::protocol::BrowserMessage;
use serverbee_common::types::LiveMetrics;
use tokio::sync::broadcast;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::service::agent_authority::AgentAuthority;
use crate::service::agent_manager::AgentManager;
use crate::service::agent_reconcile::AgentDesiredStateReconciler;
use crate::service::alert::AlertStateManager;
use crate::service::asn::AsnService;
use crate::service::auth::{AuthInvalidationEvent, auth_invalidation_sender};
use crate::service::docker_viewer::DockerViewerTracker;
use crate::service::file_transfer::FileTransferManager;
use crate::service::firewall::FirewallService;
use crate::service::geoip::GeoIpService;
use crate::service::high_risk_audit::{
    DockerLogsAuditContext, ExecAuditContext, TerminalAuditContext,
};
use crate::service::monitor_check::MonitorCheckRunner;
use crate::service::security::SecurityService;
use crate::service::server_onboarding::ServerOnboarding;
use crate::service::tailscale_control::TailscaleControlService;
use crate::service::tailscale_discovery::TailscaleDiscoveryService;
use crate::service::tailscale_ssh_deploy::TailscaleSshDeployService;
use crate::service::task_scheduler::TaskScheduler;
use crate::service::upgrade_release::UpgradeReleaseService;
use crate::service::upgrade_tracker::UpgradeJobTracker;

/// Pending TOTP setup data, keyed by user_id.
pub struct PendingTotp {
    pub secret: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// In-flight OAuth login flow state, keyed by the CSRF `state` token.
///
/// `nonce` is mirrored into a short-lived HttpOnly pre-auth cookie set on the
/// authorize redirect and re-checked on the callback, binding the flow to the
/// browser that initiated it (defends against login CSRF / session fixation).
pub struct OAuthFlowState {
    pub provider: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub nonce: String,
    pub pkce_verifier: String,
}

// Manual `Debug` that redacts the browser-binding nonce and the PKCE verifier so
// these single-use secrets never land in logs or panic messages. (`Debug` is
// still required because `Result::unwrap_err` formats the Ok value in tests.)
impl std::fmt::Debug for OAuthFlowState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthFlowState")
            .field("provider", &self.provider)
            .field("created_at", &self.created_at)
            .field("nonce", &"<redacted>")
            .field("pkce_verifier", &"<redacted>")
            .finish()
    }
}

/// Pending mobile pairing code, keyed by code string.
pub struct PendingPair {
    pub user_id: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Security snapshot for QR cleanup; not logged or used to mint tokens.
    pub recovery_account: crate::entity::user::Model,
}

/// Rate limiter entry: (count, window_start).
pub struct RateLimitEntry {
    pub count: u32,
    pub window_start: chrono::DateTime<chrono::Utc>,
}

pub struct AppState {
    pub db: DatabaseConnection,
    pub renewal_clock: Arc<dyn crate::service::renewal_clock::RenewalClock>,
    pub agent_manager: Arc<AgentManager>,
    pub agent_authority: Arc<AgentAuthority>,
    pub server_onboarding: Arc<ServerOnboarding>,
    pub browser_tx: broadcast::Sender<BrowserMessage>,
    pub browser_frame_tx: broadcast::Sender<Utf8Bytes>,
    /// Scoped DockerUpdate frames `(server_id, pre-serialized JSON)` routed
    /// strictly to browser WS clients subscribed via `docker_viewers`.
    pub docker_frame_tx: broadcast::Sender<(String, Utf8Bytes)>,
    pub auth_invalidation_tx: broadcast::Sender<AuthInvalidationEvent>,
    pub config: AppConfig,
    pub upgrade_tracker: UpgradeJobTracker,
    pub upgrade_release_service: UpgradeReleaseService,
    pub geoip: Arc<std::sync::RwLock<Option<GeoIpService>>>,
    pub geoip_downloading: AtomicBool,
    pub asn: Arc<std::sync::RwLock<Option<AsnService>>>,
    pub asn_downloading: AtomicBool,
    /// In-flight OAuth login flows, keyed by the CSRF `state` token.
    pub oauth_states: DashMap<String, OAuthFlowState>,
    pub(crate) oauth_states_guard: BoundedMapGuard,
    /// Pending TOTP secrets for 2FA setup, keyed by user_id.
    pub pending_totp: DashMap<String, PendingTotp>,
    /// Rate limiter for login attempts, keyed by IP.
    pub login_rate_limit: DashMap<String, RateLimitEntry>,
    pub(crate) login_rate_limit_guard: BoundedMapGuard,
    /// Rate limiter for agent registration attempts, keyed by IP.
    pub register_rate_limit: DashMap<String, RateLimitEntry>,
    pub(crate) register_rate_limit_guard: BoundedMapGuard,
    /// Rate limiter for the public status surface (`/api/status/*`),
    /// keyed by IP. Budget: 60 req / 60s, enforced by
    /// `router::api::status::public_status_rate_limit`.
    pub public_rate_limit: DashMap<String, RateLimitEntry>,
    pub(crate) public_rate_limit_guard: BoundedMapGuard,
    /// Manages file download/upload transfers between browser and agent.
    pub file_transfers: Arc<FileTransferManager>,
    /// Tracks browser connections subscribed to Docker updates per server.
    pub docker_viewers: DockerViewerTracker,
    /// Cron-based scheduled task scheduler.
    pub task_scheduler: Arc<TaskScheduler>,
    /// Shared alert state manager for dedup across poll-based and event-driven evaluation.
    pub alert_state_manager: Arc<AlertStateManager>,
    /// Service that persists agent-emitted security events and dispatches
    /// inline alert notifications.
    pub security_service: Arc<SecurityService>,
    /// Firewall blocklist service. CRUD wiring lives in
    /// `router::api::firewall`; WS push is invoked from there.
    pub firewall: Arc<FirewallService>,
    /// Projects server-owned desired state into full-state agent messages.
    pub agent_desired_state: AgentDesiredStateReconciler,
    /// Pending mobile pairing codes for QR login, keyed by code.
    pub pending_pairs: DashMap<String, PendingPair>,
    /// Bounded, ephemeral cleanup-only QR authorization, keyed by token hash.
    pub mobile_recovery_grants: crate::service::mobile_recovery_grant::RecoveryGrantStore,
    /// Terminal session audit contexts keyed by session_id.
    pub terminal_audit_contexts: DashMap<String, TerminalAuditContext>,
    /// Docker logs audit contexts keyed by session_id.
    pub docker_logs_audit_contexts: DashMap<String, DockerLogsAuditContext>,
    /// Manual scheduled-task exec audit contexts keyed by run_id.
    pub exec_audit_contexts: DashMap<String, ExecAuditContext>,
    /// DNS PTR enricher for traceroute hops (shared across requests).
    pub traceroute_enricher: crate::service::traceroute_enrich::TracerouteEnricher,
    /// Owns the service-monitor check transition (overlap guard, transactional
    /// record/state write, maintenance gate, notifications) for both the
    /// scheduler and the manual HTTP trigger.
    pub monitor_check_runner: MonitorCheckRunner,
    /// Global Tailscale / Headscale control-plane client & runtime config store.
    pub tailscale_control: Arc<TailscaleControlService>,
    pub tailscale_discovery: Arc<TailscaleDiscoveryService>,
    pub tailscale_ssh_deploy: Arc<TailscaleSshDeployService>,
    /// Bounded in-memory cache for extracted widget module assets.
    pub widget_asset_cache: crate::service::widget_module::service::WidgetAssetCache,
    /// Short-TTL pre-serialized snapshot cache for `GET /api/status`.
    pub public_status_cache: crate::service::public_status::PublicStatusSnapshotCache,
}

/// Hard entry cap for per-IP rate-limit maps (`login`, `register`, `public`).
pub(crate) const MAX_RATE_LIMIT_ENTRIES: usize = 10_000;

/// Hard entry cap for in-flight OAuth login states.
pub(crate) const MAX_OAUTH_STATES: usize = 10_000;

/// Minimum allocated capacity before periodic sweeps shrink a `DashMap`.
const DASHMAP_SHRINK_MIN_CAPACITY: usize = 1_024;

const AUTH_RATE_SWEEP_INTERVAL_MS: i64 = 30_000;
const PUBLIC_RATE_SWEEP_INTERVAL_MS: i64 = 15_000;
const OAUTH_STATE_SWEEP_INTERVAL_MS: i64 = 30_000;

/// Shrinks a `DashMap`'s shard tables when allocated capacity greatly exceeds
/// live entries (4× headroom), reclaiming memory after floods without thrashing.
pub(crate) fn maybe_shrink_dashmap<K, V>(map: &DashMap<K, V>)
where
    K: Eq + std::hash::Hash,
{
    let cap = map.capacity();
    let len = map.len();
    if cap >= DASHMAP_SHRINK_MIN_CAPACITY && cap > len.saturating_mul(4) {
        map.shrink_to_fit();
    }
}

/// Tracks periodic sweep timing and serializes slow-path cap eviction for a
/// bounded `DashMap` without adding locking overhead to the fast path.
#[derive(Default)]
pub(crate) struct BoundedMapGuard {
    last_sweep_ms: AtomicI64,
    evict_lock: std::sync::Mutex<()>,
}

impl BoundedMapGuard {
    /// Amortized periodic sweep: runs at most once per `interval_ms` (and on
    /// the very first call when `last_sweep_ms == 0`).
    pub(crate) fn sweep_if_due<V, F>(
        &self,
        map: &DashMap<String, V>,
        interval_ms: i64,
        cutoff: chrono::DateTime<chrono::Utc>,
        timestamp: F,
    ) where
        F: Fn(&V) -> chrono::DateTime<chrono::Utc>,
    {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let last = self.last_sweep_ms.load(Ordering::Relaxed);
        if last != 0 && now_ms.saturating_sub(last) < interval_ms {
            return;
        }
        if self
            .last_sweep_ms
            .compare_exchange(last, now_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        if let Ok(_guard) = self.evict_lock.try_lock() {
            map.retain(|_, entry| timestamp(entry) > cutoff);
            maybe_shrink_dashmap(map);
        }
    }

    /// Enforces `map.len() < max_entries` before inserting a new key.
    ///
    /// First removes expired entries; if the map is still at capacity, evicts
    /// the oldest 25% batch via O(N) `select_nth_unstable_by_key` so sustained
    /// unique-key floods stay amortized O(1) and strictly memory-bounded.
    pub(crate) fn enforce_cap<V, F>(
        &self,
        map: &DashMap<String, V>,
        max_entries: usize,
        cutoff: chrono::DateTime<chrono::Utc>,
        timestamp: F,
    ) where
        F: Fn(&V) -> chrono::DateTime<chrono::Utc>,
    {
        if map.len() < max_entries {
            return;
        }

        let _guard = self.evict_lock.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() < max_entries {
            return;
        }

        map.retain(|_, entry| timestamp(entry) > cutoff);
        self.last_sweep_ms
            .store(chrono::Utc::now().timestamp_millis(), Ordering::Release);

        let len = map.len();
        if len >= max_entries {
            let evict_batch = (max_entries / 4).max(1);
            let target = max_entries.saturating_sub(evict_batch);
            let to_evict = len.saturating_sub(target).max(1);

            let mut entries: Vec<(chrono::DateTime<chrono::Utc>, String)> =
                Vec::with_capacity(len);
            for item in map.iter() {
                entries.push((timestamp(item.value()), item.key().clone()));
            }
            if to_evict < entries.len() {
                entries.select_nth_unstable_by_key(to_evict, |(ts, _)| *ts);
                for (_, key) in entries.into_iter().take(to_evict) {
                    map.remove(&key);
                }
            } else {
                map.clear();
            }
        }

        maybe_shrink_dashmap(map);
    }
}

const BROWSER_BROADCAST_CAPACITY: usize = 1024;
/// Bounded ring capacity for pre-serialized browser WS frames (`browser_frame_tx`
/// and `docker_frame_tx`). At 500ms coalescing intervals, 32 slots hold ~16s of
/// updates while capping worst-case memory pinned by a slow browser tab by 32x
/// (lagging browsers already resync cleanly via `FullSync` on `RecvError::Lagged`).
const BROWSER_FRAME_BROADCAST_CAPACITY: usize = 32;
const BROWSER_UPDATE_COALESCE_INTERVAL: Duration = Duration::from_millis(500);

fn spawn_browser_frame_coalescer(
    mut raw_rx: broadcast::Receiver<BrowserMessage>,
    frame_tx: broadcast::Sender<Utf8Bytes>,
) {
    tokio::spawn(async move {
        let mut pending_updates: HashMap<String, LiveMetrics> = HashMap::new();
        let mut flush_interval = tokio::time::interval(BROWSER_UPDATE_COALESCE_INTERVAL);
        flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                msg = raw_rx.recv() => {
                    match msg {
                        Ok(BrowserMessage::Update { servers }) => {
                            if frame_tx.receiver_count() == 0 {
                                pending_updates.clear();
                                continue;
                            }
                            for metrics in servers {
                                pending_updates.insert(metrics.id.clone(), metrics);
                            }
                        }
                        Ok(msg) => {
                            if let BrowserMessage::ServerOffline { ref server_id } = msg {
                                pending_updates.remove(server_id);
                            }
                            if frame_tx.receiver_count() > 0
                                && let Ok(text) = serde_json::to_string(&msg)
                            {
                                let _ = frame_tx.send(Utf8Bytes::from(text));
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!("Browser frame coalescer lagged by {n} messages");
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
                _ = flush_interval.tick() => {
                    if pending_updates.is_empty() {
                        continue;
                    }
                    if frame_tx.receiver_count() == 0 {
                        pending_updates.clear();
                        continue;
                    }
                    let servers: Vec<LiveMetrics> = pending_updates.drain().map(|(_, m)| m).collect();
                    let batch = BrowserMessage::Update { servers };
                    if let Ok(text) = serde_json::to_string(&batch) {
                        let _ = frame_tx.send(Utf8Bytes::from(text));
                    }
                }
            }
        }
    });
}

#[derive(Clone, Copy)]
struct RateLimitPolicy {
    max: u32,
    window: chrono::Duration,
    sweep_cutoff_window: chrono::Duration,
    sweep_interval_ms: i64,
    max_entries: usize,
}

impl AppState {
    /// Check rate limit against a bounded `DashMap`. Returns `true` if allowed.
    fn check_rate_bounded(
        map: &DashMap<String, RateLimitEntry>,
        guard: &BoundedMapGuard,
        ip: &str,
        policy: RateLimitPolicy,
    ) -> bool {
        let now = chrono::Utc::now();
        guard.sweep_if_due(
            map,
            policy.sweep_interval_ms,
            now - policy.sweep_cutoff_window,
            |e| e.window_start,
        );

        // Fast path for existing IPs: avoids allocating a String key or checking cap.
        if let Some(mut entry) = map.get_mut(ip) {
            if now - entry.window_start > policy.window {
                entry.count = 1;
                entry.window_start = now;
                return true;
            }
            if entry.count >= policy.max {
                return false;
            }
            entry.count += 1;
            return true;
        }

        // New IP: enforce hard entry cap before inserting.
        guard.enforce_cap(
            map,
            policy.max_entries,
            now - policy.sweep_cutoff_window,
            |e| e.window_start,
        );

        let mut entry = map.entry(ip.to_string()).or_insert_with(|| RateLimitEntry {
            count: 0,
            window_start: now,
        });

        // Reset window if expired
        if now - entry.window_start > policy.window {
            entry.count = 1;
            entry.window_start = now;
            return true;
        }

        // Check before incrementing so denied requests don't grow the counter
        if entry.count >= policy.max {
            return false;
        }

        entry.count += 1;
        true
    }

    /// Check if an IP has exceeded the login rate limit.
    /// Returns true if allowed, false if rate-limited.
    pub fn check_login_rate(&self, ip: &str) -> bool {
        let window = chrono::Duration::minutes(15);
        Self::check_rate_bounded(
            &self.login_rate_limit,
            &self.login_rate_limit_guard,
            ip,
            RateLimitPolicy {
                max: self.config.rate_limit.login_max,
                window,
                sweep_cutoff_window: window,
                sweep_interval_ms: AUTH_RATE_SWEEP_INTERVAL_MS,
                max_entries: MAX_RATE_LIMIT_ENTRIES,
            },
        )
    }

    /// Check if an IP has exceeded the registration rate limit.
    /// Returns true if allowed, false if rate-limited.
    pub fn check_register_rate(&self, ip: &str) -> bool {
        let window = chrono::Duration::minutes(15);
        Self::check_rate_bounded(
            &self.register_rate_limit,
            &self.register_rate_limit_guard,
            ip,
            RateLimitPolicy {
                max: self.config.rate_limit.register_max,
                window,
                sweep_cutoff_window: window,
                sweep_interval_ms: AUTH_RATE_SWEEP_INTERVAL_MS,
                max_entries: MAX_RATE_LIMIT_ENTRIES,
            },
        )
    }

    /// Check if an IP has exceeded the public status surface rate limit.
    /// Returns true if allowed, false if rate-limited.
    pub fn check_public_rate(&self, ip: &str, max: u32, window_seconds: i64) -> bool {
        Self::check_rate_bounded(
            &self.public_rate_limit,
            &self.public_rate_limit_guard,
            ip,
            RateLimitPolicy {
                max,
                window: chrono::Duration::seconds(window_seconds),
                sweep_cutoff_window: chrono::Duration::seconds(window_seconds * 2),
                sweep_interval_ms: PUBLIC_RATE_SWEEP_INTERVAL_MS,
                max_entries: MAX_RATE_LIMIT_ENTRIES,
            },
        )
    }

    /// Insert an OAuth login flow state with amortized periodic cleanup and
    /// hard entry cap eviction (avoiding O(N) `retain()` on every request).
    pub(crate) fn insert_oauth_state(&self, key: String, flow: OAuthFlowState) {
        let cutoff = chrono::Utc::now() - chrono::Duration::minutes(10);
        self.oauth_states_guard.sweep_if_due(
            &self.oauth_states,
            OAUTH_STATE_SWEEP_INTERVAL_MS,
            cutoff,
            |f| f.created_at,
        );
        self.oauth_states_guard.enforce_cap(
            &self.oauth_states,
            MAX_OAUTH_STATES,
            cutoff,
            |f| f.created_at,
        );
        self.oauth_states.insert(key, flow);
    }

    pub async fn new(db: DatabaseConnection, config: AppConfig) -> Result<Arc<Self>, AppError> {
        Self::new_with_renewal_clock(
            db,
            config,
            Arc::new(crate::service::renewal_clock::SystemRenewalClock),
        )
        .await
    }

    pub async fn new_with_renewal_clock(
        db: DatabaseConnection,
        config: AppConfig,
        renewal_clock: Arc<dyn crate::service::renewal_clock::RenewalClock>,
    ) -> Result<Arc<Self>, AppError> {
        crate::service::renewal::advance_all(&db, renewal_clock.now()).await?;
        let (browser_tx, _) = broadcast::channel(BROWSER_BROADCAST_CAPACITY);
        let (browser_frame_tx, _) = broadcast::channel(BROWSER_FRAME_BROADCAST_CAPACITY);
        let (docker_frame_tx, _) = broadcast::channel(BROWSER_FRAME_BROADCAST_CAPACITY);
        spawn_browser_frame_coalescer(browser_tx.subscribe(), browser_frame_tx.clone());
        let auth_invalidation_tx = auth_invalidation_sender();
        let agent_manager = Arc::new(AgentManager::new(browser_tx.clone()));
        let agent_authority = Arc::new(AgentAuthority::new(db.clone(), agent_manager.clone()));
        let server_onboarding = Arc::new(ServerOnboarding::new_with_renewal_clock(
            db.clone(),
            agent_authority.clone(),
            config.auth.max_servers,
            renewal_clock.clone(),
        ));
        let upgrade_tracker = UpgradeJobTracker::new(browser_tx.clone());
        let upgrade_release_service = UpgradeReleaseService::new(&config.upgrade);
        let geoip = if !config.geoip.mmdb_path.is_empty() {
            GeoIpService::load(&config.geoip.mmdb_path)
        } else {
            let default_path = std::path::Path::new(&config.server.data_dir)
                .join(crate::service::geoip::DBIP_FILENAME);
            GeoIpService::load(&default_path.display().to_string())
        };
        if geoip.is_some() {
            tracing::info!("GeoIP database loaded");
        } else {
            tracing::info!(
                "GeoIP database not available — download via Settings or Server Map widget"
            );
        }
        let asn = if !config.asn.mmdb_path.is_empty() {
            AsnService::load(&config.asn.mmdb_path)
        } else {
            let default_path = std::path::Path::new(&config.server.data_dir)
                .join(crate::service::asn::DBIP_ASN_FILENAME);
            AsnService::load(&default_path.display().to_string())
        };
        if asn.is_some() {
            tracing::info!("ASN database loaded");
        } else {
            tracing::info!(
                "ASN database not available — download via Settings to enrich traceroute hops"
            );
        }
        let file_transfers = Arc::new(FileTransferManager::new(
            std::env::temp_dir().join("serverbee-transfers"),
        ));
        let task_scheduler = Arc::new(TaskScheduler::new(&config.scheduler.timezone).await?);
        let alert_state_manager = match AlertStateManager::load_from_db(&db).await {
            Ok(sm) => Arc::new(sm),
            Err(e) => {
                tracing::warn!("Failed to load alert states from DB, starting empty: {e}");
                Arc::new(AlertStateManager::new())
            }
        };
        // Preload capabilities and features from DB
        if let Err(e) = agent_manager.preload_capabilities(&db).await {
            tracing::warn!("Failed to preload capabilities: {e}");
        }
        let config_arc = Arc::new(config.clone());
        let firewall = Arc::new(FirewallService::new(
            db.clone(),
            config_arc.clone(),
            browser_tx.clone(),
        ));
        let agent_desired_state =
            AgentDesiredStateReconciler::new(db.clone(), agent_manager.clone(), firewall.clone());
        let security_service = Arc::new(SecurityService::new(
            db.clone(),
            browser_tx.clone(),
            alert_state_manager.clone(),
            config_arc,
            firewall.clone(),
            agent_manager.clone(),
        ));
        let asn_arc = Arc::new(std::sync::RwLock::new(asn));
        let traceroute_enricher =
            crate::service::traceroute_enrich::TracerouteEnricher::new().with_asn(asn_arc.clone());
        let tailscale_control = Arc::new(TailscaleControlService::new(
            config.tailscale.clone(),
            config.server.listen.clone(),
        ));
        let tailscale_discovery = Arc::new(TailscaleDiscoveryService::new());
        let tailscale_ssh_deploy = Arc::new(TailscaleSshDeployService::new());
        Ok(Arc::new(Self {
            db,
            renewal_clock,
            agent_manager,
            agent_authority,
            server_onboarding,
            browser_tx,
            browser_frame_tx,
            docker_frame_tx,
            auth_invalidation_tx,
            config,
            upgrade_tracker,
            upgrade_release_service,
            geoip: Arc::new(std::sync::RwLock::new(geoip)),
            geoip_downloading: AtomicBool::new(false),
            asn: asn_arc,
            asn_downloading: AtomicBool::new(false),
            oauth_states: DashMap::new(),
            oauth_states_guard: BoundedMapGuard::default(),
            pending_totp: DashMap::new(),
            login_rate_limit: DashMap::new(),
            login_rate_limit_guard: BoundedMapGuard::default(),
            register_rate_limit: DashMap::new(),
            register_rate_limit_guard: BoundedMapGuard::default(),
            public_rate_limit: DashMap::new(),
            public_rate_limit_guard: BoundedMapGuard::default(),
            file_transfers,
            docker_viewers: DockerViewerTracker::new(),
            task_scheduler,
            alert_state_manager,
            security_service,
            firewall,
            agent_desired_state,
            pending_pairs: DashMap::new(),
            mobile_recovery_grants: Default::default(),
            terminal_audit_contexts: DashMap::new(),
            docker_logs_audit_contexts: DashMap::new(),
            exec_audit_contexts: DashMap::new(),
            traceroute_enricher,
            monitor_check_runner: MonitorCheckRunner::new(),
            tailscale_control,
            tailscale_discovery,
            tailscale_ssh_deploy,
            widget_asset_cache: crate::service::widget_module::service::WidgetAssetCache::new(),
            public_status_cache: crate::service::public_status::PublicStatusSnapshotCache::new(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_map_guard_evicts_expired_then_oldest_batch() {
        let map: DashMap<String, chrono::DateTime<chrono::Utc>> = DashMap::new();
        let guard = BoundedMapGuard::default();
        let now = chrono::Utc::now();

        // Insert 20 fresh entries with strictly increasing timestamps.
        for i in 0..20i64 {
            map.insert(format!("k-{i:02}"), now - chrono::Duration::seconds(100 - i));
        }

        // Cap at 20 -> should evict oldest 25% (5 entries: k-00..k-04), leaving 15 newest.
        guard.enforce_cap(&map, 20, now - chrono::Duration::minutes(10), |ts| *ts);
        assert_eq!(map.len(), 15);
        for i in 0..5 {
            assert!(map.get(&format!("k-{i:02}")).is_none(), "oldest k-{i:02} should be evicted");
        }
        for i in 5..20 {
            assert!(map.get(&format!("k-{i:02}")).is_some(), "newer k-{i:02} should remain");
        }
    }

    #[test]
    fn bounded_map_guard_sweep_if_due_runs_first_call_then_amortizes() {
        let map: DashMap<String, chrono::DateTime<chrono::Utc>> = DashMap::new();
        let guard = BoundedMapGuard::default();
        let now = chrono::Utc::now();
        let cutoff = now - chrono::Duration::minutes(10);

        map.insert("expired-1".to_string(), now - chrono::Duration::minutes(20));
        map.insert("fresh-1".to_string(), now);

        // First call (last_sweep_ms == 0) must sweep expired entries.
        guard.sweep_if_due(&map, 30_000, cutoff, |ts| *ts);
        assert!(map.get("expired-1").is_none());
        assert!(map.get("fresh-1").is_some());

        // Second call immediately within 30s must NOT scan again (amortized O(1)).
        map.insert("expired-2".to_string(), now - chrono::Duration::minutes(20));
        guard.sweep_if_due(&map, 30_000, cutoff, |ts| *ts);
        assert!(
            map.get("expired-2").is_some(),
            "sweep within interval must be skipped for O(1) amortization"
        );
    }

    #[test]
    fn check_rate_bounded_enforces_cap_and_per_ip_limit() {
        let map: DashMap<String, RateLimitEntry> = DashMap::new();
        let guard = BoundedMapGuard::default();
        let window = chrono::Duration::seconds(60);
        let strict = RateLimitPolicy {
            max: 3,
            window,
            sweep_cutoff_window: window,
            sweep_interval_ms: 60_000,
            max_entries: 100,
        };

        // Same IP respects max = 3
        assert!(AppState::check_rate_bounded(&map, &guard, "1.2.3.4", strict));
        assert!(AppState::check_rate_bounded(&map, &guard, "1.2.3.4", strict));
        assert!(AppState::check_rate_bounded(&map, &guard, "1.2.3.4", strict));
        assert!(!AppState::check_rate_bounded(&map, &guard, "1.2.3.4", strict));

        // Flood 500 unique IPs with cap = 100 -> map never exceeds 100
        let flood = RateLimitPolicy { max: 60, ..strict };
        for i in 0..500 {
            assert!(AppState::check_rate_bounded(
                &map,
                &guard,
                &format!("10.0.{}.{}", i / 256, i % 256),
                flood,
            ));
            assert!(map.len() <= 100, "map len {} exceeded cap 100", map.len());
        }
    }

    #[test]
    fn maybe_shrink_dashmap_reclaims_excess_capacity() {
        let map: DashMap<String, usize> = DashMap::new();
        for i in 0..4_000 {
            map.insert(format!("k-{i}"), i);
        }
        let peak_cap = map.capacity();
        assert!(peak_cap >= 4_000);

        map.clear();
        maybe_shrink_dashmap(&map);
        assert!(
            map.capacity() < peak_cap,
            "expected capacity {} < peak {}",
            map.capacity(),
            peak_cap
        );
    }
}
