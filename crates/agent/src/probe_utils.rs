use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serverbee_common::ssrf;

struct MonitorSsrfResolver;

impl reqwest::dns::Resolve for MonitorSsrfResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs =
                tokio::task::spawn_blocking(move || ssrf::resolve_and_check_monitor(&host, 0))
                    .await
                    .map_err(|e| {
                        Box::new(std::io::Error::other(e.to_string()))
                            as Box<dyn std::error::Error + Send + Sync>
                    })?
                    .map_err(|e| {
                        Box::new(std::io::Error::other(e.to_string()))
                            as Box<dyn std::error::Error + Send + Sync>
                    })?;
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn shared_http_probe_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .danger_accept_invalid_certs(true)
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(Arc::new(MonitorSsrfResolver))
                .build()
                .map_err(|e| format!("Failed to create HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn extract_ssrf_error(err: &reqwest::Error) -> Option<String> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        let msg = e.to_string();
        if msg.contains("SSRF guard") {
            return Some(msg);
        }
        cur = e.source();
    }
    None
}

/// Build a [`ProbeResult`] representing a target that the SSRF guard refused to
/// probe. Keeps the guard's message so the operator sees why it was blocked.
fn ssrf_blocked(error: String) -> ProbeResult {
    ProbeResult {
        success: false,
        latency_ms: 0.0,
        error: Some(error),
    }
}

/// Split a probe target of the form `host`, `host:port`, `[::1]`, or `[::1]:443`
/// into its host and port components, defaulting the port to `default_port`.
/// A bare IPv6 literal (multiple colons, no brackets) is treated as host-only.
fn split_host_port(target: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = target.strip_prefix('[') {
        if let Some((host, port)) = rest.split_once("]:") {
            return (host.to_string(), port.parse().unwrap_or(default_port));
        }
        if let Some(host) = rest.strip_suffix(']') {
            return (host.to_string(), default_port);
        }
    }
    if let Some((host, port)) = target.rsplit_once(':')
        && !host.contains(':')
        && let Ok(parsed) = port.parse::<u16>()
    {
        return (host.to_string(), parsed);
    }
    (target.to_string(), default_port)
}

/// SSRF guard for server-pushed probe targets. Resolves `host` and rejects
/// loopback / link-local (incl. the 169.254.169.254 cloud-metadata endpoint) /
/// NAT64 / broadcast / this-network, while ALLOWING RFC1918 private ranges so
/// operators can legitimately probe internal hosts (same policy the
/// service-monitor checkers use). Returns the validated addresses so callers
/// connect to them directly and close the DNS-rebinding window.
fn guard_probe_target(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    ssrf::resolve_and_check_monitor(host, port).map_err(|e| e.to_string())
}

async fn guard_probe_target_async(host: String, port: u16) -> Result<Vec<SocketAddr>, String> {
    tokio::task::spawn_blocking(move || guard_probe_target(&host, port))
        .await
        .map_err(|e| format!("DNS resolution task failed: {e}"))?
}

pub struct ProbeResult {
    pub success: bool,
    pub latency_ms: f64,
    pub error: Option<String>,
}

pub struct BatchIcmpResult {
    pub avg_latency: Option<f64>,
    pub min_latency: Option<f64>,
    pub max_latency: Option<f64>,
    pub packet_loss: f64,
    pub packet_sent: u32,
    pub packet_received: u32,
}

fn select_icmp_target_addr(addrs: &[SocketAddr]) -> Option<IpAddr> {
    addrs
        .iter()
        .find(|addr| addr.is_ipv4())
        .or_else(|| addrs.first())
        .map(SocketAddr::ip)
}

fn build_ping_args(target_ip: IpAddr, count: u32) -> (&'static str, Vec<String>) {
    let count_str = count.to_string();
    let ip_str = target_ip.to_string();
    #[cfg(target_os = "macos")]
    if target_ip.is_ipv6() {
        return (
            "ping6",
            vec!["-n".into(), "-c".into(), count_str, "--".into(), ip_str],
        );
    }
    (
        "ping",
        vec![
            "-n".into(),
            "-c".into(),
            count_str,
            "-W".into(),
            "5".into(),
            "--".into(),
            ip_str,
        ],
    )
}

pub async fn probe_icmp(host: &str, timeout: Duration) -> ProbeResult {
    let addrs = match guard_probe_target_async(host.to_string(), 0).await {
        Ok(addrs) => addrs,
        Err(e) => return ssrf_blocked(e),
    };
    let Some(target_ip) = select_icmp_target_addr(&addrs) else {
        return ssrf_blocked(format!("SSRF guard: could not resolve host '{host}'"));
    };

    let (program, args) = build_ping_args(target_ip, 1);
    let start = Instant::now();

    let output = tokio::time::timeout(
        timeout,
        tokio::process::Command::new(program)
            .args(&args)
            .kill_on_drop(true)
            .output(),
    )
    .await;

    match output {
        Ok(Ok(out)) => {
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let latency = parse_ping_time(&stdout).unwrap_or(elapsed);
                ProbeResult {
                    success: true,
                    latency_ms: latency,
                    error: None,
                }
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                ProbeResult {
                    success: false,
                    latency_ms: 0.0,
                    error: Some(format!("Ping failed: {}", stderr.trim())),
                }
            }
        }
        Ok(Err(e)) => ProbeResult {
            success: false,
            latency_ms: 0.0,
            error: Some(format!("Failed to run ping: {e}")),
        },
        Err(_) => ProbeResult {
            success: false,
            latency_ms: 0.0,
            error: Some("Ping timed out".to_string()),
        },
    }
}

pub async fn probe_tcp(host: &str, timeout: Duration) -> ProbeResult {
    let (h, port) = split_host_port(host, 80);
    let addrs = match guard_probe_target_async(h, port).await {
        Ok(addrs) => addrs,
        Err(e) => return ssrf_blocked(e),
    };

    probe_tcp_addrs(&addrs, timeout).await
}

/// Connect to one of `addrs` (already SSRF-validated) and report reachability.
/// Split out so tests can exercise the connect logic directly against a
/// validated loopback address without tripping the guard.
pub(crate) async fn probe_tcp_addrs(addrs: &[SocketAddr], timeout: Duration) -> ProbeResult {
    let start = Instant::now();

    let result = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addrs)).await;

    let elapsed = start.elapsed().as_secs_f64() * 1000.0;

    match result {
        Ok(Ok(_stream)) => ProbeResult {
            success: true,
            latency_ms: elapsed,
            error: None,
        },
        Ok(Err(e)) => ProbeResult {
            success: false,
            latency_ms: 0.0,
            error: Some(format!("TCP connect failed: {e}")),
        },
        Err(_) => ProbeResult {
            success: false,
            latency_ms: 0.0,
            error: Some("TCP connect timed out".to_string()),
        },
    }
}

pub async fn probe_http(url: &str, timeout: Duration) -> ProbeResult {
    let start = Instant::now();

    let normalized_url = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("http://{url}")
    };

    let parsed = match ssrf::validate_monitor_url(&normalized_url) {
        Ok(u) => u,
        Err(e) => return ssrf_blocked(e.to_string()),
    };
    let host = match parsed.host_str() {
        Some(h) => h.to_string(),
        None => return ssrf_blocked("SSRF guard: URL has no host".to_string()),
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    let trimmed_host = host.trim_start_matches('[').trim_end_matches(']');
    if trimmed_host.parse::<IpAddr>().is_ok()
        && let Err(e) = guard_probe_target(trimmed_host, port)
    {
        return ssrf_blocked(e);
    }

    let client = match shared_http_probe_client() {
        Ok(c) => c,
        Err(e) => {
            return ProbeResult {
                success: false,
                latency_ms: 0.0,
                error: Some(e),
            };
        }
    };

    match client.get(&normalized_url).timeout(timeout).send().await {
        Ok(resp) => {
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            let status = resp.status();
            if status.is_success() || status.is_redirection() {
                ProbeResult {
                    success: true,
                    latency_ms: elapsed,
                    error: None,
                }
            } else {
                ProbeResult {
                    success: false,
                    latency_ms: elapsed,
                    error: Some(format!("HTTP {status}")),
                }
            }
        }
        Err(e) => {
            if let Some(ssrf_err) = extract_ssrf_error(&e) {
                return ssrf_blocked(ssrf_err);
            }
            ProbeResult {
                success: false,
                latency_ms: 0.0,
                error: Some(format!("HTTP request failed: {e}")),
            }
        }
    }
}

pub async fn probe_icmp_batch(host: &str, count: u32, timeout: Duration) -> BatchIcmpResult {
    let Ok(addrs) = guard_probe_target_async(host.to_string(), 0).await else {
        return BatchIcmpResult {
            avg_latency: None,
            min_latency: None,
            max_latency: None,
            packet_loss: 1.0,
            packet_sent: count,
            packet_received: 0,
        };
    };
    let Some(target_ip) = select_icmp_target_addr(&addrs) else {
        return BatchIcmpResult {
            avg_latency: None,
            min_latency: None,
            max_latency: None,
            packet_loss: 1.0,
            packet_sent: count,
            packet_received: 0,
        };
    };

    let (program, args) = build_ping_args(target_ip, count);
    let output = tokio::time::timeout(
        timeout,
        tokio::process::Command::new(program)
            .args(&args)
            .kill_on_drop(true)
            .output(),
    )
    .await;

    match output {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            parse_ping_batch_output(&stdout, count)
        }
        _ => BatchIcmpResult {
            avg_latency: None,
            min_latency: None,
            max_latency: None,
            packet_loss: 1.0,
            packet_sent: count,
            packet_received: 0,
        },
    }
}

/// Parse the output of a `ping -c N` invocation into a [`BatchIcmpResult`].
///
/// This is public so callers (and tests) can parse pre-captured output directly.
pub fn parse_ping_batch_output(output: &str, packet_sent: u32) -> BatchIcmpResult {
    let mut packet_received: u32 = 0;
    let mut packet_loss: f64 = 1.0;
    let mut min_latency: Option<f64> = None;
    let mut avg_latency: Option<f64> = None;
    let mut max_latency: Option<f64> = None;

    for line in output.lines() {
        // Parse "X packets transmitted, Y received, Z% packet loss, ..."
        if line.contains("packet loss") {
            // Extract received count: look for "N received" or "N packets received" (macOS)
            if let Some(received) = parse_field_before(line, " packets received")
                .or_else(|| parse_field_before(line, " received"))
            {
                packet_received = received.parse::<u32>().unwrap_or(0);
            }
            // Extract packet loss percentage: look for "N% packet loss"
            if let Some(loss_str) = parse_field_before(line, "% packet loss")
                && let Ok(pct) = loss_str.parse::<f64>()
            {
                packet_loss = pct / 100.0;
            }
        }

        // Parse "rtt min/avg/max/mdev = A/B/C/D ms"
        // Also handles "round-trip min/avg/max/stddev = A/B/C/D ms" (macOS)
        if line.contains("min/avg/max")
            && let Some(eq_pos) = line.find('=')
        {
            let values_part = line[eq_pos + 1..].trim();
            // Remove trailing " ms" if present
            let values_str = values_part.trim_end_matches(" ms").trim();
            let parts: Vec<&str> = values_str.splitn(4, '/').collect();
            if parts.len() >= 3 {
                min_latency = parts[0].trim().parse::<f64>().ok();
                avg_latency = parts[1].trim().parse::<f64>().ok();
                max_latency = parts[2].trim().parse::<f64>().ok();
            }
        }
    }

    // If no packets were received, clear latency fields
    if packet_received == 0 {
        min_latency = None;
        avg_latency = None;
        max_latency = None;
    }

    BatchIcmpResult {
        avg_latency,
        min_latency,
        max_latency,
        packet_loss,
        packet_sent,
        packet_received,
    }
}

/// Parse "time=X.XX ms" (or "time=X.XX") from a single ping reply line.
pub fn parse_ping_time(output: &str) -> Option<f64> {
    for line in output.lines() {
        if let Some(pos) = line.find("time=") {
            let rest = &line[pos + 5..];
            let num_str: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if let Ok(ms) = num_str.parse::<f64>() {
                return Some(ms);
            }
        }
    }
    None
}

/// Helper: given a line like `"10 packets transmitted, 9 received, 10% packet loss"`,
/// extract the token immediately before `suffix` (trimmed, last whitespace-separated word).
fn parse_field_before<'a>(line: &'a str, suffix: &str) -> Option<&'a str> {
    let pos = line.find(suffix)?;
    let before = line[..pos].trim();
    // The token we want is the last whitespace-separated word before the suffix
    let token = before.split_whitespace().next_back()?;
    // Strip leading comma if present
    Some(token.trim_start_matches(','))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_batch_output_success() {
        let output = "PING 1.1.1.1 (1.1.1.1): 56 data bytes\n\n--- 1.1.1.1 ping statistics ---\n10 packets transmitted, 9 received, 10% packet loss, time 9013ms\nrtt min/avg/max/mdev = 1.234/5.678/9.012/2.345 ms";
        let result = parse_ping_batch_output(output, 10);
        assert_eq!(result.packet_sent, 10);
        assert_eq!(result.packet_received, 9);
        assert!((result.packet_loss - 0.1).abs() < 0.01);
        assert!((result.min_latency.unwrap() - 1.234).abs() < 0.001);
        assert!((result.avg_latency.unwrap() - 5.678).abs() < 0.001);
        assert!((result.max_latency.unwrap() - 9.012).abs() < 0.001);
    }

    #[test]
    fn test_parse_batch_output_total_loss() {
        let output = "PING 192.0.2.1 (192.0.2.1): 56 data bytes\n\n--- 192.0.2.1 ping statistics ---\n10 packets transmitted, 0 received, 100% packet loss, time 9999ms";
        let result = parse_ping_batch_output(output, 10);
        assert_eq!(result.packet_received, 0);
        assert!((result.packet_loss - 1.0).abs() < 0.01);
        assert!(result.avg_latency.is_none());
    }

    #[test]
    fn test_parse_batch_output_macos_format() {
        let output = "PING 1.1.1.1 (1.1.1.1): 56 data bytes\n64 bytes from 1.1.1.1: icmp_seq=0 ttl=53 time=5.123 ms\n\n--- 1.1.1.1 ping statistics ---\n3 packets transmitted, 3 packets received, 0.0% packet loss\nround-trip min/avg/max/stddev = 4.123/5.456/6.789/1.234 ms";
        let result = parse_ping_batch_output(output, 3);
        assert_eq!(result.packet_sent, 3);
        assert_eq!(result.packet_received, 3);
        assert!((result.packet_loss - 0.0).abs() < 0.01);
        assert!((result.min_latency.unwrap() - 4.123).abs() < 0.001);
        assert!((result.avg_latency.unwrap() - 5.456).abs() < 0.001);
        assert!((result.max_latency.unwrap() - 6.789).abs() < 0.001);
    }

    #[test]
    fn test_parse_ping_time() {
        assert!(
            (parse_ping_time("64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=12.34 ms").unwrap()
                - 12.34)
                .abs()
                < 0.001
        );
        assert!(parse_ping_time("no match here").is_none());
    }

    // ── SSRF guard on server-pushed probe targets ────────────────────────────
    // Probe targets are free-form strings set on the server and pushed to the
    // agent. A compromised server / rogue admin must not be able to turn the
    // agent into an internal-network / cloud-metadata scanner. We reuse the
    // monitor-grade guard: RFC1918 private ranges stay allowed (legitimate
    // internal monitoring) but loopback / link-local (incl. 169.254.169.254
    // cloud metadata) / NAT64 are blocked.

    #[tokio::test]
    async fn probe_tcp_blocks_loopback_with_ssrf_guard() {
        let r = probe_tcp("127.0.0.1:1", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "loopback probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "loopback target must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_tcp_blocks_cloud_metadata_ip() {
        let r = probe_tcp("169.254.169.254:80", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "cloud-metadata probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "169.254.169.254 (cloud metadata) must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_tcp_allows_private_rfc1918_target() {
        // Guardrail for the GREEN impl: monitor policy ALLOWS RFC1918 so internal
        // monitoring keeps working. The connect itself fails/times out, but it
        // must NOT be blocked by the SSRF guard.
        let r = probe_tcp("10.255.255.255:1", std::time::Duration::from_millis(300)).await;
        assert!(
            !r.error.unwrap_or_default().contains("SSRF guard"),
            "RFC1918 private targets must remain probeable for internal monitoring"
        );
    }

    #[tokio::test]
    async fn probe_http_blocks_loopback_with_ssrf_guard() {
        let r = probe_http("http://127.0.0.1:1", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "loopback HTTP probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "loopback HTTP target must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_http_blocks_cloud_metadata() {
        let r = probe_http(
            "http://169.254.169.254/latest/meta-data/",
            std::time::Duration::from_millis(500),
        )
        .await;
        assert!(!r.success, "cloud-metadata HTTP probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "169.254.169.254 HTTP target must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_icmp_blocks_loopback_with_ssrf_guard() {
        let r = probe_icmp("127.0.0.1", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "loopback ICMP probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "loopback ICMP target must be rejected by the SSRF guard"
        );
    }

    // ── probe_tcp: additional guard-rejection branches ───────────────────────

    #[tokio::test]
    async fn probe_tcp_blocks_bracketed_ipv6_loopback() {
        // `[::1]:443` exercises the bracketed split path + IPv6 loopback guard.
        let r = probe_tcp("[::1]:443", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "IPv6 loopback probe must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "[::1] must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_tcp_blocks_host_only_loopback_default_port() {
        // No port: split_host_port returns the default (80) and the guard still
        // rejects the loopback host.
        let r = probe_tcp("127.0.0.1", std::time::Duration::from_millis(500)).await;
        assert!(!r.success);
        assert!(r.error.unwrap_or_default().contains("SSRF guard"));
    }

    // ── probe_tcp_addrs: connect failure path against a closed loopback port ──

    #[tokio::test]
    async fn probe_tcp_addrs_reports_connect_failure() {
        // Connect to a validated loopback address whose port is closed. This is
        // a local connect (no outbound traffic) and fails fast with a refused
        // connection, exercising the `Ok(Err(_))` arm.
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let r = probe_tcp_addrs(&[addr], std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "closed port must not report success");
        let err = r.error.unwrap_or_default();
        assert!(
            err.contains("TCP connect"),
            "expected a TCP connect failure/timeout, got: {err}"
        );
    }

    #[tokio::test]
    async fn probe_tcp_addrs_times_out_on_empty_addr_list() {
        // An empty address slice cannot connect; tokio's connect resolves to an
        // error immediately, hitting the `Ok(Err(_))` arm.
        let r = probe_tcp_addrs(&[], std::time::Duration::from_millis(200)).await;
        assert!(!r.success);
        assert!(r.error.is_some());
    }

    // ── probe_http: normalization + guard-rejection branches ─────────────────

    #[tokio::test]
    async fn probe_http_blocks_credentials_in_url() {
        // Embedded credentials are rejected by validate_monitor_url before any
        // network access.
        let r = probe_http(
            "http://user:pass@example.com/",
            std::time::Duration::from_millis(500),
        )
        .await;
        assert!(!r.success, "credentialed URL must not succeed");
        let err = r.error.unwrap_or_default();
        assert!(
            err.contains("credentials"),
            "expected embedded-credentials rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn probe_http_normalizes_scheme_less_target_then_blocks_loopback() {
        // A bare "host[:port]" with no scheme is normalized to http:// and then
        // the loopback host is rejected by the guard. Exercises the
        // `format!("http://{url}")` normalization branch.
        let r = probe_http("127.0.0.1:1", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "normalized loopback target must not succeed");
        assert!(
            r.error.unwrap_or_default().contains("SSRF guard"),
            "normalized loopback must be rejected by the SSRF guard"
        );
    }

    #[tokio::test]
    async fn probe_http_rejects_unparseable_url() {
        // "http://" has no host: validate_monitor_url fails to parse and the
        // error is surfaced via ssrf_blocked before any connect.
        let r = probe_http("http://", std::time::Duration::from_millis(500)).await;
        assert!(!r.success, "host-less URL must not succeed");
        assert!(r.error.is_some());
    }

    #[tokio::test]
    async fn probe_http_https_loopback_blocked() {
        // An explicit https:// loopback URL is kept as-is (not re-normalized)
        // and rejected by the address guard.
        let r = probe_http("https://127.0.0.1/", std::time::Duration::from_millis(500)).await;
        assert!(!r.success);
        assert!(r.error.unwrap_or_default().contains("SSRF guard"));
    }

    // ── probe_icmp_batch: guard rejection returns total-loss result ───────────

    #[tokio::test]
    async fn probe_icmp_batch_blocks_loopback_returns_total_loss() {
        let r = probe_icmp_batch("127.0.0.1", 5, std::time::Duration::from_millis(500)).await;
        assert_eq!(r.packet_sent, 5);
        assert_eq!(r.packet_received, 0);
        assert!((r.packet_loss - 1.0).abs() < f64::EPSILON);
        assert!(r.avg_latency.is_none());
        assert!(r.min_latency.is_none());
        assert!(r.max_latency.is_none());
    }

    #[tokio::test]
    async fn probe_icmp_batch_blocks_cloud_metadata() {
        let r = probe_icmp_batch("169.254.169.254", 3, std::time::Duration::from_millis(500)).await;
        assert_eq!(r.packet_sent, 3);
        assert_eq!(r.packet_received, 0);
        assert!((r.packet_loss - 1.0).abs() < f64::EPSILON);
    }

    // ── probe_tcp_addrs: success arm against a real local loopback listener ────

    #[tokio::test]
    async fn probe_tcp_addrs_reports_success_against_open_local_port() {
        // Bind a TCP listener on an ephemeral loopback port, then connect to its
        // real address. This is a purely local connect (no external network, no
        // privileges, no daemon) and exercises the `Ok(Ok(_stream))` success arm
        // that the guard-rejection paths never reach.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Keep accepting in the background so the connect completes cleanly.
        let accept = tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        let r = probe_tcp_addrs(&[addr], std::time::Duration::from_millis(500)).await;
        assert!(r.success, "open local port must report success");
        assert!(r.error.is_none(), "successful connect must carry no error");
        assert!(
            r.latency_ms >= 0.0,
            "latency must be a non-negative duration"
        );

        accept.abort();
    }

    // ── RUST_AGENT2-BUG-002: ICMP pins validated IP literal after `--` ───────

    #[test]
    fn select_icmp_target_addr_prefers_ipv4_and_handles_ipv6_and_empty() {
        assert_eq!(select_icmp_target_addr(&[]), None);

        let v6: SocketAddr = "[2606:4700:4700::1111]:0".parse().unwrap();
        let v4: SocketAddr = "1.1.1.1:0".parse().unwrap();
        assert_eq!(
            select_icmp_target_addr(&[v6, v4]),
            Some("1.1.1.1".parse().unwrap())
        );
        assert_eq!(
            select_icmp_target_addr(&[v6]),
            Some("2606:4700:4700::1111".parse().unwrap())
        );
    }

    #[test]
    fn build_ping_args_passes_end_of_options_and_numeric_ip() {
        let v4: IpAddr = "8.8.8.8".parse().unwrap();
        let (prog, args) = build_ping_args(v4, 4);
        assert_eq!(prog, "ping");
        assert!(args.contains(&"-n".to_string()));
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "8.8.8.8");

        let v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();
        let (_prog6, args6) = build_ping_args(v6, 1);
        assert_eq!(args6[args6.len() - 2], "--");
        assert_eq!(args6[args6.len() - 1], "2606:4700:4700::1111");
    }

    #[tokio::test]
    async fn probe_icmp_blocks_multicast_and_option_like_host() {
        let r = probe_icmp("224.0.0.1", Duration::from_millis(500)).await;
        assert!(!r.success);
        assert!(r.error.unwrap_or_default().contains("SSRF guard"));

        let r_flag = probe_icmp("-f", Duration::from_millis(500)).await;
        assert!(!r_flag.success);

        let batch = probe_icmp_batch("ff02::1", 3, Duration::from_millis(500)).await;
        assert_eq!(batch.packet_received, 0);
        assert!((batch.packet_loss - 1.0).abs() < f64::EPSILON);
    }
}
