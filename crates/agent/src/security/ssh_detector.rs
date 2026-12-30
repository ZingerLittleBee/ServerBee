//! Sliding-window SSH brute-force detector.
//!
//! For each source IP we keep a `VecDeque<(Instant, AuthAttempt)>` clipped to
//! `window`. When the number of failed attempts in the window reaches
//! `threshold` the IP is flagged with a severity escalated by the number of
//! *distinct usernames* observed:
//!
//! * 1 distinct user        → `Severity::Medium`
//! * 2 – 4 distinct users   → `Severity::High`
//! * ≥ 5 distinct users     → `Severity::Critical`
//!
//! After the detector fires for an IP its queue is cleared so we don't
//! re-emit on every additional failed attempt (a fresh window must build up
//! again before the next event).

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serverbee_common::security::{SecurityEvidence, Severity, SshAuthMethod};

use crate::security::ssh_parser::{AuthAttempt, AuthOutcome};

type Clock = Box<dyn Fn() -> Instant + Send + Sync>;

const MAX_TRACKED_IPS: usize = 20_000;
const SHRINK_MIN_CAPACITY: usize = 1024;

#[derive(Default)]
struct SshState {
    attempts: VecDeque<(Instant, AuthAttempt)>,
    evict_gen: u64,
}

pub struct SshDetector {
    window: Duration,
    threshold: u32,
    clock: Clock,
    per_ip: HashMap<String, SshState>,
    evict_queue: VecDeque<(u64, String)>,
    next_gen: u64,
}

#[derive(Debug)]
pub enum DetectorEmit {
    None,
    BruteForce {
        source_ip: String,
        severity: Severity,
        evidence: SecurityEvidence,
        started_at: Instant,
        ended_at: Instant,
    },
    Login {
        username: String,
        source_ip: String,
        source_port: Option<u16>,
        auth_method: SshAuthMethod,
    },
}

impl SshDetector {
    pub fn new(window: Duration, threshold: u32) -> Self {
        Self {
            window,
            threshold,
            clock: Box::new(Instant::now),
            per_ip: HashMap::new(),
            evict_queue: VecDeque::new(),
            next_gen: 0,
        }
    }

    #[cfg(test)]
    pub fn with_clock(
        window: Duration,
        threshold: u32,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        Self {
            window,
            threshold,
            clock: Box::new(clock),
            per_ip: HashMap::new(),
            evict_queue: VecDeque::new(),
            next_gen: 0,
        }
    }

    pub fn sweep(&mut self) {
        let now = (self.clock)();
        self.sweep_at(now);
    }

    fn sweep_at(&mut self, now: Instant) {
        if let Some(cutoff) = now.checked_sub(self.window) {
            self.per_ip.retain(|_, state| {
                while let Some((ts, _)) = state.attempts.front() {
                    if *ts < cutoff {
                        state.attempts.pop_front();
                    } else {
                        break;
                    }
                }
                !state.attempts.is_empty()
            });
        } else {
            self.per_ip.retain(|_, state| !state.attempts.is_empty());
        }
        if self.per_ip.capacity() > SHRINK_MIN_CAPACITY
            && self.per_ip.capacity() > self.per_ip.len().saturating_mul(4)
        {
            self.per_ip
                .shrink_to(self.per_ip.len().saturating_mul(2).max(256));
        }
        self.compact_evict_queue();
    }

    fn alloc_gen(&mut self) -> u64 {
        self.next_gen = self.next_gen.wrapping_add(1);
        self.next_gen
    }

    fn push_evict_entry(&mut self, epoch: u64, ip: String) {
        if let Some((back_gen, back_ip)) = self.evict_queue.back_mut()
            && back_ip == &ip
        {
            *back_gen = epoch;
        } else {
            self.evict_queue.push_back((epoch, ip));
        }
        let max_queue = self.per_ip.len().saturating_mul(2).max(SHRINK_MIN_CAPACITY);
        if self.evict_queue.len() > max_queue {
            self.compact_evict_queue();
        }
    }

    fn compact_evict_queue(&mut self) {
        self.evict_queue
            .retain(|(epoch, ip)| self.per_ip.get(ip).is_some_and(|s| s.evict_gen == *epoch));
        if self.evict_queue.capacity() > SHRINK_MIN_CAPACITY
            && self.evict_queue.capacity() > self.evict_queue.len().saturating_mul(4)
        {
            self.evict_queue
                .shrink_to(self.evict_queue.len().saturating_mul(2).max(256));
        }
    }

    fn ensure_capacity_for(&mut self, ip: &str) {
        if self.per_ip.len() < MAX_TRACKED_IPS || self.per_ip.contains_key(ip) {
            return;
        }
        while self.per_ip.len() >= MAX_TRACKED_IPS {
            let Some((epoch, candidate)) = self.evict_queue.pop_front() else {
                if let Some(key) = self.per_ip.keys().next().cloned() {
                    self.per_ip.remove(&key);
                } else {
                    break;
                }
                continue;
            };
            if self
                .per_ip
                .get(&candidate)
                .is_some_and(|state| state.evict_gen == epoch)
            {
                self.per_ip.remove(&candidate);
            }
        }
    }

    pub fn observe(&mut self, attempt: AuthAttempt) -> DetectorEmit {
        match attempt.outcome {
            AuthOutcome::Success { auth_method } => DetectorEmit::Login {
                username: attempt.username,
                source_ip: attempt.source_ip,
                source_port: attempt.source_port,
                auth_method,
            },
            AuthOutcome::Failure { .. } => self.observe_failure(attempt),
        }
    }

    fn observe_failure(&mut self, attempt: AuthAttempt) -> DetectorEmit {
        let now = (self.clock)();
        let cutoff = now.checked_sub(self.window);
        let ip = attempt.source_ip.clone();
        self.ensure_capacity_for(&ip);
        let epoch = self.alloc_gen();
        let emit = {
            let state = self.per_ip.entry(ip.clone()).or_default();
            // Expire old entries when monotonic uptime has passed the window.
            if let Some(cutoff) = cutoff {
                while let Some((ts, _)) = state.attempts.front() {
                    if *ts < cutoff {
                        state.attempts.pop_front();
                    } else {
                        break;
                    }
                }
            }
            state.attempts.push_back((now, attempt));
            state.evict_gen = epoch;

            if state.attempts.len() as u32 >= self.threshold {
                let failed_count = state.attempts.len() as u32;
                let mut users: HashSet<&str> = HashSet::new();
                let mut sample_users: Vec<String> = Vec::new();
                let mut invalid_user_count: u32 = 0;
                for (_, a) in state.attempts.iter() {
                    if users.insert(a.username.as_str()) && sample_users.len() < 5 {
                        sample_users.push(a.username.clone());
                    }
                    if matches!(a.outcome, AuthOutcome::Failure { invalid_user: true }) {
                        invalid_user_count += 1;
                    }
                }
                let distinct_users = users.len() as u32;
                let severity = match distinct_users {
                    0 | 1 => Severity::Medium,
                    2..=4 => Severity::High,
                    _ => Severity::Critical,
                };
                let started_at = state.attempts.front().map(|(t, _)| *t).unwrap_or(now);
                let ended_at = now;
                let window_seconds = self.window.as_secs() as u32;
                let threshold = self.threshold;

                Some(DetectorEmit::BruteForce {
                    source_ip: ip.clone(),
                    severity,
                    evidence: SecurityEvidence::SshBruteForce {
                        failed_count,
                        distinct_users,
                        sample_users,
                        invalid_user_count,
                        window_seconds,
                        threshold,
                    },
                    started_at,
                    ended_at,
                })
            } else {
                None
            }
        };

        if let Some(emit) = emit {
            self.per_ip.remove(&ip);
            emit
        } else {
            self.push_evict_entry(epoch, ip);
            DetectorEmit::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn attempt(user: &str, ip: &str, success: bool) -> AuthAttempt {
        AuthAttempt {
            outcome: if success {
                AuthOutcome::Success {
                    auth_method: SshAuthMethod::Publickey,
                }
            } else {
                AuthOutcome::Failure {
                    invalid_user: false,
                }
            },
            username: user.into(),
            source_ip: ip.into(),
            source_port: Some(22),
        }
    }

    #[test]
    fn single_user_hammering_triggers_medium() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 10, move || *nowc.lock().unwrap());
        for _ in 0..9 {
            assert!(matches!(
                det.observe(attempt("root", "1.2.3.4", false)),
                DetectorEmit::None
            ));
        }
        let emit = det.observe(attempt("root", "1.2.3.4", false));
        match emit {
            DetectorEmit::BruteForce {
                severity,
                source_ip,
                evidence,
                ..
            } => {
                assert_eq!(severity, Severity::Medium);
                assert_eq!(source_ip, "1.2.3.4");
                if let SecurityEvidence::SshBruteForce {
                    failed_count,
                    distinct_users,
                    threshold,
                    ..
                } = evidence
                {
                    assert_eq!(failed_count, 10);
                    assert_eq!(distinct_users, 1);
                    assert_eq!(threshold, 10);
                } else {
                    panic!("wrong evidence variant");
                }
            }
            _ => panic!("expected brute force trigger"),
        }
    }

    #[test]
    fn two_to_four_users_escalates_to_high() {
        let mut det = SshDetector::new(Duration::from_secs(60), 4);
        det.observe(attempt("root", "1.2.3.4", false));
        det.observe(attempt("admin", "1.2.3.4", false));
        det.observe(attempt("ubuntu", "1.2.3.4", false));
        let last = det.observe(attempt("postgres", "1.2.3.4", false));
        match last {
            DetectorEmit::BruteForce { severity, .. } => assert_eq!(severity, Severity::High),
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn five_or_more_users_escalates_to_critical() {
        let mut det = SshDetector::new(Duration::from_secs(60), 6);
        for u in &["root", "admin", "ubuntu", "postgres", "git"] {
            det.observe(attempt(u, "1.2.3.4", false));
        }
        let last = det.observe(attempt("nginx", "1.2.3.4", false));
        match last {
            DetectorEmit::BruteForce { severity, .. } => assert_eq!(severity, Severity::Critical),
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn window_expiry_resets() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 3, move || *nowc.lock().unwrap());
        det.observe(attempt("root", "1.2.3.4", false));
        det.observe(attempt("root", "1.2.3.4", false));
        *now.lock().unwrap() += Duration::from_secs(120);
        // First two should now have aged out.
        assert!(matches!(
            det.observe(attempt("root", "1.2.3.4", false)),
            DetectorEmit::None
        ));
    }

    #[test]
    fn success_emits_login() {
        let mut det = SshDetector::new(Duration::from_secs(60), 10);
        let e = det.observe(attempt("ubuntu", "5.6.7.8", true));
        match e {
            DetectorEmit::Login {
                username,
                source_ip,
                auth_method,
                ..
            } => {
                assert_eq!(username, "ubuntu");
                assert_eq!(source_ip, "5.6.7.8");
                assert!(matches!(auth_method, SshAuthMethod::Publickey));
            }
            _ => panic!("expected login emit"),
        }
    }

    #[test]
    fn fire_clears_queue_so_next_window_must_refill() {
        let mut det = SshDetector::new(Duration::from_secs(60), 3);
        for _ in 0..3 {
            det.observe(attempt("root", "1.2.3.4", false));
        }
        // Next attempt should be back to None — queue cleared after fire.
        assert!(matches!(
            det.observe(attempt("root", "1.2.3.4", false)),
            DetectorEmit::None
        ));
    }

    #[test]
    fn sweep_evicts_fully_aged_ips() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 10, move || *nowc.lock().unwrap());
        det.observe(attempt("root", "1.2.3.4", false));
        det.observe(attempt("root", "5.6.7.8", false));
        assert_eq!(det.per_ip.len(), 2);
        // Advance past the window so every entry is older than cutoff.
        *now.lock().unwrap() += Duration::from_secs(120);
        det.sweep();
        // Both IPs should be gone since their queues drained empty.
        assert!(det.per_ip.is_empty());
    }

    #[test]
    fn sweep_retains_ip_with_recent_entries() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 10, move || *nowc.lock().unwrap());
        det.observe(attempt("root", "1.2.3.4", false));
        // Advance only a little — entry is still inside the window.
        *now.lock().unwrap() += Duration::from_secs(5);
        det.sweep();
        // IP must be retained because its queue still has a fresh entry.
        assert_eq!(det.per_ip.len(), 1);
    }

    #[test]
    fn expiry_partially_drops_then_refills_to_fire() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 3, move || *nowc.lock().unwrap());
        // Two failures at t0.
        det.observe(attempt("root", "1.2.3.4", false));
        det.observe(attempt("root", "1.2.3.4", false));
        // Advance past the window so the two t0 entries age out on next observe.
        *now.lock().unwrap() += Duration::from_secs(90);
        // This observe expires both old entries, leaving only itself → None.
        assert!(matches!(
            det.observe(attempt("root", "1.2.3.4", false)),
            DetectorEmit::None
        ));
        // Two more recent ones now reach the threshold of 3.
        det.observe(attempt("root", "1.2.3.4", false));
        let last = det.observe(attempt("root", "1.2.3.4", false));
        match last {
            DetectorEmit::BruteForce { evidence, .. } => {
                if let SecurityEvidence::SshBruteForce { failed_count, .. } = evidence {
                    assert_eq!(failed_count, 3);
                } else {
                    panic!("wrong evidence variant");
                }
            }
            _ => panic!("expected fire after refill"),
        }
    }

    #[test]
    fn started_and_ended_at_reflect_window_bounds() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            SshDetector::with_clock(Duration::from_secs(600), 3, move || *nowc.lock().unwrap());
        let t0 = *now.lock().unwrap();
        det.observe(attempt("root", "1.2.3.4", false)); // at t0
        *now.lock().unwrap() += Duration::from_secs(10);
        det.observe(attempt("root", "1.2.3.4", false)); // t0 + 10
        *now.lock().unwrap() += Duration::from_secs(10);
        let t_end = *now.lock().unwrap();
        let last = det.observe(attempt("root", "1.2.3.4", false)); // t0 + 20
        match last {
            DetectorEmit::BruteForce {
                started_at,
                ended_at,
                ..
            } => {
                // started_at is the oldest queued entry (t0); ended_at is now.
                assert_eq!(started_at, t0);
                assert_eq!(ended_at, t_end);
            }
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn sample_users_capped_at_five() {
        // Six distinct usernames but sample_users must hold at most five.
        let mut det = SshDetector::new(Duration::from_secs(60), 6);
        for u in &["a", "b", "c", "d", "e"] {
            det.observe(attempt(u, "1.2.3.4", false));
        }
        let last = det.observe(attempt("f", "1.2.3.4", false));
        match last {
            DetectorEmit::BruteForce {
                evidence, severity, ..
            } => {
                assert_eq!(severity, Severity::Critical);
                if let SecurityEvidence::SshBruteForce {
                    sample_users,
                    distinct_users,
                    ..
                } = evidence
                {
                    assert_eq!(distinct_users, 6);
                    assert_eq!(sample_users.len(), 5);
                    assert_eq!(sample_users, vec!["a", "b", "c", "d", "e"]);
                } else {
                    panic!("wrong evidence variant");
                }
            }
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn distinct_ips_tracked_independently() {
        // Failures on different IPs must not share a window.
        let mut det = SshDetector::new(Duration::from_secs(60), 2);
        assert!(matches!(
            det.observe(attempt("root", "1.1.1.1", false)),
            DetectorEmit::None
        ));
        // Different IP, still only one failure for it → None.
        assert!(matches!(
            det.observe(attempt("root", "2.2.2.2", false)),
            DetectorEmit::None
        ));
        // Second failure on the first IP reaches threshold.
        match det.observe(attempt("root", "1.1.1.1", false)) {
            DetectorEmit::BruteForce { source_ip, .. } => assert_eq!(source_ip, "1.1.1.1"),
            _ => panic!("expected fire on first IP"),
        }
    }

    #[test]
    fn invalid_user_counted_in_evidence() {
        let mut det = SshDetector::new(Duration::from_secs(60), 3);
        let inv = AuthAttempt {
            outcome: AuthOutcome::Failure { invalid_user: true },
            username: "fake".into(),
            source_ip: "1.2.3.4".into(),
            source_port: Some(22),
        };
        det.observe(inv.clone());
        det.observe(inv.clone());
        let last = det.observe(inv);
        match last {
            DetectorEmit::BruteForce { evidence, .. } => {
                if let SecurityEvidence::SshBruteForce {
                    invalid_user_count, ..
                } = evidence
                {
                    assert_eq!(invalid_user_count, 3);
                } else {
                    panic!("wrong evidence variant");
                }
            }
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn detects_brute_force_when_monotonic_uptime_is_shorter_than_window() {
        let initial = Instant::now();
        // Duration::MAX exceeds any Instant epoch on every OS, so checked_sub returns None.
        let window = Duration::MAX;
        assert!(
            initial.checked_sub(window).is_none(),
            "test requires checked_sub(window) to underflow"
        );

        let now = Arc::new(Mutex::new(initial));
        let now_clock = Arc::clone(&now);
        let mut det = SshDetector::with_clock(window, 3, move || *now_clock.lock().unwrap());

        assert!(matches!(
            det.observe(attempt("root", "10.0.0.2", false)),
            DetectorEmit::None
        ));
        *now.lock().unwrap() += Duration::from_secs(1);
        det.sweep();
        assert!(matches!(
            det.observe(attempt("root", "10.0.0.2", false)),
            DetectorEmit::None
        ));
        *now.lock().unwrap() += Duration::from_secs(1);

        match det.observe(attempt("root", "10.0.0.2", false)) {
            DetectorEmit::BruteForce {
                evidence:
                    SecurityEvidence::SshBruteForce {
                        failed_count,
                        threshold,
                        ..
                    },
                ..
            } => {
                assert_eq!(failed_count, 3);
                assert_eq!(threshold, 3);
            }
            other => panic!("expected BruteForce emit without underflow eviction, got {other:?}"),
        }
    }

    #[test]
    fn evicts_least_recently_seen_ip_at_cap_in_o1_amortized() {
        let initial = Instant::now();
        let now = Arc::new(Mutex::new(initial));
        let nowc = Arc::clone(&now);
        let mut det =
            SshDetector::with_clock(Duration::from_secs(60), 10, move || *nowc.lock().unwrap());

        for i in 0..MAX_TRACKED_IPS {
            let ip = format!("10.{}.{}.{}", (i >> 16) & 0xff, (i >> 8) & 0xff, i & 0xff);
            det.observe(attempt("root", &ip, false));
        }
        assert_eq!(det.per_ip.len(), MAX_TRACKED_IPS);

        // Refresh IP #0 so IP #1 becomes the oldest.
        *now.lock().unwrap() += Duration::from_secs(1);
        det.observe(attempt("root", "10.0.0.0", false));

        for j in 0..2_000 {
            let idx = MAX_TRACKED_IPS + j;
            let ip = format!(
                "10.{}.{}.{}",
                (idx >> 16) & 0xff,
                (idx >> 8) & 0xff,
                idx & 0xff
            );
            det.observe(attempt("root", &ip, false));
        }
        assert_eq!(det.per_ip.len(), MAX_TRACKED_IPS);
        assert!(
            det.per_ip.contains_key("10.0.0.0"),
            "recently refreshed IP must survive eviction ahead of older untouched IPs"
        );
        assert!(!det.per_ip.contains_key("10.0.0.1"));
        assert!(det.evict_queue.len() <= MAX_TRACKED_IPS * 2);
    }

    #[test]
    fn evict_queue_compacts_under_repeated_updates() {
        let mut det = SshDetector::new(Duration::from_secs(60), 10_000);
        for i in 0..5_000 {
            let ip = if i % 2 == 0 { "1.1.1.1" } else { "2.2.2.2" };
            det.observe(attempt("root", ip, false));
        }
        assert_eq!(det.per_ip.len(), 2);
        assert!(
            det.evict_queue.len() <= SHRINK_MIN_CAPACITY,
            "evict_queue must stay bounded via compaction, got {}",
            det.evict_queue.len()
        );
    }
}
