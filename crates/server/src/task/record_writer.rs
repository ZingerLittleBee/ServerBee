use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Timelike, Utc};
use sea_orm::{DatabaseConnection, TransactionTrait};
use serverbee_common::types::SystemReport;

use crate::service::record::RecordService;
use crate::service::traffic::{TrafficService, compute_delta};
use crate::state::AppState;

/// Periodically writes cached agent reports to the database (every 60 seconds).
pub async fn run(state: Arc<AppState>) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));

    // Initialize transfer cache from traffic_state table
    let mut transfer_cache: HashMap<String, (i64, i64)> =
        match TrafficService::load_transfer_cache(&state.db).await {
            Ok(cache) => {
                tracing::info!("Loaded {} transfer cache entries", cache.len());
                cache
            }
            Err(e) => {
                tracing::error!("Failed to load transfer cache: {e}");
                HashMap::new()
            }
        };

    loop {
        interval.tick().await;

        // Only flush reports for currently-connected agents. Offline agents
        // keep their last report cached for display, but persisting it here
        // would fabricate fresh metric/traffic rows every tick forever.
        let reports = state.agent_manager.online_latest_reports();
        let now = Utc::now();
        flush_reports(&state.db, &reports, &mut transfer_cache, now).await;
    }
}

/// Persist one batch of cached agent reports and update traffic accounting.
///
/// This is the per-tick body of [`run`], extracted so it can be unit-tested.
/// It writes each report as a metrics record, then computes per-server traffic
/// deltas against `transfer_cache` (carried across ticks) and upserts the
/// hourly/state traffic rows. `now` is the wall-clock instant for the tick;
/// it is truncated to the hour boundary for hourly bucketing. Returns the
/// number of metric records successfully written.
pub(crate) async fn flush_reports(
    db: &DatabaseConnection,
    reports: &[(String, Arc<SystemReport>)],
    transfer_cache: &mut HashMap<String, (i64, i64)>,
    now: DateTime<Utc>,
) -> usize {
    if reports.is_empty() {
        return 0;
    }

    let hour = now
        .date_naive()
        .and_hms_opt(now.time().hour(), 0, 0)
        .unwrap()
        .and_utc();

    let txn = match db.begin().await {
        Ok(txn) => txn,
        Err(e) => {
            tracing::error!("Failed to begin record writer transaction: {e}");
            return 0;
        }
    };

    let mut count = 0;
    let mut cache_updates: Vec<(String, i64, i64)> = Vec::new();
    for (server_id, report) in reports {
        if let Err(e) = RecordService::save_report(&txn, server_id, report).await {
            tracing::error!("Failed to save record for {server_id}: {e}");
        } else {
            count += 1;
        }

        if let Some(ref gpu) = report.gpu
            && let Err(e) = RecordService::save_gpu_records(&txn, server_id, gpu).await
        {
            tracing::error!("Failed to save GPU records for {server_id}: {e}");
        }

        let curr_in = report.net_in_transfer;
        let curr_out = report.net_out_transfer;

        if curr_in == 0 && curr_out == 0 {
            continue;
        }

        let (delta_in, delta_out) = if let Some(&(prev_in, prev_out)) =
            transfer_cache.get(server_id)
        {
            compute_delta(prev_in, prev_out, curr_in, curr_out)
        } else {
            cache_updates.push((server_id.clone(), curr_in, curr_out));
            if let Err(e) = TrafficService::upsert_state(&txn, server_id, curr_in, curr_out).await {
                tracing::error!("Failed to upsert traffic state for {server_id}: {e}");
            }
            continue;
        };

        cache_updates.push((server_id.clone(), curr_in, curr_out));

        if (delta_in > 0 || delta_out > 0)
            && let Err(e) =
                TrafficService::upsert_hourly(&txn, server_id, hour, delta_in, delta_out).await
        {
            tracing::error!("Failed to upsert traffic hourly for {server_id}: {e}");
        }

        if let Err(e) = TrafficService::upsert_state(&txn, server_id, curr_in, curr_out).await {
            tracing::error!("Failed to upsert traffic state for {server_id}: {e}");
        }
    }

    if let Err(e) = txn.commit().await {
        tracing::error!("Failed to commit record writer transaction: {e}");
        return 0;
    }

    for (server_id, curr_in, curr_out) in cache_updates {
        transfer_cache.insert(server_id, (curr_in, curr_out));
    }

    tracing::debug!("Wrote {count} metric records");
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::{record, server, traffic_hourly, traffic_state};
    use crate::service::auth::AuthService;
    use crate::test_utils::setup_test_db;
    use chrono::TimeZone;
    use sea_orm::{
        ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set,
    };
    use serverbee_common::constants::CAP_DEFAULT;
    use serverbee_common::types::SystemReport;

    /// Fixed instant used for all deterministic assertions (2026-03-17 10:30:00 UTC).
    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 17, 10, 30, 0).unwrap()
    }

    /// Insert a parent `server` row so FK-constrained record/traffic writes succeed.
    async fn insert_test_server(db: &DatabaseConnection, id: &str) {
        let token_hash = AuthService::hash_password("test").expect("hash_password should succeed");
        let now = Utc::now();
        server::ActiveModel {
            id: Set(id.to_string()),
            token_hash: Set(Some(token_hash)),
            token_prefix: Set(Some("serverbee_test".to_string())),
            name: Set("Test Server".to_string()),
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
        .expect("insert test server should succeed");
    }

    fn report_with_transfer(net_in: i64, net_out: i64) -> Arc<SystemReport> {
        Arc::new(SystemReport {
            cpu: 12.5,
            mem_used: 2048,
            net_in_transfer: net_in,
            net_out_transfer: net_out,
            ..Default::default()
        })
    }

    /// Happy path: a batch of reports is persisted as records, one per server.
    #[tokio::test]
    async fn flush_reports_persists_records_for_batch() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-a").await;
        insert_test_server(&db, "srv-b").await;

        // Zero transfer so the traffic branch short-circuits; we only assert records here.
        let reports = vec![
            ("srv-a".to_string(), report_with_transfer(0, 0)),
            ("srv-b".to_string(), report_with_transfer(0, 0)),
        ];
        let mut cache: HashMap<String, (i64, i64)> = HashMap::new();

        let written = flush_reports(&db, &reports, &mut cache, fixed_now()).await;
        assert_eq!(written, 2, "both reports should be written as records");

        let rec_a = record::Entity::find()
            .filter(record::Column::ServerId.eq("srv-a"))
            .all(&db)
            .await
            .expect("query srv-a records should succeed");
        assert_eq!(rec_a.len(), 1, "srv-a should have exactly one record");
        assert!(
            (rec_a[0].cpu - 12.5).abs() < f64::EPSILON,
            "persisted cpu should match the report"
        );
        assert_eq!(rec_a[0].mem_used, 2048, "persisted mem_used should match");

        let rec_b = record::Entity::find()
            .filter(record::Column::ServerId.eq("srv-b"))
            .all(&db)
            .await
            .expect("query srv-b records should succeed");
        assert_eq!(rec_b.len(), 1, "srv-b should have exactly one record");

        // Zero-transfer reports never touch the traffic tables or the cache.
        assert!(cache.is_empty(), "zero-transfer report must not seed cache");
        let states = traffic_state::Entity::find()
            .all(&db)
            .await
            .expect("query traffic_state should succeed");
        assert!(
            states.is_empty(),
            "no traffic_state rows for zero-transfer reports"
        );
    }

    /// First observation with non-zero transfer: state is seeded, cache primed,
    /// but no hourly delta is written (no previous baseline).
    #[tokio::test]
    async fn flush_reports_first_observation_seeds_state_only() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-c").await;

        let reports = vec![("srv-c".to_string(), report_with_transfer(1_000, 2_000))];
        let mut cache: HashMap<String, (i64, i64)> = HashMap::new();

        let written = flush_reports(&db, &reports, &mut cache, fixed_now()).await;
        assert_eq!(written, 1, "the single report should be recorded");

        // Cache is primed with the current counters.
        assert_eq!(
            cache.get("srv-c"),
            Some(&(1_000i64, 2_000i64)),
            "cache should hold the first observation"
        );

        // traffic_state seeded with the raw counters.
        let state = traffic_state::Entity::find()
            .filter(traffic_state::Column::ServerId.eq("srv-c"))
            .one(&db)
            .await
            .expect("query traffic_state should succeed")
            .expect("traffic_state row should exist");
        assert_eq!(state.last_in, 1_000);
        assert_eq!(state.last_out, 2_000);

        // No hourly delta on first observation (no prior baseline).
        let hourly = traffic_hourly::Entity::find()
            .filter(traffic_hourly::Column::ServerId.eq("srv-c"))
            .all(&db)
            .await
            .expect("query traffic_hourly should succeed");
        assert!(
            hourly.is_empty(),
            "first observation must not write an hourly delta"
        );
    }

}
