#[cfg(target_os = "linux")]
pub fn count() -> i32 {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut total: i32 = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit) {
            total = total.saturating_add(1);
        }
    }
    total
}

#[cfg(not(target_os = "linux"))]
pub fn count() -> i32 {
    use sysinfo::{ProcessRefreshKind, RefreshKind, System};
    let sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.processes().len() as i32
}

/// Count total TCP and UDP sockets in one pass.
///
/// On Linux this reads `/proc/net/sockstat` and `/proc/net/sockstat6` once each
/// (O(1) kernel per-CPU counters) instead of scanning `/proc/net/{tcp,tcp6,udp,udp6}`
/// (which walk the full socket hash tables under `spin_lock_bh`).
///
/// Semantics: `/proc/net/tcp` + `/proc/net/tcp6` list every listening, active,
/// and TIME_WAIT TCP socket, which matches `TCP: inuse + tw` from
/// `/proc/net/sockstat` plus `TCP6: inuse` from `/proc/net/sockstat6` (Linux's
/// `tw` counter already aggregates both IPv4 and IPv6 TIME_WAIT sockets).
/// UDP matches `UDP: inuse` + `UDP6: inuse`. Falls back to line-counting the
/// legacy proc tables if `sockstat` is unavailable or unparseable.
#[cfg(target_os = "linux")]
pub fn socket_counts_with_buf(buf: &mut [u8]) -> (i32, i32) {
    linux_socket_counts_from_paths(
        "/proc/net/sockstat",
        "/proc/net/sockstat6",
        "/proc/net/tcp",
        "/proc/net/tcp6",
        "/proc/net/udp",
        "/proc/net/udp6",
        buf,
    )
}

#[cfg(not(target_os = "linux"))]
pub fn tcp_connections_with_buf(buf: &mut [u8]) -> i32 {
    #[cfg(target_os = "windows")]
    {
        let _ = buf;
        count_connections_netstat("TCP")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = buf;
        0
    }
}

#[cfg(not(target_os = "linux"))]
pub fn udp_connections_with_buf(buf: &mut [u8]) -> i32 {
    #[cfg(target_os = "windows")]
    {
        let _ = buf;
        count_connections_netstat("UDP")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = buf;
        0
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default, PartialEq, Eq)]
struct SockstatCounts {
    tcp: Option<i32>,
    udp: Option<i32>,
}

#[cfg(target_os = "linux")]
fn read_proc_into_buf(path: &str, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut total = 0;
    loop {
        if total == buf.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "proc file exceeds scratch buffer",
            ));
        }
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

#[cfg(target_os = "linux")]
fn parse_sockstat_v4(content: &str) -> SockstatCounts {
    let mut out = SockstatCounts::default();
    for line in content.lines() {
        let mut tokens = line.split_whitespace();
        match tokens.next() {
            Some("TCP:") => {
                let mut inuse: Option<i32> = None;
                let mut tw: Option<i32> = None;
                while let Some(key) = tokens.next() {
                    if let Some(val) = tokens.next() {
                        match key {
                            "inuse" => inuse = val.parse::<i32>().ok(),
                            "tw" => tw = val.parse::<i32>().ok(),
                            _ => {}
                        }
                    }
                }
                if let Some(inuse) = inuse {
                    out.tcp = Some(inuse.saturating_add(tw.unwrap_or(0)));
                }
            }
            Some("UDP:") => {
                while let Some(key) = tokens.next() {
                    if let Some(val) = tokens.next()
                        && key == "inuse"
                    {
                        out.udp = val.parse::<i32>().ok();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn parse_sockstat_v6(content: &str) -> SockstatCounts {
    let mut out = SockstatCounts::default();
    for line in content.lines() {
        let mut tokens = line.split_whitespace();
        match tokens.next() {
            Some("TCP6:") => {
                while let Some(key) = tokens.next() {
                    if let Some(val) = tokens.next()
                        && key == "inuse"
                    {
                        out.tcp = val.parse::<i32>().ok();
                        break;
                    }
                }
            }
            Some("UDP6:") => {
                while let Some(key) = tokens.next() {
                    if let Some(val) = tokens.next()
                        && key == "inuse"
                    {
                        out.udp = val.parse::<i32>().ok();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn linux_socket_counts_from_paths(
    sockstat_v4_path: &str,
    sockstat_v6_path: &str,
    tcp_fallback: &str,
    tcp6_fallback: &str,
    udp_fallback: &str,
    udp6_fallback: &str,
    buf: &mut [u8],
) -> (i32, i32) {
    let v4 = match read_proc_into_buf(sockstat_v4_path, buf) {
        Ok(n) => std::str::from_utf8(&buf[..n])
            .map(parse_sockstat_v4)
            .unwrap_or_default(),
        Err(_) => SockstatCounts::default(),
    };

    let v6 = match read_proc_into_buf(sockstat_v6_path, buf) {
        Ok(n) => std::str::from_utf8(&buf[..n])
            .map(parse_sockstat_v6)
            .unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SockstatCounts {
            tcp: Some(0),
            udp: Some(0),
        },
        Err(_) => SockstatCounts::default(),
    };

    let tcp4 = v4
        .tcp
        .unwrap_or_else(|| count_lines_with_buf(tcp_fallback, buf).unwrap_or(0));
    let tcp6 = v6
        .tcp
        .unwrap_or_else(|| count_lines_with_buf(tcp6_fallback, buf).unwrap_or(0));
    let udp4 = v4
        .udp
        .unwrap_or_else(|| count_lines_with_buf(udp_fallback, buf).unwrap_or(0));
    let udp6 = v6
        .udp
        .unwrap_or_else(|| count_lines_with_buf(udp6_fallback, buf).unwrap_or(0));

    (tcp4.saturating_add(tcp6), udp4.saturating_add(udp6))
}

#[cfg(target_os = "linux")]
fn count_lines_with_buf(path: &str, buf: &mut [u8]) -> std::io::Result<i32> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut lines: usize = 0;
    let mut last_byte: Option<u8> = None;

    loop {
        let n = file.read(buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        lines += chunk.iter().filter(|&&b| b == b'\n').count();
        last_byte = Some(chunk[n - 1]);
    }

    if let Some(last) = last_byte
        && last != b'\n'
    {
        lines += 1;
    }

    Ok(lines.saturating_sub(1) as i32)
}

/// On Windows, run `netstat -an -p <protocol>` and count established/active lines.
#[cfg(target_os = "windows")]
fn count_connections_netstat(protocol: &str) -> i32 {
    let output = match std::process::Command::new("netstat")
        .args(["-an", "-p", protocol])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            tracing::debug!("Failed to run netstat for {protocol}: {e}");
            return 0;
        }
    };

    if !output.status.success() {
        return 0;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Count lines that start with whitespace followed by the protocol name,
    // which indicates actual connection entries (skip header lines).
    stdout
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with(protocol)
        })
        .count() as i32
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn parse_sockstat_v4_counts_inuse_plus_tw_for_tcp_and_inuse_for_udp() {
        let sample = "\
sockets: used 412
TCP: inuse 27 orphan 1 tw 15 alloc 31 mem 4
UDP: inuse 8 mem 12
UDPLITE: inuse 0
RAW: inuse 0
FRAG: inuse 0 memory 0
";
        let counts = parse_sockstat_v4(sample);
        assert_eq!(counts.tcp, Some(42));
        assert_eq!(counts.udp, Some(8));
    }

    #[test]
    fn parse_sockstat_v4_handles_missing_tw_and_malformed_lines() {
        assert_eq!(
            parse_sockstat_v4("TCP: inuse 5\nUDP: garbage\n"),
            SockstatCounts {
                tcp: Some(5),
                udp: None,
            }
        );
        assert_eq!(
            parse_sockstat_v4("corrupted content"),
            SockstatCounts::default()
        );
    }

    #[test]
    fn parse_sockstat_v6_parses_tcp6_and_udp6_inuse() {
        let sample = "\
TCP6: inuse 11
UDP6: inuse 4
UDPLITE6: inuse 0
RAW6: inuse 0
FRAG6: inuse 0 memory 0
";
        let counts = parse_sockstat_v6(sample);
        assert_eq!(counts.tcp, Some(11));
        assert_eq!(counts.udp, Some(4));
    }

    #[test]
    fn linux_socket_counts_uses_sockstat_and_falls_back_when_missing_or_unparseable() {
        let dir = tempfile::tempdir().unwrap();
        let sockstat = dir.path().join("sockstat");
        let sockstat6 = dir.path().join("sockstat6");
        let tcp = dir.path().join("tcp");
        let tcp6 = dir.path().join("tcp6");
        let udp = dir.path().join("udp");
        let udp6 = dir.path().join("udp6");

        std::fs::write(
            &sockstat,
            "sockets: used 50\nTCP: inuse 10 orphan 0 tw 3 alloc 12 mem 1\nUDP: inuse 4 mem 2\n",
        )
        .unwrap();
        std::fs::write(&sockstat6, "TCP6: inuse 2\nUDP6: inuse 1\n").unwrap();
        // Put different numbers in fallback files to prove sockstat is preferred.
        std::fs::write(&tcp, "header\nline1\n").unwrap();
        std::fs::write(&tcp6, "header\n").unwrap();
        std::fs::write(&udp, "header\nline1\nline2\n").unwrap();
        std::fs::write(&udp6, "header\nline1\n").unwrap();

        let mut buf = vec![0u8; 8192];
        let (tcp_n, udp_n) = linux_socket_counts_from_paths(
            sockstat.to_str().unwrap(),
            sockstat6.to_str().unwrap(),
            tcp.to_str().unwrap(),
            tcp6.to_str().unwrap(),
            udp.to_str().unwrap(),
            udp6.to_str().unwrap(),
            &mut buf,
        );
        assert_eq!(tcp_n, 15); // 10 + 3 + 2
        assert_eq!(udp_n, 5); // 4 + 1

        // When sockstat6 is missing (IPv6 disabled), v6 contributes 0 without falling back.
        std::fs::remove_file(&sockstat6).unwrap();
        let (tcp_n, udp_n) = linux_socket_counts_from_paths(
            sockstat.to_str().unwrap(),
            sockstat6.to_str().unwrap(),
            tcp.to_str().unwrap(),
            tcp6.to_str().unwrap(),
            udp.to_str().unwrap(),
            udp6.to_str().unwrap(),
            &mut buf,
        );
        assert_eq!(tcp_n, 13);
        assert_eq!(udp_n, 4);

        // When sockstat is unparseable, fall back cleanly to line counting.
        std::fs::write(&sockstat, "unparseable\n").unwrap();
        std::fs::write(&sockstat6, "also unparseable\n").unwrap();
        let (tcp_n, udp_n) = linux_socket_counts_from_paths(
            sockstat.to_str().unwrap(),
            sockstat6.to_str().unwrap(),
            tcp.to_str().unwrap(),
            tcp6.to_str().unwrap(),
            udp.to_str().unwrap(),
            udp6.to_str().unwrap(),
            &mut buf,
        );
        assert_eq!(tcp_n, 1);
        assert_eq!(udp_n, 3);
    }

    #[test]
    fn live_sockstat_matches_proc_net_tables_including_time_wait() {
        use std::net::{TcpListener, TcpStream};

        let mut buf = vec![0u8; 8192];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // Create both established and TIME_WAIT sockets.
        let mut live = Vec::new();
        for _ in 0..8 {
            let c = TcpStream::connect(addr).unwrap();
            let (s, _) = listener.accept().unwrap();
            live.push((c, s));
        }
        for _ in 0..8 {
            let c = TcpStream::connect(addr).unwrap();
            let (s, _) = listener.accept().unwrap();
            drop(c); // active close -> TIME_WAIT
            drop(s);
        }

        let (sockstat_tcp, sockstat_udp) = socket_counts_with_buf(&mut buf);
        let legacy_tcp = count_lines_with_buf("/proc/net/tcp", &mut buf).unwrap_or(0)
            + count_lines_with_buf("/proc/net/tcp6", &mut buf).unwrap_or(0);
        let legacy_udp = count_lines_with_buf("/proc/net/udp", &mut buf).unwrap_or(0)
            + count_lines_with_buf("/proc/net/udp6", &mut buf).unwrap_or(0);

        // Allow small slack for concurrent background host sockets during test runs.
        assert!(
            (sockstat_tcp - legacy_tcp).abs() <= 4,
            "sockstat_tcp={sockstat_tcp} vs legacy_tcp={legacy_tcp}"
        );
        assert!(
            (sockstat_udp - legacy_udp).abs() <= 4,
            "sockstat_udp={sockstat_udp} vs legacy_udp={legacy_udp}"
        );
        drop(live);
    }
}
