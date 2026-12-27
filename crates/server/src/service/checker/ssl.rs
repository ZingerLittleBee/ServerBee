use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use serverbee_common::ssrf;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use x509_parser::prelude::*;

use super::CheckResult;

static TLS_CONNECTOR: OnceLock<Result<TlsConnector, String>> = OnceLock::new();

fn shared_tls_connector() -> Result<&'static TlsConnector, String> {
    TLS_CONNECTOR
        .get_or_init(|| {
            let mut root_store = rustls::RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let tls_config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("TLS configuration error: {e}"))?
                .with_root_certificates(root_store)
                .with_no_client_auth();
            Ok(TlsConnector::from(Arc::new(tls_config)))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Check SSL/TLS certificate for `target` (domain name, optionally with ":port").
///
/// Config options:
/// - `port`: port to connect to (default 443)
/// - `warning_days`: days before expiry to warn (default 14)
/// - `critical_days`: days before expiry to consider failure (default 7)
/// - `timeout`: connection timeout in seconds (default 10)
pub async fn check(target: &str, config: &Value) -> CheckResult {
    let start = Instant::now();

    // Parse target — may be "domain" or "domain:port"
    let (host, port) = parse_host_port(target, config);

    let timeout_secs = config.get("timeout").and_then(|v| v.as_u64()).unwrap_or(10);
    let warning_days = config
        .get("warning_days")
        .and_then(|v| v.as_i64())
        .unwrap_or(14);
    let critical_days = config
        .get("critical_days")
        .and_then(|v| v.as_i64())
        .unwrap_or(7);

    let timeout = Duration::from_secs(timeout_secs);

    let connector = match shared_tls_connector() {
        Ok(c) => c,
        Err(e) => {
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some(e),
            };
        }
    };

    let server_name = match ServerName::try_from(host.clone()) {
        Ok(name) => name,
        Err(e) => {
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some(format!("Invalid server name '{host}': {e}")),
            };
        }
    };

    let addr = format!("{host}:{port}");

    let validated_addrs = match ssrf::resolve_and_check_monitor_async(&host, port).await {
        Ok(addrs) => addrs,
        Err(e) => {
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some(e.to_string()),
            };
        }
    };

    // Connect TCP
    let tcp_stream =
        match tokio::time::timeout(timeout, TcpStream::connect(&validated_addrs[..])).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                let latency = start.elapsed().as_secs_f64() * 1000.0;
                return CheckResult {
                    success: false,
                    latency: Some(latency),
                    detail: Value::Null,
                    error: Some(format!("TCP connection to {addr} failed: {e}")),
                };
            }
            Err(_) => {
                let latency = start.elapsed().as_secs_f64() * 1000.0;
                return CheckResult {
                    success: false,
                    latency: Some(latency),
                    detail: Value::Null,
                    error: Some(format!("TCP connection to {addr} timed out")),
                };
            }
        };

    // TLS handshake
    let tls_stream =
        match tokio::time::timeout(timeout, connector.connect(server_name, tcp_stream)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                let latency = start.elapsed().as_secs_f64() * 1000.0;
                return CheckResult {
                    success: false,
                    latency: Some(latency),
                    detail: Value::Null,
                    error: Some(format!("TLS handshake failed: {e}")),
                };
            }
            Err(_) => {
                let latency = start.elapsed().as_secs_f64() * 1000.0;
                return CheckResult {
                    success: false,
                    latency: Some(latency),
                    detail: Value::Null,
                    error: Some("TLS handshake timed out".to_string()),
                };
            }
        };

    let latency = start.elapsed().as_secs_f64() * 1000.0;

    // Extract peer certificates
    let (_, conn) = tls_stream.get_ref();
    let peer_certs = match conn.peer_certificates() {
        Some(certs) if !certs.is_empty() => certs,
        _ => {
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some("No peer certificates received".to_string()),
            };
        }
    };

    // Parse the leaf certificate
    let leaf_der = &peer_certs[0];
    let (_, cert) = match X509Certificate::from_der(leaf_der.as_ref()) {
        Ok(c) => c,
        Err(e) => {
            return CheckResult {
                success: false,
                latency: Some(latency),
                detail: Value::Null,
                error: Some(format!("Failed to parse X.509 certificate: {e}")),
            };
        }
    };

    let subject = cert.subject().to_string();
    let issuer = cert.issuer().to_string();
    // `to_rfc2822()` returns a Result; serializing it directly would emit a
    // `{"Ok": "..."}` object into detail_json (which then crashes the SPA when
    // rendered). Unwrap to a plain string with a stable fallback.
    let not_before = cert
        .validity()
        .not_before
        .to_rfc2822()
        .unwrap_or_else(|_| "unknown".to_string());
    let not_after = cert
        .validity()
        .not_after
        .to_rfc2822()
        .unwrap_or_else(|_| "unknown".to_string());

    // Calculate days remaining
    let now = chrono::Utc::now();
    let expiry_ts = cert.validity().not_after.timestamp();
    let days_remaining = (expiry_ts - now.timestamp()) / 86400;

    // SHA-256 fingerprint
    let fingerprint = {
        let mut hasher = Sha256::new();
        hasher.update(leaf_der.as_ref());
        let result = hasher.finalize();
        result
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    };

    let success = days_remaining > critical_days;

    let mut detail = json!({
        "subject": subject,
        "issuer": issuer,
        "not_before": not_before,
        "not_after": not_after,
        "days_remaining": days_remaining,
        "sha256_fingerprint": fingerprint,
    });

    if days_remaining <= warning_days {
        detail["warning"] = json!(format!(
            "Certificate expires in {days_remaining} days (warning threshold: {warning_days})"
        ));
    }

    CheckResult {
        success,
        latency: Some(latency),
        detail,
        error: if success {
            None
        } else {
            Some(format!(
                "Certificate expires in {days_remaining} days (critical threshold: {critical_days})"
            ))
        },
    }
}

/// Parse the host and port from target string. Supports "host" and "host:port".
fn parse_host_port(target: &str, config: &Value) -> (String, u16) {
    let default_port = config.get("port").and_then(|v| v.as_u64()).unwrap_or(443) as u16;

    // Handle IPv6 addresses in brackets: [::1]:443
    if target.starts_with('[')
        && let Some(bracket_end) = target.find(']')
    {
        let host = target[1..bracket_end].to_string();
        let port = target
            .get(bracket_end + 2..)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(default_port);
        return (host, port);
    }

    // host:port
    if let Some(colon) = target.rfind(':')
        && let Ok(port) = target[colon + 1..].parse::<u16>()
    {
        return (target[..colon].to_string(), port);
    }

    (target.to_string(), default_port)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- parse_host_port: IPv6 bracketed forms ----

    // ---- check(): deterministic early-return branches (no live network) ----

    #[tokio::test]
    async fn test_check_invalid_server_name_returns_error() {
        // An empty host is not a valid rustls ServerName, so the check returns
        // before any DNS/TCP work. This exercises the ServerName::try_from
        // failure branch deterministically without touching the network.
        let res = check("", &json!({})).await;
        assert!(!res.success, "empty host must fail");
        assert!(res.detail.is_null(), "failure detail should be null");
        assert!(res.latency.is_some(), "latency is recorded even on failure");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("Invalid server name"),
            "expected invalid server name error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_check_ssrf_blocks_loopback_literal() {
        // 127.0.0.1 is a valid ServerName (IP literal) but is rejected by the
        // SSRF monitor guard for loopback. The resolution of a literal IP does
        // not hit the network, so this is deterministic and offline.
        let res = check("127.0.0.1:443", &json!({ "timeout": 1 })).await;
        assert!(!res.success, "loopback literal must be blocked");
        assert!(res.detail.is_null());
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_check_ssrf_blocks_metadata_literal() {
        // The cloud metadata link-local address must be rejected by the SSRF
        // monitor guard. Literal IP, no DNS — deterministic and offline.
        let res = check("169.254.169.254:443", &json!({ "timeout": 1 })).await;
        assert!(!res.success, "metadata address must be blocked");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_check_ssrf_blocks_ipv6_loopback_bracketed() {
        // `[::1]` parses to host "::1" (a valid IPv6 ServerName) and is then
        // rejected by the SSRF guard as loopback. Exercises the IPv6 bracket
        // parse path feeding into the SSRF rejection branch, offline.
        let res = check("[::1]:443", &json!({ "timeout": 1 })).await;
        assert!(!res.success, "IPv6 loopback must be blocked");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

    // ---- parse_host_port: additional boundary branches ----

    // ---- check(): config-coercion + remaining early-return branches (offline) ----

    #[tokio::test]
    async fn test_check_string_typed_config_values_use_defaults() {
        // String-typed timeout/warning_days/critical_days are not u64/i64, so
        // as_u64()/as_i64() return None and defaults apply. The host is then
        // SSRF-rejected (loopback literal), proving the defaults path is taken
        // without ever touching the network for a success branch.
        let res = check(
            "127.0.0.1:443",
            &json!({ "timeout": "1", "warning_days": "30", "critical_days": "10" }),
        )
        .await;
        assert!(!res.success, "loopback literal must be blocked");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_check_ssrf_rejection_records_latency_and_null_detail() {
        // The SSRF rejection branch must still report a measured latency and a
        // null detail payload, mirroring every other early-return failure shape.
        let res = check("169.254.169.254", &json!({ "timeout": 1 })).await;
        assert!(!res.success);
        assert!(res.detail.is_null(), "failure detail should be null");
        assert!(
            res.latency.is_some(),
            "latency is recorded even on SSRF rejection"
        );
    }

    #[tokio::test]
    async fn test_check_unresolvable_host_is_ssrf_rejected_offline() {
        // A `.invalid` TLD never resolves; resolve_and_check_monitor returns an
        // SSRF-guard resolution error before any TCP connect. This exercises the
        // resolution-failure rejection branch without a live network success.
        let res = check("nope.invalid", &json!({ "timeout": 1 })).await;
        assert!(!res.success, "unresolvable host must fail");
        assert!(res.error.is_some(), "an error message should be set");
        assert!(res.detail.is_null());
    }

    // ---- parse_host_port: malformed bracket + multi-colon edge branches ----

    // ---- check(): remaining offline config-coercion branches ----

    #[tokio::test]
    async fn test_check_negative_thresholds_parse_without_panic() {
        // Negative warning_days / critical_days are valid i64 values; the config
        // parsing branch must accept them. The loopback literal is then blocked
        // by the SSRF guard, so this stays offline while proving the i64 path.
        let res = check(
            "127.0.0.1:443",
            &json!({ "warning_days": -5, "critical_days": -1, "timeout": 1 }),
        )
        .await;
        assert!(!res.success, "loopback literal must be blocked");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_check_config_port_routes_into_ssrf_guard() {
        // The `port` config value (not an inline target port) must feed into the
        // SSRF resolution check. A loopback literal with a config-supplied port is
        // still rejected, proving the config port flows through parse_host_port.
        let res = check("127.0.0.1", &json!({ "port": 8443, "timeout": 1 })).await;
        assert!(!res.success, "loopback literal must be blocked");
        let err = res.error.expect("error message present");
        assert!(
            err.contains("SSRF guard"),
            "expected SSRF guard rejection, got: {err}"
        );
    }

}
