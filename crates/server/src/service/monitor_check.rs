//! The complete service-monitor check transition.
//!
//! Both the background scheduler ([`crate::task::service_monitor_checker`])
//! and the manual HTTP trigger execute checks through
//! [`MonitorCheckRunner::run_check`], which owns the entire transition:
//! per-monitor overlap guard, checker dispatch, transactional record + state
//! write, maintenance gating, and failure/recovery notifications. Callers
//! only choose *when* a check happens; *what a check means* lives here.

use std::sync::Arc;

use chrono::Utc;
use dashmap::DashMap;
use sea_orm::{DatabaseConnection, TransactionTrait};
use tokio::sync::Semaphore;

use crate::config::AppConfig;
use crate::entity::{service_monitor, service_monitor_record};
use crate::error::AppError;
use crate::service::checker::{self, CheckResult};
use crate::service::maintenance::MaintenanceService;
use crate::service::notification::{NotificationService, NotifyContext};
use crate::service::service_monitor::ServiceMonitorService;

const MAX_CONCURRENT_MONITOR_NOTIFICATIONS: usize = 32;

/// Outcome of a check request.
pub enum CheckOutcome {
    /// The check ran to completion; the inserted record is returned.
    Completed(service_monitor_record::Model),
    /// A check for this monitor is still in flight; nothing was run.
    AlreadyRunning,
}

/// Owns the check transition for all callers and guarantees at most one
/// in-flight check per monitor.
pub struct MonitorCheckRunner {
    in_flight: DashMap<String, ()>,
    notify_semaphore: Arc<Semaphore>,
}

impl Default for MonitorCheckRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorCheckRunner {
    pub fn new() -> Self {
        Self {
            in_flight: DashMap::new(),
            notify_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_MONITOR_NOTIFICATIONS)),
        }
    }

    /// Returns true if a check for `monitor_id` is currently running.
    pub fn is_in_flight(&self, monitor_id: &str) -> bool {
        self.in_flight.contains_key(monitor_id)
    }

    /// Run one complete check transition for the monitor with `monitor_id`.
    ///
    /// Returns [`CheckOutcome::AlreadyRunning`] without touching the database
    /// when a check for the same monitor has not finished yet, so slow checks
    /// can never interleave their record/state writes. External notification
    /// delivery is spawned asynchronously with bounded concurrency after the
    /// database transaction commits and the in-flight slot is released, so slow
    /// webhooks never hold check concurrency permits or stall other monitors.
    pub async fn run_check(
        &self,
        db: &DatabaseConnection,
        config: &AppConfig,
        monitor_id: &str,
    ) -> Result<CheckOutcome, AppError> {
        let Some(guard) = self.try_acquire(monitor_id) else {
            return Ok(CheckOutcome::AlreadyRunning);
        };

        // Load fresh state so a run dispatched from a stale model (the
        // scheduler fetches monitors up to a tick earlier) still sees the
        // current failure count and last status.
        let monitor = ServiceMonitorService::get(db, monitor_id).await?;

        let checker_config: serde_json::Value =
            serde_json::from_str(&monitor.config_json).unwrap_or_default();
        let result =
            checker::run_check(&monitor.monitor_type, &monitor.target, &checker_config).await;

        let consecutive_failures = if result.success {
            0
        } else {
            monitor.consecutive_failures.saturating_add(1)
        };

        // The record and the monitor state describe the same transition —
        // commit them together so readers never see one without the other.
        let txn = db.begin().await?;
        let record = ServiceMonitorService::insert_record(
            &txn,
            &monitor.id,
            result.success,
            result.latency,
            result.detail.clone(),
            result.error.clone(),
        )
        .await?;
        ServiceMonitorService::update_check_state(
            &txn,
            &monitor.id,
            result.success,
            consecutive_failures,
        )
        .await?;
        txn.commit().await?;

        // Release the per-monitor in-flight slot before external notification I/O.
        drop(guard);

        if Self::should_attempt_notify(&monitor, &result, consecutive_failures) {
            let db = db.clone();
            let config = config.clone();
            let semaphore = Arc::clone(&self.notify_semaphore);
            tokio::spawn(async move {
                let Ok(_permit) = semaphore.acquire_owned().await else {
                    return;
                };
                Self::deliver_notification(&db, &config, &monitor, &result, consecutive_failures)
                    .await;
            });
        }

        Ok(CheckOutcome::Completed(record))
    }

    fn should_attempt_notify(
        monitor: &service_monitor::Model,
        result: &CheckResult,
        consecutive_failures: i32,
    ) -> bool {
        if monitor.notification_group_id.is_none() {
            return false;
        }
        let threshold = monitor.retry_count.max(0).saturating_add(1);
        let failure_crossed_threshold = !result.success && consecutive_failures == threshold;
        let recovered = result.success
            && monitor.last_status == Some(false)
            && monitor.consecutive_failures >= threshold;
        failure_crossed_threshold || recovered
    }

    /// Reserve the in-flight slot for `monitor_id`, or return `None` if a
    /// check is already running. The slot is released when the guard drops,
    /// including on panic or early return.
    fn try_acquire(&self, monitor_id: &str) -> Option<InFlightGuard<'_>> {
        match self.in_flight.entry(monitor_id.to_string()) {
            dashmap::mapref::entry::Entry::Occupied(_) => None,
            dashmap::mapref::entry::Entry::Vacant(v) => {
                v.insert(());
                Some(InFlightGuard {
                    map: &self.in_flight,
                    id: monitor_id.to_string(),
                })
            }
        }
    }

    /// Maintenance gate plus failure/recovery notifications.
    ///
    /// `monitor` carries the *pre-check* state (`last_status`,
    /// `consecutive_failures`), which decides whether this transition is a
    /// new failure past the retry threshold or a recovery.
    #[cfg(test)]
    async fn notify(
        &self,
        db: &DatabaseConnection,
        config: &AppConfig,
        monitor: &service_monitor::Model,
        result: &CheckResult,
        consecutive_failures: i32,
    ) {
        Self::deliver_notification(db, config, monitor, result, consecutive_failures).await;
    }

    async fn deliver_notification(
        db: &DatabaseConnection,
        config: &AppConfig,
        monitor: &service_monitor::Model,
        result: &CheckResult,
        consecutive_failures: i32,
    ) {
        let Some(ref group_id) = monitor.notification_group_id else {
            return;
        };

        let threshold = monitor.retry_count.max(0).saturating_add(1);
        let failure_crossed_threshold = !result.success && consecutive_failures == threshold;
        let recovered = result.success
            && monitor.last_status == Some(false)
            && monitor.consecutive_failures >= threshold;
        if !failure_crossed_threshold && !recovered {
            return;
        }

        if Self::any_server_in_maintenance(db, monitor).await {
            tracing::debug!(
                "Skipping notification for service monitor '{}': associated server in maintenance",
                monitor.name
            );
            return;
        }

        let ctx = if failure_crossed_threshold {
            let error_msg = result.error.as_deref().unwrap_or("Unknown error");
            NotifyContext {
                server_name: monitor.name.clone(),
                server_id: monitor.id.clone(),
                rule_name: format!("{} ({})", monitor.name, monitor.monitor_type),
                event: "triggered".to_string(),
                message: format!(
                    "Service monitor '{}' failed after {} consecutive failures: {}",
                    monitor.name, consecutive_failures, error_msg
                ),
                time: Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
                ..Default::default()
            }
        } else {
            NotifyContext {
                server_name: monitor.name.clone(),
                server_id: monitor.id.clone(),
                rule_name: format!("{} ({})", monitor.name, monitor.monitor_type),
                event: "recovered".to_string(),
                message: format!(
                    "Service monitor '{}' has recovered after {} consecutive failures",
                    monitor.name, monitor.consecutive_failures
                ),
                time: Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
                ..Default::default()
            }
        };

        if let Err(e) = NotificationService::send_group(db, config, group_id, &ctx).await {
            tracing::error!(
                "Failed to send {} notification for {}: {e}",
                ctx.event,
                monitor.name
            );
        }
    }

    async fn any_server_in_maintenance(
        db: &DatabaseConnection,
        monitor: &service_monitor::Model,
    ) -> bool {
        let Some(ref server_ids_json) = monitor.server_ids_json else {
            return false;
        };
        let server_ids: Vec<String> = serde_json::from_str(server_ids_json).unwrap_or_default();
        if server_ids.is_empty() {
            return false;
        }
        MaintenanceService::get_in_maintenance_set(db, &server_ids, Utc::now())
            .await
            .map(|set| !set.is_empty())
            .unwrap_or(false)
    }
}

/// Releases the per-monitor in-flight slot on drop.
struct InFlightGuard<'a> {
    map: &'a DashMap<String, ()>,
    id: String,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.map.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::service_monitor;
    use crate::test_utils::setup_test_db;
    use chrono::TimeZone;
    use sea_orm::{ActiveModelTrait, Set};

    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap()
    }

    /// Insert a monitor row so `run_check` can write a record and update state.
    async fn insert_monitor(
        db: &DatabaseConnection,
        id: &str,
        monitor_type: &str,
        target: &str,
        retry_count: i32,
        last_status: Option<bool>,
        consecutive_failures: i32,
    ) -> service_monitor::Model {
        service_monitor::ActiveModel {
            id: Set(id.to_string()),
            name: Set(format!("monitor-{id}")),
            monitor_type: Set(monitor_type.to_string()),
            target: Set(target.to_string()),
            interval: Set(60),
            config_json: Set("{}".to_string()),
            notification_group_id: Set(None),
            retry_count: Set(retry_count),
            server_ids_json: Set(None),
            enabled: Set(true),
            last_status: Set(last_status),
            consecutive_failures: Set(consecutive_failures),
            last_checked_at: Set(None),
            created_at: Set(fixed_now()),
            updated_at: Set(fixed_now()),
        }
        .insert(db)
        .await
        .expect("insert monitor should succeed")
    }

    #[tokio::test]
    async fn run_check_writes_failure_record_for_offline_target() {
        let (db, _tmp) = setup_test_db().await;
        // Invalid TCP target ("no-port") fails fast and offline (no network).
        insert_monitor(&db, "mon-fail", "tcp", "no-port-here", 1, None, 0).await;
        let runner = MonitorCheckRunner::new();

        let outcome = runner
            .run_check(&db, &AppConfig::default(), "mon-fail")
            .await
            .unwrap();

        // The outcome carries the failure record that was written.
        let CheckOutcome::Completed(record) = outcome else {
            panic!("expected Completed outcome");
        };
        assert!(!record.success);
        assert!(
            record.error.is_some(),
            "offline check should record an error message"
        );

        let records = ServiceMonitorService::get_records(&db, "mon-fail", None, None, None)
            .await
            .unwrap();
        assert_eq!(records.len(), 1);

        // Monitor state advanced: last_status=false, consecutive_failures bumped to 1.
        let updated = ServiceMonitorService::get(&db, "mon-fail").await.unwrap();
        assert_eq!(updated.last_status, Some(false));
        assert_eq!(updated.consecutive_failures, 1);
        assert!(updated.last_checked_at.is_some());
    }

    #[tokio::test]
    async fn run_check_accumulates_consecutive_failures() {
        let (db, _tmp) = setup_test_db().await;
        // Seed a monitor that has already failed once.
        insert_monitor(&db, "mon-fail2", "tcp", "no-port-here", 1, Some(false), 1).await;
        let runner = MonitorCheckRunner::new();

        runner
            .run_check(&db, &AppConfig::default(), "mon-fail2")
            .await
            .unwrap();

        // The failure count increments from the monitor's prior value (1 -> 2).
        let updated = ServiceMonitorService::get(&db, "mon-fail2").await.unwrap();
        assert_eq!(updated.consecutive_failures, 2);
        assert_eq!(updated.last_status, Some(false));
    }

    #[tokio::test]
    async fn run_check_handles_unknown_monitor_type() {
        let (db, _tmp) = setup_test_db().await;
        // Unknown type returns a deterministic failure without any network call.
        insert_monitor(&db, "mon-unknown", "bogus", "whatever", 1, None, 0).await;
        let runner = MonitorCheckRunner::new();

        runner
            .run_check(&db, &AppConfig::default(), "mon-unknown")
            .await
            .unwrap();

        let records = ServiceMonitorService::get_records(&db, "mon-unknown", None, None, None)
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert!(!records[0].success);
        assert!(
            records[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Unknown monitor type")
        );
    }

    #[tokio::test]
    async fn run_check_skips_when_already_in_flight() {
        let (db, _tmp) = setup_test_db().await;
        insert_monitor(&db, "mon-busy", "tcp", "no-port-here", 1, None, 0).await;
        let runner = MonitorCheckRunner::new();

        // Simulate a check that has not finished yet.
        let guard = runner.try_acquire("mon-busy").expect("slot must be free");

        let outcome = runner
            .run_check(&db, &AppConfig::default(), "mon-busy")
            .await
            .unwrap();
        assert!(matches!(outcome, CheckOutcome::AlreadyRunning));

        // No record was written and state did not advance.
        let records = ServiceMonitorService::get_records(&db, "mon-busy", None, None, None)
            .await
            .unwrap();
        assert!(records.is_empty());

        // Once the in-flight check finishes, the next run proceeds.
        drop(guard);
        let outcome = runner
            .run_check(&db, &AppConfig::default(), "mon-busy")
            .await
            .unwrap();
        assert!(matches!(outcome, CheckOutcome::Completed(_)));
    }

    // ── RS3-BUG-004: failure threshold crossing & recovery gating ──

    async fn start_recording_webhook(
        db: &DatabaseConnection,
    ) -> (
        String,
        std::sync::Arc<tokio::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{Router, routing::post};
        let events = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let sink = events.clone();
        let app = Router::new().route(
            "/hook",
            post(move |body: String| {
                let sink = sink.clone();
                async move {
                    sink.lock().await.push(body);
                    "ok"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let loopback_guard = NotificationService::allow_test_loopback_port(addr.port());
        let handle = tokio::spawn(async move {
            let _guard = loopback_guard;
            let _ = axum::serve(listener, app).await;
        });

        let now = Utc::now();
        crate::entity::notification::ActiveModel {
            id: Set("notif-mon".to_string()),
            name: Set("Monitor Hook".to_string()),
            notify_type: Set("webhook".to_string()),
            config_json: Set(format!(
                r#"{{"url":"http://{addr}/hook","method":"POST","body_template":"{{{{event}}}}"}}"#
            )),
            enabled: Set(true),
            created_at: Set(now),
        }
        .insert(db)
        .await
        .unwrap();
        crate::entity::notification_group::ActiveModel {
            id: Set("grp-mon".to_string()),
            name: Set("Monitor Group".to_string()),
            notification_ids_json: Set(r#"["notif-mon"]"#.to_string()),
            created_at: Set(now),
        }
        .insert(db)
        .await
        .unwrap();
        ("grp-mon".to_string(), events, handle)
    }

    fn failed_check_result() -> CheckResult {
        CheckResult {
            success: false,
            latency: Some(1.0),
            detail: serde_json::Value::Null,
            error: Some("connection refused".to_string()),
        }
    }

    fn ok_check_result() -> CheckResult {
        CheckResult {
            success: true,
            latency: Some(1.0),
            detail: serde_json::Value::Null,
            error: None,
        }
    }

    #[tokio::test]
    async fn notify_suppresses_spurious_recovery_below_retry_count_and_repeated_failure_spam() {
        let (db, _tmp) = setup_test_db().await;
        let (group_id, events, server) = start_recording_webhook(&db).await;
        let runner = MonitorCheckRunner::new();
        let cfg = AppConfig::default();

        // retry_count = 2 => threshold = 3 consecutive failures.
        let mut monitor =
            insert_monitor(&db, "mon-retry", "tcp", "example.com:80", 2, None, 0).await;
        monitor.notification_group_id = Some(group_id);

        // Failure #1 (1 <= 2): no alert.
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 1)
            .await;
        assert!(events.lock().await.is_empty());

        // Failure #2 (2 <= 2): still below threshold, no alert.
        monitor.last_status = Some(false);
        monitor.consecutive_failures = 1;
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 2)
            .await;
        assert!(events.lock().await.is_empty());

        // Transient recovery after only 2 failures (never alerted): MUST NOT send "recovered".
        monitor.last_status = Some(false);
        monitor.consecutive_failures = 2;
        runner
            .notify(&db, &cfg, &monitor, &ok_check_result(), 0)
            .await;
        assert!(
            events.lock().await.is_empty(),
            "recovery after sub-threshold failures must not send a spurious recovered alert"
        );

        // Failure #3 (3 == retry_count + 1): crosses threshold -> sends "triggered" ONCE.
        monitor.last_status = Some(false);
        monitor.consecutive_failures = 2;
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 3)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered"]);

        // Failure #4 & #5 (4, 5 > retry_count + 1): MUST NOT spam additional "triggered" alerts.
        monitor.consecutive_failures = 3;
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 4)
            .await;
        monitor.consecutive_failures = 4;
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 5)
            .await;
        assert_eq!(
            *events.lock().await,
            vec!["triggered"],
            "subsequent failures beyond threshold must not repeat triggered alerts"
        );

        // Recovery after crossing threshold (consecutive_failures == 5 >= 3): sends "recovered" ONCE.
        monitor.consecutive_failures = 5;
        runner
            .notify(&db, &cfg, &monitor, &ok_check_result(), 0)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered", "recovered"]);

        // Subsequent healthy check: no alert.
        monitor.last_status = Some(true);
        monitor.consecutive_failures = 0;
        runner
            .notify(&db, &cfg, &monitor, &ok_check_result(), 0)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered", "recovered"]);

        server.abort();
    }

    #[tokio::test]
    async fn notify_with_zero_retry_count_alerts_once_and_recovers_once() {
        let (db, _tmp) = setup_test_db().await;
        let (group_id, events, server) = start_recording_webhook(&db).await;
        let runner = MonitorCheckRunner::new();
        let cfg = AppConfig::default();

        let mut monitor = insert_monitor(&db, "mon-r0", "tcp", "example.com:80", 0, None, 0).await;
        monitor.notification_group_id = Some(group_id);

        // Failure #1 (1 == 0 + 1): alerts immediately.
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 1)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered"]);

        // Failure #2: does not spam.
        monitor.last_status = Some(false);
        monitor.consecutive_failures = 1;
        runner
            .notify(&db, &cfg, &monitor, &failed_check_result(), 2)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered"]);

        // Recovery after 2 failures: sends recovered.
        monitor.consecutive_failures = 2;
        runner
            .notify(&db, &cfg, &monitor, &ok_check_result(), 0)
            .await;
        assert_eq!(*events.lock().await, vec!["triggered", "recovered"]);

        server.abort();
    }

    #[tokio::test]
    async fn run_check_releases_permit_before_slow_webhook_preventing_fast_monitor_starvation() {
        use axum::{Router, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (db, _tmp) = setup_test_db().await;
        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_c = Arc::clone(&delivered);
        let app = Router::new().route(
            "/hook",
            post(move |_body: String| {
                let d = Arc::clone(&delivered_c);
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                    d.fetch_add(1, Ordering::Relaxed);
                    "ok"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _guard = NotificationService::allow_test_loopback_port(port);
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let now = Utc::now();
        crate::entity::notification::ActiveModel {
            id: Set("mon-slow-wh".into()),
            name: Set("Slow Hook".into()),
            notify_type: Set("webhook".into()),
            config_json: Set(format!(
                r#"{{"url":"http://127.0.0.1:{port}/hook","method":"POST"}}"#
            )),
            enabled: Set(true),
            created_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();
        crate::entity::notification_group::ActiveModel {
            id: Set("mon-slow-grp".into()),
            name: Set("Slow Group".into()),
            notification_ids_json: Set(r#"["mon-slow-wh"]"#.into()),
            created_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        // 4 monitors that trigger the 450ms webhook on first failure (retry_count = 0)
        for i in 0..4 {
            service_monitor::ActiveModel {
                id: Set(format!("slow-{i}")),
                name: Set(format!("Slow {i}")),
                monitor_type: Set("tcp".into()),
                target: Set("no-port".into()),
                interval: Set(60),
                config_json: Set("{}".into()),
                notification_group_id: Set(Some("mon-slow-grp".into())),
                retry_count: Set(0),
                server_ids_json: Set(None),
                enabled: Set(true),
                last_status: Set(None),
                consecutive_failures: Set(0),
                last_checked_at: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
            }
            .insert(&db)
            .await
            .unwrap();
        }
        // 16 fast monitors without webhooks
        for i in 0..16 {
            insert_monitor(&db, &format!("fast-{i}"), "tcp", "no-port", 1, None, 0).await;
        }

        let runner = Arc::new(MonitorCheckRunner::new());
        let cfg = Arc::new(AppConfig::default());
        let sem = Arc::new(Semaphore::new(4));

        let t0 = std::time::Instant::now();
        let mut js = tokio::task::JoinSet::new();
        for id in (0..4)
            .map(|i| format!("slow-{i}"))
            .chain((0..16).map(|i| format!("fast-{i}")))
        {
            let db = db.clone();
            let cfg = Arc::clone(&cfg);
            let runner = Arc::clone(&runner);
            let sem = Arc::clone(&sem);
            js.spawn(async move {
                let _permit = sem.acquire().await.unwrap();
                runner.run_check(&db, &cfg, &id).await.unwrap();
            });
        }
        while js.join_next().await.is_some() {}
        let all_checks_elapsed = t0.elapsed();

        // Checks must complete well before the 450ms webhooks finish.
        assert!(
            all_checks_elapsed < std::time::Duration::from_millis(350),
            "fast monitors were starved by slow webhooks: {all_checks_elapsed:?}"
        );

        // Webhooks still deliver asynchronously.
        for _ in 0..40 {
            if delivered.load(Ordering::Relaxed) == 4 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        srv_handle.abort();
        assert_eq!(delivered.load(Ordering::Relaxed), 4);
    }
}
