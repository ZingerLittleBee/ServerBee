use sysinfo::Networks;

/// Returns `true` for virtual Tailscale TUN interfaces (e.g. `tailscale`,
/// `tailscale0`, `Tailscale`), whose byte counters mirror encrypted WireGuard
/// packets already counted on the underlying physical NIC.
pub fn is_tailscale_interface(name: &str) -> bool {
    name.get(.."tailscale".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tailscale"))
}

pub fn sum_network_bytes<'a, I>(interfaces: I, exclude_tailscale: bool) -> (u64, u64)
where
    I: IntoIterator<Item = (&'a str, u64, u64)>,
{
    let (mut total_in, mut total_out) = (0u64, 0u64);
    for (name, rx, tx) in interfaces {
        if exclude_tailscale && is_tailscale_interface(name) {
            continue;
        }
        total_in = total_in.saturating_add(rx);
        total_out = total_out.saturating_add(tx);
    }
    (total_in, total_out)
}

pub fn total_bytes(networks: &Networks, exclude_tailscale: bool) -> (u64, u64) {
    sum_network_bytes(
        networks.iter().map(|(name, data)| {
            (
                name.as_str(),
                data.total_received(),
                data.total_transmitted(),
            )
        }),
        exclude_tailscale,
    )
}

/// Parse `/proc/net/dev` content and sum `(rx_bytes, tx_bytes)` across all
/// interfaces, optionally skipping virtual Tailscale TUN interfaces.
///
/// Returns `None` if no valid interface rows were found so callers can fall
/// back cleanly to `sysinfo::Networks`.
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_net_dev(content: &str, exclude_tailscale: bool) -> Option<(u64, u64)> {
    let mut total_in: u64 = 0;
    let mut total_out: u64 = 0;
    let mut saw_iface = false;

    for line in content.lines().skip(2) {
        let Some((raw_name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        let mut cols = rest.split_whitespace();
        let Some(rx) = cols.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        // /proc/net/dev columns after ':':
        // 0: rx_bytes, 1..=7: rx_packets..rx_multicast, 8: tx_bytes
        let Some(tx) = cols.nth(7).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        saw_iface = true;
        if exclude_tailscale && is_tailscale_interface(name) {
            continue;
        }
        total_in = total_in.saturating_add(rx);
        total_out = total_out.saturating_add(tx);
    }

    saw_iface.then_some((total_in, total_out))
}

/// Read `/proc/net/dev` in a single buffered read using a reusable scratch
/// buffer, avoiding per-interface sysfs opens and netlink `getifaddrs()` dumps.
#[cfg(target_os = "linux")]
pub fn read_proc_net_dev_with_buf(
    buf: &mut Vec<u8>,
    exclude_tailscale: bool,
) -> std::io::Result<(u64, u64)> {
    read_proc_net_dev_from_path("/proc/net/dev", buf, exclude_tailscale)
}

#[cfg(target_os = "linux")]
fn read_proc_net_dev_from_path(
    path: &str,
    buf: &mut Vec<u8>,
    exclude_tailscale: bool,
) -> std::io::Result<(u64, u64)> {
    use std::io::Read;

    if buf.capacity() < 16_384 {
        buf.reserve(16_384 - buf.len());
    }
    buf.clear();
    let mut file = std::fs::File::open(path)?;
    file.read_to_end(buf)?;
    let content = std::str::from_utf8(buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    parse_proc_net_dev(content, exclude_tailscale).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "no interface entries parsed from /proc/net/dev",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_tailscale_interface_matches_virtual_tun_names() {
        assert!(is_tailscale_interface("tailscale"));
        assert!(is_tailscale_interface("tailscale0"));
        assert!(is_tailscale_interface("tailscale1"));
        assert!(is_tailscale_interface("Tailscale"));
        assert!(is_tailscale_interface("TAILSCALE0"));
        assert!(!is_tailscale_interface("eth0"));
        assert!(!is_tailscale_interface("en0"));
        assert!(!is_tailscale_interface("utun3"));
        assert!(!is_tailscale_interface("wg0"));
        assert!(!is_tailscale_interface("lo"));
    }

    #[test]
    fn test_total_bytes_empty_networks_is_zero() {
        let networks = Networks::new();
        let (rx, tx) = total_bytes(&networks, true);
        assert_eq!(rx, 0);
        assert_eq!(tx, 0);
    }

    #[test]
    fn test_total_bytes_refreshed_list_is_consistent() {
        let networks = Networks::new_with_refreshed_list();
        let (rx_all, tx_all) = total_bytes(&networks, false);
        let (rx_filtered, tx_filtered) = total_bytes(&networks, true);

        let mut sum_in = 0u64;
        let mut sum_out = 0u64;
        for data in networks.values() {
            sum_in += data.total_received();
            sum_out += data.total_transmitted();
        }
        assert_eq!(rx_all, sum_in);
        assert_eq!(tx_all, sum_out);
        assert!(rx_filtered <= rx_all);
        assert!(tx_filtered <= tx_all);
    }

    #[test]
    fn test_parse_proc_net_dev_handles_no_space_after_colon_and_tailscale_exclusion() {
        let sample = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0
  eth0:123456789012345 100 0 0 0 0 0 0 9876543210 50 0 0 0 0 0 0
tailscale0: 5000 5 0 0 0 0 0 0 6000 5 0 0 0 0 0 0
";
        let (rx_all, tx_all) = parse_proc_net_dev(sample, false).unwrap();
        assert_eq!(rx_all, 1000 + 123456789012345 + 5000);
        assert_eq!(tx_all, 1000 + 9876543210 + 6000);

        let (rx_excl, tx_excl) = parse_proc_net_dev(sample, true).unwrap();
        assert_eq!(rx_excl, 1000 + 123456789012345);
        assert_eq!(tx_excl, 1000 + 9876543210);
    }

    #[test]
    fn test_parse_proc_net_dev_returns_none_on_invalid_input() {
        assert_eq!(parse_proc_net_dev("", false), None);
        assert_eq!(parse_proc_net_dev("header1\nheader2\n", false), None);
        assert_eq!(
            parse_proc_net_dev("header1\nheader2\nbadline without colon\n", false),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_live_proc_net_dev_matches_sysinfo_networks() {
        let networks = Networks::new_with_refreshed_list();
        let (sys_rx, sys_tx) = total_bytes(&networks, true);
        let mut buf = Vec::with_capacity(16_384);
        let (proc_rx, proc_tx) = read_proc_net_dev_with_buf(&mut buf, true).unwrap();
        // Both read the same kernel interface byte counters; counters are
        // monotonic so proc read shortly after sysinfo must be >= sysinfo (or
        // close within normal background traffic).
        assert!(
            proc_rx >= sys_rx.saturating_sub(1_048_576),
            "proc_rx={proc_rx} sys_rx={sys_rx}"
        );
        assert!(
            proc_tx >= sys_tx.saturating_sub(1_048_576),
            "proc_tx={proc_tx} sys_tx={sys_tx}"
        );
    }
}
