use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use dashmap::DashSet;
use tokio::sync::Semaphore;

use crate::service::monitor_check::CheckOutcome;
use crate::service::service_monitor::ServiceMonitorService;
use crate::state::AppState;

/// Maximum number of concurrent service monitor checks.
const MAX_CONCURRENT_CHECKS: usize = 64;

/// Maximum number of concurrent checks for monitors that failed their previous
/// check (`last_status == Some(false)`), guaranteeing healthy/fast monitors
/// always retain dedicated concurrency permits even during widespread outages.
const MAX_CONCURRENT_FAILING_CHECKS: usize = 16;

/// RAII guard that keeps a monitor marked as queued/running in the scheduler's
/// `pending_checks` set from before `tokio::spawn` until the spawned task exits
/// (including while parked behind bulkhead semaphores or on early return/panic).
struct ScheduledCheckGuard {
    pending: Arc<DashSet<String>>,
    id: String,
}

impl Drop for ScheduledCheckGuard {
    fn drop(&mut self) {
        self.pending.remove(&self.id);
    }
}

fn try_reserve_scheduled_check(
    pending: &Arc<DashSet<String>>,
    monitor_id: &str,
) -> Option<ScheduledCheckGuard> {
    if pending.insert(monitor_id.to_string()) {
        Some(ScheduledCheckGuard {
            pending: Arc::clone(pending),
            id: monitor_id.to_string(),
        })
    } else {
        None
    }
}

/// Background task that periodically checks enabled service monitors.
///
/// Ticks every 10 seconds, queries enabled monitors from the database,
/// and dispatches checks using a semaphore-bounded concurrency pool.
pub async fn run(state: Arc<AppState>) {
    // Wait a bit before starting to let migrations and other init complete
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;

    tracing::info!("Service monitor checker started");

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_CHECKS));
    let failing_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_FAILING_CHECKS));
    let pending_checks: Arc<DashSet<String>> = Arc::new(DashSet::new());
    let mut schedule = HashMap::new();

    let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;

        let monitors = match ServiceMonitorService::list_enabled(&state.db).await {
            Ok(m) => m,
            Err(e) => {
                tracing::error!("Failed to list enabled service monitors: {e}");
                continue;
            }
        };

        if monitors.is_empty() {
            continue;
        }

        let now = Instant::now();
        let mut due_monitors = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            now,
            Utc::now(),
            |id| pending_checks.contains(id) || state.monitor_check_runner.is_in_flight(id),
        );

        // Prioritize healthy/unchecked monitors ahead of already-failing ones
        // so fast targets are not queued behind slow/blackholed endpoints.
        due_monitors.sort_by_key(|m| m.last_status == Some(false));

        // Dispatch checks with bounded concurrency
        for monitor in due_monitors {
            if state.monitor_check_runner.is_in_flight(&monitor.id) {
                tracing::debug!(
                    "Skipping schedule for '{}': previous check still running",
                    monitor.name
                );
                continue;
            }
            let Some(_scheduled_guard) = try_reserve_scheduled_check(&pending_checks, &monitor.id)
            else {
                tracing::debug!(
                    "Skipping schedule for '{}': previous check already queued",
                    monitor.name
                );
                continue;
            };
            let state = state.clone();
            let semaphore = semaphore.clone();
            let failing_semaphore = failing_semaphore.clone();
            let previously_failing = monitor.last_status == Some(false);

            tokio::spawn(async move {
                let _scheduled_guard = _scheduled_guard;
                let _failing_permit = if previously_failing {
                    match failing_semaphore.acquire().await {
                        Ok(p) => Some(p),
                        Err(_) => return,
                    }
                } else {
                    None
                };

                let _permit = match semaphore.acquire().await {
                    Ok(p) => p,
                    Err(_) => return,
                };

                match state
                    .monitor_check_runner
                    .run_check(&state.db, &state.config, &monitor.id)
                    .await
                {
                    Ok(CheckOutcome::Completed(_)) => {}
                    Ok(CheckOutcome::AlreadyRunning) => tracing::debug!(
                        "Skipping check for '{}': previous check still running",
                        monitor.name
                    ),
                    Err(e) => {
                        tracing::error!("Service monitor check failed for {}: {e}", monitor.id);
                    }
                }
            });
        }
    }
}

/// Update the per-monitor `schedule` against the current monitor set and return the
/// monitors that are due for a check at `now`.
///
/// This is the deterministic core of one scheduler tick, extracted from [`run`] so it
/// can be unit-tested without any timing dependency. New monitors are bootstrapped from
/// their `last_checked_at`, stale schedule entries (for monitors that no longer exist)
/// are pruned, and each due monitor's next check is rescheduled `interval` seconds out.
/// `now` is the monotonic clock instant; `wall_now` is the wall clock used to compute
/// how overdue a previously-checked monitor is.
#[cfg(test)]
pub(crate) fn select_due_monitors(
    monitors: &[crate::entity::service_monitor::Model],
    schedule: &mut HashMap<String, Instant>,
    now: Instant,
    wall_now: chrono::DateTime<Utc>,
) -> Vec<crate::entity::service_monitor::Model> {
    select_due_monitors_excluding_in_flight(monitors, schedule, now, wall_now, |_| false)
}

/// Same as [`select_due_monitors`], skipping any monitor currently reported as
/// `in_flight` so slow checks do not pile up duplicate queued tasks across ticks.
pub(crate) fn select_due_monitors_excluding_in_flight<F>(
    monitors: &[crate::entity::service_monitor::Model],
    schedule: &mut HashMap<String, Instant>,
    now: Instant,
    wall_now: chrono::DateTime<Utc>,
    mut is_in_flight: F,
) -> Vec<crate::entity::service_monitor::Model>
where
    F: FnMut(&str) -> bool,
{
    // Bootstrap schedule for new monitors based on last_checked_at
    for monitor in monitors {
        schedule.entry(monitor.id.clone()).or_insert_with(|| {
            if let Some(last_checked) = monitor.last_checked_at {
                let elapsed_since_check = wall_now
                    .signed_duration_since(last_checked)
                    .num_seconds()
                    .max(0) as u64;
                let interval_secs = monitor.interval.max(1) as u64;
                if elapsed_since_check >= interval_secs {
                    // Overdue: schedule immediately
                    now
                } else {
                    // Not yet due: schedule for remaining time
                    let remaining = interval_secs - elapsed_since_check;
                    now + std::time::Duration::from_secs(remaining)
                }
            } else {
                // Never checked: run immediately
                now
            }
        });
    }

    // Clean up schedule entries for monitors that no longer exist
    let active_ids: std::collections::HashSet<&str> =
        monitors.iter().map(|m| m.id.as_str()).collect();
    schedule.retain(|id, _| active_ids.contains(id.as_str()));

    // Collect monitors that are due for a check and not already in flight
    let mut due_monitors = Vec::new();
    for monitor in monitors {
        if let Some(next_at) = schedule.get(&monitor.id)
            && now >= *next_at
        {
            if is_in_flight(&monitor.id) {
                tracing::debug!(
                    "Deferring check for '{}': previous check still in flight",
                    monitor.name
                );
                continue;
            }
            due_monitors.push(monitor.clone());
            // Schedule next check
            let interval_secs = monitor.interval.max(1) as u64;
            schedule.insert(
                monitor.id.clone(),
                now + std::time::Duration::from_secs(interval_secs),
            );
        }
    }

    due_monitors
}

#[cfg(test)]
mod tests {
    // `super::*` already brings `HashMap`, `Instant`, and `Utc` into scope
    // from the parent module.
    use super::*;
    use crate::entity::service_monitor;
    use chrono::TimeZone;

    /// Fixed wall-clock instant used so scheduling math is deterministic.
    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap()
    }

    /// Build a bare `service_monitor::Model` for pure scheduling tests (no DB).
    fn make_monitor(
        id: &str,
        interval: i32,
        last_checked_at: Option<chrono::DateTime<Utc>>,
    ) -> service_monitor::Model {
        service_monitor::Model {
            id: id.to_string(),
            name: format!("monitor-{id}"),
            monitor_type: "tcp".to_string(),
            target: "example.com:443".to_string(),
            interval,
            config_json: "{}".to_string(),
            notification_group_id: None,
            retry_count: 1,
            server_ids_json: None,
            enabled: true,
            last_status: None,
            consecutive_failures: 0,
            last_checked_at,
            created_at: fixed_now(),
            updated_at: fixed_now(),
        }
    }

    // ---- select_due_monitors (pure scheduler core) ----

    #[test]
    fn select_due_never_checked_is_due_immediately() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        let monitors = vec![make_monitor("m1", 60, None)];

        let due = select_due_monitors(&monitors, &mut schedule, now, fixed_now());

        // Never-checked monitor is scheduled at `now`, so it is immediately due.
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "m1");
        // After dispatch, its next check is pushed out by the interval (60s).
        let next = *schedule.get("m1").expect("schedule entry must exist");
        assert!(next >= now + std::time::Duration::from_secs(60));
    }

    #[test]
    fn select_due_recently_checked_is_skipped() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        // Checked 5s ago with a 3600s interval => not yet due.
        let last = fixed_now() - chrono::Duration::seconds(5);
        let monitors = vec![make_monitor("m1", 3600, Some(last))];

        let due = select_due_monitors(&monitors, &mut schedule, now, fixed_now());

        assert!(due.is_empty(), "recently-checked monitor must not be due");
        // It is still scheduled, just for a future instant (~3595s out).
        let next = *schedule.get("m1").expect("schedule entry must exist");
        assert!(next > now);
    }

    #[test]
    fn select_due_overdue_monitor_is_due() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        // Checked 1 hour ago with a 60s interval => overdue.
        let last = fixed_now() - chrono::Duration::seconds(3600);
        let monitors = vec![make_monitor("m1", 60, Some(last))];

        let due = select_due_monitors(&monitors, &mut schedule, now, fixed_now());

        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "m1");
    }

    #[test]
    fn select_due_prunes_stale_schedule_entries() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        // A leftover entry for a monitor no longer in the active set.
        schedule.insert("gone".to_string(), now);
        let monitors = vec![make_monitor("m1", 60, None)];

        let due = select_due_monitors(&monitors, &mut schedule, now, fixed_now());

        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "m1");
        // Stale entry pruned, only the active monitor remains scheduled.
        assert!(!schedule.contains_key("gone"));
        assert!(schedule.contains_key("m1"));
    }

    #[test]
    fn select_due_already_scheduled_future_is_not_re_added() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        // Pre-seed a future schedule (e.g. set on a previous tick): not yet due.
        schedule.insert("m1".to_string(), now + std::time::Duration::from_secs(30));
        let monitors = vec![make_monitor("m1", 60, None)];

        let due = select_due_monitors(&monitors, &mut schedule, now, fixed_now());

        // The existing future entry is preserved (or_insert does not overwrite),
        // so the monitor is not due on this tick.
        assert!(due.is_empty());
    }

    #[test]
    fn select_due_skips_in_flight_monitors_without_rescheduling() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        let monitors = vec![
            make_monitor("m-busy", 10, None),
            make_monitor("m-free", 10, None),
        ];

        // Tick 1: m-busy is already in flight, m-free is not.
        let due = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            now,
            fixed_now(),
            |id| id == "m-busy",
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "m-free");
        // m-busy stays due (at `now`) without advancing its schedule, while m-free advances by 10s.
        assert_eq!(*schedule.get("m-busy").unwrap(), now);
        assert_eq!(
            *schedule.get("m-free").unwrap(),
            now + std::time::Duration::from_secs(10)
        );

        // Tick 2: once m-busy finishes, it is selected immediately without duplicate pile-up.
        let later = now + std::time::Duration::from_secs(2);
        let due2 = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            later,
            fixed_now() + chrono::Duration::seconds(2),
            |_| false,
        );
        assert_eq!(due2.len(), 1);
        assert_eq!(due2[0].id, "m-busy");
    }

    #[tokio::test]
    async fn queued_monitor_waiting_on_bulkhead_is_not_respawned_on_next_tick() {
        let now = Instant::now();
        let mut schedule = HashMap::new();
        let pending_checks: Arc<DashSet<String>> = Arc::new(DashSet::new());
        let bulkhead = Arc::new(Semaphore::new(1));
        // Saturate the bulkhead permit so a spawned monitor parks on acquire()
        // without yet entering MonitorCheckRunner::in_flight.
        let held_permit = bulkhead.clone().acquire_owned().await.unwrap();

        let monitors = vec![make_monitor("m-parked", 10, None)];

        // Tick 1: select and reserve m-parked before spawning into the saturated bulkhead.
        let due1 = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            now,
            fixed_now(),
            |id| pending_checks.contains(id),
        );
        assert_eq!(due1.len(), 1);
        let guard = try_reserve_scheduled_check(&pending_checks, "m-parked")
            .expect("first reservation must succeed");
        assert!(
            try_reserve_scheduled_check(&pending_checks, "m-parked").is_none(),
            "duplicate reservation while queued must be rejected"
        );

        let bulkhead_c = Arc::clone(&bulkhead);
        let task = tokio::spawn(async move {
            let _guard = guard;
            let _permit = bulkhead_c.acquire().await.unwrap();
        });
        tokio::task::yield_now().await;

        // Tick 2 (+10s): m-parked is still parked on the bulkhead semaphore, so it
        // must NOT be selected or re-spawned again.
        let tick2 = now + std::time::Duration::from_secs(10);
        let due2 = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            tick2,
            fixed_now() + chrono::Duration::seconds(10),
            |id| pending_checks.contains(id),
        );
        assert!(
            due2.is_empty(),
            "monitor waiting on saturated bulkhead must not be re-scheduled"
        );

        // Once the bulkhead frees up and the queued task exits, the guard drops
        // and the next tick schedules it cleanly.
        drop(held_permit);
        task.await.unwrap();
        assert!(!pending_checks.contains("m-parked"));

        let tick3 = now + std::time::Duration::from_secs(11);
        let due3 = select_due_monitors_excluding_in_flight(
            &monitors,
            &mut schedule,
            tick3,
            fixed_now() + chrono::Duration::seconds(11),
            |id| pending_checks.contains(id),
        );
        assert_eq!(due3.len(), 1);
        assert_eq!(due3[0].id, "m-parked");
    }

    // The full check transition (record/state writes, overlap guard,
    // notifications) is owned and tested by `service::monitor_check`.
}
