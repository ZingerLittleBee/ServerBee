use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Extension, Multipart, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use futures_util::StreamExt;
use serde::Deserialize;

use crate::{
    error::{ApiResponse, AppError, ok},
    middleware::auth::CurrentUser,
    router::utils::extract_client_ip,
    service::{
        audit::AuditService,
        widget_module::{
            WidgetModuleService,
            service::{AssetServeResult, InstalledFrom, WidgetModuleListEntry},
        },
    },
    state::AppState,
};

pub fn read_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/widget-modules", get(list_modules))
        .route("/widget-modules/{id}/{*asset_path}", get(serve_asset))
}

pub fn write_router() -> Router<Arc<AppState>> {
    // Apply a per-route body cap so this endpoint cannot be used as a memory
    // amplifier even before our MAX_MODULE_BYTES check runs. We add a small
    // headroom over MAX_MODULE_BYTES for multipart envelope overhead.
    Router::new()
        .route("/widget-modules", post(install_widget_module))
        .route("/widget-modules/{id}", delete(uninstall_module))
        .layer(DefaultBodyLimit::max(MAX_MODULE_BYTES + 65_536))
}

#[utoipa::path(
    get,
    path = "/api/widget-modules",
    tag = "widget-modules",
    responses(
        (status = 200, description = "List installed widget modules", body = Vec<WidgetModuleListEntry>),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn list_modules(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ApiResponse<Vec<WidgetModuleListEntry>>>, AppError> {
    let modules = WidgetModuleService::list(&state.db).await?;
    ok(modules)
}

#[utoipa::path(
    get,
    path = "/api/widget-modules/{id}/{asset_path}",
    tag = "widget-modules",
    params(
        ("id" = String, Path, description = "Module ID"),
        ("asset_path" = String, Path, description = "Asset path within the package"),
    ),
    responses(
        (status = 200, description = "Asset bytes"),
        (status = 404, description = "Module or asset not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []), ("bearer_token" = []))
)]
pub async fn serve_asset(
    State(state): State<Arc<AppState>>,
    Path((id, asset_path)): Path<(String, String)>,
    req_headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let result = WidgetModuleService::serve_asset_conditional(
        &state.db,
        Some(&state.widget_asset_cache),
        &id,
        &asset_path,
        Some(&req_headers),
    )
    .await?;

    match result {
        AssetServeResult::NotModified { etag } => {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::ETAG,
                HeaderValue::from_str(&etag).map_err(|e| AppError::Internal(e.to_string()))?,
            );
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400, immutable"),
            );
            Ok((StatusCode::NOT_MODIFIED, headers, axum::body::Bytes::new()))
        }
        AssetServeResult::Asset {
            asset: served,
            etag,
        } => {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&served.mime)
                    .map_err(|e| AppError::Internal(e.to_string()))?,
            );
            headers.insert(
                header::ETAG,
                HeaderValue::from_str(&etag).map_err(|e| AppError::Internal(e.to_string()))?,
            );
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400, immutable"),
            );
            Ok((StatusCode::OK, headers, served.bytes))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct InstallQuery {
    pub url: Option<String>,
}

/// Max accepted module size (1 MiB) — applies to both URL fetch and multipart upload.
const MAX_MODULE_BYTES: usize = 1_048_576;
/// Connect timeout for fetching a remote widget module.
const MODULE_FETCH_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Total request timeout (connect + headers + body stream) for fetching a remote widget module.
const MODULE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// SSRF guard: rejects an IP that falls into any reserved / private / loopback /
/// link-local / multicast / documentation range. Cloud metadata (169.254.169.254),
/// CGNAT (100.64.0.0/10), this-network (0.0.0.0/8), and IPv6 ULA / link-local /
/// v4-mapped / v4-compatible / NAT64 are explicitly covered.
/// Returns `true` only for addresses that we consider safe to dial from the server.
pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
    {
        return false;
    }
    let [a, b, c, _] = ip.octets();
    // 0.0.0.0/8 "this network" (RFC 1122 / RFC 6890); is_unspecified() only checks 0.0.0.0
    if a == 0 {
        return false;
    }
    // 100.64.0.0/10 CGNAT
    if a == 100 && (b & 0b1100_0000) == 0b0100_0000 {
        return false;
    }
    // 192.0.0.0/24 IETF (and 192.0.2.0/24 documentation already filtered by is_documentation)
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 192.88.99.0/24 (6to4 anycast, deprecated)
    if a == 192 && b == 88 && c == 99 {
        return false;
    }
    // 198.18.0.0/15 benchmarking
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 240.0.0.0/4 reserved for future use (covers 255.255.255.255 too)
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    let segments = ip.segments();
    // fc00::/7 unique-local
    if (segments[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // fe80::/10 link-local
    if (segments[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // fec0::/10 deprecated site-local
    if (segments[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    let octets = ip.octets();
    // ::ffff:0:0/96 IPv4-mapped — check octets 0..=9 are zero and 10..=11 are 0xff
    if octets[..10] == [0u8; 10] && octets[10] == 0xff && octets[11] == 0xff {
        // Recurse on the embedded v4 address.
        let v4 = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        return is_public_ipv4(v4);
    }
    // ::ffff:0:0:0/96 IPv4-translated (RFC 2765)
    if octets[..8] == [0u8; 8]
        && octets[8] == 0xff
        && octets[9] == 0xff
        && octets[10] == 0
        && octets[11] == 0
    {
        let v4 = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        return is_public_ipv4(v4);
    }
    // ::/96 deprecated IPv4-compatible addresses (::a.b.c.d, RFC 4291)
    if octets[..12] == [0u8; 12] {
        return false;
    }
    // 64:ff9b::/96 NAT64 well-known prefix (RFC 6052) and 64:ff9b:1::/48 local-use NAT64 (RFC 8215)
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && (segments[2] == 0x0001
            || (segments[2] == 0 && segments[3] == 0 && segments[4] == 0 && segments[5] == 0))
    {
        return false;
    }
    // 2002::/16 6to4 (RFC 3056) embeds IPv4 in octets 2..=5
    if segments[0] == 0x2002 {
        let v4 = Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]);
        return is_public_ipv4(v4);
    }
    // 2001::/32 Teredo (RFC 4380)
    if segments[0] == 0x2001 && segments[1] == 0x0000 {
        return false;
    }
    // 2001:2::/48 benchmarking (RFC 5180)
    if segments[0] == 0x2001 && segments[1] == 0x0002 && segments[2] == 0x0000 {
        return false;
    }
    // 2001:db8::/32 documentation
    if segments[0] == 0x2001 && segments[1] == 0x0db8 {
        return false;
    }
    // 100::/64 discard prefix
    if segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0 {
        return false;
    }
    true
}

/// Validated remote module URL along with any DNS-resolved addresses that must
/// be pinned on the outbound HTTP client to prevent DNS-rebinding TOCTOU.
#[derive(Debug)]
struct ValidatedUrl {
    pinned_domain: Option<(String, Vec<std::net::SocketAddr>)>,
}

/// Resolves the URL's host to its IP addresses and rejects if ANY resolved
/// address lives in a reserved range. Returns the validated addresses so the
/// caller can pin them via `reqwest::ClientBuilder::resolve_to_addrs` and avoid
/// a second DNS resolution. We bias toward false-negatives (refuse the fetch)
/// because the cost of a wrong allow is "talked to internal box"; the cost of a
/// wrong reject is "user must self-host the module".
async fn enforce_url_safety(url: &str) -> Result<ValidatedUrl, AppError> {
    let parsed = url::Url::parse(url).map_err(|e| AppError::BadRequest(format!("bad url: {e}")))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(AppError::BadRequest("url must be http(s)".into()));
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| AppError::BadRequest("url missing port".into()))?;

    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => {
            if !is_public_ip(IpAddr::V4(v4)) {
                return Err(AppError::BadRequest(
                    "private/loopback/reserved address rejected".into(),
                ));
            }
            Ok(ValidatedUrl {
                pinned_domain: None,
            })
        }
        Some(url::Host::Ipv6(v6)) => {
            if !is_public_ip(IpAddr::V6(v6)) {
                return Err(AppError::BadRequest(
                    "private/loopback/reserved address rejected".into(),
                ));
            }
            Ok(ValidatedUrl {
                pinned_domain: None,
            })
        }
        Some(url::Host::Domain(domain)) => {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| AppError::BadRequest(format!("dns lookup failed: {e}")))?
                .collect();
            if addrs.is_empty() {
                return Err(AppError::BadRequest("host resolved to no addresses".into()));
            }
            for sa in &addrs {
                if !is_public_ip(sa.ip()) {
                    return Err(AppError::BadRequest(
                        "host resolves to private/reserved address".into(),
                    ));
                }
            }
            Ok(ValidatedUrl {
                pinned_domain: Some((domain.to_string(), addrs)),
            })
        }
        None => Err(AppError::BadRequest("url missing host".into())),
    }
}

fn build_module_fetch_client_with_timeouts(
    validated: &ValidatedUrl,
    connect_timeout: std::time::Duration,
    timeout: std::time::Duration,
) -> Result<reqwest::Client, AppError> {
    // Disable redirects: a 3xx Location could re-enter a private address
    // after the initial public-IP check passed.
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if let Some((domain, addrs)) = &validated.pinned_domain {
        builder = builder.resolve_to_addrs(domain, addrs);
    }
    builder
        .build()
        .map_err(|e| AppError::Internal(format!("http client: {e}")))
}

fn build_module_fetch_client(validated: &ValidatedUrl) -> Result<reqwest::Client, AppError> {
    build_module_fetch_client_with_timeouts(
        validated,
        MODULE_FETCH_CONNECT_TIMEOUT,
        MODULE_FETCH_TIMEOUT,
    )
}

#[utoipa::path(
    post,
    path = "/api/widget-modules",
    tag = "widget-modules",
    params(
        ("url" = Option<String>, Query, description = "HTTPS URL to fetch the widget bundle from. Accepts either a single `.js` file or a `.zip` collection bundle."),
    ),
    request_body(
        content_type = "multipart/form-data",
        description = "Alternatively, upload the widget bundle in a `file` field. Accepts either a single `.js` file or a `.zip` collection bundle.",
    ),
    responses(
        (
            status = 200,
            description = "Installed (or upgraded) widget module(s). For a single `.js` file the response is `{ data: { id, version } }`. For a `.zip` collection it is `{ data: [{ id, version }, ...] }` — one entry per widget in the collection.",
        ),
        (status = 400, description = "Bad URL, unsupported source, or invalid manifest"),
        (status = 409, description = "Module id conflicts with an existing install of a different source type"),
    ),
    security(("session_cookie" = []), ("api_key" = []))
)]
pub async fn install_widget_module(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    Extension(user): Extension<CurrentUser>,
    Query(q): Query<InstallQuery>,
    headers: HeaderMap,
    multipart: Option<Multipart>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let user_id = user.user_id.parse::<i64>().ok();
    let client_ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();

    let (bytes, from) = if let Some(url) = q.url {
        let validated = enforce_url_safety(&url).await?;
        let client = build_module_fetch_client(&validated)?;
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("fetch: {e}")))?;
        if resp.status().is_redirection() {
            return Err(AppError::BadRequest("redirects not allowed".into()));
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "fetch {}: {}",
                url,
                resp.status()
            )));
        }

        // Stream the body with a running total so we abort early on oversize
        // responses instead of buffering an unbounded payload.
        let mut total = 0usize;
        let mut buf = Vec::with_capacity(64 * 1024);
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| AppError::Internal(format!("read body: {e}")))?;
            total += chunk.len();
            if total > MAX_MODULE_BYTES {
                return Err(AppError::BadRequest("module too large (>1MB)".into()));
            }
            buf.extend_from_slice(&chunk);
        }
        (buf, InstalledFrom::Url(url))
    } else if let Some(mut mp) = multipart {
        let mut bytes_opt: Option<Vec<u8>> = None;
        let mut name_opt: Option<String> = None;
        while let Some(field) = mp
            .next_field()
            .await
            .map_err(|e| AppError::BadRequest(format!("multipart: {e}")))?
        {
            if field.name() == Some("file") {
                name_opt = field.file_name().map(|s| s.to_string());
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("multipart body: {e}")))?;
                if data.len() > MAX_MODULE_BYTES {
                    return Err(AppError::BadRequest("module too large (>1MB)".into()));
                }
                bytes_opt = Some(data.to_vec());
                break;
            }
        }
        let bytes = bytes_opt.ok_or_else(|| AppError::BadRequest("missing 'file' part".into()))?;
        (
            bytes,
            InstalledFrom::Upload(name_opt.unwrap_or_else(|| "upload.js".into())),
        )
    } else {
        return Err(AppError::BadRequest(
            "provide ?url=... or multipart file".into(),
        ));
    };

    if bytes.starts_with(b"PK\x03\x04") {
        let rows =
            WidgetModuleService::install_collection_from_zip(&state.db, bytes, from, user_id)
                .await?;
        for row in rows.iter() {
            state.widget_asset_cache.invalidate_module(&row.id);
        }
        let payload: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| serde_json::json!({ "id": r.id, "version": r.version }))
            .collect();
        // Best-effort audit log per installed widget — failures here must
        // never poison the install response.
        for row in rows.iter() {
            let detail = serde_json::json!({
                "id": row.id,
                "version": row.version,
                "source_type": format!("{:?}", row.source_type),
                "source_url": row.source_url,
                "code_sha256": row.code_sha256,
            })
            .to_string();
            let _ = AuditService::log(
                &state.db,
                &user.user_id,
                "widget_module.install",
                Some(&detail),
                &client_ip,
            )
            .await;
        }
        ok(serde_json::Value::Array(payload))
    } else {
        let row = WidgetModuleService::install_single_file(&state.db, bytes, from, user_id).await?;
        state.widget_asset_cache.invalidate_module(&row.id);
        let detail = serde_json::json!({
            "id": row.id,
            "version": row.version,
            "source_type": format!("{:?}", row.source_type),
            "source_url": row.source_url,
            "code_sha256": row.code_sha256,
        })
        .to_string();
        let _ = AuditService::log(
            &state.db,
            &user.user_id,
            "widget_module.install",
            Some(&detail),
            &client_ip,
        )
        .await;
        ok(serde_json::json!({ "id": row.id, "version": row.version }))
    }
}

#[utoipa::path(
    delete,
    path = "/api/widget-modules/{id}",
    tag = "widget-modules",
    params(("id" = String, Path, description = "Module ID")),
    responses(
        (status = 204, description = "Module uninstalled"),
        (status = 400, description = "Cannot uninstall builtin module"),
        (status = 404, description = "Module not found"),
    ),
    security(("session_cookie" = []), ("api_key" = []))
)]
pub async fn uninstall_module(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    Extension(user): Extension<CurrentUser>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let client_ip = extract_client_ip(
        &ConnectInfo(addr),
        &headers,
        &state.config.server.trusted_proxies,
    )
    .to_string();
    WidgetModuleService::uninstall(&state.db, &id).await?;
    state.widget_asset_cache.invalidate_module(&id);
    let detail = serde_json::json!({ "id": id }).to_string();
    let _ = AuditService::log(
        &state.db,
        &user.user_id,
        "widget_module.uninstall",
        Some(&detail),
        &client_ip,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_this_network_range_rejected() {
        assert!(!is_public_ip("0.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("0.1.2.3".parse().unwrap()));
        assert!(!is_public_ip("0.255.255.255".parse().unwrap()));
    }

    #[test]
    fn ipv6_nat64_and_ipv4_compatible_rejected() {
        // NAT64 well-known 64:ff9b::/96 and local-use 64:ff9b:1::/48
        assert!(!is_public_ip("64:ff9b::127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("64:ff9b::169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("64:ff9b::8.8.8.8".parse().unwrap()));
        assert!(!is_public_ip("64:ff9b:1::1".parse().unwrap()));
        // IPv4-compatible ::a.b.c.d (deprecated ::/96)
        assert!(!is_public_ip("::127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("::169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("::10.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("::8.8.8.8".parse().unwrap()));
        // Deprecated site-local, Teredo, and 6to4 wrapping loopback
        assert!(!is_public_ip("fec0::1".parse().unwrap()));
        assert!(!is_public_ip("2001:0::1".parse().unwrap()));
        assert!(!is_public_ip("2002:7f00:0001::1".parse().unwrap()));
    }

    #[tokio::test]
    async fn enforce_url_safety_rejects_reserved_ipv4_and_bracketed_ipv6_literals() {
        for url in [
            "http://0.1.2.3/widget.js",
            "http://[::1]:8080/widget.js",
            "http://[64:ff9b::127.0.0.1]/widget.js",
            "http://[64:ff9b::169.254.169.254]/widget.js",
            "http://[::127.0.0.1]/widget.js",
            "http://[::ffff:0.1.2.3]/widget.js",
        ] {
            let err = enforce_url_safety(url)
                .await
                .expect_err(&format!("must reject {url}"));
            assert!(
                matches!(err, AppError::BadRequest(_)),
                "expected BadRequest for {url}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn build_module_fetch_client_pins_resolved_addrs_without_dns_relookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf).await;
            let body = b"pinned-ok";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.write_all(body).await.unwrap();
        });

        // `.invalid` is RFC 2606 reserved and cannot resolve via DNS; the fetch
        // can only succeed if the client pins the pre-validated SocketAddr.
        let validated = ValidatedUrl {
            pinned_domain: Some(("rebinding-test.invalid".to_string(), vec![addr])),
        };
        let client = build_module_fetch_client(&validated).unwrap();
        let resp = client
            .get(format!(
                "http://rebinding-test.invalid:{}/w.js",
                addr.port()
            ))
            .send()
            .await
            .expect("pinned domain request should connect without DNS re-lookup");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "pinned-ok");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn build_module_fetch_client_enforces_request_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stalling_server = tokio::spawn(async move {
            // Accept connection and never respond to verify timeout fires.
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        });

        let validated = ValidatedUrl {
            pinned_domain: Some(("slow-host.invalid".to_string(), vec![addr])),
        };
        let client = build_module_fetch_client_with_timeouts(
            &validated,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(200),
        )
        .unwrap();
        let err = client
            .get(format!("http://slow-host.invalid:{}/w.js", addr.port()))
            .send()
            .await
            .expect_err("stalling server must time out");
        assert!(err.is_timeout(), "expected timeout error, got {err}");
    }
}
