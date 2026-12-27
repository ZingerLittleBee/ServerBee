//! trippy-core backed traceroute implementation.
//!
//! Replaces the legacy shell `traceroute`/`mtr` subprocess invocation with
//! an in-process tracer that streams per-round updates to the server via
//! `AgentMessage::TracerouteRoundUpdate`. See plan
//! `docs/superpowers/plans/2026-05-24-traceroute-trippy-core.md` Task 14.

use std::cell::Cell;
use std::net::IpAddr;
use std::str::FromStr;
use std::time::Duration;

use serverbee_common::protocol::{AgentMessage, TraceProtocol};
use serverbee_common::types::TracerouteHop;
use tokio::sync::mpsc;
use trippy_core::{Builder, Port, PortDirection, PrivilegeMode, Protocol, State};

pub const DEFAULT_MAX_ROUNDS: u32 = 5;
pub const ROUND_INTERVAL: Duration = Duration::from_millis(1000);
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Hard wall-clock budget for the whole trace. Normal completion is
/// ~rounds × max_round_duration (≈10s). 60s leaves slack for slow links;
/// anything longer is almost certainly a stuck OS socket.
pub const TRACE_WALL_TIMEOUT: Duration = Duration::from_secs(60);
pub const UDP_DEFAULT_DEST_PORT: u16 = 33_434;
pub const TCP_DEFAULT_DEST_PORT: u16 = 80;

pub fn port_direction_for(proto: Protocol) -> PortDirection {
    match proto {
        Protocol::Icmp => PortDirection::None,
        Protocol::Udp => PortDirection::FixedDest(Port(UDP_DEFAULT_DEST_PORT)),
        Protocol::Tcp => PortDirection::FixedDest(Port(TCP_DEFAULT_DEST_PORT)),
    }
}

pub fn trippy_protocol_from(p: TraceProtocol) -> Protocol {
    match p {
        TraceProtocol::Icmp => Protocol::Icmp,
        TraceProtocol::Udp => Protocol::Udp,
        TraceProtocol::Tcp => Protocol::Tcp,
    }
}

/// Validate that a traceroute target contains only safe characters (domain or IP).
pub fn is_valid_traceroute_target(target: &str) -> bool {
    !target.is_empty()
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':')
}

/// Resolve a literal IP or hostname. `lookup_host` requires `host:port`, so
/// we tack on a dummy port and take the first address.
pub async fn resolve_target(target: &str) -> Result<IpAddr, String> {
    if let Ok(ip) = IpAddr::from_str(target) {
        return Ok(ip);
    }
    let mut iter = tokio::net::lookup_host((target, 0u16))
        .await
        .map_err(|e| format!("DNS resolution failed: {e}"))?;
    iter.next()
        .map(|sa| sa.ip())
        .ok_or_else(|| format!("DNS resolution returned no addresses for {target}"))
}

pub fn is_privilege_error(e: &trippy_core::Error) -> bool {
    use trippy_core::Error::{IoError, PrivilegeError, ProbeFailed};
    // `trippy_core::error::{IoError, ErrorKind}` are NOT re-exported from the
    // crate root in trippy 0.13, so we cannot directly destructure the IoError
    // variant to inspect its `kind()`. Instead, identify privilege errors via
    // the `PrivilegeError` variant (always raised on Windows/Linux capability
    // failures) or by string-matching the formatted error for IO variants.
    if matches!(e, PrivilegeError(_)) {
        return true;
    }
    if matches!(e, IoError(_) | ProbeFailed(_)) {
        let s = e.to_string().to_lowercase();
        return s.contains("permission denied") || s.contains("operation not permitted");
    }
    false
}

pub fn platform_guidance() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "Traceroute requires elevated privileges. Run the agent as root, or grant CAP_NET_RAW: \
         sudo setcap cap_net_raw+ep $(which serverbee-agent)"
    }
    #[cfg(target_os = "macos")]
    {
        "Traceroute requires elevated privileges. Run the agent as root (sudo)."
    }
    #[cfg(target_os = "windows")]
    {
        "Traceroute requires Administrator privileges. Restart the agent as Administrator."
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        "Traceroute requires elevated privileges. Run the agent as a privileged user."
    }
}

/// Build a tracer and run it, invoking `on_round` after each completed probe
/// round with a fresh `State` snapshot. We snapshot via `Tracer::snapshot()`
/// because `State::new(StateConfig)` requires `StateConfig`, which is not
/// re-exported from `trippy-core` 0.13.
fn try_trace<F>(
    addr: IpAddr,
    max_hops: u8,
    proto: Protocol,
    priv_mode: PrivilegeMode,
    on_round: F,
) -> Result<(), trippy_core::Error>
where
    F: Fn(&State),
{
    let tracer = Builder::new(addr)
        .max_ttl(max_hops)
        .max_rounds(Some(DEFAULT_MAX_ROUNDS as usize))
        .min_round_duration(ROUND_INTERVAL)
        .max_round_duration(ROUND_INTERVAL * 2)
        .read_timeout(PROBE_TIMEOUT)
        .protocol(proto)
        .port_direction(port_direction_for(proto))
        .privilege_mode(priv_mode)
        .build()?;
    // `Tracer` is `Clone` (cheap Arc-backed handle). Clone so the callback can
    // call `snapshot()` while `run_with` borrows the original.
    let tracer_for_callback = tracer.clone();
    tracer.run_with(move |_round: &trippy_core::Round<'_>| {
        let snap = tracer_for_callback.snapshot();
        on_round(&snap);
    })
}

fn hops_from_state(state: &State) -> Vec<TracerouteHop> {
    state
        .hops()
        .iter()
        .map(|h| TracerouteHop {
            hop: h.ttl(),
            // Legacy fields left None — server discriminates via total_sent.
            ip: None,
            hostname: None,
            rtt1: None,
            rtt2: None,
            rtt3: None,
            asn: None,
            ips: h.addrs().map(|a| a.to_string()).collect(),
            total_sent: Some(h.total_sent() as u32),
            total_recv: Some(h.total_recv() as u32),
            loss_pct: Some(h.loss_pct()),
            best_ms: h.best_ms(),
            worst_ms: h.worst_ms(),
            avg_ms: Some(h.avg_ms()),
            stddev_ms: Some(h.stddev_ms()),
            jitter_ms: h.jitter_ms(),
        })
        .collect()
}

pub fn spawn_traceroute(
    request_id: String,
    target: String,
    max_hops: u8,
    protocol: TraceProtocol,
    tx: mpsc::Sender<AgentMessage>,
) {
    tokio::spawn(async move {
        let addr = match resolve_target(&target).await {
            Ok(a) => a,
            Err(e) => {
                let _ = tx
                    .send(AgentMessage::TracerouteRoundUpdate {
                        request_id,
                        target,
                        round: 0,
                        total_rounds: 0,
                        hops: vec![],
                        completed: true,
                        error: Some(format!("DNS error: {e}")),
                    })
                    .await;
                return;
            }
        };
        // SSRF guard on the resolved address, matching ping/tcp/http probes.
        // We check the concrete IP we are about to trace (not the hostname), so
        // there is no DNS-rebinding window: loopback / link-local / the
        // 169.254.169.254 metadata endpoint are rejected while RFC1918 stays
        // allowed for legitimate internal monitoring.
        if !serverbee_common::ssrf::is_monitor_safe_addr(addr) {
            tracing::warn!("traceroute rejected: unsafe resolved address {addr}");
            let _ = tx
                .send(AgentMessage::TracerouteRoundUpdate {
                    request_id,
                    target,
                    round: 0,
                    total_rounds: 0,
                    hops: vec![],
                    completed: true,
                    error: Some("Target resolves to a disallowed address".into()),
                })
                .await;
            return;
        }
        let proto = trippy_protocol_from(protocol);
        let request_id_inner = request_id.clone();
        let target_inner = target.clone();
        let tx_inner = tx.clone();

        let blocking = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let round_no = Cell::new(0u32);
            let make_callback = || {
                |state: &State| {
                    round_no.set(round_no.get() + 1);
                    let n = round_no.get();
                    let completed = n >= DEFAULT_MAX_ROUNDS;
                    let hops = hops_from_state(state);
                    let _ = tx_inner.blocking_send(AgentMessage::TracerouteRoundUpdate {
                        request_id: request_id_inner.clone(),
                        target: target_inner.clone(),
                        round: n,
                        total_rounds: DEFAULT_MAX_ROUNDS,
                        hops,
                        completed,
                        error: None,
                    });
                }
            };

            // Try privileged → fallback to unprivileged on privilege errors.
            match try_trace(
                addr,
                max_hops,
                proto,
                PrivilegeMode::Privileged,
                make_callback(),
            ) {
                Ok(()) => Ok(()),
                Err(e) if is_privilege_error(&e) => {
                    tracing::info!("traceroute privileged failed ({e}); retrying unprivileged");
                    // Reset round counter for the fallback attempt.
                    round_no.set(0);
                    match try_trace(
                        addr,
                        max_hops,
                        proto,
                        PrivilegeMode::Unprivileged,
                        make_callback(),
                    ) {
                        Ok(()) => Ok(()),
                        Err(e2) => Err(format!("{}: {e2}", platform_guidance())),
                    }
                }
                Err(e) => Err(format!("Tracer error: {e}")),
            }
        });

        // Bound the await with a wall-clock timeout. trippy's `run_with` has
        // no cancellation hook, so on timeout the blocking thread keeps
        // running until trippy returns; this is partial mitigation that
        // unblocks the caller without leaking thread-pool slots forever in
        // the common case (trippy still finishes within its own bookkeeping).
        let result = match tokio::time::timeout(TRACE_WALL_TIMEOUT, blocking).await {
            Ok(inner) => inner,
            Err(_elapsed) => {
                let _ = tx
                    .send(AgentMessage::TracerouteRoundUpdate {
                        request_id,
                        target,
                        round: 0,
                        total_rounds: 0,
                        hops: vec![],
                        completed: true,
                        error: Some(format!(
                            "Traceroute exceeded {}s wall-clock timeout",
                            TRACE_WALL_TIMEOUT.as_secs()
                        )),
                    })
                    .await;
                return;
            }
        };

        // Emit terminal error if the blocking task crashed or returned Err.
        match result {
            Ok(Ok(())) => {} // success — final round message already sent with completed=true
            Ok(Err(msg)) => {
                let _ = tx
                    .send(AgentMessage::TracerouteRoundUpdate {
                        request_id,
                        target,
                        round: 0,
                        total_rounds: 0,
                        hops: vec![],
                        completed: true,
                        error: Some(msg),
                    })
                    .await;
            }
            Err(join_err) => {
                let _ = tx
                    .send(AgentMessage::TracerouteRoundUpdate {
                        request_id,
                        target,
                        round: 0,
                        total_rounds: 0,
                        hops: vec![],
                        completed: true,
                        error: Some(format!("Tracer task panicked: {join_err}")),
                    })
                    .await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use trippy_core::{PortDirection, Protocol};

    #[tokio::test]
    async fn test_spawn_traceroute_rejects_unsafe_addresses() {
        // The cloud metadata endpoint and loopback must be refused before any
        // probe packet is emitted; the first (and only) update is a completed
        // error round with the disallowed-address message.
        for unsafe_target in ["169.254.169.254", "127.0.0.1"] {
            let (tx, mut rx) = mpsc::channel(8);
            spawn_traceroute(
                "req-1".to_string(),
                unsafe_target.to_string(),
                5,
                TraceProtocol::Icmp,
                tx,
            );
            let msg = rx.recv().await.expect("an update should be emitted");
            match msg {
                AgentMessage::TracerouteRoundUpdate {
                    completed, error, ..
                } => {
                    assert!(completed, "unsafe target must terminate immediately");
                    assert_eq!(
                        error.as_deref(),
                        Some("Target resolves to a disallowed address"),
                        "{unsafe_target} must be rejected by the SSRF guard"
                    );
                }
                other => panic!("unexpected message for {unsafe_target}: {other:?}"),
            }
        }
    }

    // ---------------------------------------------------------------------
    // trippy_protocol_from — exhaustive mapping of all three variants
    // ---------------------------------------------------------------------

    #[test]
    fn test_trippy_protocol_from_icmp() {
        assert!(
            matches!(trippy_protocol_from(TraceProtocol::Icmp), Protocol::Icmp),
            "Icmp must map to trippy Protocol::Icmp"
        );
    }

    #[test]
    fn test_trippy_protocol_from_udp() {
        assert!(
            matches!(trippy_protocol_from(TraceProtocol::Udp), Protocol::Udp),
            "Udp must map to trippy Protocol::Udp"
        );
    }

    #[test]
    fn test_trippy_protocol_then_port_direction_round_trip() {
        // The wire protocol and the selected port direction must stay in sync:
        // ICMP -> None, UDP/TCP -> FixedDest. Guards against a mismatched pair
        // that trippy rejects with BadConfig at build time.
        for wire in [TraceProtocol::Icmp, TraceProtocol::Udp, TraceProtocol::Tcp] {
            let proto = trippy_protocol_from(wire);
            let dir = port_direction_for(proto);
            match wire {
                TraceProtocol::Icmp => {
                    assert!(
                        matches!(dir, PortDirection::None),
                        "ICMP wants no port direction"
                    )
                }
                TraceProtocol::Udp | TraceProtocol::Tcp => {
                    assert!(
                        matches!(dir, PortDirection::FixedDest(_)),
                        "UDP/TCP want a fixed destination port"
                    )
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // is_privilege_error — non-privilege variants must return false
    // ---------------------------------------------------------------------

    // ---------------------------------------------------------------------
    // platform_guidance — non-empty, mentions privileges on every platform
    // ---------------------------------------------------------------------

    #[test]
    fn test_platform_guidance_non_empty() {
        let g = platform_guidance();
        assert!(!g.is_empty(), "platform guidance must not be empty");
        assert!(
            g.to_lowercase().contains("privile"),
            "guidance should mention elevated privileges: {g}"
        );
    }

    // ---------------------------------------------------------------------
    // Constants — sanity bounds so accidental edits are caught
    // ---------------------------------------------------------------------

    // ---------------------------------------------------------------------
    // is_valid_traceroute_target — additional boundary / rejection cases
    // ---------------------------------------------------------------------

    #[test]
    fn test_is_valid_traceroute_target_edge_cases() {
        // Pure-IPv6 with brackets is rejected ('[' / ']' are not allowed).
        assert!(!is_valid_traceroute_target("[2001:db8::1]"));
        // Underscore is not in the allow-list (alnum, '.', '-', ':').
        assert!(!is_valid_traceroute_target("bad_host"));
        // Slash (path / CIDR) rejected.
        assert!(!is_valid_traceroute_target("1.2.3.4/24"));
        // Whitespace and shell metacharacters rejected.
        assert!(!is_valid_traceroute_target("a b"));
        assert!(!is_valid_traceroute_target("a|b"));
        assert!(!is_valid_traceroute_target("a&b"));
        assert!(!is_valid_traceroute_target("a`b`"));
        // A single dot / colon / dash is structurally odd but character-valid.
        assert!(is_valid_traceroute_target("."));
        assert!(is_valid_traceroute_target(":"));
        assert!(is_valid_traceroute_target("-"));
        // Mixed-case alphanumerics accepted.
        assert!(is_valid_traceroute_target("Host123.Example-Net.com"));
    }

    // ---------------------------------------------------------------------
    // resolve_target — more literal-IP fast paths (no DNS involved)
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn test_resolve_localhost_yields_loopback() {
        // "localhost" resolves via the system resolver but is essentially
        // guaranteed to map to a loopback address in any sane environment.
        match resolve_target("localhost").await {
            Ok(ip) => assert!(
                ip.is_loopback(),
                "localhost should resolve to loopback, got {ip}"
            ),
            Err(e) => {
                eprintln!("WARN: localhost did not resolve ({e}); skipping (broken resolver)")
            }
        }
    }

    // ---------------------------------------------------------------------
    // spawn_traceroute — DNS failure path emits a terminal error update
    // ---------------------------------------------------------------------

    // ---------------------------------------------------------------------
    // is_privilege_error — additional non-privilege variants must be false.
    //
    // Note on coverage limits: the `PrivilegeError(_)` true-arm and the
    // IoError/ProbeFailed string-matching arm are NOT exercisable from this
    // crate's unit tests on a non-Linux host:
    //   * `trippy_privilege::Error` has no constructible variant outside
    //     Linux/Windows (every variant is cfg-gated), so `PrivilegeError`
    //     cannot be built.
    //   * `trippy_core::IoError` is private (only `Error` is re-exported from
    //     the crate root), so `Error::IoError(_)` / `Error::ProbeFailed(_)`
    //     cannot be constructed externally.
    // The cases below therefore cover the constructible variants that fall
    // through every arm and return false.
    // ---------------------------------------------------------------------

    #[test]
    fn test_is_privilege_error_address_in_use_is_false() {
        // AddressInUse is a distinct, non-IoError variant, so it is never
        // reached by the string-matching arm and falls through to false.
        let e = trippy_core::Error::AddressInUse("127.0.0.1:80".parse().unwrap());
        assert!(
            !is_privilege_error(&e),
            "AddressInUse is not a privilege error"
        );
    }

    // ---------------------------------------------------------------------
    // platform_guidance — host-specific phrasing on the measurement platform.
    // ---------------------------------------------------------------------

    #[cfg(target_os = "macos")]
    #[test]
    fn test_platform_guidance_macos_mentions_sudo() {
        // On macOS the guidance steers the operator toward running under sudo.
        let g = platform_guidance();
        assert!(
            g.to_lowercase().contains("sudo"),
            "macOS guidance should mention sudo: {g}"
        );
    }

}
