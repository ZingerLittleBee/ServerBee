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
    evict_queue: VecDeque<(u64, String)>,
    next_gen: u64,
}

struct ScanState {
    events: VecDeque<(Instant, u16)>,
    port_counts: HashMap<u16, u32>,
    total: u32,
    blocked: u32,
    blocked_updated_at: Option<Instant>,
    window_started_at: Option<Instant>,
    last_seen: Instant,
    evict_gen: u64,
}

impl ScanState {
    fn new(now: Instant, evict_gen: u64) -> Self {
        Self {
            events: VecDeque::new(),
            port_counts: HashMap::new(),
            total: 0,
            blocked: 0,
            blocked_updated_at: None,
            window_started_at: Some(now),
            last_seen: now,
            evict_gen,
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

    pub fn observe(&mut self, source_ip: String, dst_port: u16) -> ScanEmit {
        let now = (self.clock)();
        self.ensure_capacity_for(&source_ip);
        let epoch = self.alloc_gen();
        let cutoff = now.checked_sub(self.window);
        let emit = {
            let state = self
                .per_ip
                .entry(source_ip.clone())
                .or_insert_with(|| ScanState::new(now, epoch));
            if let Some(cutoff) = cutoff {
                Self::expire_head(state, cutoff);
            }
            state.events.push_back((now, dst_port));
            *state.port_counts.entry(dst_port).or_insert(0) += 1;
            state.total += 1;
            state.last_seen = now;
            state.evict_gen = epoch;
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
                Some(ScanEmit::PortScan {
                    source_ip: source_ip.clone(),
                    evidence,
                    started_at,
                    ended_at,
                })
            } else {
                None
            }
        };

        if let Some(emit) = emit {
            self.per_ip.remove(&source_ip);
            emit
        } else {
            self.push_evict_entry(epoch, source_ip);
            ScanEmit::None
        }
    }

    pub fn record_blocked(&mut self, source_ip: &str) {
        let now = (self.clock)();
        self.ensure_capacity_for(source_ip);
        let epoch = self.alloc_gen();
        let cutoff = now.checked_sub(self.window);
        let state = self
            .per_ip
            .entry(source_ip.to_string())
            .or_insert_with(|| ScanState::new(now, epoch));
        if let Some(cutoff) = cutoff {
            Self::expire_head(state, cutoff);
        }
        state.blocked = state.blocked.saturating_add(1);
        state.blocked_updated_at = Some(now);
        state.last_seen = now;
        state.evict_gen = epoch;
        self.push_evict_entry(epoch, source_ip.to_string());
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

    #[test]
    fn evicts_least_recently_seen_ip_at_cap_in_o1_amortized() {
        let initial = Instant::now();
        let now = Arc::new(Mutex::new(initial));
        let nowc = Arc::clone(&now);
        let mut det =
            ScanDetector::with_clock(Duration::from_secs(60), 10, move || *nowc.lock().unwrap());

        for i in 0..MAX_TRACKED_IPS {
            det.observe(
                format!("10.{}.{}.{}", (i >> 16) & 0xff, (i >> 8) & 0xff, i & 0xff),
                22,
            );
        }
        assert_eq!(det.per_ip.len(), MAX_TRACKED_IPS);

        // Refresh the very first IP so it becomes most-recently-seen; IP #1 is now oldest.
        *now.lock().unwrap() += Duration::from_secs(1);
        det.observe("10.0.0.0".into(), 80);

        // Insert 2,000 new IPs past cap: IP #0 must survive while #1..=#2000 are evicted.
        for j in 0..2_000 {
            let idx = MAX_TRACKED_IPS + j;
            det.observe(
                format!(
                    "10.{}.{}.{}",
                    (idx >> 16) & 0xff,
                    (idx >> 8) & 0xff,
                    idx & 0xff
                ),
                22,
            );
        }
        assert_eq!(det.per_ip.len(), MAX_TRACKED_IPS);
        assert!(
            det.per_ip.contains_key("10.0.0.0"),
            "recently refreshed IP must not be evicted before older untouched IPs"
        );
        assert!(!det.per_ip.contains_key("10.0.0.1"));
        assert!(det.evict_queue.len() <= MAX_TRACKED_IPS * 2);
    }

    #[test]
    fn evict_queue_compacts_under_repeated_updates() {
        let mut det = ScanDetector::new(Duration::from_secs(60), 10_000);
        for i in 0..5_000 {
            let ip = if i % 2 == 0 { "1.1.1.1" } else { "2.2.2.2" };
            det.observe(ip.into(), 80);
        }
        assert_eq!(det.per_ip.len(), 2);
        assert!(
            det.evict_queue.len() <= SHRINK_MIN_CAPACITY,
            "evict_queue must stay bounded via compaction, got {}",
            det.evict_queue.len()
        );
    }
}
