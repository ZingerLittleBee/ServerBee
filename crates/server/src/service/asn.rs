use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Datelike;
use maxminddb::Reader;
use serde::Deserialize;

use crate::service::geoip::is_private;

/// Thread-safe ASN reader backed by MaxMind/DB-IP MMDB.
pub struct AsnService {
    reader: Reader<Vec<u8>>,
    /// Which file this was loaded from (for status endpoint).
    pub source_path: String,
}

#[derive(Deserialize)]
struct AsnRecord {
    /// DB-IP Lite ASN uses this field name.
    autonomous_system_number: Option<u32>,
    /// DB-IP Lite ASN organization name (kept aligned with MaxMind GeoLite2-ASN).
    autonomous_system_organization: Option<String>,
}

/// Default filename for the downloaded DB-IP Lite ASN database.
pub const DBIP_ASN_FILENAME: &str = "dbip-asn-lite.mmdb";

impl AsnService {
    /// Load from a file path. Returns None if file doesn't exist or is invalid.
    pub fn load(mmdb_path: &str) -> Option<Self> {
        if mmdb_path.is_empty() || !Path::new(mmdb_path).exists() {
            return None;
        }

        match Reader::open_readfile(mmdb_path) {
            Ok(reader) => {
                tracing::info!("ASN MMDB loaded from {mmdb_path}");
                Some(Self {
                    reader,
                    source_path: mmdb_path.to_string(),
                })
            }
            Err(e) => {
                tracing::error!("Failed to load ASN MMDB from {mmdb_path}: {e}");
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

    /// Lookup an IP address and return a display string like "AS15169 Google LLC".
    /// Returns None for private/loopback IPs or unknown IPs.
    pub fn lookup(&self, ip: IpAddr) -> Option<String> {
        if ip.is_loopback() || is_private(&ip) {
            return None;
        }

        let record = self.reader.lookup(ip).ok()?;
        let decoded: Option<AsnRecord> = record.decode().ok()?;
        let decoded = decoded?;
        match (
            decoded.autonomous_system_number,
            decoded.autonomous_system_organization,
        ) {
            (Some(num), Some(org)) => Some(format!("AS{num} {org}")),
            (Some(num), None) => Some(format!("AS{num}")),
            (None, Some(org)) => Some(org),
            (None, None) => None,
        }
    }
}

const ASN_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ASN_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_COMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("TempFileGuard still armed")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn decompress_gzip_bounded(compressed: &[u8], max_bytes: u64) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(compressed));
    let mut decompressed = Vec::new();
    decoder
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut decompressed)
        .map_err(|e| format!("Failed to decompress: {e}"))?;
    if decompressed.len() as u64 > max_bytes {
        return Err(format!(
            "Decompressed ASN database exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }
    Ok(decompressed)
}

fn write_dbip_asn_atomic(data_dir: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let final_path = Path::new(data_dir).join(DBIP_ASN_FILENAME);
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("Failed to create data directory: {e}"))?;
    let mut tmp = TempFileGuard::new(
        Path::new(data_dir).join(format!("{DBIP_ASN_FILENAME}.{}.tmp", uuid::Uuid::new_v4())),
    );
    std::fs::write(tmp.path(), bytes).map_err(|e| format!("Failed to write database: {e}"))?;
    std::fs::rename(tmp.path(), &final_path)
        .map_err(|e| format!("Failed to save database: {e}"))?;
    tmp.disarm();
    Ok(final_path)
}

async fn download_dbip_asn_from_url(
    data_dir: &str,
    url: &str,
    connect_timeout: Duration,
    timeout: Duration,
    max_compressed_bytes: u64,
    max_decompressed_bytes: u64,
) -> Result<AsnService, String> {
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
            "Compressed ASN database exceeds maximum allowed size ({max_compressed_bytes} bytes)"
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
                "Compressed ASN database exceeds maximum allowed size ({max_compressed_bytes} bytes)"
            ));
        }
        compressed.extend_from_slice(&chunk);
    }

    let data_dir = data_dir.to_string();
    let (service, final_path) = tokio::task::spawn_blocking(move || {
        let decompressed = decompress_gzip_bounded(&compressed, max_decompressed_bytes)?;

        Reader::from_source(decompressed.as_slice())
            .map_err(|e| format!("Invalid MMDB data: {e}"))?;

        let final_path = write_dbip_asn_atomic(&data_dir, &decompressed)?;

        let service = AsnService::load_from_bytes(decompressed, final_path.display().to_string())?;
        Ok::<_, String>((service, final_path))
    })
    .await
    .map_err(|e| format!("Decompression task failed: {e}"))??;

    tracing::info!("ASN database saved to {}", final_path.display());
    Ok(service)
}

/// Download DB-IP Lite ASN MMDB, decompress, save to data_dir, return loaded service.
pub async fn download_dbip_asn(data_dir: &str) -> Result<AsnService, String> {
    let now = chrono::Utc::now();
    let url = format!(
        "https://download.db-ip.com/free/dbip-asn-lite-{}-{:02}.mmdb.gz",
        now.year(),
        now.month()
    );
    tracing::info!("Downloading ASN database from {url}");

    download_dbip_asn_from_url(
        data_dir,
        &url,
        ASN_CONNECT_TIMEOUT,
        ASN_DOWNLOAD_TIMEOUT,
        MAX_COMPRESSED_BYTES,
        MAX_DECOMPRESSED_BYTES,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_nonexistent_returns_none() {
        assert!(AsnService::load("").is_none());
        assert!(AsnService::load("/nonexistent/path.mmdb").is_none());
    }

    #[test]
    fn test_load_existing_but_invalid_file_returns_none() {
        use std::io::Write;

        // A real file that exists but is not a valid MMDB exercises the
        // `Reader::open_readfile` error branch (distinct from the
        // "missing path" short-circuit above).
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("not-a-real.mmdb");
        {
            let mut f = std::fs::File::create(&path).expect("create file");
            f.write_all(b"this is not a valid mmdb file at all")
                .expect("write garbage");
        }

        let path_str = path.to_str().expect("utf8 path");
        // File exists, so the existence check passes, but parsing fails -> None.
        assert!(AsnService::load(path_str).is_none());
    }

    // ── RSS2-BUG-011 parity: bounded gzip decompression, unique atomic temp file, HTTP timeout ──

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
    fn test_write_dbip_asn_atomic_writes_final_and_leaves_no_tmp_files() {
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_str().unwrap();

        let path = write_dbip_asn_atomic(dir_str, b"fake-asn-mmdb-bytes").expect("atomic write");
        assert_eq!(path, dir.path().join(DBIP_ASN_FILENAME));
        assert_eq!(std::fs::read(&path).unwrap(), b"fake-asn-mmdb-bytes");

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![DBIP_ASN_FILENAME.to_string()]);
    }

    #[test]
    fn test_write_dbip_asn_atomic_cleans_up_tmp_file_on_rename_error() {
        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_str().unwrap();
        // Occupy the target filename with a directory so renaming the temp file fails.
        std::fs::create_dir(dir.path().join(DBIP_ASN_FILENAME)).unwrap();

        let err = write_dbip_asn_atomic(dir_str, b"fake-asn-mmdb-bytes")
            .expect_err("rename over directory must fail");
        assert!(
            err.contains("Failed to save database"),
            "unexpected error: {err}"
        );

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries,
            vec![DBIP_ASN_FILENAME.to_string()],
            "failed atomic write must clean up temporary file"
        );
    }

    #[tokio::test]
    async fn test_download_dbip_asn_from_url_enforces_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept the connection and stall without sending any response bytes.
        let server = tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let url = format!("http://{addr}/dbip-asn.mmdb.gz");
        let start = std::time::Instant::now();
        let err = match download_dbip_asn_from_url(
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
    async fn test_download_dbip_asn_from_url_rejects_oversized_compressed_response() {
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

        let url = format!("http://{addr}/dbip-asn.mmdb.gz");
        let err = match download_dbip_asn_from_url(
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

    #[tokio::test]
    async fn test_download_dbip_asn_from_url_rejects_oversized_streamed_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = vec![0u8; 2048];
                // Omit Content-Length to exercise the chunked streaming byte cap.
                let header = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });

        let url = format!("http://{addr}/dbip-asn.mmdb.gz");
        let err = match download_dbip_asn_from_url(
            dir.path().to_str().unwrap(),
            &url,
            Duration::from_secs(2),
            Duration::from_secs(2),
            512,
            1024,
        )
        .await
        {
            Ok(_) => panic!("oversized streamed download must be rejected"),
            Err(err) => err,
        };
        assert!(
            err.contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );
    }
}
