//! Streams `conntrack -E -e NEW` and forwards `(source_ip, dst_port)` to
//! the scan detector. CLI-based (no netlink) to keep the surface small.

use std::collections::HashSet;
use std::io;
use std::net::IpAddr;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use tokio::process::{Child, Command};

#[cfg(target_os = "linux")]
const LOCAL_IP_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConntrackEvent {
    pub source_ip: String,
    pub dst_port: u16,
}

#[cfg(target_os = "linux")]
struct LocalIpCache {
    ips: HashSet<IpAddr>,
    last_refresh: Instant,
}

#[cfg(target_os = "linux")]
impl LocalIpCache {
    fn new() -> Self {
        Self {
            ips: collect_local_ips(),
            last_refresh: Instant::now(),
        }
    }

    fn current(&mut self) -> &HashSet<IpAddr> {
        if self.last_refresh.elapsed() >= LOCAL_IP_REFRESH_INTERVAL {
            self.ips = collect_local_ips();
            self.last_refresh = Instant::now();
        }
        &self.ips
    }
}

#[cfg(target_os = "linux")]
fn collect_local_ips() -> HashSet<IpAddr> {
    let networks = sysinfo::Networks::new_with_refreshed_list();
    let mut ips = HashSet::new();
    for data in networks.values() {
        for ip_net in data.ip_networks() {
            ips.insert(canonical_ip(ip_net.addr));
        }
    }
    ips
}

/// Open the conntrack event stream. Returns `Err` immediately if the
/// subprocess cannot be started — the manager interprets this as
/// "disable scan detection".
#[cfg(target_os = "linux")]
pub async fn start_conntrack_stream(out_tx: mpsc::Sender<ConntrackEvent>) -> io::Result<()> {
    let mut local_ips = LocalIpCache::new();
    // First attempt: must succeed to enable the watcher.
    let mut child = spawn_conntrack()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("conntrack stdout missing"))?;
    let _ = drain_conntrack_events_with_parser(BufReader::new(stdout), out_tx.clone(), |line| {
        parse_conntrack_line_with_local_ips(line, local_ips.current())
    })
    .await;
    let _ = child.kill().await;

    // Reconnect loop with backoff. Errors are logged but do not propagate.
    let mut backoff = Duration::from_secs(1);
    loop {
        tokio::time::sleep(backoff).await;
        match spawn_conntrack() {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let _ = drain_conntrack_events_with_parser(
                        BufReader::new(stdout),
                        out_tx.clone(),
                        |line| parse_conntrack_line_with_local_ips(line, local_ips.current()),
                    )
                    .await;
                }
                let _ = child.kill().await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "conntrack respawn failed");
            }
        }
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

#[cfg(not(target_os = "linux"))]
pub async fn start_conntrack_stream(_out_tx: mpsc::Sender<ConntrackEvent>) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "conntrack stream is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn spawn_conntrack() -> io::Result<Child> {
    Command::new("conntrack")
        .args(["-E", "-e", "NEW", "-o", "extended"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

fn contains_ip(set: &HashSet<IpAddr>, ip: IpAddr) -> bool {
    let canon = canonical_ip(ip);
    if set.contains(&canon) {
        return true;
    }
    match canon {
        IpAddr::V4(v4) => set.contains(&IpAddr::V6(v4.to_ipv6_mapped())),
        IpAddr::V6(_) => false,
    }
}

/// Parse a line of conntrack output and produce a `ConntrackEvent` for
/// TCP SYN_SENT new flows. Returns `None` for non-TCP, non-SYN_SENT,
/// loopback, unspecified, self-to-self, or malformed events.
///
/// Example input line (extended TCP output):
///   `[NEW] ipv4     2 tcp      6 120 SYN_SENT src=1.2.3.4 dst=10.0.0.1 sport=54321 dport=22 ...`
#[cfg(test)]
pub fn parse_conntrack_line(line: &str) -> Option<ConntrackEvent> {
    parse_conntrack_line_with_local_ips(line, &HashSet::new())
}

/// Like [`parse_conntrack_line`], additionally filtering against the host's
/// local interface IPs: when `local_ips` is non-empty, outbound flows whose
/// `src` is a local IP and forwarded flows whose `dst` is not a local IP are
/// ignored so only inbound connection attempts targeting this host reach the
/// scan detector.
pub fn parse_conntrack_line_with_local_ips(
    line: &str,
    local_ips: &HashSet<IpAddr>,
) -> Option<ConntrackEvent> {
    let mut is_new = false;
    let mut is_tcp = false;
    let mut is_syn_sent = false;
    let mut src: Option<IpAddr> = None;
    let mut dst: Option<IpAddr> = None;
    let mut dport: Option<u16> = None;

    for token in line.split_whitespace() {
        if token == "[UNREPLIED]" {
            break;
        }
        if token == "[NEW]" {
            is_new = true;
        } else if token == "tcp" && src.is_none() {
            is_tcp = true;
        } else if token == "SYN_SENT" && src.is_none() {
            is_syn_sent = true;
        } else if let Some(val) = token.strip_prefix("src=") {
            if src.is_some() {
                break;
            }
            src = Some(canonical_ip(val.parse::<IpAddr>().ok()?));
        } else if let Some(val) = token.strip_prefix("dst=") {
            if dst.is_some() {
                break;
            }
            dst = Some(canonical_ip(val.parse::<IpAddr>().ok()?));
        } else if let Some(val) = token.strip_prefix("dport=") {
            if dport.is_some() {
                break;
            }
            dport = Some(val.parse::<u16>().ok()?);
        }
    }

    if !(is_new && is_tcp && is_syn_sent) {
        return None;
    }

    let src_ip = src?;
    let dst_ip = dst?;
    let port = dport?;

    if src_ip.is_loopback() || src_ip.is_unspecified() {
        return None;
    }
    if dst_ip.is_loopback() || dst_ip.is_unspecified() {
        return None;
    }
    if src_ip == dst_ip {
        return None;
    }

    if !local_ips.is_empty() && (contains_ip(local_ips, src_ip) || !contains_ip(local_ips, dst_ip))
    {
        return None;
    }

    Some(ConntrackEvent {
        source_ip: src_ip.to_string(),
        dst_port: port,
    })
}

/// Drain lines from an arbitrary reader. Exposed for tests so we can feed
/// canned conntrack output without invoking the subprocess.
#[cfg(test)]
pub async fn drain_conntrack_events<R: AsyncRead + Unpin>(
    reader: BufReader<R>,
    out_tx: mpsc::Sender<ConntrackEvent>,
) -> io::Result<()> {
    drain_conntrack_events_with_parser(reader, out_tx, parse_conntrack_line).await
}

/// Drain lines from an arbitrary reader while filtering against `local_ips`.
#[cfg(test)]
pub async fn drain_conntrack_events_with_local_ips<R: AsyncRead + Unpin>(
    reader: BufReader<R>,
    out_tx: mpsc::Sender<ConntrackEvent>,
    local_ips: &HashSet<IpAddr>,
) -> io::Result<()> {
    drain_conntrack_events_with_parser(reader, out_tx, |line| {
        parse_conntrack_line_with_local_ips(line, local_ips)
    })
    .await
}

async fn drain_conntrack_events_with_parser<R, F>(
    reader: BufReader<R>,
    out_tx: mpsc::Sender<ConntrackEvent>,
    mut parse: F,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    F: FnMut(&str) -> Option<ConntrackEvent>,
{
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(ev) = parse(&line)
            && out_tx.send(ev).await.is_err()
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_non_tcp() {
        let line = "[NEW] udp      17 30 src=1.2.3.4 dst=10.0.0.1 sport=53 dport=53";
        assert!(parse_conntrack_line(line).is_none());
    }

    #[tokio::test]
    async fn drain_forwards_only_matching_events() {
        let input = concat!(
            "[NEW] tcp      6 120 SYN_SENT src=1.2.3.4 dst=10.0.0.1 sport=54321 dport=22\n",
            "[UPDATE] tcp   6 432000 ESTABLISHED src=1.2.3.4 dst=10.0.0.1\n",
            "[NEW] udp      17 30 src=1.2.3.4 dst=10.0.0.1 sport=53 dport=53\n",
            "[NEW] tcp      6 120 SYN_SENT src=5.6.7.8 dst=10.0.0.1 sport=11111 dport=80\n",
        );
        let (tx, mut rx) = mpsc::channel(8);
        drain_conntrack_events(BufReader::new(input.as_bytes()), tx)
            .await
            .unwrap();
        let a = rx.recv().await.unwrap();
        assert_eq!(a.source_ip, "1.2.3.4");
        assert_eq!(a.dst_port, 22);
        let b = rx.recv().await.unwrap();
        assert_eq!(b.source_ip, "5.6.7.8");
        assert_eq!(b.dst_port, 80);
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn parses_extended_ipv4_and_ipv6_syn_sent_lines() {
        let v4 = "    [NEW] ipv4     2 tcp      6 120 SYN_SENT src=198.51.100.7 dst=10.0.0.1 sport=54321 dport=443 [UNREPLIED] src=10.0.0.1 dst=198.51.100.7 sport=443 dport=54321";
        let ev4 = parse_conntrack_line(v4).unwrap();
        assert_eq!(ev4.source_ip, "198.51.100.7");
        assert_eq!(ev4.dst_port, 443);

        let v6 = "    [NEW] ipv6     10 tcp      6 120 SYN_SENT src=2001:0db8:0000:0000:0000:0000:0000:0099 dst=2001:0db8:0000:0000:0000:0000:0000:0001 sport=54321 dport=22 [UNREPLIED] src=2001:db8::1 dst=2001:db8::99 sport=22 dport=54321";
        let ev6 = parse_conntrack_line(v6).unwrap();
        assert_eq!(ev6.source_ip, "2001:db8::99");
        assert_eq!(ev6.dst_port, 22);
    }

    #[test]
    fn ignores_non_syn_sent_new_tcp_events() {
        let established = "[NEW] ipv4     2 tcp      6 432000 ESTABLISHED src=1.2.3.4 dst=10.0.0.1 sport=54321 dport=22";
        assert!(parse_conntrack_line(established).is_none());

        let syn_recv =
            "[NEW] ipv4     2 tcp      6 60 SYN_RECV src=1.2.3.4 dst=10.0.0.1 sport=54321 dport=22";
        assert!(parse_conntrack_line(syn_recv).is_none());
    }

    #[test]
    fn ignores_loopback_unspecified_and_self_connections() {
        let cases = [
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=127.0.0.1 dst=127.0.0.1 sport=40000 dport=8080",
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=127.0.1.1 dst=10.0.0.1 sport=40000 dport=8080",
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=1.2.3.4 dst=127.0.0.1 sport=40000 dport=8080",
            "[NEW] ipv6 10 tcp 6 120 SYN_SENT src=::1 dst=::1 sport=40000 dport=8080",
            "[NEW] ipv6 10 tcp 6 120 SYN_SENT src=0000:0000:0000:0000:0000:0000:0000:0001 dst=2001:db8::1 sport=40000 dport=8080",
            "[NEW] ipv6 10 tcp 6 120 SYN_SENT src=::ffff:127.0.0.1 dst=10.0.0.1 sport=40000 dport=8080",
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=0.0.0.0 dst=10.0.0.1 sport=40000 dport=8080",
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=10.0.0.1 dst=10.0.0.1 sport=40000 dport=8080",
        ];
        for line in cases {
            assert!(
                parse_conntrack_line(line).is_none(),
                "expected line to be ignored: {line}"
            );
        }
    }

    #[test]
    fn filters_outbound_and_forwarded_flows_using_local_ips() {
        let local_ips: HashSet<IpAddr> =
            ["10.0.0.1".parse().unwrap(), "2001:db8::1".parse().unwrap()]
                .into_iter()
                .collect();

        // Outbound IPv4 connection from host itself must be ignored.
        let outbound_v4 = "    [NEW] ipv4 2 tcp 6 120 SYN_SENT src=10.0.0.1 dst=93.184.216.34 sport=41234 dport=443 [UNREPLIED] src=93.184.216.34 dst=10.0.0.1 sport=443 dport=41234";
        assert!(parse_conntrack_line_with_local_ips(outbound_v4, &local_ips).is_none());

        // Outbound IPv6 connection from host itself (expanded form) must be ignored.
        let outbound_v6 = "    [NEW] ipv6 10 tcp 6 120 SYN_SENT src=2001:0db8:0000:0000:0000:0000:0000:0001 dst=2606:4700:4700::1111 sport=41234 dport=443";
        assert!(parse_conntrack_line_with_local_ips(outbound_v6, &local_ips).is_none());

        // Forwarded / container outbound flow whose dst is not a local host IP must be ignored.
        let container_outbound = "    [NEW] ipv4 2 tcp 6 120 SYN_SENT src=172.17.0.2 dst=93.184.216.34 sport=41234 dport=443 [UNREPLIED] src=93.184.216.34 dst=10.0.0.1 sport=443 dport=41234";
        assert!(parse_conntrack_line_with_local_ips(container_outbound, &local_ips).is_none());

        // Inbound IPv4 scan targeting host local IP is forwarded.
        let inbound_v4 = "    [NEW] ipv4 2 tcp 6 120 SYN_SENT src=198.51.100.7 dst=10.0.0.1 sport=51234 dport=22 [UNREPLIED] src=10.0.0.1 dst=198.51.100.7 sport=22 dport=51234";
        assert_eq!(
            parse_conntrack_line_with_local_ips(inbound_v4, &local_ips),
            Some(ConntrackEvent {
                source_ip: "198.51.100.7".into(),
                dst_port: 22,
            })
        );

        // Inbound IPv6 scan targeting host local IP is forwarded.
        let inbound_v6 = "    [NEW] ipv6 10 tcp 6 120 SYN_SENT src=2001:db8::99 dst=2001:db8::1 sport=51234 dport=80";
        assert_eq!(
            parse_conntrack_line_with_local_ips(inbound_v6, &local_ips),
            Some(ConntrackEvent {
                source_ip: "2001:db8::99".into(),
                dst_port: 80,
            })
        );
    }

    #[tokio::test]
    async fn drain_with_local_ips_suppresses_outbound_and_loopback_burst() {
        let local_ips: HashSet<IpAddr> = ["10.0.0.1".parse().unwrap()].into_iter().collect();
        let mut input = String::new();
        // 25 outbound connections from host to distinct ports (would trigger ScanDetector if not filtered).
        for port in 1..=25u16 {
            input.push_str(&format!(
                "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=10.0.0.1 dst=93.184.216.34 sport=40000 dport={port}\n"
            ));
        }
        // Loopback burst.
        for port in 8000..8005u16 {
            input.push_str(&format!(
                "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=127.0.0.1 dst=127.0.0.1 sport=40000 dport={port}\n"
            ));
        }
        // Non-SYN_SENT new flow.
        input.push_str(
            "[NEW] ipv4 2 tcp 6 432000 ESTABLISHED src=198.51.100.9 dst=10.0.0.1 sport=50000 dport=22\n",
        );
        // Two genuine inbound SYN_SENT events.
        input.push_str(
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=198.51.100.7 dst=10.0.0.1 sport=50001 dport=22\n",
        );
        input.push_str(
            "[NEW] ipv4 2 tcp 6 120 SYN_SENT src=198.51.100.7 dst=10.0.0.1 sport=50002 dport=80\n",
        );

        let (tx, mut rx) = mpsc::channel(32);
        drain_conntrack_events_with_local_ips(BufReader::new(input.as_bytes()), tx, &local_ips)
            .await
            .unwrap();

        let first = rx.recv().await.unwrap();
        assert_eq!(first.source_ip, "198.51.100.7");
        assert_eq!(first.dst_port, 22);
        let second = rx.recv().await.unwrap();
        assert_eq!(second.source_ip, "198.51.100.7");
        assert_eq!(second.dst_port, 80);
        assert!(rx.recv().await.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn collect_local_ips_returns_host_addresses() {
        let ips = collect_local_ips();
        assert!(
            !ips.is_empty(),
            "expected at least one interface IP on Linux"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn start_conntrack_stream_errors_on_non_linux() {
        let (tx, _rx) = mpsc::channel(1);
        let err = start_conntrack_stream(tx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

}
