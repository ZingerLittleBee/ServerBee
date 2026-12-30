use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, SecondsFormat, Utc};
use sea_orm::*;
use serde::Serialize;

use crate::entity::uptime_daily;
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
        let today = now.date_naive();
        let yesterday = today - chrono::Duration::days(1);
        let yesterday_date_str = yesterday.format("%Y-%m-%d").to_string();
        let today_date_str = today.format("%Y-%m-%d").to_string();

        // Fetch server IDs together with each server's yesterday total_minutes
        // via idx_uptime_daily_unique(server_id, date) so we avoid a full
        // `uptime_daily` scan and can skip already-finalized servers per-server.
        let server_rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT s.id, u.total_minutes \
                 FROM servers s \
                 LEFT JOIN uptime_daily u ON u.server_id = s.id AND u.date = $1",
                [yesterday_date_str.clone().into()],
            ))
            .await?;

        if server_rows.is_empty() {
            return Ok(0);
        }

        let mut server_ids = Vec::with_capacity(server_rows.len());
        let mut finalized_yesterday = HashSet::new();
        let mut incomplete_yesterday = HashSet::new();
        for row in server_rows {
            let server_id: String = row
                .try_get_by_index(0)
                .map_err(|e| AppError::Internal(format!("Failed to read server_id: {e}")))?;
            let total_minutes: Option<i32> = row
                .try_get_by_index(1)
                .map_err(|e| AppError::Internal(format!("Failed to read total_minutes: {e}")))?;
            if let Some(mins) = total_minutes {
                if mins >= 1440 {
                    finalized_yesterday.insert(server_id.clone());
                } else {
                    incomplete_yesterday.insert(server_id.clone());
                }
            }
            server_ids.push(server_id);
        }

        let yesterday_start_dt = yesterday.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let today_start_dt = today.and_hms_opt(0, 0, 0).unwrap().and_utc();

        let yesterday_start = yesterday_start_dt.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        let today_start = today_start_dt.to_rfc3339_opts(SecondsFormat::AutoSi, false);
        let today_end = now.to_rfc3339_opts(SecondsFormat::AutoSi, false);

        let today_total_minutes = (now - today_start_dt).num_minutes().max(1) as i32;

        // Only scan yesterday's records for servers whose yesterday row is not
        // yet finalized (>= 1440m). Checking per-server in SQL ensures that
        // adding a brand-new server today does not re-scan yesterday for all
        // already-finalized servers on every hourly tick.
        let yesterday_stats = if finalized_yesterday.len() == server_ids.len() {
            HashMap::new()
        } else {
            Self::query_record_stats_filtered(
                db,
                &yesterday_start,
                &today_start,
                Some(&yesterday_date_str),
            )
            .await?
        };
        let today_stats = Self::query_record_stats(db, &today_start, &today_end).await?;

        let txn = db.begin().await?;
        let mut aggregated_servers = 0u32;

        for server_id in &server_ids {
            if !finalized_yesterday.contains(server_id)
                && (yesterday_stats.contains_key(server_id)
                    || incomplete_yesterday.contains(server_id))
            {
                let (online_minutes, downtime_incidents) =
                    yesterday_stats.get(server_id).copied().unwrap_or((0, 0));
                Self::upsert_uptime_row(
                    &txn,
                    server_id,
                    &yesterday_date_str,
                    1440,
                    online_minutes,
                    downtime_incidents,
                )
                .await?;
            }

            let (online_minutes, downtime_incidents) =
                today_stats.get(server_id).copied().unwrap_or((0, 0));
            Self::upsert_uptime_row(
                &txn,
                server_id,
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

    /// Build the SQLite in-SQL `LAG()` aggregation query for `query_record_stats`.
    ///
    /// Driving from `servers s` with a correlated scalar subquery forces SQLite
    /// to use `COVERING INDEX idx_records_server_id_time (server_id=? AND time>? AND time<?)`
    /// with zero temp B-tree sorts and zero table-heap lookups (even without `ANALYZE`),
    /// returning one packed `(online_minutes << 32) | downtime_incidents` row per server.
    ///
    /// A gap is counted as a downtime incident when `(time - prev_time).num_seconds() > 120`,
    /// which for non-negative durations is equivalent to `>= 121_000 ms`.
    fn record_stats_sql(exclude_finalized_date: bool) -> &'static str {
        if exclude_finalized_date {
            "SELECT s.id, \
                    ( \
                        SELECT (COUNT(*) << 32) | COALESCE( \
                            SUM( \
                                CASE \
                                    WHEN prev_ts IS NOT NULL \
                                         AND CAST(round((ts - prev_ts) * 1000.0) AS INTEGER) >= 121000 \
                                    THEN 1 \
                                    ELSE 0 \
                                END \
                            ), \
                            0 \
                        ) \
                        FROM ( \
                            SELECT ts, LAG(ts) OVER (ORDER BY time) AS prev_ts \
                            FROM ( \
                                SELECT time, unixepoch(time, 'subsec') AS ts \
                                FROM records \
                                WHERE server_id = s.id AND time >= $1 AND time < $2 \
                            ) \
                        ) \
                    ) AS packed_stats \
             FROM servers s \
             WHERE NOT EXISTS ( \
                 SELECT 1 \
                 FROM uptime_daily u \
                 WHERE u.server_id = s.id AND u.date = $3 AND u.total_minutes >= 1440 \
             )"
        } else {
            "SELECT s.id, \
                    ( \
                        SELECT (COUNT(*) << 32) | COALESCE( \
                            SUM( \
                                CASE \
                                    WHEN prev_ts IS NOT NULL \
                                         AND CAST(round((ts - prev_ts) * 1000.0) AS INTEGER) >= 121000 \
                                    THEN 1 \
                                    ELSE 0 \
                                END \
                            ), \
                            0 \
                        ) \
                        FROM ( \
                            SELECT ts, LAG(ts) OVER (ORDER BY time) AS prev_ts \
                            FROM ( \
                                SELECT time, unixepoch(time, 'subsec') AS ts \
                                FROM records \
                                WHERE server_id = s.id AND time >= $1 AND time < $2 \
                            ) \
                        ) \
                    ) AS packed_stats \
             FROM servers s"
        }
    }

    async fn query_record_stats(
        db: &DatabaseConnection,
        range_start: &str,
        range_end: &str,
    ) -> Result<HashMap<String, (i32, i32)>, AppError> {
        Self::query_record_stats_filtered(db, range_start, range_end, None).await
    }

    async fn query_record_stats_filtered(
        db: &DatabaseConnection,
        range_start: &str,
        range_end: &str,
        exclude_finalized_date: Option<&str>,
    ) -> Result<HashMap<String, (i32, i32)>, AppError> {
        let stmt = match exclude_finalized_date {
            Some(date_str) => Statement::from_sql_and_values(
                db.get_database_backend(),
                Self::record_stats_sql(true),
                [range_start.into(), range_end.into(), date_str.into()],
            ),
            None => Statement::from_sql_and_values(
                db.get_database_backend(),
                Self::record_stats_sql(false),
                [range_start.into(), range_end.into()],
            ),
        };

        let rows = db.query_all(stmt).await?;
        let mut stats = HashMap::with_capacity(rows.len());
        for row in rows {
            let server_id: String = row
                .try_get_by_index(0)
                .map_err(|e| AppError::Internal(format!("Failed to read server_id: {e}")))?;
            let packed: i64 = row
                .try_get_by_index(1)
                .map_err(|e| AppError::Internal(format!("Failed to read packed_stats: {e}")))?;
            let count = (packed >> 32) as i32;
            let incidents = (packed & 0xFFFF_FFFF) as i32;
            if count > 0 {
                stats.insert(server_id, (count, incidents));
            }
        }

        Ok(stats)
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

    #[tokio::test]
    async fn test_query_record_stats_plan_uses_covering_index_without_temp_btree() {
        let (db, _tmp) = setup_test_db().await;

        for (exclude_finalized, values) in [
            (
                false,
                vec![
                    "2026-06-01T00:00:00+00:00".into(),
                    "2026-06-02T00:00:00+00:00".into(),
                ],
            ),
            (
                true,
                vec![
                    "2026-06-01T00:00:00+00:00".into(),
                    "2026-06-02T00:00:00+00:00".into(),
                    "2026-06-01".into(),
                ],
            ),
        ] {
            let plan = db
                .query_all(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    format!("EXPLAIN QUERY PLAN {}", UptimeService::record_stats_sql(exclude_finalized)),
                    values,
                ))
                .await
                .expect("EXPLAIN QUERY PLAN should succeed");

            let detail = plan
                .iter()
                .filter_map(|row| row.try_get::<String>("", "detail").ok())
                .collect::<Vec<_>>()
                .join(" | ");

            assert!(
                detail.contains("COVERING INDEX idx_records_server_id_time"),
                "expected covering index idx_records_server_id_time (exclude_finalized={exclude_finalized}), got: {detail}"
            );
            assert!(
                !detail.contains("TEMP B-TREE"),
                "expected no TEMP B-TREE sort/group (exclude_finalized={exclude_finalized}), got: {detail}"
            );
        }
    }

    #[tokio::test]
    async fn test_query_record_stats_edge_cases_and_parity() {
        let (db, _tmp) = setup_test_db().await;
        let created = "2026-06-01T00:00:00+00:00";

        let servers = [
            "srv-empty",
            "srv-single",
            "srv-exact-120s",
            "srv-subsec-120s",
            "srv-mixed-rfc3339-outages",
            "srv-midnight-bounds",
        ];
        for sid in servers {
            db.execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO servers (id, token_hash, token_prefix, name, weight, hidden, capabilities, protocol_version, features, created_at, updated_at) \
                 VALUES ($1, 'h', 'p', $1, 0, 0, 0, 1, '[]', $2, $2)",
                [sid.into(), created.into()],
            ))
            .await
            .unwrap();
        }

        let insert_raw = |sid: &'static str, ts: &'static str| {
            let db = db.clone();
            async move {
                db.execute(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "INSERT INTO records (server_id, time, cpu, mem_used, swap_used, disk_used, \
                     net_in_speed, net_out_speed, net_in_transfer, net_out_transfer, \
                     load1, load5, load15, tcp_conn, udp_conn, process_count) \
                     VALUES ($1, $2, 0.5, 100, 0, 200, 0, 0, 0, 0, 0.1, 0.1, 0.1, 10, 5, 50)",
                    [sid.into(), ts.into()],
                ))
                .await
                .unwrap();
            }
        };

        // 1 record -> (1, 0)
        insert_raw("srv-single", "2026-06-01T12:00:00+00:00").await;

        // Exact 120s gap -> 0 incidents; 121s gap -> 1 incident
        insert_raw("srv-exact-120s", "2026-06-01T10:00:00+00:00").await;
        insert_raw("srv-exact-120s", "2026-06-01T10:02:00+00:00").await; // +120s => NOT an incident
        insert_raw("srv-exact-120s", "2026-06-01T10:04:01+00:00").await; // +121s => 1 incident

        // Sub-second 120.2s gap -> chrono num_seconds() == 120 -> 0 incidents
        // Followed by 120.9s gap -> num_seconds() == 120 -> 0 incidents
        insert_raw("srv-subsec-120s", "2026-06-01T10:00:00.900+00:00").await;
        insert_raw("srv-subsec-120s", "2026-06-01T10:02:01.100+00:00").await; // +120.2s => 0
        insert_raw("srv-subsec-120s", "2026-06-01T10:04:02.000Z").await; // +120.9s => 0

        // Mixed Z, +00:00, fractional seconds, multiple outages
        insert_raw("srv-mixed-rfc3339-outages", "2026-06-01T01:00:00.100Z").await;
        insert_raw("srv-mixed-rfc3339-outages", "2026-06-01T01:02:01.100+00:00").await; // +121.0s => 1
        insert_raw("srv-mixed-rfc3339-outages", "2026-06-01T01:03:00Z").await; // +58.9s => 0
        insert_raw("srv-mixed-rfc3339-outages", "2026-06-01T01:10:00.500+00:00").await; // +420.5s => 1
        insert_raw("srv-mixed-rfc3339-outages", "2026-06-01T01:15:00.500Z").await; // +300.0s => 1

        // Midnight boundaries: [2026-06-01T00:00:00+00:00, 2026-06-02T00:00:00+00:00)
        insert_raw("srv-midnight-bounds", "2026-05-31T23:59:59+00:00").await; // excluded
        insert_raw("srv-midnight-bounds", "2026-06-01T00:00:00+00:00").await; // included
        insert_raw("srv-midnight-bounds", "2026-06-01T23:59:59+00:00").await; // included (+86399s => 1)
        insert_raw("srv-midnight-bounds", "2026-06-02T00:00:00+00:00").await; // excluded

        let stats = UptimeService::query_record_stats(
            &db,
            "2026-06-01T00:00:00+00:00",
            "2026-06-02T00:00:00+00:00",
        )
        .await
        .expect("query_record_stats should succeed");

        assert!(!stats.contains_key("srv-empty"));
        assert_eq!(stats.get("srv-single"), Some(&(1, 0)));
        assert_eq!(stats.get("srv-exact-120s"), Some(&(3, 1)));
        assert_eq!(stats.get("srv-subsec-120s"), Some(&(3, 0)));
        assert_eq!(stats.get("srv-mixed-rfc3339-outages"), Some(&(5, 3)));
        assert_eq!(stats.get("srv-midnight-bounds"), Some(&(2, 1)));
    }

    #[tokio::test]
    async fn test_per_server_yesterday_finalization_skips_finalized_servers() {
        use chrono::TimeZone;

        let (db, _tmp) = setup_test_db().await;
        let created = "2026-06-01T00:00:00+00:00";

        for sid in ["srv-finalized", "srv-unfinalized", "srv-new-today"] {
            db.execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO servers (id, token_hash, token_prefix, name, weight, hidden, capabilities, protocol_version, features, created_at, updated_at) \
                 VALUES ($1, 'h', 'p', $1, 0, 0, 0, 1, '[]', $2, $2)",
                [sid.into(), created.into()],
            ))
            .await
            .unwrap();
        }

        // Seed yesterday records for both srv-finalized and srv-unfinalized.
        for (sid, ts) in [
            ("srv-finalized", "2026-06-01T10:00:00+00:00"),
            ("srv-finalized", "2026-06-01T10:01:00+00:00"),
            ("srv-unfinalized", "2026-06-01T10:00:00+00:00"),
            ("srv-unfinalized", "2026-06-01T10:05:00+00:00"),
        ] {
            db.execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO records (server_id, time, cpu, mem_used, swap_used, disk_used, \
                 net_in_speed, net_out_speed, net_in_transfer, net_out_transfer, \
                 load1, load5, load15, tcp_conn, udp_conn, process_count) \
                 VALUES ($1, $2, 0.5, 100, 0, 200, 0, 0, 0, 0, 0.1, 0.1, 0.1, 10, 5, 50)",
                [sid.into(), ts.into()],
            ))
            .await
            .unwrap();
        }

        // Mark srv-finalized as already finalized for 2026-06-01 with preserved stats (999, 7).
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO uptime_daily (server_id, date, total_minutes, online_minutes, downtime_incidents) \
             VALUES ('srv-finalized', '2026-06-01', 1440, 999, 7)",
            [],
        ))
        .await
        .unwrap();

        // Filtered stats must exclude srv-finalized and include only srv-unfinalized.
        let filtered = UptimeService::query_record_stats_filtered(
            &db,
            "2026-06-01T00:00:00+00:00",
            "2026-06-02T00:00:00+00:00",
            Some("2026-06-01"),
        )
        .await
        .unwrap();
        assert!(!filtered.contains_key("srv-finalized"));
        assert!(!filtered.contains_key("srv-new-today"));
        assert_eq!(filtered.get("srv-unfinalized"), Some(&(2, 1)));

        // Running aggregate_daily_at on June 2 finalizes srv-unfinalized, keeps srv-finalized untouched,
        // and creates no fake June 1 row for srv-new-today.
        UptimeService::aggregate_daily_at(&db, Utc.with_ymd_and_hms(2026, 6, 2, 1, 0, 0).unwrap())
            .await
            .unwrap();

        let june_1 = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        let fin = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq("srv-finalized"))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((fin.total_minutes, fin.online_minutes, fin.downtime_incidents), (1440, 999, 7));

        let unfin = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq("srv-unfinalized"))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((unfin.total_minutes, unfin.online_minutes, unfin.downtime_incidents), (1440, 2, 1));

        let brand_new = uptime_daily::Entity::find()
            .filter(uptime_daily::Column::ServerId.eq("srv-new-today"))
            .filter(uptime_daily::Column::Date.eq(june_1))
            .one(&db)
            .await
            .unwrap();
        assert!(brand_new.is_none());

        // On the next tick, even though srv-new-today still has no June 1 row,
        // filtered yesterday query returns empty (zero work for the 2 finalized servers).
        let filtered_after = UptimeService::query_record_stats_filtered(
            &db,
            "2026-06-01T00:00:00+00:00",
            "2026-06-02T00:00:00+00:00",
            Some("2026-06-01"),
        )
        .await
        .unwrap();
        assert!(filtered_after.is_empty());
    }
}
