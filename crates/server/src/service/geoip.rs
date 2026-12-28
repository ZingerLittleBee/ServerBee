use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

const GEOIP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const GEOIP_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_COMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

fn decompress_gzip_bounded(compressed: &[u8], max_bytes: u64) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(compressed));
    let mut decompressed = Vec::new();
    decoder
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut decompressed)
        .map_err(|e| format!("Failed to decompress: {e}"))?;
    if decompressed.len() as u64 > max_bytes {
        return Err(format!(
            "Decompressed GeoIP database exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }
    Ok(decompressed)
}

fn write_dbip_atomic(data_dir: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let final_path = Path::new(data_dir).join(DBIP_FILENAME);
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("Failed to create data directory: {e}"))?;
    let tmp_path =
        Path::new(data_dir).join(format!("{DBIP_FILENAME}.{}.tmp", uuid::Uuid::new_v4()));
    if let Err(e) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to write database: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to save database: {e}"));
    }
    Ok(final_path)
}

async fn download_dbip_from_url(
    data_dir: &str,
    url: &str,
    connect_timeout: Duration,
    timeout: Duration,
    max_compressed_bytes: u64,
    max_decompressed_bytes: u64,
) -> Result<GeoIpService, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to download: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Failed to download: server returned {}",
            resp.status()
        ));
    }

    if let Some(content_length) = resp.content_length()
        && content_length > max_compressed_bytes
    {
        return Err(format!(
            "Compressed GeoIP database exceeds maximum allowed size ({max_compressed_bytes} bytes)"
        ));
    }

    let mut compressed = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read response: {e}"))?
    {
        if compressed.len().saturating_add(chunk.len()) as u64 > max_compressed_bytes {
            return Err(format!(
                "Compressed GeoIP database exceeds maximum allowed size ({max_compressed_bytes} bytes)"
            ));
        }
        compressed.extend_from_slice(&chunk);
    }

    let data_dir = data_dir.to_string();
    let (service, final_path) = tokio::task::spawn_blocking(move || {
        let decompressed = decompress_gzip_bounded(&compressed, max_decompressed_bytes)?;

        Reader::from_source(decompressed.as_slice())
            .map_err(|e| format!("Invalid MMDB data: {e}"))?;

        let final_path = write_dbip_atomic(&data_dir, &decompressed)?;

        let service =
            GeoIpService::load_from_bytes(decompressed, final_path.display().to_string())?;
        Ok::<_, String>((service, final_path))
    })
    .await
    .map_err(|e| format!("Decompression task failed: {e}"))??;

    tracing::info!("GeoIP database saved to {}", final_path.display());
    Ok(service)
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

    download_dbip_from_url(
        data_dir,
        &url,
        GEOIP_CONNECT_TIMEOUT,
        GEOIP_DOWNLOAD_TIMEOUT,
        MAX_COMPRESSED_BYTES,
        MAX_DECOMPRESSED_BYTES,
    )
    .await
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

    // ── RSS2-BUG-011: bounded gzip decompression, unique atomic temp file, HTTP timeout ──

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn test_decompress_gzip_bounded_rejects_oversized_payload() {
        let compressed = gzip_bytes(&vec![b'A'; 4096]);
        let err = decompress_gzip_bounded(&compressed, 1024)
            .expect_err("payload exceeding limit must be rejected");
        assert!(
            err.contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );

        let exact = decompress_gzip_bounded(&compressed, 4096)
            .expect("payload equal to limit should succeed");
        assert_eq!(exact.len(), 4096);
    }

    #[test]
    fn test_write_dbip_atomic_writes_final_and_leaves_no_tmp_files() {
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_str().unwrap();

        let path = write_dbip_atomic(dir_str, b"fake-mmdb-bytes").expect("atomic write");
        assert_eq!(path, dir.path().join(DBIP_FILENAME));
        assert_eq!(std::fs::read(&path).unwrap(), b"fake-mmdb-bytes");

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![DBIP_FILENAME.to_string()]);
    }

    #[tokio::test]
    async fn test_download_dbip_from_url_enforces_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept the connection and stall without sending any response bytes.
        let server = tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let url = format!("http://{addr}/dbip.mmdb.gz");
        let start = std::time::Instant::now();
        let err = match download_dbip_from_url(
            dir.path().to_str().unwrap(),
            &url,
            Duration::from_millis(200),
            Duration::from_millis(200),
            MAX_COMPRESSED_BYTES,
            MAX_DECOMPRESSED_BYTES,
        )
        .await
        {
            Ok(_) => panic!("hung server must time out"),
            Err(err) => err,
        };
        server.abort();

        assert!(
            start.elapsed() < Duration::from_secs(5),
            "download must fail promptly on timeout, elapsed={:?}",
            start.elapsed()
        );
        assert!(
            err.contains("Failed to download"),
            "expected download timeout error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_download_dbip_from_url_rejects_oversized_compressed_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = vec![0u8; 2048];
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });

        let url = format!("http://{addr}/dbip.mmdb.gz");
        let err = match download_dbip_from_url(
            dir.path().to_str().unwrap(),
            &url,
            Duration::from_secs(2),
            Duration::from_secs(2),
            512,
            1024,
        )
        .await
        {
            Ok(_) => panic!("oversized compressed download must be rejected"),
            Err(err) => err,
        };
        assert!(
            err.contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );
    }
}
