//! Port-scan detector.
//!
//! For each source IP we keep a `VecDeque<(Instant, port)>` of recent
//! connection attempts plus a `HashMap<port, count>` so we can answer
//! "distinct ports in the current window" in `O(1)`. When the distinct port
//! count reaches `threshold` we emit a `PortScan` event and clear that IP's
//! state to debounce subsequent emits.
//!
//! `record_blocked` is fed by the kernel firewall log stream so we can
//! enrich the emitted evidence with `blocked_count`.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serverbee_common::security::SecurityEvidence;

type Clock = Box<dyn Fn() -> Instant + Send + Sync>;

const MAX_TRACKED_IPS: usize = 20_000;
const SHRINK_MIN_CAPACITY: usize = 1024;

pub struct ScanDetector {
    window: Duration,
    threshold: u32,
    clock: Clock,
    per_ip: HashMap<String, ScanState>,
}

struct ScanState {
    events: VecDeque<(Instant, u16)>,
    port_counts: HashMap<u16, u32>,
    total: u32,
    blocked: u32,
    blocked_updated_at: Option<Instant>,
    window_started_at: Option<Instant>,
    last_seen: Instant,
}

impl ScanState {
    fn new(now: Instant) -> Self {
        Self {
            events: VecDeque::new(),
            port_counts: HashMap::new(),
            total: 0,
            blocked: 0,
            blocked_updated_at: None,
            window_started_at: Some(now),
            last_seen: now,
        }
    }
}

#[derive(Debug)]
pub enum ScanEmit {
    None,
    PortScan {
        source_ip: String,
        evidence: SecurityEvidence,
        started_at: Instant,
        ended_at: Instant,
    },
}

impl ScanDetector {
    pub fn new(window: Duration, threshold: u32) -> Self {
        Self {
            window,
            threshold,
            clock: Box::new(Instant::now),
            per_ip: HashMap::new(),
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
        }
    }

    pub fn observe(&mut self, source_ip: String, dst_port: u16) -> ScanEmit {
        let now = (self.clock)();
        self.ensure_capacity_for(&source_ip, now);
        let cutoff = now.checked_sub(self.window);
        let state = self
            .per_ip
            .entry(source_ip.clone())
            .or_insert_with(|| ScanState::new(now));
        if let Some(cutoff) = cutoff {
            Self::expire_head(state, cutoff);
        }
        state.events.push_back((now, dst_port));
        *state.port_counts.entry(dst_port).or_insert(0) += 1;
        state.total += 1;
        state.last_seen = now;
        if state.window_started_at.is_none() {
            state.window_started_at = Some(now);
        }

        if state.port_counts.len() as u32 >= self.threshold {
            let mut sample_ports: Vec<u16> = Vec::with_capacity(20);
            let mut seen = std::collections::HashSet::new();
            for (_, p) in &state.events {
                if seen.insert(*p) {
                    sample_ports.push(*p);
                    if sample_ports.len() >= 20 {
                        break;
                    }
                }
            }
            let evidence = SecurityEvidence::PortScan {
                distinct_ports: state.port_counts.len() as u32,
                sample_ports,
                total_attempts: state.total,
                window_seconds: self.window.as_secs() as u32,
                threshold: self.threshold,
                blocked_count: state.blocked,
            };
            let started_at = state.window_started_at.unwrap_or(now);
            let ended_at = now;
            state.events.clear();
            state.port_counts.clear();
            state.total = 0;
            state.blocked = 0;
            state.blocked_updated_at = None;
            state.window_started_at = None;
            ScanEmit::PortScan {
                source_ip,
                evidence,
                started_at,
                ended_at,
            }
        } else {
            ScanEmit::None
        }
    }

    pub fn record_blocked(&mut self, source_ip: &str) {
        let now = (self.clock)();
        self.ensure_capacity_for(source_ip, now);
        let cutoff = now.checked_sub(self.window);
        let state = self
            .per_ip
            .entry(source_ip.to_string())
            .or_insert_with(|| ScanState::new(now));
        if let Some(cutoff) = cutoff {
            Self::expire_head(state, cutoff);
        }
        state.blocked = state.blocked.saturating_add(1);
        state.blocked_updated_at = Some(now);
        state.last_seen = now;
    }

    pub fn sweep(&mut self) {
        let now = (self.clock)();
        self.sweep_at(now);
    }

    fn sweep_at(&mut self, now: Instant) {
        if let Some(cutoff) = now.checked_sub(self.window) {
            for state in self.per_ip.values_mut() {
                Self::expire_head(state, cutoff);
            }
        }
        self.per_ip
            .retain(|_, s| !s.events.is_empty() || s.blocked > 0);
        if self.per_ip.capacity() > SHRINK_MIN_CAPACITY
            && self.per_ip.capacity() > self.per_ip.len().saturating_mul(4)
        {
            self.per_ip
                .shrink_to(self.per_ip.len().saturating_mul(2).max(256));
        }
    }

    fn ensure_capacity_for(&mut self, ip: &str, now: Instant) {
        if self.per_ip.len() < MAX_TRACKED_IPS || self.per_ip.contains_key(ip) {
            return;
        }
        self.sweep_at(now);
        if self.per_ip.len() >= MAX_TRACKED_IPS
            && let Some(oldest_ip) = self
                .per_ip
                .iter()
                .min_by_key(|(_, state)| state.last_seen)
                .map(|(k, _)| k.clone())
        {
            self.per_ip.remove(&oldest_ip);
        }
    }

    fn expire_head(state: &mut ScanState, cutoff: Instant) {
        while let Some((ts, port)) = state.events.front().copied() {
            if ts < cutoff {
                state.events.pop_front();
                if let Some(c) = state.port_counts.get_mut(&port) {
                    *c -= 1;
                    if *c == 0 {
                        state.port_counts.remove(&port);
                    }
                }
                state.total = state.total.saturating_sub(1);
            } else {
                break;
            }
        }
        if state.blocked_updated_at.is_some_and(|ts| ts < cutoff) {
            state.blocked = 0;
            state.blocked_updated_at = None;
        }
        state.window_started_at = state.events.front().map(|(timestamp, _)| *timestamp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn window_slide_drops_ports() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            ScanDetector::with_clock(Duration::from_secs(30), 20, move || *nowc.lock().unwrap());
        for port in 1..15 {
            det.observe("1.2.3.4".into(), port);
        }
        *now.lock().unwrap() += Duration::from_secs(60);
        det.sweep();
        // All ports aged out — next attempt should not trigger.
        for port in 100..115 {
            assert!(matches!(
                det.observe("1.2.3.4".into(), port),
                ScanEmit::None
            ));
        }
    }

    #[test]
    fn emitted_window_starts_at_oldest_retained_attempt() {
        let initial = Instant::now();
        let now = Arc::new(Mutex::new(initial));
        let now_for_detector = Arc::clone(&now);
        let mut detector = ScanDetector::with_clock(Duration::from_secs(30), 3, move || {
            *now_for_detector.lock().unwrap()
        });
        assert!(matches!(
            detector.observe("1.2.3.4".into(), 1),
            ScanEmit::None
        ));
        *now.lock().unwrap() = initial + Duration::from_secs(20);
        assert!(matches!(
            detector.observe("1.2.3.4".into(), 2),
            ScanEmit::None
        ));
        *now.lock().unwrap() = initial + Duration::from_secs(31);
        assert!(matches!(
            detector.observe("1.2.3.4".into(), 3),
            ScanEmit::None
        ));
        *now.lock().unwrap() = initial + Duration::from_secs(32);

        match detector.observe("1.2.3.4".into(), 4) {
            ScanEmit::PortScan {
                started_at,
                ended_at,
                evidence:
                    SecurityEvidence::PortScan {
                        sample_ports,
                        total_attempts,
                        ..
                    },
                ..
            } => {
                assert_eq!(started_at, initial + Duration::from_secs(20));
                assert_eq!(ended_at, initial + Duration::from_secs(32));
                assert_eq!(sample_ports, vec![2, 3, 4]);
                assert_eq!(total_attempts, 3);
            }
            other => panic!("expected retained attempts to trigger a scan, got {other:?}"),
        }
    }

    #[test]
    fn window_slide_decrements_port_counts() {
        let now = Arc::new(Mutex::new(Instant::now()));
        let nowc = now.clone();
        let mut det =
            ScanDetector::with_clock(Duration::from_secs(30), 20, move || *nowc.lock().unwrap());
        // Ten distinct ports at t0.
        for port in 1..=10 {
            det.observe("1.2.3.4".into(), port);
        }
        // Advance past window so all ten age out via expire_head on next observe,
        // exercising the per-port count decrement + removal branch.
        *now.lock().unwrap() += Duration::from_secs(60);
        // One fresh port: expire_head drops the 10 old ports, leaving 1 distinct.
        assert!(matches!(det.observe("1.2.3.4".into(), 100), ScanEmit::None));
        // Add 18 more distinct fresh ports → 19 distinct, still below 20.
        for port in 101..=118 {
            assert!(matches!(
                det.observe("1.2.3.4".into(), port),
                ScanEmit::None
            ));
        }
        // 20th distinct fresh port fires; old ports must NOT inflate the count.
        match det.observe("1.2.3.4".into(), 119) {
            ScanEmit::PortScan { evidence, .. } => {
                if let SecurityEvidence::PortScan { distinct_ports, .. } = evidence {
                    assert_eq!(distinct_ports, 20);
                } else {
                    panic!("wrong evidence variant");
                }
            }
            _ => panic!("expected fire"),
        }
    }

    #[test]
    fn record_blocked_creates_state_for_new_ip() {
        let mut det = ScanDetector::new(Duration::from_secs(30), 5);
        det.record_blocked("9.9.9.9");
        assert_eq!(det.per_ip.get("9.9.9.9").unwrap().blocked, 1);
    }

    #[test]
    fn detects_scan_when_monotonic_uptime_is_shorter_than_window() {
        let initial = Instant::now();
        // Duration::MAX exceeds any Instant epoch on every OS, so checked_sub returns None.
        let window = Duration::MAX;
        assert!(
            initial.checked_sub(window).is_none(),
            "test requires checked_sub(window) to underflow"
        );

        let now = Arc::new(Mutex::new(initial));
        let now_clock = Arc::clone(&now);
        let mut det = ScanDetector::with_clock(window, 3, move || *now_clock.lock().unwrap());

        assert!(matches!(det.observe("10.0.0.1".into(), 22), ScanEmit::None));
        *now.lock().unwrap() += Duration::from_secs(1);
        det.record_blocked("10.0.0.1");
        *now.lock().unwrap() += Duration::from_secs(1);
        det.sweep();
        assert!(matches!(det.observe("10.0.0.1".into(), 80), ScanEmit::None));
        *now.lock().unwrap() += Duration::from_secs(1);

        match det.observe("10.0.0.1".into(), 443) {
            ScanEmit::PortScan {
                evidence:
                    SecurityEvidence::PortScan {
                        distinct_ports,
                        total_attempts,
                        blocked_count,
                        ..
                    },
                ..
            } => {
                assert_eq!(distinct_ports, 3);
                assert_eq!(total_attempts, 3);
                assert_eq!(blocked_count, 1);
            }
            other => panic!("expected PortScan emit without underflow eviction, got {other:?}"),
        }
    }
}
