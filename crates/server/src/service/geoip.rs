use std::io::Read;
use std::net::IpAddr;
use std::path::Path;

use chrono::Datelike;
use maxminddb::Reader;
use serde::Deserialize;

/// GeoIP lookup result
pub struct GeoLookup {
    pub country_code: Option<String>,
    pub region: Option<String>,
}

/// Thread-safe GeoIP reader backed by MaxMind MMDB.
pub struct GeoIpService {
    reader: Reader<Vec<u8>>,
    /// Which file this was loaded from (for status endpoint).
    pub source_path: String,
}

#[derive(Deserialize)]
struct GeoCity {
    country: Option<GeoCountry>,
    subdivisions: Option<Vec<GeoSubdivision>>,
    city: Option<GeoCityNames>,
}

#[derive(Deserialize)]
struct GeoCountry {
    iso_code: Option<String>,
}

#[derive(Deserialize)]
struct GeoSubdivision {
    names: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct GeoCityNames {
    names: Option<std::collections::BTreeMap<String, String>>,
}

/// Default filename for the downloaded DB-IP Lite Country database.
pub const DBIP_FILENAME: &str = "dbip-country-lite.mmdb";

impl GeoIpService {
    /// Load from a file path. Returns None if file doesn't exist or is invalid.
    pub fn load(mmdb_path: &str) -> Option<Self> {
        if mmdb_path.is_empty() || !Path::new(mmdb_path).exists() {
            return None;
        }

        match Reader::open_readfile(mmdb_path) {
            Ok(reader) => {
                tracing::info!("GeoIP MMDB loaded from {mmdb_path}");
                Some(Self {
                    reader,
                    source_path: mmdb_path.to_string(),
                })
            }
            Err(e) => {
                tracing::error!("Failed to load GeoIP MMDB from {mmdb_path}: {e}");
                None
            }
        }
    }

    /// Load from in-memory bytes (used after download + decompress).
    pub fn load_from_bytes(bytes: Vec<u8>, source_path: String) -> Result<Self, String> {
        Reader::from_source(bytes)
            .map(|reader| Self {
                reader,
                source_path,
            })
            .map_err(|e| format!("Invalid MMDB data: {e}"))
    }

    /// Lookup an IP address and return country/region info.
    pub fn lookup(&self, ip: IpAddr) -> GeoLookup {
        if ip.is_loopback() || is_private(&ip) {
            return GeoLookup {
                country_code: None,
                region: None,
            };
        }

        match self.reader.lookup(ip) {
            Ok(result) => match result.decode::<GeoCity>() {
                Ok(Some(city)) => {
                    let country_code = city.country.and_then(|c| c.iso_code);
                    let region = city
                        .city
                        .and_then(|c| c.names)
                        .and_then(|n| n.get("en").cloned())
                        .or_else(|| {
                            city.subdivisions
                                .and_then(|subs| subs.into_iter().next())
                                .and_then(|s| s.names)
                                .and_then(|n| n.get("en").cloned())
                        });
                    GeoLookup {
                        country_code,
                        region,
                    }
                }
                Ok(None) => GeoLookup {
                    country_code: None,
                    region: None,
                },
                Err(e) => {
                    tracing::debug!("GeoIP decode failed for {ip}: {e}");
                    GeoLookup {
                        country_code: None,
                        region: None,
                    }
                }
            },
            Err(e) => {
                tracing::debug!("GeoIP lookup failed for {ip}: {e}");
                GeoLookup {
                    country_code: None,
                    region: None,
                }
            }
        }
    }
}

/// Download DB-IP Lite Country MMDB, decompress, save to data_dir, return loaded service.
pub async fn download_dbip(data_dir: &str) -> Result<GeoIpService, String> {
    let now = chrono::Utc::now();
    let url = format!(
        "https://download.db-ip.com/free/dbip-country-lite-{}-{:02}.mmdb.gz",
        now.year(),
        now.month()
    );
    tracing::info!("Downloading GeoIP database from {url}");

    let resp = reqwest::get(&url)
        .await
        .map_err(|e| format!("Failed to download: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Failed to download: server returned {}",
            resp.status()
        ));
    }

    let compressed = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed to read response: {e}"))?;

    let data_dir = data_dir.to_string();
    let (service, final_path) = tokio::task::spawn_blocking(move || {
        let mut decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(&compressed));
        let mut decompressed = Vec::new();
        decoder
            .read_to_end(&mut decompressed)
            .map_err(|e| format!("Failed to decompress: {e}"))?;

        Reader::from_source(decompressed.as_slice())
            .map_err(|e| format!("Invalid MMDB data: {e}"))?;

        let final_path = Path::new(&data_dir).join(DBIP_FILENAME);
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("Failed to create data directory: {e}"))?;
        let tmp_path = Path::new(&data_dir).join(format!("{DBIP_FILENAME}.tmp"));
        std::fs::write(&tmp_path, &decompressed)
            .map_err(|e| format!("Failed to write database: {e}"))?;
        std::fs::rename(&tmp_path, &final_path)
            .map_err(|e| format!("Failed to save database: {e}"))?;

        let service =
            GeoIpService::load_from_bytes(decompressed, final_path.display().to_string())?;
        Ok::<_, String>((service, final_path))
    })
    .await
    .map_err(|e| format!("Decompression task failed: {e}"))??;

    tracing::info!("GeoIP database saved to {}", final_path.display());
    Ok(service)
}

pub(crate) fn is_private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_link_local()
                || serverbee_common::tailscale_types::is_cgnat_ipv4(*v4)
        }
        IpAddr::V6(v6) => {
            // Unique local fc00::/7 (including Tailscale fd7a:115c:a1e0::/48)
            // and link-local fe80::/10 are non-routable and produce no useful
            // GeoIP result.
            let seg = v6.segments();
            (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Choose the first routable (non-loopback, non-private) address from a
/// server's recorded `ipv4`/`ipv6` strings for GeoIP resolution, preferring
/// IPv4. Returns `None` when neither is present, parseable, or public. Mirrors
/// the candidate-selection used on the agent SystemInfo / IP-change paths so
/// the download-time backfill resolves the same address a live report would.
pub(crate) fn pick_public_ip(ipv4: Option<&str>, ipv6: Option<&str>) -> Option<IpAddr> {
    [ipv4, ipv6]
        .into_iter()
        .flatten()
        .filter_map(|s| s.parse::<IpAddr>().ok())
        .find(|ip| !ip.is_loopback() && !is_private(ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_private_ipv4_172_boundaries() {
        // The 172.16.0.0/12 private block runs from 172.16.x to 172.31.x.
        // Addresses just outside the block must be classified as public.
        assert!(!is_private(&"172.15.255.255".parse().unwrap()));
        assert!(!is_private(&"172.32.0.0".parse().unwrap()));
        // And the very edges inside the block are private.
        assert!(is_private(&"172.16.0.0".parse().unwrap()));
        assert!(is_private(&"172.31.255.255".parse().unwrap()));
    }

    #[test]
    fn test_is_private_ipv4_link_local_boundaries() {
        // 169.254.0.0/16 is link-local; 169.253.x and 169.255.x are not.
        assert!(is_private(&"169.254.0.0".parse().unwrap()));
        assert!(is_private(&"169.254.255.255".parse().unwrap()));
        assert!(!is_private(&"169.253.255.255".parse().unwrap()));
        assert!(!is_private(&"169.255.0.0".parse().unwrap()));
    }

    #[test]
    fn test_is_private_ipv6_ula_boundaries() {
        // ULA is fc00::/7, i.e. fc00:: through fdff:: -> the first 7 bits match.
        // fbff:: is just below the range, fe00:: is just above (and is the
        // start of the fe80::/10 link-local check, which fe00:: does not match).
        assert!(!is_private(&"fbff::1".parse().unwrap()));
        assert!(is_private(&"fc00::1".parse().unwrap()));
        assert!(is_private(&"fdff:ffff::1".parse().unwrap()));
        // fe00:: is neither ULA (fc00::/7) nor link-local (fe80::/10).
        assert!(!is_private(&"fe00::1".parse().unwrap()));
    }

    #[test]
    fn test_is_private_ipv6_link_local_boundaries() {
        // Link-local is fe80::/10, i.e. fe80:: through febf::.
        assert!(is_private(&"fe80::1".parse().unwrap()));
        assert!(is_private(&"febf:ffff::1".parse().unwrap()));
        // fec0:: is outside the /10 link-local range -> public.
        assert!(!is_private(&"fec0::1".parse().unwrap()));
    }

    #[test]
    fn test_pick_public_ip_prefers_public_ipv4() {
        let ip = pick_public_ip(Some("203.0.113.5"), Some("2606:4700::1"));
        assert_eq!(ip, Some("203.0.113.5".parse().unwrap()));
    }

    #[test]
    fn test_pick_public_ip_skips_private_ipv4_falls_to_ipv6() {
        // A private LAN v4 must be skipped in favour of a public v6.
        let ip = pick_public_ip(Some("192.168.1.10"), Some("2606:4700::1"));
        assert_eq!(ip, Some("2606:4700::1".parse().unwrap()));
    }

    #[test]
    fn test_pick_public_ip_skips_loopback_and_unparseable() {
        assert_eq!(pick_public_ip(Some("127.0.0.1"), None), None);
        assert_eq!(pick_public_ip(Some("not-an-ip"), None), None);
        assert_eq!(pick_public_ip(None, None), None);
    }

    #[test]
    fn test_is_private_cgnat_tailscale_boundaries() {
        // RFC 6598 CGNAT 100.64.0.0/10 (used by Tailscale/Headscale) is non-public.
        assert!(!is_private(&"100.63.255.255".parse().unwrap()));
        assert!(is_private(&"100.64.0.0".parse().unwrap()));
        assert!(is_private(&"100.100.100.100".parse().unwrap()));
        assert!(is_private(&"100.127.255.255".parse().unwrap()));
        assert!(!is_private(&"100.128.0.0".parse().unwrap()));
        // Tailscale IPv6 ULA fd7a:115c:a1e0::/48 is also non-public.
        assert!(is_private(&"fd7a:115c:a1e0::1".parse().unwrap()));
    }

    #[test]
    fn test_pick_public_ip_skips_tailscale_cgnat() {
        let ip = pick_public_ip(Some("100.100.10.20"), Some("2606:4700::1"));
        assert_eq!(ip, Some("2606:4700::1".parse().unwrap()));
        assert_eq!(
            pick_public_ip(Some("100.100.10.20"), Some("fd7a:115c:a1e0::1")),
            None
        );
    }
}
