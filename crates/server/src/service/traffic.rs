use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate, SecondsFormat, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, Statement};
use serde::Serialize;

use crate::entity::{server, traffic_state};
use crate::error::AppError;

pub struct TrafficService;

impl TrafficService {
    pub async fn upsert_hourly<C: ConnectionTrait>(
        db: &C,
        server_id: &str,
        hour: chrono::DateTime<Utc>,
        delta_in: i64,
        delta_out: i64,
    ) -> Result<(), AppError> {
        let hour_str = hour.format("%Y-%m-%d %H:%M:%S").to_string();
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO traffic_hourly (server_id, hour, bytes_in, bytes_out) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT(server_id, hour) DO UPDATE SET \
             bytes_in = traffic_hourly.bytes_in + excluded.bytes_in, \
             bytes_out = traffic_hourly.bytes_out + excluded.bytes_out",
            [
                server_id.into(),
                hour_str.into(),
                delta_in.into(),
                delta_out.into(),
            ],
        ))
        .await?;
        Ok(())
    }

    pub async fn upsert_state<C: ConnectionTrait>(
        db: &C,
        server_id: &str,
        last_in: i64,
        last_out: i64,
    ) -> Result<(), AppError> {
        let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
        db.execute(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO traffic_state (server_id, last_in, last_out, updated_at) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT(server_id) DO UPDATE SET \
             last_in = excluded.last_in, \
             last_out = excluded.last_out, \
             updated_at = excluded.updated_at",
            [
                server_id.into(),
                last_in.into(),
                last_out.into(),
                now.into(),
            ],
        ))
        .await?;
        Ok(())
    }

    /// Load all traffic_state rows into a HashMap for the transfer cache.
    pub async fn load_transfer_cache(
        db: &DatabaseConnection,
    ) -> Result<HashMap<String, (i64, i64)>, AppError> {
        let rows = traffic_state::Entity::find().all(db).await?;
        let mut cache = HashMap::new();
        for row in rows {
            cache.insert(row.server_id, (row.last_in, row.last_out));
        }
        Ok(cache)
    }

    /// Aggregate hourly traffic into daily buckets using the given timezone.
    pub async fn aggregate_daily(db: &DatabaseConnection, timezone: &str) -> Result<u64, AppError> {
        use chrono_tz::Tz;
        let tz: Tz = timezone
            .parse()
            .map_err(|_| AppError::Internal(format!("Invalid timezone: {timezone}")))?;

        // Get all hourly rows that haven't been aggregated into daily yet
        // We aggregate yesterday and today in local timezone
        let now = Utc::now().with_timezone(&tz);
        let today_local = now.date_naive();
        let yesterday_local = today_local - Duration::days(1);

        // Process yesterday and today
        let mut total_affected = 0u64;
        for date in [yesterday_local, today_local] {
            total_affected += Self::aggregate_daily_for_date(db, date, &tz).await?;
        }

        Ok(total_affected)
    }

    async fn aggregate_daily_for_date(
        db: &DatabaseConnection,
        date: NaiveDate,
        tz: &chrono_tz::Tz,
    ) -> Result<u64, AppError> {
        let Some((start_utc, end_utc)) = local_date_utc_bounds(date, tz) else {
            return Ok(0);
        };

        let start_str = start_utc.format("%Y-%m-%d %H:%M:%S").to_string();
        let end_str = end_utc.format("%Y-%m-%d %H:%M:%S").to_string();
        let date_str = date.format("%Y-%m-%d").to_string();

        // Aggregate and upsert into traffic_daily
        let result = db
            .execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO traffic_daily (server_id, date, bytes_in, bytes_out) \
                 SELECT server_id, $1, SUM(bytes_in), SUM(bytes_out) \
                 FROM traffic_hourly \
                 WHERE hour >= $2 AND hour <= $3 \
                 GROUP BY server_id \
                 ON CONFLICT(server_id, date) DO UPDATE SET \
                 bytes_in = excluded.bytes_in, \
                 bytes_out = excluded.bytes_out",
                [date_str.into(), start_str.into(), end_str.into()],
            ))
            .await?;

        Ok(result.rows_affected())
    }

    /// Clean up traffic_hourly rows older than the given number of days.
    pub async fn cleanup_hourly(db: &DatabaseConnection, days: u32) -> Result<u64, AppError> {
        let cutoff = (Utc::now() - Duration::days(days as i64))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let result = db
            .execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM traffic_hourly WHERE hour < $1",
                [cutoff.into()],
            ))
            .await?;
        Ok(result.rows_affected())
    }

    /// Clean up traffic_daily rows older than the given number of days.
    pub async fn cleanup_daily(db: &DatabaseConnection, days: u32) -> Result<u64, AppError> {
        let cutoff = (Utc::now() - Duration::days(days as i64))
            .naive_utc()
            .date()
            .format("%Y-%m-%d")
            .to_string();
        let result = db
            .execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM traffic_daily WHERE date < $1",
                [cutoff.into()],
            ))
            .await?;
        Ok(result.rows_affected())
    }

    /// Clean up task_results older than the given number of days.
    pub async fn cleanup_task_results(db: &DatabaseConnection, days: u32) -> Result<u64, AppError> {
        // Use RFC3339 format to match sea-orm's DateTimeUtc storage format
        let cutoff = (Utc::now() - Duration::days(days as i64))
            .to_rfc3339_opts(SecondsFormat::AutoSi, false);
        let result = db
            .execute(Statement::from_sql_and_values(
                db.get_database_backend(),
                "DELETE FROM task_results WHERE finished_at < $1",
                [cutoff.into()],
            ))
            .await?;
        Ok(result.rows_affected())
    }

    /// Query total traffic for a server within a date range, combining daily + hourly for today.
    pub async fn query_cycle_traffic(
        db: &DatabaseConnection,
        server_id: &str,
        start_date: NaiveDate,
        end_date: NaiveDate,
    ) -> Result<(i64, i64), AppError> {
        let start_str = start_date.format("%Y-%m-%d").to_string();
        let end_str = end_date.format("%Y-%m-%d").to_string();

        // Query daily totals
        let result = db
            .query_one(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT COALESCE(SUM(bytes_in), 0) as total_in, COALESCE(SUM(bytes_out), 0) as total_out \
                 FROM traffic_daily \
                 WHERE server_id = $1 AND date >= $2 AND date <= $3",
                [server_id.into(), start_str.into(), end_str.into()],
            ))
            .await?;

        let (daily_in, daily_out) = match result {
            Some(row) => {
                let bytes_in: i64 = row.try_get_by_index(0).unwrap_or(0);
                let bytes_out: i64 = row.try_get_by_index(1).unwrap_or(0);
                (bytes_in, bytes_out)
            }
            None => (0, 0),
        };

        let today = Utc::now().naive_utc().date();
        let (hourly_in, hourly_out) = if start_date <= today && today <= end_date {
            let today_str = today.format("%Y-%m-%d").to_string();
            let tomorrow_str = (today + Duration::days(1)).format("%Y-%m-%d").to_string();

            let hourly_result = db
                .query_one(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "SELECT COALESCE(SUM(h.bytes_in), 0), COALESCE(SUM(h.bytes_out), 0) \
                     FROM traffic_hourly h \
                     WHERE h.server_id = $1 \
                     AND h.hour >= $2 AND h.hour < $3 \
                     AND NOT EXISTS (SELECT 1 FROM traffic_daily d WHERE d.server_id = h.server_id AND d.date = $2)",
                    [server_id.into(), today_str.into(), tomorrow_str.into()],
                ))
                .await?;

            match hourly_result {
                Some(row) => {
                    let bytes_in: i64 = row.try_get_by_index(0).unwrap_or(0);
                    let bytes_out: i64 = row.try_get_by_index(1).unwrap_or(0);
                    (bytes_in, bytes_out)
                }
                None => (0, 0),
            }
        } else {
            (0, 0)
        };

        Ok((daily_in + hourly_in, daily_out + hourly_out))
    }

    /// Query daily traffic breakdown for charts.
    pub async fn query_daily_breakdown(
        db: &DatabaseConnection,
        server_id: &str,
        start_date: NaiveDate,
        end_date: NaiveDate,
    ) -> Result<Vec<DailyTraffic>, AppError> {
        let start_str = start_date.format("%Y-%m-%d").to_string();
        let end_str = end_date.format("%Y-%m-%d").to_string();

        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT date, bytes_in, bytes_out FROM traffic_daily \
                 WHERE server_id = $1 AND date >= $2 AND date <= $3 \
                 ORDER BY date",
                [server_id.into(), start_str.into(), end_str.into()],
            ))
            .await?;

        let mut result = Vec::new();
        for row in rows {
            let date: String = row.try_get_by_index(0).unwrap_or_default();
            let bytes_in: i64 = row.try_get_by_index(1).unwrap_or(0);
            let bytes_out: i64 = row.try_get_by_index(2).unwrap_or(0);
            result.push(DailyTraffic {
                date,
                bytes_in,
                bytes_out,
            });
        }
        Ok(result)
    }

    /// Query hourly traffic for a specific date.
    pub async fn query_hourly_breakdown(
        db: &DatabaseConnection,
        server_id: &str,
        date: NaiveDate,
    ) -> Result<Vec<HourlyTraffic>, AppError> {
        let start = date.and_hms_opt(0, 0, 0).unwrap();
        let end = date.and_hms_opt(23, 59, 59).unwrap();
        let start_str = start.format("%Y-%m-%d %H:%M:%S").to_string();
        let end_str = end.format("%Y-%m-%d %H:%M:%S").to_string();

        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT hour, bytes_in, bytes_out FROM traffic_hourly \
                 WHERE server_id = $1 AND hour >= $2 AND hour <= $3 \
                 ORDER BY hour",
                [server_id.into(), start_str.into(), end_str.into()],
            ))
            .await?;

        let mut result = Vec::new();
        for row in rows {
            let hour: String = row.try_get_by_index(0).unwrap_or_default();
            let bytes_in: i64 = row.try_get_by_index(1).unwrap_or(0);
            let bytes_out: i64 = row.try_get_by_index(2).unwrap_or(0);
            result.push(HourlyTraffic {
                hour,
                bytes_in,
                bytes_out,
            });
        }
        Ok(result)
    }

    pub async fn overview(db: &DatabaseConnection) -> Result<Vec<ServerTrafficOverview>, AppError> {
        let servers = server::Entity::find().all(db).await?;
        let today = Utc::now().date_naive();

        let mut billed: Vec<(server::Model, NaiveDate, NaiveDate)> = Vec::new();
        for s in servers {
            let billing_cycle = match s.billing_cycle.as_deref() {
                Some(bc) if !bc.is_empty() => bc,
                _ => continue,
            };
            let (cycle_start, cycle_end) =
                get_cycle_range(billing_cycle, s.billing_start_day, today);
            billed.push((s, cycle_start, cycle_end));
        }

        if billed.is_empty() {
            return Ok(Vec::new());
        }

        let range_placeholders = vec!["(?, ?, ?)"; billed.len()].join(", ");
        let mut range_values: Vec<sea_orm::Value> = Vec::with_capacity(billed.len() * 3);
        for (s, start, end) in &billed {
            range_values.push(s.id.clone().into());
            range_values.push(start.format("%Y-%m-%d").to_string().into());
            range_values.push(end.format("%Y-%m-%d").to_string().into());
        }
        let daily_sql = format!(
            "WITH ranges(server_id, start_date, end_date) AS (VALUES {range_placeholders}) \
             SELECT r.server_id, COALESCE(SUM(d.bytes_in), 0), COALESCE(SUM(d.bytes_out), 0) \
             FROM ranges r \
             LEFT JOIN traffic_daily d \
               ON d.server_id = r.server_id \
              AND d.date >= r.start_date \
              AND d.date <= r.end_date \
             GROUP BY r.server_id"
        );
        let daily_rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                daily_sql,
                range_values,
            ))
            .await?;

        let mut totals: HashMap<String, (i64, i64)> = HashMap::with_capacity(billed.len());
        for row in daily_rows {
            let server_id: String = row.try_get_by_index(0).unwrap_or_default();
            let bytes_in: i64 = row.try_get_by_index(1).unwrap_or(0);
            let bytes_out: i64 = row.try_get_by_index(2).unwrap_or(0);
            totals.insert(server_id, (bytes_in, bytes_out));
        }

        let today_utc = Utc::now().naive_utc().date();
        let today_str = today_utc.format("%Y-%m-%d").to_string();
        let tomorrow_str = (today_utc + Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let in_placeholders = vec!["?"; billed.len()].join(", ");
        let mut hourly_values: Vec<sea_orm::Value> = Vec::with_capacity(billed.len() + 3);
        for (s, _, _) in &billed {
            hourly_values.push(s.id.clone().into());
        }
        hourly_values.push(today_str.clone().into());
        hourly_values.push(tomorrow_str.into());
        hourly_values.push(today_str.into());

        let hourly_sql = format!(
            "SELECT h.server_id, COALESCE(SUM(h.bytes_in), 0), COALESCE(SUM(h.bytes_out), 0) \
             FROM traffic_hourly h \
             WHERE h.server_id IN ({in_placeholders}) \
               AND h.hour >= ? AND h.hour < ? \
               AND NOT EXISTS (SELECT 1 FROM traffic_daily d WHERE d.server_id = h.server_id AND d.date = ?) \
             GROUP BY h.server_id"
        );
        let hourly_rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                hourly_sql,
                hourly_values,
            ))
            .await?;

        for row in hourly_rows {
            let server_id: String = row.try_get_by_index(0).unwrap_or_default();
            let bytes_in: i64 = row.try_get_by_index(1).unwrap_or(0);
            let bytes_out: i64 = row.try_get_by_index(2).unwrap_or(0);
            let entry = totals.entry(server_id).or_insert((0, 0));
            entry.0 += bytes_in;
            entry.1 += bytes_out;
        }

        let mut result = Vec::with_capacity(billed.len());
        for (s, _, cycle_end) in billed {
            let (cycle_in, cycle_out) = totals.get(&s.id).copied().unwrap_or((0, 0));
            let percent_used = s.traffic_limit.and_then(|limit| {
                if limit > 0 {
                    let relevant = match s.traffic_limit_type.as_deref() {
                        Some("up") => cycle_out,
                        Some("down") => cycle_in,
                        _ => cycle_in + cycle_out,
                    };
                    Some(relevant as f64 / limit as f64 * 100.0)
                } else {
                    None
                }
            });
            let days_remaining = (cycle_end - today).num_days();

            result.push(ServerTrafficOverview {
                server_id: s.id,
                name: s.name,
                cycle_in,
                cycle_out,
                traffic_limit: s.traffic_limit,
                billing_cycle: s.billing_cycle,
                percent_used,
                days_remaining,
            });
        }

        Ok(result)
    }

    /// Global daily traffic aggregation across all servers.
    pub async fn overview_daily(
        db: &DatabaseConnection,
        days: u32,
    ) -> Result<Vec<DailyTraffic>, AppError> {
        let cutoff = (Utc::now().date_naive() - Duration::days(days as i64))
            .format("%Y-%m-%d")
            .to_string();

        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT date, SUM(bytes_in) as bytes_in, SUM(bytes_out) as bytes_out \
                 FROM traffic_daily \
                 WHERE date >= $1 \
                 GROUP BY date \
                 ORDER BY date",
                [cutoff.into()],
            ))
            .await?;

        let mut result = Vec::new();
        for row in rows {
            let date: String = row.try_get_by_index(0).unwrap_or_default();
            let bytes_in: i64 = row.try_get_by_index(1).unwrap_or(0);
            let bytes_out: i64 = row.try_get_by_index(2).unwrap_or(0);
            result.push(DailyTraffic {
                date,
                bytes_in,
                bytes_out,
            });
        }
        Ok(result)
    }

    pub async fn cycle_history(
        db: &DatabaseConnection,
        server_id: &str,
        billing_cycle: &str,
        billing_start_day: Option<i32>,
        count: u32,
    ) -> Result<Vec<CycleTraffic>, AppError> {
        if count == 0 {
            return Ok(Vec::new());
        }

        let today = Utc::now().date_naive();
        let mut ranges: Vec<(NaiveDate, NaiveDate)> = Vec::with_capacity(count as usize);
        let (mut start, mut end) = get_cycle_range(billing_cycle, billing_start_day, today);

        for _ in 0..count {
            ranges.push((start, end));
            let prev_day = start - Duration::days(1);
            let (prev_start, prev_end) =
                get_cycle_range(billing_cycle, billing_start_day, prev_day);
            start = prev_start;
            end = prev_end;
        }

        let range_placeholders = vec!["(?, ?, ?)"; ranges.len()].join(", ");
        let mut range_values: Vec<sea_orm::Value> = Vec::with_capacity(ranges.len() * 3 + 1);
        for (idx, (range_start, range_end)) in ranges.iter().enumerate() {
            range_values.push((idx as i64).into());
            range_values.push(range_start.format("%Y-%m-%d").to_string().into());
            range_values.push(range_end.format("%Y-%m-%d").to_string().into());
        }
        range_values.push(server_id.into());

        let daily_sql = format!(
            "WITH ranges(idx, start_date, end_date) AS (VALUES {range_placeholders}) \
             SELECT r.idx, COALESCE(SUM(d.bytes_in), 0), COALESCE(SUM(d.bytes_out), 0) \
             FROM ranges r \
             LEFT JOIN traffic_daily d \
               ON d.server_id = ? \
              AND d.date >= r.start_date \
              AND d.date <= r.end_date \
             GROUP BY r.idx \
             ORDER BY r.idx"
        );
        let daily_rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                daily_sql,
                range_values,
            ))
            .await?;

        let mut totals: Vec<(i64, i64)> = vec![(0, 0); ranges.len()];
        for row in daily_rows {
            let idx: i64 = row.try_get_by_index(0).unwrap_or(-1);
            if let Some(slot) = usize::try_from(idx).ok().and_then(|i| totals.get_mut(i)) {
                slot.0 = row.try_get_by_index(1).unwrap_or(0);
                slot.1 = row.try_get_by_index(2).unwrap_or(0);
            }
        }

        if ranges
            .iter()
            .any(|(range_start, range_end)| *range_start <= today && today <= *range_end)
        {
            let today_str = today.format("%Y-%m-%d").to_string();
            let tomorrow_str = (today + Duration::days(1)).format("%Y-%m-%d").to_string();
            let hourly_row = db
                .query_one(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "SELECT COALESCE(SUM(h.bytes_in), 0), COALESCE(SUM(h.bytes_out), 0) \
                     FROM traffic_hourly h \
                     WHERE h.server_id = $1 \
                       AND h.hour >= $2 AND h.hour < $3 \
                       AND NOT EXISTS (SELECT 1 FROM traffic_daily d WHERE d.server_id = h.server_id AND d.date = $2)",
                    [server_id.into(), today_str.into(), tomorrow_str.into()],
                ))
                .await?;

            if let Some(row) = hourly_row {
                let hourly_in: i64 = row.try_get_by_index(0).unwrap_or(0);
                let hourly_out: i64 = row.try_get_by_index(1).unwrap_or(0);
                for (idx, (range_start, range_end)) in ranges.iter().enumerate() {
                    if *range_start <= today && today <= *range_end {
                        totals[idx].0 += hourly_in;
                        totals[idx].1 += hourly_out;
                    }
                }
            }
        }

        let mut result = Vec::with_capacity(ranges.len());
        for ((range_start, range_end), (bytes_in, bytes_out)) in ranges.into_iter().zip(totals) {
            let start_str = range_start.format("%Y-%m-%d").to_string();
            let end_str = range_end.format("%Y-%m-%d").to_string();
            result.push(CycleTraffic {
                period: format!("{start_str} ~ {end_str}"),
                start: start_str,
                end: end_str,
                bytes_in,
                bytes_out,
            });
        }

        Ok(result)
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DailyTraffic {
    pub date: String,
    pub bytes_in: i64,
    pub bytes_out: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct HourlyTraffic {
    pub hour: String,
    pub bytes_in: i64,
    pub bytes_out: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ServerTrafficOverview {
    pub server_id: String,
    pub name: String,
    pub cycle_in: i64,
    pub cycle_out: i64,
    pub traffic_limit: Option<i64>,
    pub billing_cycle: Option<String>,
    pub percent_used: Option<f64>,
    pub days_remaining: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CycleTraffic {
    pub period: String,
    pub start: String,
    pub end: String,
    pub bytes_in: i64,
    pub bytes_out: i64,
}

/// Resolve a local calendar date's `[start, end]` boundaries in UTC without
/// panicking on midnight DST spring-forward gaps (e.g. `America/Havana`,
/// `America/Santiago`, `America/Sao_Paulo`) or skipped calendar days.
fn local_date_utc_bounds(
    date: NaiveDate,
    tz: &chrono_tz::Tz,
) -> Option<(chrono::DateTime<Utc>, chrono::DateTime<Utc>)> {
    use chrono::TimeZone;

    let start_local = date.and_hms_opt(0, 0, 0)?;
    let end_local = date.and_hms_opt(23, 59, 59)?;

    let start_dt = tz
        .from_local_datetime(&start_local)
        .earliest()
        .or_else(|| {
            (1..1440).find_map(|mins| {
                tz.from_local_datetime(&(start_local + Duration::minutes(mins)))
                    .earliest()
            })
        })?;

    let end_dt = tz.from_local_datetime(&end_local).latest().or_else(|| {
        (1..1440).find_map(|mins| {
            tz.from_local_datetime(&(end_local - Duration::minutes(mins)))
                .latest()
        })
    })?;

    Some((start_dt.with_timezone(&Utc), end_dt.with_timezone(&Utc)))
}

/// Compute per-direction independent delta.
/// If a direction's current value < previous, treat as restart (use raw value).
pub fn compute_delta(prev_in: i64, prev_out: i64, curr_in: i64, curr_out: i64) -> (i64, i64) {
    let delta_in = if curr_in >= prev_in {
        curr_in - prev_in
    } else {
        curr_in
    };
    let delta_out = if curr_out >= prev_out {
        curr_out - prev_out
    } else {
        curr_out
    };
    (delta_in, delta_out)
}

/// Compute billing cycle date range.
/// Returns (start_date_inclusive, end_date_inclusive).
pub fn get_cycle_range(
    billing_cycle: &str,
    billing_start_day: Option<i32>,
    today: NaiveDate,
) -> (NaiveDate, NaiveDate) {
    let anchor = billing_start_day.unwrap_or(1).clamp(1, 28);

    match billing_cycle {
        "quarterly" => get_quarterly_range(anchor, today),
        "yearly" => get_yearly_range(anchor, today),
        _ => get_monthly_range(anchor, today), // "monthly" or unknown
    }
}

fn get_monthly_range(anchor: i32, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let (y, m) = (today.year(), today.month());

    let cycle_start = if today.day() as i32 >= anchor {
        NaiveDate::from_ymd_opt(y, m, anchor as u32).unwrap()
    } else {
        // Go to previous month
        let prev = today - Duration::days(today.day() as i64);
        NaiveDate::from_ymd_opt(prev.year(), prev.month(), anchor as u32).unwrap()
    };

    // End = day before next anchor
    let cycle_end = add_months(cycle_start, 1) - Duration::days(1);

    (cycle_start, cycle_end)
}

fn get_quarterly_range(anchor: i32, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let (y, _m) = (today.year(), today.month());
    let quarter_start_months = [1, 4, 7, 10];

    let mut cycle_start = None;
    for &qm in quarter_start_months.iter().rev() {
        let candidate = NaiveDate::from_ymd_opt(y, qm, anchor as u32);
        if let Some(c) = candidate
            && c <= today
        {
            cycle_start = Some(c);
            break;
        }
    }
    let cycle_start =
        cycle_start.unwrap_or_else(|| NaiveDate::from_ymd_opt(y - 1, 10, anchor as u32).unwrap());

    let end = add_months(cycle_start, 3) - Duration::days(1);
    (cycle_start, end)
}

fn get_yearly_range(anchor: i32, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let start = NaiveDate::from_ymd_opt(today.year(), 1, anchor as u32).unwrap();
    if start <= today {
        let end = add_months(start, 12) - Duration::days(1);
        (start, end)
    } else {
        let start = NaiveDate::from_ymd_opt(today.year() - 1, 1, anchor as u32).unwrap();
        let end = add_months(start, 12) - Duration::days(1);
        (start, end)
    }
}

fn add_months(date: NaiveDate, months: u32) -> NaiveDate {
    let total_months = date.year() * 12 + date.month() as i32 - 1 + months as i32;
    let y = total_months / 12;
    let m = (total_months % 12) + 1;
    let d = date.day().min(days_in_month(y, m as u32));
    NaiveDate::from_ymd_opt(y, m as u32, d).unwrap()
}

fn days_in_month(year: i32, month: u32) -> u32 {
    NaiveDate::from_ymd_opt(
        if month == 12 { year + 1 } else { year },
        if month == 12 { 1 } else { month + 1 },
        1,
    )
    .unwrap()
    .pred_opt()
    .unwrap()
    .day()
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TrafficPrediction {
    pub estimated_total: i64,
    pub estimated_percent: f64,
    pub will_exceed: bool,
}

/// Returns None if days_elapsed < 3 or no traffic_limit set.
pub fn compute_prediction(
    recent_sum: i64,
    days_elapsed: i64,
    days_remaining: i64,
    traffic_limit: Option<i64>,
) -> Option<TrafficPrediction> {
    if days_elapsed < 3 {
        return None;
    }
    let traffic_limit = traffic_limit?;
    if traffic_limit <= 0 {
        return None;
    }

    let daily_avg = recent_sum as f64 / days_elapsed as f64;
    let estimated_total = recent_sum + (daily_avg * days_remaining as f64) as i64;
    let estimated_percent = estimated_total as f64 / traffic_limit as f64 * 100.0;
    let will_exceed = estimated_total > traffic_limit;

    Some(TrafficPrediction {
        estimated_total,
        estimated_percent,
        will_exceed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::traffic_hourly;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    async fn insert_test_server(db: &DatabaseConnection, id: &str) {
        use crate::entity::server;
        use serverbee_common::constants::CAP_DEFAULT;
        let token_hash =
            crate::service::auth::AuthService::hash_password("test").expect("hash should work");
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
        .expect("insert test server");
    }

    #[test]
    fn test_compute_delta_both_restart() {
        let (d_in, d_out) = compute_delta(100_000, 50_000, 500, 300);
        assert_eq!(d_in, 500);
        assert_eq!(d_out, 300);
    }

    #[test]
    fn test_compute_delta_single_direction_restart_in() {
        let (d_in, d_out) = compute_delta(100_000, 50_000, 500, 51_000);
        assert_eq!(d_in, 500);
        assert_eq!(d_out, 1_000);
    }

    #[test]
    fn test_cycle_range_natural_month() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 20).unwrap();
        let (start, end) = get_cycle_range("monthly", None, today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 31).unwrap());
    }

    #[test]
    fn test_cycle_range_billing_day_before_anchor() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
        let (start, end) = get_cycle_range("monthly", Some(15), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 2, 15).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 14).unwrap());
    }

    #[test]
    fn test_cycle_range_quarterly() {
        let today = NaiveDate::from_ymd_opt(2026, 5, 10).unwrap();
        let (start, end) = get_cycle_range("quarterly", Some(1), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 4, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 6, 30).unwrap());
    }

    #[test]
    fn test_cycle_range_unknown_falls_back_to_monthly() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 20).unwrap();
        let (start, end) = get_cycle_range("unknown", None, today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 31).unwrap());
    }

    #[test]
    fn test_prediction_normal() {
        let p = compute_prediction(60_000_000_000, 7, 10, Some(100_000_000_000));
        assert!(p.is_some());
        let p = p.unwrap();
        assert!(p.estimated_total > 60_000_000_000);
        assert!(p.will_exceed);
    }

    #[test]
    fn test_prediction_no_limit() {
        let p = compute_prediction(60_000_000_000, 7, 10, None);
        assert!(p.is_none());
    }

    #[tokio::test]
    async fn test_upsert_traffic_hourly_accumulates() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let hour = Utc::now()
            .date_naive()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        TrafficService::upsert_hourly(&db, "srv-1", hour, 100, 200)
            .await
            .unwrap();
        TrafficService::upsert_hourly(&db, "srv-1", hour, 50, 30)
            .await
            .unwrap();
        let row = traffic_hourly::Entity::find()
            .filter(traffic_hourly::Column::ServerId.eq("srv-1"))
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.bytes_in, 150);
        assert_eq!(row.bytes_out, 230);
    }

    #[tokio::test]
    async fn test_aggregate_daily_timezone_bucketing() {
        use crate::entity::traffic_daily;
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        // For Asia/Shanghai (UTC+8): Mar 17 local = Mar 16 16:00 UTC to Mar 17 15:59 UTC
        let h1 = NaiveDate::from_ymd_opt(2026, 3, 16)
            .unwrap()
            .and_hms_opt(20, 0, 0)
            .unwrap()
            .and_utc(); // Mar 17 04:00 CST
        let h2 = NaiveDate::from_ymd_opt(2026, 3, 17)
            .unwrap()
            .and_hms_opt(2, 0, 0)
            .unwrap()
            .and_utc(); // Mar 17 10:00 CST
        TrafficService::upsert_hourly(&db, "srv-1", h1, 100, 200)
            .await
            .unwrap();
        TrafficService::upsert_hourly(&db, "srv-1", h2, 300, 400)
            .await
            .unwrap();

        TrafficService::aggregate_daily_for_date(
            &db,
            NaiveDate::from_ymd_opt(2026, 3, 17).unwrap(),
            &chrono_tz::Asia::Shanghai,
        )
        .await
        .unwrap();

        let daily = traffic_daily::Entity::find()
            .filter(traffic_daily::Column::ServerId.eq("srv-1"))
            .all(&db)
            .await
            .unwrap();
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].bytes_in, 400);
        assert_eq!(daily[0].bytes_out, 600);
    }

    // --- Helpers for seeding daily/state rows directly ---

    async fn insert_server_with_billing(
        db: &DatabaseConnection,
        id: &str,
        billing_cycle: Option<&str>,
        billing_start_day: Option<i32>,
        traffic_limit: Option<i64>,
    ) {
        use crate::entity::server;
        use serverbee_common::constants::CAP_DEFAULT;
        let now = Utc::now();
        server::ActiveModel {
            id: Set(id.to_string()),
            name: Set("Billed Server".to_string()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(CAP_DEFAULT as i32),
            protocol_version: Set(1),
            billing_cycle: Set(billing_cycle.map(|s| s.to_string())),
            billing_start_day: Set(billing_start_day),
            traffic_limit: Set(traffic_limit),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert billed server");
    }

    async fn insert_daily(
        db: &DatabaseConnection,
        server_id: &str,
        date: NaiveDate,
        bytes_in: i64,
        bytes_out: i64,
    ) {
        use crate::entity::traffic_daily;
        traffic_daily::ActiveModel {
            server_id: Set(server_id.to_string()),
            date: Set(date),
            bytes_in: Set(bytes_in),
            bytes_out: Set(bytes_out),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert daily row");
    }

    // --- Billing cycle math: boundary & wrap-around cases ---

    #[test]
    fn test_cycle_range_anchor_clamped_below_1() {
        // billing_start_day below 1 is clamped to 1 (natural-month path)
        let today = NaiveDate::from_ymd_opt(2026, 3, 20).unwrap();
        let (start, end) = get_cycle_range("monthly", Some(0), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 31).unwrap());
    }

    #[test]
    fn test_cycle_range_monthly_december_wraps_year() {
        // Natural-month December must roll the end into the next year
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let (start, end) = get_cycle_range("monthly", None, today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
    }

    #[test]
    fn test_cycle_range_monthly_feb_anchor_28_to_march() {
        // anchor=28 in February maps end to the day before next 28th (March 27)
        let today = NaiveDate::from_ymd_opt(2026, 2, 28).unwrap();
        let (start, end) = get_cycle_range("monthly", Some(28), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 2, 28).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 27).unwrap());
    }

    #[test]
    fn test_cycle_range_quarterly_first_quarter() {
        // Date in Q1 with anchor=1 -> Jan 1 to Mar 31
        let today = NaiveDate::from_ymd_opt(2026, 2, 14).unwrap();
        let (start, end) = get_cycle_range("quarterly", Some(1), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 3, 31).unwrap());
    }

    #[test]
    fn test_cycle_range_quarterly_before_first_anchor_falls_to_prev_year() {
        // anchor=15, today=Jan 10 is before any quarter anchor this year ->
        // previous-year Q4 fallback (Oct 15 of prior year)
        let today = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap();
        let (start, end) = get_cycle_range("quarterly", Some(15), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2025, 10, 15).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 1, 14).unwrap());
    }

    #[test]
    fn test_cycle_range_yearly_before_anchor_uses_previous_year() {
        // anchor day 15; Jan 10 is before the Jan 15 anchor -> previous-year cycle
        let today = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap();
        let (start, end) = get_cycle_range("yearly", Some(15), today);
        assert_eq!(start, NaiveDate::from_ymd_opt(2025, 1, 15).unwrap());
        assert_eq!(end, NaiveDate::from_ymd_opt(2026, 1, 14).unwrap());
    }

    // --- Prediction edge cases ---

    #[test]
    fn test_prediction_will_not_exceed() {
        // Low usage projection should not flag will_exceed
        let p = compute_prediction(1_000, 5, 25, Some(1_000_000)).unwrap();
        assert!(!p.will_exceed);
        assert!(p.estimated_total < 1_000_000);
        // estimated = 1000 + (1000/5)*25 = 1000 + 5000 = 6000
        assert_eq!(p.estimated_total, 6_000);
        assert!((p.estimated_percent - 0.6).abs() < 1e-9);
    }

    // --- query_cycle_traffic: daily + today's un-aggregated hourly ---

    #[tokio::test]
    async fn test_query_cycle_traffic_combines_daily_and_today_hourly() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let today = Utc::now().naive_utc().date();
        let yesterday = today - Duration::days(1);
        // A prior day already aggregated into daily
        insert_daily(&db, "srv-1", yesterday, 1_000, 2_000).await;
        // Today's hourly that has NOT been aggregated into daily yet
        let hour = today.and_hms_opt(10, 0, 0).unwrap().and_utc();
        TrafficService::upsert_hourly(&db, "srv-1", hour, 300, 400)
            .await
            .unwrap();

        let (total_in, total_out) =
            TrafficService::query_cycle_traffic(&db, "srv-1", yesterday, today)
                .await
                .unwrap();
        // daily(1000,2000) + today's hourly(300,400)
        assert_eq!(total_in, 1_300);
        assert_eq!(total_out, 2_400);
    }

    // --- query_daily_breakdown ---

    #[tokio::test]
    async fn test_query_daily_breakdown_ordered_and_filtered() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let d1 = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 3, 2).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 3, 5).unwrap();
        // Insert out of order to verify ORDER BY date
        insert_daily(&db, "srv-1", d2, 20, 21).await;
        insert_daily(&db, "srv-1", d1, 10, 11).await;
        insert_daily(&db, "srv-1", d3, 30, 31).await;

        let rows = TrafficService::query_daily_breakdown(&db, "srv-1", d1, d2)
            .await
            .unwrap();
        // d3 is outside [d1,d2]; result must be ordered ascending
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].date, "2026-03-01");
        assert_eq!(rows[0].bytes_in, 10);
        assert_eq!(rows[1].date, "2026-03-02");
        assert_eq!(rows[1].bytes_out, 21);
    }

    // --- query_hourly_breakdown ---

    #[tokio::test]
    async fn test_query_hourly_breakdown_filters_to_date() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let date = NaiveDate::from_ymd_opt(2026, 3, 17).unwrap();
        let in_day = date.and_hms_opt(8, 0, 0).unwrap().and_utc();
        let next_day = NaiveDate::from_ymd_opt(2026, 3, 18)
            .unwrap()
            .and_hms_opt(8, 0, 0)
            .unwrap()
            .and_utc();
        TrafficService::upsert_hourly(&db, "srv-1", in_day, 100, 200)
            .await
            .unwrap();
        TrafficService::upsert_hourly(&db, "srv-1", next_day, 999, 999)
            .await
            .unwrap();

        let rows = TrafficService::query_hourly_breakdown(&db, "srv-1", date)
            .await
            .unwrap();
        // Only the in-day row is returned (next_day is outside the [00:00,23:59:59] window)
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].bytes_in, 100);
        assert_eq!(rows[0].bytes_out, 200);
    }

    // --- overview with configured data (percent_used + days_remaining) ---

    #[tokio::test]
    async fn test_overview_no_limit_yields_none_percent() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let today = Utc::now().date_naive();
        // Billing cycle set but no traffic_limit -> percent_used is None
        insert_server_with_billing(&db, "srv-nolimit", Some("monthly"), Some(1), None).await;
        let cycle_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();
        insert_daily(&db, "srv-nolimit", cycle_start, 50, 60).await;

        let result = TrafficService::overview(&db).await.unwrap();
        let entry = result
            .iter()
            .find(|o| o.server_id == "srv-nolimit")
            .expect("server present");
        assert!(entry.percent_used.is_none());
        assert_eq!(entry.cycle_in, 50);
        assert_eq!(entry.cycle_out, 60);
    }

    #[tokio::test]
    async fn test_overview_zero_limit_yields_none_percent() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        // traffic_limit of 0 must yield None percent (the limit>0 guard)
        insert_server_with_billing(&db, "srv-zero", Some("monthly"), Some(1), Some(0)).await;
        let result = TrafficService::overview(&db).await.unwrap();
        let entry = result
            .iter()
            .find(|o| o.server_id == "srv-zero")
            .expect("server present");
        assert!(entry.percent_used.is_none());
    }

    #[tokio::test]
    async fn test_overview_respects_traffic_limit_type() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let today = Utc::now().date_naive();
        let cycle_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();

        for (id, limit_type) in [
            ("srv-up", Some("up")),
            ("srv-down", Some("down")),
            ("srv-sum", Some("sum")),
            ("srv-default", None),
        ] {
            let now = Utc::now();
            server::ActiveModel {
                id: Set(id.to_string()),
                name: Set(id.to_string()),
                weight: Set(0),
                hidden: Set(false),
                capabilities: Set(0),
                protocol_version: Set(1),
                billing_cycle: Set(Some("monthly".to_string())),
                billing_start_day: Set(Some(1)),
                traffic_limit: Set(Some(1_000)),
                traffic_limit_type: Set(limit_type.map(str::to_string)),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
            insert_daily(&db, id, cycle_start, 200, 700).await;
        }

        let result = TrafficService::overview(&db).await.unwrap();
        let pct = |id: &str| {
            result
                .iter()
                .find(|o| o.server_id == id)
                .expect("server present")
                .percent_used
                .expect("percent_used present")
        };

        // "up" uses cycle_out (700 / 1000 = 70%)
        assert!((pct("srv-up") - 70.0).abs() < 1e-9);
        // "down" uses cycle_in (200 / 1000 = 20%)
        assert!((pct("srv-down") - 20.0).abs() < 1e-9);
        // "sum" uses cycle_in + cycle_out (900 / 1000 = 90%)
        assert!((pct("srv-sum") - 90.0).abs() < 1e-9);
        // None defaults to sum (900 / 1000 = 90%)
        assert!((pct("srv-default") - 90.0).abs() < 1e-9);
    }
    // --- overview_daily: global aggregation across servers ---

    #[tokio::test]
    async fn test_overview_daily_aggregates_across_servers() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-a").await;
        insert_server_with_billing(&db, "srv-b", None, None, None).await;
        let today = Utc::now().date_naive();
        let d = today - Duration::days(1);
        // Two servers contribute to the same date -> summed in overview_daily
        insert_daily(&db, "srv-a", d, 100, 200).await;
        insert_daily(&db, "srv-b", d, 50, 25).await;

        let rows = TrafficService::overview_daily(&db, 7).await.unwrap();
        let entry = rows
            .iter()
            .find(|r| r.date == d.format("%Y-%m-%d").to_string())
            .expect("date present");
        assert_eq!(entry.bytes_in, 150);
        assert_eq!(entry.bytes_out, 225);
    }

    #[tokio::test]
    async fn test_overview_daily_respects_cutoff() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-a").await;
        let today = Utc::now().date_naive();
        let recent = today - Duration::days(2);
        let old = today - Duration::days(40);
        insert_daily(&db, "srv-a", recent, 10, 11).await;
        insert_daily(&db, "srv-a", old, 9_999, 9_999).await;

        // Only the last 7 days are returned; the 40-day-old row is excluded
        let rows = TrafficService::overview_daily(&db, 7).await.unwrap();
        assert!(
            rows.iter()
                .all(|r| r.date != old.format("%Y-%m-%d").to_string())
        );
        assert!(
            rows.iter()
                .any(|r| r.date == recent.format("%Y-%m-%d").to_string())
        );
    }

    // --- cycle_history with a configured cycle and real data ---

    #[tokio::test]
    async fn test_cycle_history_iterates_backwards_with_data() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-h").await;
        let today = Utc::now().date_naive();
        // Current natural-month cycle starts on the 1st of this month
        let cur_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();
        // Previous cycle = the previous month
        let prev_start = cur_start - Duration::days(1); // last day of previous month
        let prev_cycle_start =
            NaiveDate::from_ymd_opt(prev_start.year(), prev_start.month(), 1).unwrap();
        // Seed data in the current cycle and the previous cycle
        insert_daily(&db, "srv-h", cur_start, 100, 200).await;
        insert_daily(&db, "srv-h", prev_cycle_start, 300, 400).await;

        let history = TrafficService::cycle_history(&db, "srv-h", "monthly", Some(1), 2)
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        // First entry = current cycle
        assert_eq!(history[0].start, cur_start.format("%Y-%m-%d").to_string());
        assert_eq!(history[0].bytes_in, 100);
        assert_eq!(history[0].bytes_out, 200);
        // Second entry = previous cycle (iterating backwards)
        assert_eq!(
            history[1].start,
            prev_cycle_start.format("%Y-%m-%d").to_string()
        );
        assert_eq!(history[1].bytes_in, 300);
        assert_eq!(history[1].bytes_out, 400);
        // Period string formatting "<start> ~ <end>"
        assert!(history[0].period.contains(" ~ "));
    }

    // --- load_transfer_cache: multiple rows and empty ---

    #[tokio::test]
    async fn test_upsert_state_updates_existing_row() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        // Second upsert on the same server_id replaces (not accumulates) values
        TrafficService::upsert_state(&db, "srv-1", 100, 200)
            .await
            .unwrap();
        TrafficService::upsert_state(&db, "srv-1", 500, 600)
            .await
            .unwrap();
        let cache = TrafficService::load_transfer_cache(&db).await.unwrap();
        assert_eq!(cache.get("srv-1"), Some(&(500i64, 600i64)));
    }

    // --- aggregate_daily: full method (yesterday + today buckets) ---

    #[tokio::test]
    async fn test_aggregate_daily_invalid_timezone_errors() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        // An unparseable timezone string must surface an error (not panic)
        let err = TrafficService::aggregate_daily(&db, "Not/AZone")
            .await
            .expect_err("invalid timezone should error");
        let msg = format!("{err}");
        assert!(msg.contains("Invalid timezone"), "got: {msg}");
    }

    #[tokio::test]
    async fn test_aggregate_daily_for_date_upsert_overwrites() {
        use crate::entity::traffic_daily;
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let date = NaiveDate::from_ymd_opt(2026, 3, 17).unwrap();
        let h = date.and_hms_opt(12, 0, 0).unwrap().and_utc();
        TrafficService::upsert_hourly(&db, "srv-1", h, 100, 200)
            .await
            .unwrap();
        // First aggregation
        TrafficService::aggregate_daily_for_date(&db, date, &chrono_tz::UTC)
            .await
            .unwrap();
        // Add more hourly, then re-aggregate: ON CONFLICT replaces with the new SUM
        let h2 = date.and_hms_opt(13, 0, 0).unwrap().and_utc();
        TrafficService::upsert_hourly(&db, "srv-1", h2, 50, 60)
            .await
            .unwrap();
        TrafficService::aggregate_daily_for_date(&db, date, &chrono_tz::UTC)
            .await
            .unwrap();

        let rows = traffic_daily::Entity::find().all(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        // Overwritten total = 100+50 / 200+60
        assert_eq!(rows[0].bytes_in, 150);
        assert_eq!(rows[0].bytes_out, 260);
    }

    // --- cleanup helpers ---

    #[tokio::test]
    async fn test_cleanup_daily_removes_old_rows() {
        use crate::entity::traffic_daily;
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-1").await;
        let old = (Utc::now() - Duration::days(400)).date_naive();
        let recent = Utc::now().date_naive();
        insert_daily(&db, "srv-1", old, 1, 1).await;
        insert_daily(&db, "srv-1", recent, 2, 2).await;

        // Cleanup older than 365 days -> only the very old row is deleted
        let deleted = TrafficService::cleanup_daily(&db, 365).await.unwrap();
        assert_eq!(deleted, 1);
        let remaining = traffic_daily::Entity::find().all(&db).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].date, recent);
    }

    #[tokio::test]
    async fn test_cleanup_task_results_removes_old_rows() {
        use crate::entity::task_result;
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let old_finished = Utc::now() - Duration::days(100);
        let recent_finished = Utc::now();
        // Two task_results: one old, one recent (no FK on this table)
        task_result::ActiveModel {
            task_id: Set("t-1".to_string()),
            server_id: Set("srv-1".to_string()),
            output: Set("old".to_string()),
            exit_code: Set(0),
            attempt: Set(1),
            finished_at: Set(old_finished),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        task_result::ActiveModel {
            task_id: Set("t-2".to_string()),
            server_id: Set("srv-1".to_string()),
            output: Set("recent".to_string()),
            exit_code: Set(0),
            attempt: Set(1),
            finished_at: Set(recent_finished),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        // Cleanup older than 30 days -> deletes only the 100-day-old result
        let deleted = TrafficService::cleanup_task_results(&db, 30).await.unwrap();
        assert_eq!(deleted, 1);
        let remaining = task_result::Entity::find().all(&db).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].output, "recent");
    }

    #[tokio::test]
    async fn test_aggregate_daily_for_date_handles_midnight_dst_spring_forward() {
        use crate::entity::traffic_daily;
        use chrono::TimeZone;

        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        insert_test_server(&db, "srv-dst").await;

        // America/Havana springs forward at 2024-03-10 00:00:00 -> 01:00:00 CDT (05:00:00 UTC).
        // 2024-03-10 04:00:00 UTC is still 2024-03-09 23:00:00 CST (previous local day).
        // 2024-03-10 05:00:00 UTC is 2024-03-10 01:00:00 CDT (first valid hour of 2024-03-10).
        let prev_day_utc = Utc.with_ymd_and_hms(2024, 3, 10, 4, 0, 0).unwrap();
        let spring_day_utc = Utc.with_ymd_and_hms(2024, 3, 10, 5, 0, 0).unwrap();
        TrafficService::upsert_hourly(&db, "srv-dst", prev_day_utc, 111, 222)
            .await
            .unwrap();
        TrafficService::upsert_hourly(&db, "srv-dst", spring_day_utc, 500, 700)
            .await
            .unwrap();

        let havana: chrono_tz::Tz = "America/Havana".parse().unwrap();
        let spring_date = NaiveDate::from_ymd_opt(2024, 3, 10).unwrap();
        let affected = TrafficService::aggregate_daily_for_date(&db, spring_date, &havana)
            .await
            .expect("midnight DST spring-forward must not panic");
        assert_eq!(affected, 1);

        let daily = traffic_daily::Entity::find()
            .filter(traffic_daily::Column::ServerId.eq("srv-dst"))
            .filter(traffic_daily::Column::Date.eq(spring_date))
            .one(&db)
            .await
            .unwrap()
            .expect("daily row should be aggregated for spring-forward date");
        assert_eq!(daily.bytes_in, 500);
        assert_eq!(daily.bytes_out, 700);

        // Verify other midnight spring-forward zones and a completely skipped day do not panic.
        for (tz_name, y, m, d) in [
            ("America/Santiago", 2024, 9, 8),
            ("America/Sao_Paulo", 2018, 11, 4),
            ("Pacific/Apia", 2011, 12, 30),
        ] {
            let tz: chrono_tz::Tz = tz_name.parse().unwrap();
            let date = NaiveDate::from_ymd_opt(y, m, d).unwrap();
            TrafficService::aggregate_daily_for_date(&db, date, &tz)
                .await
                .unwrap_or_else(|e| panic!("{tz_name} {date} failed: {e}"));
        }
    }
}
