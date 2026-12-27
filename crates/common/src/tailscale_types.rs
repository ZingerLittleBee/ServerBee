use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SAS_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn derive_tailscale_sas(tailscale_ip: &str, proposed_run_token: &str) -> String {
    let ip = tailscale_ip
        .trim()
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(b"serverbee-tailscale-sas-v1:");
    hasher.update(ip.as_bytes());
    hasher.update(b":");
    hasher.update(proposed_run_token.as_bytes());
    let digest = hasher.finalize();

    let bits = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let mut chars = [0u8; 6];
    for (i, slot) in chars.iter_mut().enumerate() {
        let shift = 27 - (i * 5);
        let idx = ((bits >> shift) & 0x1f) as usize;
        *slot = SAS_ALPHABET[idx];
    }
    format!(
        "{}{}{}-{}{}{}",
        chars[0] as char,
        chars[1] as char,
        chars[2] as char,
        chars[3] as char,
        chars[4] as char,
        chars[5] as char,
    )
}

/// Returns `true` if `v4` falls within RFC 6598 Shared Address Space
/// (`100.64.0.0/10`), used by Tailscale (and Headscale) for Tailnet IPv4s.
pub fn is_cgnat_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

/// Returns `true` if `v6` falls within Tailscale's ULA prefix
/// (`fd7a:115c:a1e0::/48`).
pub fn is_tailscale_ipv6(v6: Ipv6Addr) -> bool {
    let seg = v6.segments();
    seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct TailscaleNodeSummary {
    pub backend_state: String,
    pub tailscale_ips: Vec<String>,
    pub dns_name: Option<String>,
    pub tailnet_name: Option<String>,
    pub version: Option<String>,
    pub hostname: Option<String>,
    pub online: bool,
    pub exit_node: bool,
    pub exit_node_option: bool,
    pub key_expiry: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct TailscalePeerInfo {
    pub id: String,
    pub host_name: String,
    pub dns_name: Option<String>,
    pub os: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub active: bool,
    /// One of `"direct"`, `"derp"`, `"peer_relay"`, or `"idle"`.
    pub connection_mode: String,
    pub cur_addr: Option<String>,
    pub relay: Option<String>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub last_handshake: Option<String>,
    pub last_seen: Option<String>,
    pub exit_node: bool,
    pub exit_node_option: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct TailscaleStatusReport {
    pub summary: TailscaleNodeSummary,
    pub advertised_routes: Vec<String>,
    pub tags: Vec<String>,
    pub derp_region: Option<String>,
    pub peers: Vec<TailscalePeerInfo>,
    pub health_warnings: Vec<String>,
    pub collected_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgnat_ipv4_boundaries() {
        assert!(!is_cgnat_ipv4("100.63.255.255".parse().unwrap()));
        assert!(is_cgnat_ipv4("100.64.0.0".parse().unwrap()));
        assert!(is_cgnat_ipv4("100.100.100.100".parse().unwrap()));
        assert!(is_cgnat_ipv4("100.127.255.255".parse().unwrap()));
        assert!(!is_cgnat_ipv4("100.128.0.0".parse().unwrap()));
        assert!(!is_cgnat_ipv4("192.168.1.1".parse().unwrap()));
        assert!(!is_cgnat_ipv4("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn tailscale_ipv6_boundaries() {
        assert!(is_tailscale_ipv6("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(is_tailscale_ipv6(
            "fd7a:115c:a1e0:ab12:4843:cd96:626b:6464".parse().unwrap()
        ));
        assert!(!is_tailscale_ipv6("fd7a:115c:a1e1::1".parse().unwrap()));
        assert!(!is_tailscale_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_tailscale_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_tailscale_ipv6("2001:4860:4860::8888".parse().unwrap()));
    }

}
