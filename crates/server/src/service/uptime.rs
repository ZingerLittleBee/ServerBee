use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, SecondsFormat, Utc};
use sea_orm::*;
use serde::Serialize;

use crate::entity::{server, uptime_daily};
use crate::error::AppError;

/// A single day's uptime data, with gap-filling for missing dates.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct UptimeDailyEntry {
    pub date: NaiveDate,
    pub total_minutes: i32,
    pub online_minutes: i32,
    pub downtime_incidents: i32,
}

pub struct UptimeService;

impl UptimeService {
    /// Get daily uptime records for a server, returning exactly `days` entries.
    ///
    /// Date range: `[today - (days-1), today]` (inclusive).
    /// Missing dates are gap-filled with zeros. Results are ordered date-ascending.
    pub async fn get_daily_filled(
        db: &DatabaseConnection,
        server_id: &str,
        days: u32,
    ) -> Result<Vec<UptimeDailyEntry>, AppError> {
        let today = Utc::now().date_naive();
        let start_date = today - chrono::Duration::days((days as i64) - 1);

        // Fetch existing records in the date range
        let records = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(server_id))
            .filter(uptime_daily::Column::Date.gte(start_date))
            .filter(uptime_daily::Column::Date.lte(today))
            .order_by_asc(uptime_daily::Column::Date)
            .all(db)
            .await?;

        // Build a lookup map: date -> record
        let mut record_map: std::collections::HashMap<NaiveDate, &uptime_daily::Model> =
            std::collections::HashMap::new();
        for r in &records {
            record_map.insert(r.date, r);
        }

        // Generate exactly `days` entries, gap-filling with zeros
        let mut result = Vec::with_capacity(days as usize);
        let mut current = start_date;
        while current <= today {
            let entry = if let Some(r) = record_map.get(&current) {
                UptimeDailyEntry {
                    date: current,
                    total_minutes: r.total_minutes,
                    online_minutes: r.online_minutes,
                    downtime_incidents: r.downtime_incidents,
                }
            } else {
                UptimeDailyEntry {
                    date: current,
                    total_minutes: 0,
                    online_minutes: 0,
                    downtime_incidents: 0,
                }
            };
            result.push(entry);
            current += chrono::Duration::days(1);
        }

        Ok(result)
    }

    pub async fn get_daily_filled_batch(
        db: &DatabaseConnection,
        server_ids: &[String],
        days: u32,
    ) -> Result<HashMap<String, Vec<UptimeDailyEntry>>, AppError> {
        if server_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let today = Utc::now().date_naive();
        let start_date = today - chrono::Duration::days((days as i64) - 1);

        let records = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.is_in(server_ids.iter().cloned()))
            .filter(uptime_daily::Column::Date.gte(start_date))
            .filter(uptime_daily::Column::Date.lte(today))
            .order_by_asc(uptime_daily::Column::Date)
            .all(db)
            .await?;

        let mut records_by_server: HashMap<&str, HashMap<NaiveDate, &uptime_daily::Model>> =
            HashMap::new();
        for r in &records {
            records_by_server
                .entry(r.server_id.as_str())
                .or_default()
                .insert(r.date, r);
        }

        let mut out = HashMap::with_capacity(server_ids.len());
        for server_id in server_ids {
            let record_map = records_by_server.get(server_id.as_str());
            let mut entries = Vec::with_capacity(days as usize);
            let mut current = start_date;
            while current <= today {
                let entry = if let Some(r) = record_map.and_then(|m| m.get(&current)) {
                    UptimeDailyEntry {
                        date: current,
                        total_minutes: r.total_minutes,
                        online_minutes: r.online_minutes,
                        downtime_incidents: r.downtime_incidents,
                    }
                } else {
                    UptimeDailyEntry {
                        date: current,
                        total_minutes: 0,
                        online_minutes: 0,
                        downtime_incidents: 0,
                    }
                };
                entries.push(entry);
                current += chrono::Duration::days(1);
            }
            out.insert(server_id.clone(), entries);
        }

        Ok(out)
    }

    pub async fn aggregate_daily(db: &DatabaseConnection) -> Result<u32, AppError> {
        Self::aggregate_daily_at(db, Utc::now()).await
    }

    pub(crate) async fn aggregate_daily_at(
        db: &DatabaseConnection,
        now: chrono::DateTime<Utc>,
    ) -> Result<u32, AppError> {
        let servers = server::Entity::find().all(db).await?;
        if servers.is_empty() {
            return Ok(0);
        }

        let today = now.date_naive();
        let yesterday = today - chrono::Duration::days(1);

        let yesterday_start_dt = yesterday.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let today_start_dt = today.and_hms_opt(0, 0, 0).unwrap().and_utc();

        let yesterday_start = yesterday_start_dt.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        let today_start = today_start_dt.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        let today_end = now.to_rfc3339_opts(SecondsFormat::AutoSi, false);

        let today_total_minutes = (now - today_start_dt).num_minutes().max(1) as i32;

        // Fetch existing yesterday rows in one query so we can:
        // 1. Skip servers whose yesterday row is already finalized (>= 1440m), preventing
        //    later ticks (after record retention prunes yesterday's records) from overwriting it.
        // 2. Finalize servers with an incomplete yesterday row (< 1440m) even if offline at midnight.
        let existing_yesterday = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::Date.eq(yesterday))
            .all(db)
            .await?;

        let mut finalized_yesterday = HashSet::new();
        let mut incomplete_yesterday = HashSet::new();
        for row in existing_yesterday {
            if row.total_minutes >= 1440 {
                finalized_yesterday.insert(row.server_id);
            } else {
                incomplete_yesterday.insert(row.server_id);
            }
        }

        // Also aggregate yesterday when at least one server is not yet finalized,
        // so hourly ticks straddling UTC midnight capture yesterday's final partial
        // hour instead of permanently dropping it.
        let yesterday_stats = if servers
            .iter()
            .all(|srv| finalized_yesterday.contains(&srv.id))
        {
            HashMap::new()
        } else {
            Self::query_record_stats(db, &yesterday_start, &today_start).await?
        };
        let today_stats = Self::query_record_stats(db, &today_start, &today_end).await?;

        let yesterday_date_str = yesterday.format("%Y-%m-%d").to_string();
        let today_date_str = today.format("%Y-%m-%d").to_string();
        let txn = db.begin().await?;
        let mut aggregated_servers = 0u32;

        for srv in &servers {
            if !finalized_yesterday.contains(&srv.id)
                && (yesterday_stats.contains_key(&srv.id) || incomplete_yesterday.contains(&srv.id))
            {
                let (online_minutes, downtime_incidents) =
                    yesterday_stats.get(&srv.id).copied().unwrap_or((0, 0));
                Self::upsert_uptime_row(
                    &txn,
                    &srv.id,
                    &yesterday_date_str,
                    1440,
                    online_minutes,
                    downtime_incidents,
                )
                .await?;
            }

            let (online_minutes, downtime_incidents) =
                today_stats.get(&srv.id).copied().unwrap_or((0, 0));
            Self::upsert_uptime_row(
                &txn,
                &srv.id,
                &today_date_str,
                today_total_minutes,
                online_minutes,
                downtime_incidents,
            )
            .await?;

            aggregated_servers += 1;
        }

        txn.commit().await?;
        Ok(aggregated_servers)
    }

    async fn query_record_stats(
        db: &DatabaseConnection,
        range_start: &str,
        range_end: &str,
    ) -> Result<HashMap<String, (i32, i32)>, AppError> {
        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT server_id, time FROM records WHERE time >= $1 AND time < $2 ORDER BY server_id, time",
                [range_start.into(), range_end.into()],
            ))
            .await?;

        let mut stats: HashMap<String, (i32, i32, chrono::DateTime<Utc>)> = HashMap::new();
        for row in &rows {
            let server_id: String = row
                .try_get_by_index(0)
                .map_err(|e| AppError::Internal(format!("Failed to read server_id: {e}")))?;
            let time: chrono::DateTime<Utc> = row
                .try_get_by_index(1)
                .map_err(|e| AppError::Internal(format!("Failed to read record time: {e}")))?;

            match stats.get_mut(&server_id) {
                Some((count, incidents, prev_time)) => {
                    *count += 1;
                    if (time - *prev_time).num_seconds() > 120 {
                        *incidents += 1;
                    }
                    *prev_time = time;
                }
                None => {
                    stats.insert(server_id, (1, 0, time));
                }
            }
        }

        Ok(stats
            .into_iter()
            .map(|(server_id, (count, incidents, _))| (server_id, (count, incidents)))
            .collect())
    }

    async fn upsert_uptime_row<C: ConnectionTrait>(
        db: &C,
        server_id: &str,
        date_str: &str,
        total_minutes: i32,
        online_minutes: i32,
        downtime_incidents: i32,
    ) -> Result<(), AppError> {
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO uptime_daily (server_id, date, total_minutes, online_minutes, downtime_incidents) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT(server_id, date) DO UPDATE SET \
                 total_minutes = excluded.total_minutes, \
                 online_minutes = excluded.online_minutes, \
                 downtime_incidents = excluded.downtime_incidents",
            [
                server_id.into(),
                date_str.into(),
                total_minutes.into(),
                online_minutes.into(),
                downtime_incidents.into(),
            ],
        ))
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::setup_test_db;
    use sea_orm::ConnectionTrait;

    #[tokio::test]
    async fn test_get_daily_filled_date_range() {
        let (db, _tmp) = setup_test_db().await;

        let today = Utc::now().date_naive();
        let entries = UptimeService::get_daily_filled(&db, "server-1", 3)
            .await
            .unwrap();

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].date, today - chrono::Duration::days(2));
        assert_eq!(entries[1].date, today - chrono::Duration::days(1));
        assert_eq!(entries[2].date, today);
    }

    #[tokio::test]
    async fn test_get_daily_filled_with_data() {
        let (db, _tmp) = setup_test_db().await;

        let today = Utc::now().date_naive();
        let yesterday = today - chrono::Duration::days(1);

        // Insert uptime data for yesterday only
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO uptime_daily (server_id, date, total_minutes, online_minutes, downtime_incidents) VALUES ($1, $2, $3, $4, $5)",
            [
                "server-1".into(),
                yesterday.format("%Y-%m-%d").to_string().into(),
                1440i32.into(),
                1400i32.into(),
                2i32.into(),
            ],
        ))
        .await
        .unwrap();

        let entries = UptimeService::get_daily_filled(&db, "server-1", 3)
            .await
            .unwrap();

        assert_eq!(entries.len(), 3);

        // Day before yesterday: gap-filled with zeros
        assert_eq!(entries[0].total_minutes, 0);
        assert_eq!(entries[0].online_minutes, 0);

        // Yesterday: should have actual data
        assert_eq!(entries[1].date, yesterday);
        assert_eq!(entries[1].total_minutes, 1440);
        assert_eq!(entries[1].online_minutes, 1400);
        assert_eq!(entries[1].downtime_incidents, 2);

        // Today: gap-filled with zeros
        assert_eq!(entries[2].total_minutes, 0);
        assert_eq!(entries[2].online_minutes, 0);
    }

    #[tokio::test]
    async fn test_aggregate_daily_counts_rfc3339_records() {
        let (db, _tmp) = setup_test_db().await;

        let now = Utc::now();
        let server_id = "test-server-uptime";

        // Insert a server
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO servers (id, token_hash, token_prefix, name, weight, hidden, capabilities, protocol_version, features, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 0, 0, 0, 1, '[]', $5, $5)",
            [
                server_id.into(),
                "hash".into(),
                "prefix".into(),
                "Test Server".into(),
                now.to_rfc3339_opts(SecondsFormat::AutoSi, false).into(),
            ],
        ))
        .await
        .unwrap();

        // Insert 5 records with RFC3339 timestamps (as sea-orm stores DateTimeUtc)
        for i in 0..5 {
            let time = now - chrono::Duration::minutes(i * 2);
            let time_str = time.to_rfc3339_opts(SecondsFormat::AutoSi, false);
            db.execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO records (server_id, time, cpu, mem_used, swap_used, disk_used, \
                 net_in_speed, net_out_speed, net_in_transfer, net_out_transfer, \
                 load1, load5, load15, tcp_conn, udp_conn, process_count) \
                 VALUES ($1, $2, 0.5, 100, 0, 200, 0, 0, 0, 0, 0.1, 0.1, 0.1, 10, 5, 50)",
                [server_id.into(), time_str.into()],
            ))
            .await
            .unwrap();
        }

        // Run aggregation
        let count = UptimeService::aggregate_daily(&db).await.unwrap();
        assert_eq!(count, 1, "Should aggregate for 1 server");

        // Verify the uptime_daily record was created with correct online_minutes
        let entries = UptimeService::get_daily_filled(&db, server_id, 1)
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].online_minutes, 5,
            "Should count 5 records as 5 online minutes"
        );
        assert!(
            entries[0].total_minutes > 0,
            "total_minutes should be > 0 for today"
        );
    }

    #[tokio::test]
    async fn test_aggregate_daily_captures_yesterdays_final_hour_across_utc_midnight() {
        use chrono::TimeZone;

        let (db, _tmp) = setup_test_db().await;
        let srv_active = "srv-midnight-active";
        let srv_offline_late = "srv-midnight-offline-late";
        let srv_brand_new = "srv-brand-new-today";

        let created = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        let created_str = created.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        for sid in [srv_active, srv_offline_late, srv_brand_new] {
            db.execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO servers (id, token_hash, token_prefix, name, weight, hidden, capabilities, protocol_version, features, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, 0, 0, 0, 1, '[]', $5, $5)",
                [
                    sid.into(),
                    "hash".into(),
                    "prefix".into(),
                    sid.into(),
                    created_str.clone().into(),
                ],
            ))
            .await
            .unwrap();
        }

        let insert_rec = |server_id: &'static str, ts: chrono::DateTime<Utc>| {
            let db = db.clone();
            async move {
                db.execute(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "INSERT INTO records (server_id, time, cpu, mem_used, swap_used, disk_used, \
                     net_in_speed, net_out_speed, net_in_transfer, net_out_transfer, \
                     load1, load5, load15, tcp_conn, udp_conn, process_count) \
                     VALUES ($1, $2, 0.5, 100, 0, 200, 0, 0, 0, 0, 0.1, 0.1, 0.1, 10, 5, 50)",
                    [
                        server_id.into(),
                        ts.to_rfc3339_opts(SecondsFormat::AutoSi, false).into(),
                    ],
                ))
                .await
                .unwrap();
            }
        };

        // Pre-midnight tick at 2026-06-01 23:30:00 UTC:
        // srv_active has 2 records before 23:30; srv_offline_late has 0 records but gets a partial row (1410m).
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 1, 23, 20, 0).unwrap(),
        )
        .await;
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 1, 23, 21, 0).unwrap(),
        )
        .await;

        let before_midnight = Utc.with_ymd_and_hms(2026, 6, 1, 23, 30, 0).unwrap();
        UptimeService::aggregate_daily_at(&db, before_midnight)
            .await
            .unwrap();

        // Remove srv_brand_new's June 1 row to simulate a server added on June 2.
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "DELETE FROM uptime_daily WHERE server_id = $1 AND date = '2026-06-01'",
            [srv_brand_new.into()],
        ))
        .await
        .unwrap();

        // Late records arrive in the final 30 minutes of June 1 (after the 23:30 tick),
        // plus early records on June 2.
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 1, 23, 45, 0).unwrap(),
        )
        .await;
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 1, 23, 55, 0).unwrap(),
        )
        .await;
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 1, 23, 59, 0).unwrap(),
        )
        .await;
        insert_rec(
            srv_active,
            Utc.with_ymd_and_hms(2026, 6, 2, 0, 10, 0).unwrap(),
        )
        .await;

        // Post-midnight hourly tick at 2026-06-02 00:30:00 UTC.
        let after_midnight = Utc.with_ymd_and_hms(2026, 6, 2, 0, 30, 0).unwrap();
        let count = UptimeService::aggregate_daily_at(&db, after_midnight)
            .await
            .unwrap();
        assert_eq!(count, 3);

        let june_1 = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let june_2 = NaiveDate::from_ymd_opt(2026, 6, 2).unwrap();

        // srv_active: June 1 must be finalized to 1440m with all 5 records (2 pre-tick + 3 final-hour).
        let active_yest = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_active))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .expect("yesterday row must exist");
        assert_eq!(active_yest.total_minutes, 1440);
        assert_eq!(active_yest.online_minutes, 5);

        // srv_active: June 2 captures only June 2's record and 30 elapsed minutes.
        let active_today = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_active))
            .filter(uptime_daily::Column::Date.eq(june_2))
            .one(&db)
            .await
            .unwrap()
            .expect("today row must exist");
        assert_eq!(active_today.total_minutes, 30);
        assert_eq!(active_today.online_minutes, 1);

        // srv_offline_late: partial June 1 row (1410m) must be finalized to 1440m.
        let offline_yest = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_offline_late))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .expect("incomplete yesterday row must be finalized");
        assert_eq!(offline_yest.total_minutes, 1440);
        assert_eq!(offline_yest.online_minutes, 0);

        // srv_brand_new: had no June 1 records and no June 1 row, so no fake outage is created.
        let brand_new_yest = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_brand_new))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap();
        assert!(
            brand_new_yest.is_none(),
            "must not fabricate a yesterday outage row for a server with no yesterday data"
        );
    }

    #[tokio::test]
    async fn test_aggregate_daily_does_not_overwrite_finalized_yesterday_after_record_pruning() {
        use chrono::TimeZone;

        let (db, _tmp) = setup_test_db().await;
        let srv_id = "srv-finalized-yesterday";

        let created = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        let created_str = created.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO servers (id, token_hash, token_prefix, name, weight, hidden, capabilities, protocol_version, features, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 0, 0, 0, 1, '[]', $5, $5)",
            [
                srv_id.into(),
                "hash".into(),
                "prefix".into(),
                srv_id.into(),
                created_str.into(),
            ],
        ))
        .await
        .unwrap();

        let insert_rec = |ts: chrono::DateTime<Utc>| {
            let db = db.clone();
            async move {
                db.execute(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "INSERT INTO records (server_id, time, cpu, mem_used, swap_used, disk_used, \
                     net_in_speed, net_out_speed, net_in_transfer, net_out_transfer, \
                     load1, load5, load15, tcp_conn, udp_conn, process_count) \
                     VALUES ($1, $2, 0.5, 100, 0, 200, 0, 0, 0, 0, 0.1, 0.1, 0.1, 10, 5, 50)",
                    [
                        srv_id.into(),
                        ts.to_rfc3339_opts(SecondsFormat::AutoSi, false).into(),
                    ],
                ))
                .await
                .unwrap();
            }
        };

        // 5 records spread across 2026-06-01 (4 gaps > 120s => 4 downtime incidents).
        for (hour, min) in [(1, 0), (6, 0), (12, 0), (18, 0), (23, 55)] {
            insert_rec(Utc.with_ymd_and_hms(2026, 6, 1, hour, min, 0).unwrap()).await;
        }

        // First post-midnight tick finalizes June 1 to 1440 total_minutes.
        UptimeService::aggregate_daily_at(&db, Utc.with_ymd_and_hms(2026, 6, 2, 0, 30, 0).unwrap())
            .await
            .unwrap();

        let june_1 = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let june_2 = NaiveDate::from_ymd_opt(2026, 6, 2).unwrap();

        let finalized = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_id))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .expect("June 1 row must be finalized");
        assert_eq!(finalized.total_minutes, 1440);
        assert_eq!(finalized.online_minutes, 5);
        assert_eq!(finalized.downtime_incidents, 4);

        // Simulate retention.records_days == 1 partial pruning during June 2.
        let partial_cutoff = Utc
            .with_ymd_and_hms(2026, 6, 1, 15, 0, 0)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::AutoSi, false);
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "DELETE FROM records WHERE time < $1",
            [partial_cutoff.into()],
        ))
        .await
        .unwrap();

        UptimeService::aggregate_daily_at(&db, Utc.with_ymd_and_hms(2026, 6, 2, 15, 0, 0).unwrap())
            .await
            .unwrap();

        let after_partial_prune = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_id))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .expect("June 1 row must remain");
        assert_eq!(after_partial_prune.total_minutes, 1440);
        assert_eq!(
            after_partial_prune.online_minutes, 5,
            "partial record pruning must not overwrite finalized yesterday row"
        );
        assert_eq!(after_partial_prune.downtime_incidents, 4);

        // Simulate full pruning of June 1 records plus a new June 2 record.
        let full_cutoff = Utc
            .with_ymd_and_hms(2026, 6, 2, 0, 0, 0)
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::AutoSi, false);
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "DELETE FROM records WHERE time < $1",
            [full_cutoff.into()],
        ))
        .await
        .unwrap();
        insert_rec(Utc.with_ymd_and_hms(2026, 6, 2, 22, 0, 0).unwrap()).await;

        UptimeService::aggregate_daily_at(&db, Utc.with_ymd_and_hms(2026, 6, 2, 23, 0, 0).unwrap())
            .await
            .unwrap();

        let after_full_prune = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_id))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .expect("June 1 row must remain");
        assert_eq!(after_full_prune.total_minutes, 1440);
        assert_eq!(
            after_full_prune.online_minutes, 5,
            "full record pruning must not overwrite finalized yesterday row"
        );
        assert_eq!(after_full_prune.downtime_incidents, 4);

        // Today's aggregation still updates normally.
        let today_row = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq(srv_id))
            .filter(uptime_daily::Column::Date.eq(june_2))
            .one(&db)
            .await
            .unwrap()
            .expect("June 2 row must exist");
        assert_eq!(today_row.total_minutes, 23 * 60);
        assert_eq!(today_row.online_minutes, 1);
    }
}
