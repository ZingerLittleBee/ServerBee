use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use sea_orm::*;

use crate::config::RetentionConfig;
use crate::service::file_transfer::FileTransferManager;
use crate::service::network_probe::NetworkProbeService;
use crate::service::record::RecordService;
use crate::service::service_monitor::ServiceMonitorService;
use crate::service::traffic::TrafficService;
use crate::state::AppState;

/// Periodically cleans up expired records based on retention config.
/// Runs every 3600 seconds, offset by 60s from the aggregator.
pub async fn run(state: Arc<AppState>) {
    // Offset by 60 seconds so cleanup doesn't run at the same time as aggregation
    tokio::time::sleep(Duration::from_secs(60)).await;

    let mut interval = tokio::time::interval(Duration::from_secs(3600));

    loop {
        interval.tick().await;

        run_cleanup_tick(&state.db, &state.config.retention, &state.file_transfers).await;
    }
}

/// Performs a single cleanup tick: prunes every retention-bound table and evicts
/// idle file transfers. Extracted from `run` so it can be unit-tested without the
/// infinite loop. The loop calls this once per interval, preserving the original
/// work, ordering, and logging.
pub(crate) async fn run_cleanup_tick(
    db: &DatabaseConnection,
    retention: &RetentionConfig,
    file_transfers: &FileTransferManager,
) {
    // Clean up raw records
    match RecordService::cleanup_expired(db, retention.records_days, "records").await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired raw records"),
        Err(e) => tracing::error!("Failed to clean up raw records: {e}"),
        _ => {}
    }

    // Clean up hourly records
    match RecordService::cleanup_expired(db, retention.records_hourly_days, "records_hourly").await
    {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired hourly records"),
        Err(e) => tracing::error!("Failed to clean up hourly records: {e}"),
        _ => {}
    }

    // Clean up GPU records
    match RecordService::cleanup_expired(db, retention.gpu_records_days, "gpu_records").await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired GPU records"),
        Err(e) => tracing::error!("Failed to clean up GPU records: {e}"),
        _ => {}
    }

    // Clean up ping records
    cleanup_ping_records(db, retention.ping_records_days).await;

    // Clean up audit logs
    cleanup_audit_logs(db, retention.audit_logs_days).await;

    // Clean up network probe records
    match NetworkProbeService::cleanup_old_records(db, retention).await {
        Ok((raw, hourly)) => {
            if raw > 0 {
                tracing::info!("Cleaned up {raw} expired network probe raw records");
            }
            if hourly > 0 {
                tracing::info!("Cleaned up {hourly} expired network probe hourly records");
            }
        }
        Err(e) => tracing::error!("Failed to clean up network probe records: {e}"),
    }

    // Clean up traffic hourly
    match TrafficService::cleanup_hourly(db, retention.traffic_hourly_days).await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired traffic hourly records"),
        Err(e) => tracing::error!("Failed to clean up traffic hourly records: {e}"),
        _ => {}
    }

    // Clean up traffic daily
    match TrafficService::cleanup_daily(db, retention.traffic_daily_days).await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired traffic daily records"),
        Err(e) => tracing::error!("Failed to clean up traffic daily records: {e}"),
        _ => {}
    }

    // Clean up task results
    match TrafficService::cleanup_task_results(db, retention.task_results_days).await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired task results"),
        Err(e) => tracing::error!("Failed to clean up task results: {e}"),
        _ => {}
    }

    // Clean up docker events
    match crate::service::docker::DockerService::cleanup_expired(db, retention.docker_events_days)
        .await
    {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired docker events"),
        Err(e) => tracing::error!("Failed to clean up docker events: {e}"),
        _ => {}
    }

    // Clean up service monitor records
    match ServiceMonitorService::cleanup_records(db, retention.service_monitor_days).await {
        Ok(n) if n > 0 => {
            tracing::info!("Cleaned up {n} expired service monitor records")
        }
        Err(e) => tracing::error!("Failed to clean up service monitor records: {e}"),
        _ => {}
    }

    // Clean up security events
    cleanup_security_events(db, retention.security_event_days).await;

    // Clean up expired file transfers (idle for > 30 minutes)
    file_transfers.cleanup_expired(Duration::from_secs(
        serverbee_common::constants::FILE_TRANSFER_TIMEOUT_SECS,
    ));

    // Clean up IP quality event history
    match cleanup_ip_quality_events(db, retention.ip_quality_event_days).await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} expired IP quality events"),
        Err(e) => tracing::error!("Failed to clean up IP quality events: {e}"),
        _ => {}
    }

    match cleanup_ip_risk_cache(db, 30).await {
        Ok(n) if n > 0 => tracing::info!("Cleaned up {n} stale IP risk cache entries"),
        Err(e) => tracing::error!("Failed to clean up IP risk cache: {e}"),
        _ => {}
    }

    cleanup_mobile_push_outbox(db, 7).await;
    cleanup_task_runs(db, retention.task_results_days).await;
    cleanup_traceroute_records(db, retention.network_probe_days).await;
    cleanup_agent_authority_events(db, retention.audit_logs_days).await;
    cleanup_enrollment_offers(db, 30).await;
}

async fn cleanup_ping_records(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "ping_records",
        "time < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired ping records");
        }
        Err(e) => tracing::error!("Failed to clean up ping records: {e}"),
        _ => {}
    }
}

async fn cleanup_security_events(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "security_event",
        "created_at < ? AND admission_payload IS NULL AND push_intent IS NULL",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired security events");
        }
        Err(e) => tracing::error!("Failed to clean up security events: {e}"),
        _ => {}
    }
}

async fn cleanup_audit_logs(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "audit_logs",
        "created_at < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired audit logs");
        }
        Err(e) => tracing::error!("Failed to clean up audit logs: {e}"),
        _ => {}
    }
}

pub async fn cleanup_ip_quality_events(
    db: &DatabaseConnection,
    retention_days: u32,
) -> Result<u64, sea_orm::DbErr> {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    crate::service::chunked_delete::delete_in_chunks(
        db,
        "unlock_event",
        "changed_at < ?",
        vec![cutoff.into()],
    )
    .await
}

pub async fn cleanup_ip_risk_cache(
    db: &DatabaseConnection,
    retention_days: u32,
) -> Result<u64, sea_orm::DbErr> {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    crate::service::chunked_delete::delete_in_chunks(
        db,
        "ip_risk_cache",
        "checked_at < ?",
        vec![cutoff.into()],
    )
    .await
}

async fn cleanup_mobile_push_outbox(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = (Utc::now() - ChronoDuration::days(retention_days as i64)).timestamp();
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "mobile_push_outbox",
        "outcome IN ('accepted', 'permanent', 'expired') AND expires_at < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired mobile push outbox rows");
        }
        Err(e) => tracing::error!("Failed to clean up mobile push outbox: {e}"),
        _ => {}
    }
}

async fn cleanup_task_runs(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = (Utc::now() - ChronoDuration::days(retention_days as i64)).timestamp();
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "task_runs",
        "status IN ('completed', 'incomplete') AND completed_at < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired task runs");
        }
        Err(e) => tracing::error!("Failed to clean up task runs: {e}"),
        _ => {}
    }
}

async fn cleanup_traceroute_records(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = (Utc::now() - ChronoDuration::days(retention_days as i64)).timestamp();
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "traceroute_record",
        "started_at < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired traceroute records");
        }
        Err(e) => tracing::error!("Failed to clean up traceroute records: {e}"),
        _ => {}
    }
}

async fn cleanup_agent_authority_events(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "agent_authority_events",
        "created_at < ?",
        vec![cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired agent authority events");
        }
        Err(e) => tracing::error!("Failed to clean up agent authority events: {e}"),
        _ => {}
    }
}

async fn cleanup_enrollment_offers(db: &DatabaseConnection, retention_days: u32) {
    let cutoff = Utc::now() - ChronoDuration::days(retention_days as i64);
    match crate::service::chunked_delete::delete_in_chunks(
        db,
        "enrollment_offers",
        "(outcome IS NOT NULL AND terminal_at < ?) OR (outcome IS NULL AND expires_at < ?)",
        vec![cutoff.into(), cutoff.into()],
    )
    .await
    {
        Ok(deleted) if deleted > 0 => {
            tracing::info!("Cleaned up {deleted} expired enrollment offers");
        }
        Err(e) => tracing::error!("Failed to clean up enrollment offers: {e}"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};
    use uuid::Uuid;

    use crate::entity::{audit_log, ip_risk_cache, ping_record, security_event, unlock_event};
    use crate::test_utils::setup_test_db;

    use super::*;

    /// Build a `FileTransferManager` backed by a fresh temp dir for tick tests.
    /// Returns the manager plus the `TempDir` guard, which must stay alive.
    fn make_file_transfers() -> (FileTransferManager, tempfile::TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mgr = FileTransferManager::new(tmp.path().to_path_buf());
        (mgr, tmp)
    }

    /// Insert a `ping_record` at `days_ago` (no FK on this table).
    async fn insert_ping_record(db: &sea_orm::DatabaseConnection, days_ago: i64) {
        let time = Utc::now() - ChronoDuration::days(days_ago);
        ping_record::ActiveModel {
            id: sea_orm::NotSet,
            task_id: Set("task-cleanup".to_string()),
            server_id: Set("srv-cleanup".to_string()),
            latency: Set(12.5),
            success: Set(true),
            error: Set(None),
            time: Set(time),
        }
        .insert(db)
        .await
        .expect("insert ping_record");
    }

    /// Insert an `audit_log` at `days_ago` (no FK on this table).
    async fn insert_audit_log(db: &sea_orm::DatabaseConnection, days_ago: i64) {
        let created_at = Utc::now() - ChronoDuration::days(days_ago);
        audit_log::ActiveModel {
            id: sea_orm::NotSet,
            user_id: Set("user-cleanup".to_string()),
            action: Set("login".to_string()),
            detail: Set(None),
            ip: Set("127.0.0.1".to_string()),
            created_at: Set(created_at),
        }
        .insert(db)
        .await
        .expect("insert audit_log");
    }

    /// Insert a `security_event` at `days_ago` (no FK on this table).
    async fn insert_security_event(db: &sea_orm::DatabaseConnection, days_ago: i64) -> String {
        let created_at = Utc::now() - ChronoDuration::days(days_ago);
        let id = Uuid::new_v4().to_string();
        security_event::ActiveModel {
            id: Set(id.clone()),
            server_id: Set("srv-cleanup".to_string()),
            event_type: Set("ssh_bruteforce".to_string()),
            severity: Set("high".to_string()),
            source_ip: Set("10.0.0.9".to_string()),
            source_port: Set(None),
            username: Set(None),
            started_at: Set(created_at),
            ended_at: Set(created_at),
            first_seen: Set(true),
            detector_source: Set("agent".to_string()),
            evidence: Set("{}".to_string()),
            created_at: Set(created_at),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert security_event");
        id
    }

    async fn ensure_server(db: &sea_orm::DatabaseConnection) {
        use crate::entity::server;
        use crate::service::auth::AuthService;
        use serverbee_common::constants::CAP_DEFAULT;

        // Avoid duplicate insertion
        if server::Entity::find_by_id("srv-cleanup")
            .one(db)
            .await
            .expect("server lookup")
            .is_some()
        {
            return;
        }
        let hash = AuthService::hash_password("tok").expect("hash");
        let now = Utc::now();
        server::ActiveModel {
            id: Set("srv-cleanup".to_string()),
            token_hash: Set(Some(hash)),
            token_prefix: Set(Some("serverbee_test".to_string())),
            name: Set("cleanup-test-server".to_string()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(CAP_DEFAULT as i32),
            protocol_version: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert test server");
    }

    /// Insert an `unlock_event` with the given `changed_at` offset (negative = in the past).
    async fn insert_event(db: &sea_orm::DatabaseConnection, days_ago: i64) -> String {
        use crate::entity::unlock_service;

        ensure_server(db).await;

        // Pick the first available service id (seeded by migration)
        let svc = unlock_service::Entity::find()
            .one(db)
            .await
            .expect("find service")
            .expect("at least one service should be seeded");

        let id = Uuid::new_v4().to_string();
        let changed_at = Utc::now() - ChronoDuration::days(days_ago);
        unlock_event::ActiveModel {
            id: Set(id.clone()),
            server_id: Set("srv-cleanup".to_string()),
            service_id: Set(svc.id),
            old_status: Set("unlocked".to_string()),
            new_status: Set("blocked".to_string()),
            changed_at: Set(changed_at),
        }
        .insert(db)
        .await
        .expect("insert unlock_event");
        id
    }

    /// Insert an `ip_risk_cache` row with the given `checked_at` offset.
    async fn insert_cache(db: &sea_orm::DatabaseConnection, ip: &str, days_ago: i64) {
        let checked_at = Utc::now() - ChronoDuration::days(days_ago);
        ip_risk_cache::ActiveModel {
            ip: Set(ip.to_string()),
            asn: Set(None),
            as_org: Set(None),
            country: Set(None),
            region: Set(None),
            city: Set(None),
            ip_type: Set("unknown".to_string()),
            is_proxy: Set(false),
            is_vpn: Set(false),
            is_hosting: Set(false),
            risk_score: Set(None),
            risk_level: Set("unknown".to_string()),
            is_tor: Set(false),
            is_abuser: Set(false),
            is_mobile: Set(false),
            asn_abuser_score: Set(None),
            abuse_email: Set(None),
            providers: Set("{}".to_string()),
            checked_at: Set(checked_at),
        }
        .insert(db)
        .await
        .expect("insert ip_risk_cache");
    }

    #[tokio::test]
    async fn cleanup_ip_risk_cache_removes_old_rows_and_keeps_recent() {
        let (db, _tmp) = setup_test_db().await;

        // Insert old cache entry (40 days ago) and a recent one (10 days ago)
        insert_cache(&db, "10.0.0.1", 40).await;
        insert_cache(&db, "10.0.0.2", 10).await;

        // Cleanup with 30-day retention
        let removed = cleanup_ip_risk_cache(&db, 30).await.unwrap();
        assert_eq!(removed, 1, "should delete the old cache entry");

        let remaining = ip_risk_cache::Entity::find().all(&db).await.unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "only the recent cache entry should remain"
        );
        assert_eq!(remaining[0].ip, "10.0.0.2");
    }

    // --- cleanup_ping_records ---

    // --- cleanup_audit_logs ---

    #[tokio::test]
    async fn cleanup_audit_logs_removes_old_keeps_recent() {
        let (db, _tmp) = setup_test_db().await;
        // 200 days old (before a 180-day cutoff) and 5 days old (after the cutoff).
        insert_audit_log(&db, 200).await;
        insert_audit_log(&db, 5).await;

        cleanup_audit_logs(&db, 180).await;

        let remaining = audit_log::Entity::find().all(&db).await.unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "only the old audit log should be deleted"
        );
    }

    // --- cleanup_security_events ---

    #[tokio::test]
    async fn cleanup_security_events_empty_is_noop() {
        let (db, _tmp) = setup_test_db().await;
        cleanup_security_events(&db, 30).await;
        let count = security_event::Entity::find().all(&db).await.unwrap().len();
        assert_eq!(count, 0, "empty table stays empty");
    }

    #[tokio::test]
    async fn cleanup_security_events_removes_old_keeps_recent() {
        let (db, _tmp) = setup_test_db().await;
        // 40 days old (before a 30-day cutoff) and 2 days old (after the cutoff).
        insert_security_event(&db, 40).await;
        let recent_id = insert_security_event(&db, 2).await;

        cleanup_security_events(&db, 30).await;

        let remaining = security_event::Entity::find().all(&db).await.unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "only the old security event should be deleted"
        );
        assert_eq!(
            remaining[0].id, recent_id,
            "the recent event should be retained"
        );
    }

    #[tokio::test]
    async fn cleanup_security_events_retains_original_pending_admission_and_push_intent() {
        let (db, _tmp) = setup_test_db().await;
        let admission = insert_security_event(&db, 40).await;
        let push = insert_security_event(&db, 40).await;
        security_event::Entity::update_many()
            .col_expr(
                security_event::Column::AdmissionPayload,
                sea_orm::sea_query::Expr::value("original-payload"),
            )
            .filter(security_event::Column::Id.eq(&admission))
            .exec(&db)
            .await
            .unwrap();
        security_event::Entity::update_many()
            .col_expr(
                security_event::Column::PushIntent,
                sea_orm::sea_query::Expr::value("[]"),
            )
            .filter(security_event::Column::Id.eq(&push))
            .exec(&db)
            .await
            .unwrap();
        cleanup_security_events(&db, 30).await;
        assert_eq!(
            security_event::Entity::find().all(&db).await.unwrap().len(),
            2
        );
        security_event::Entity::update_many()
            .col_expr(
                security_event::Column::AdmissionPayload,
                sea_orm::sea_query::Expr::value(Option::<String>::None),
            )
            .col_expr(
                security_event::Column::PushIntent,
                sea_orm::sea_query::Expr::value(Option::<String>::None),
            )
            .exec(&db)
            .await
            .unwrap();
        cleanup_security_events(&db, 30).await;
        assert!(
            security_event::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
    }

    // --- run_cleanup_tick (full per-tick orchestration) ---

    #[tokio::test]
    async fn run_cleanup_tick_prunes_old_rows_across_tables() {
        let (db, _tmp) = setup_test_db().await;
        let (file_transfers, _ft_tmp) = make_file_transfers();
        let retention = RetentionConfig::default();

        // Seed one old + one recent row in every helper-pruned table, using
        // offsets comfortably beyond / within each table's default retention.
        insert_ping_record(&db, retention.ping_records_days as i64 + 5).await; // old
        insert_ping_record(&db, 1).await; // recent
        insert_audit_log(&db, retention.audit_logs_days as i64 + 5).await; // old
        insert_audit_log(&db, 1).await; // recent
        insert_security_event(&db, retention.security_event_days as i64 + 5).await; // old
        let recent_event = insert_security_event(&db, 1).await; // recent
        insert_event(&db, retention.ip_quality_event_days as i64 + 5).await; // old unlock_event
        let recent_unlock = insert_event(&db, 1).await; // recent unlock_event
        insert_cache(&db, "10.1.0.1", 40).await; // old (fixed 30-day window)
        insert_cache(&db, "10.1.0.2", 10).await; // recent

        run_cleanup_tick(&db, &retention, &file_transfers).await;

        // Each table retains exactly its single recent row.
        let pings = ping_record::Entity::find().all(&db).await.unwrap();
        assert_eq!(pings.len(), 1, "old ping record pruned");

        let logs = audit_log::Entity::find().all(&db).await.unwrap();
        assert_eq!(logs.len(), 1, "old audit log pruned");

        let events = security_event::Entity::find().all(&db).await.unwrap();
        assert_eq!(events.len(), 1, "old security event pruned");
        assert_eq!(events[0].id, recent_event);

        let unlocks = unlock_event::Entity::find().all(&db).await.unwrap();
        assert_eq!(unlocks.len(), 1, "old unlock event pruned");
        assert_eq!(unlocks[0].id, recent_unlock);

        let caches = ip_risk_cache::Entity::find().all(&db).await.unwrap();
        assert_eq!(caches.len(), 1, "old ip risk cache pruned");
        assert_eq!(caches[0].ip, "10.1.0.2");
    }
}
