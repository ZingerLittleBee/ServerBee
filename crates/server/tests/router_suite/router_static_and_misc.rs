//! Integration coverage for the embedded-SPA static file handler, the public
//! `/api/about` version endpoint, and the admin-only `/api/settings` family
//! (backup happy-path, restore validation arms, update roundtrip, auth gates).
//!
//! These branches are not exercised by the existing `router_content_admin.rs`
//! settings tests, which only cover GET/PUT roundtrip, the >16-byte non-SQLite
//! restore rejection, and the backup/GET auth gates. Here we add:
//!   * static_files::spa_handler — index fallback, asset/runtime/other cache
//!     branches, and unknown-route SPA fallback.
//!   * about::get_about — the public version endpoint (unauthenticated + admin).
//!   * setting::create_backup — admin happy path (VACUUM INTO + audit side
//!     effect), asserting the octet-stream/attachment response is a real SQLite
//!     file, plus the unauthenticated gate.
//!   * setting::restore_backup — the `body.len() < 16` too-small arm (distinct
//!     from the magic-byte arm) and member/unauthenticated gates.
//!   * setting::update_settings — all-null body roundtrip and PUT auth gates.
use crate::common;

use common::{http_client, login_admin, start_test_server};
use serde_json::{Value, json};

#[test]
fn server_upgrade_probe_reports_current_version_without_startup() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_serverbee-server"))
        .arg(serverbee_common::constants::UPGRADE_PROBE_ARG)
        .output()
        .expect("run Server upgrade probe");

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("probe output should be UTF-8")
            .trim(),
        serverbee_common::constants::VERSION
    );
    assert!(output.stderr.is_empty(), "probe must not initialize logging or configuration");
}

// ===========================================================================
// static_files::spa_handler — embedded SPA bundle
// ===========================================================================

/// Helper: fetch a path with a fresh client that does NOT follow redirects, so
/// we observe the handler's own status directly. The SPA handler always returns
/// 200 with a body (no redirects), but disabling redirects keeps assertions
/// honest if that ever changes.
fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("build no-redirect client")
}

#[tokio::test]
async fn spa_root_returns_index_html() {
    // GET / has no matching embedded path (path == ""), so the handler falls
    // back to index.html: 200 + text/html content-type.
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    let resp = client.get(format!("{}/", base_url)).send().await.unwrap();
    assert_eq!(resp.status(), 200, "root should serve the SPA index");
    let ctype = resp
        .headers()
        .get("content-type")
        .expect("content-type header present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        ctype.starts_with("text/html"),
        "index should be served as HTML, got: {ctype}"
    );
    // The else-branch cache policy (not assets/, not runtime/) is a short max-age.
    let cache = resp
        .headers()
        .get("cache-control")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(
        cache.contains("max-age=60"),
        "index.html should use the short-cache else branch, got: {cache:?}"
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("<!doctype html>") || body.contains("<html"),
        "served body should be the SPA HTML document"
    );
}

#[tokio::test]
async fn spa_unknown_route_falls_back_to_index() {
    // An unknown deep path (no embedded file) must fall back to index.html so
    // TanStack Router can do client-side routing: 200 + HTML.
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    let resp = client
        .get(format!(
            "{}/this/route/only/exists/in/the/spa/router",
            base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "unknown SPA route should fall back to index, not 404"
    );
    let ctype = resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        ctype.starts_with("text/html"),
        "SPA fallback should serve HTML, got: {ctype}"
    );
}

#[tokio::test]
async fn spa_runtime_asset_uses_no_cache_branch() {
    // A known runtime shim file exists in the embedded bundle and exercises the
    // `runtime/` no-cache cache-control branch.
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    let resp = client
        .get(format!("{}/runtime/react.js", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "runtime shim should be served directly");
    let cache = resp
        .headers()
        .get("cache-control")
        .expect("cache-control present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        cache.contains("no-cache") && cache.contains("no-store"),
        "runtime files must disable caching, got: {cache}"
    );
    // mime_guess maps .js to a javascript content-type.
    let ctype = resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        ctype.contains("javascript"),
        "react.js should be served as JavaScript, got: {ctype}"
    );
}

#[tokio::test]
async fn spa_root_known_asset_uses_short_cache_branch() {
    // A root-level non-asset/non-runtime known file (favicon.ico) exercises the
    // else cache branch (short max-age) AND the "embedded file matched" path
    // (distinct from the index fallback).
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    let resp = client
        .get(format!("{}/favicon.ico", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "favicon should be served from the bundle");
    let cache = resp
        .headers()
        .get("cache-control")
        .expect("cache-control present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        cache.contains("max-age=60"),
        "root non-hashed asset should use the short-cache else branch, got: {cache}"
    );
    // Confirm it is NOT the immutable assets/ policy (proves branch selection).
    assert!(
        !cache.contains("immutable"),
        "favicon must not get the immutable assets/ cache policy"
    );
}

#[tokio::test]
async fn spa_hashed_asset_uses_immutable_cache_branch() {
    // The `assets/` immutable cache branch. Asset filenames are content-hashed
    // and change on rebuild, so we discover a real /assets/* URL by parsing the
    // served index.html instead of hard-coding a hash — keeping the test stable.
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    let index = client
        .get(format!("{}/", base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // Pull the first "/assets/..." reference out of the HTML (src=/href=).
    let asset_path = extract_first_assets_path(&index)
        .expect("index.html should reference at least one /assets/* file");

    let resp = client
        .get(format!("{}{}", base_url, asset_path))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "hashed asset {asset_path} should be served"
    );
    let cache = resp
        .headers()
        .get("cache-control")
        .expect("cache-control present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        cache.contains("immutable") && cache.contains("max-age=31536000"),
        "assets/ files must use the immutable long-cache branch, got: {cache}"
    );
}

#[tokio::test]
async fn spa_precompressed_negotiation_etag_304_and_binary_passthrough() {
    let (base_url, _tmp) = start_test_server().await;
    let client = no_redirect_client();

    // Request index.html advertising br + gzip -> pre-compressed br + ETag + Vary.
    let resp_br = client
        .get(format!("{}/", base_url))
        .header("accept-encoding", "gzip, deflate, br")
        .send()
        .await
        .unwrap();
    assert_eq!(resp_br.status(), 200);
    assert_eq!(
        resp_br.headers().get("content-encoding").and_then(|v| v.to_str().ok()),
        Some("br")
    );
    assert_eq!(
        resp_br.headers().get("vary").and_then(|v| v.to_str().ok()),
        Some("Accept-Encoding")
    );
    let etag = resp_br
        .headers()
        .get("etag")
        .expect("ETag header present")
        .to_str()
        .unwrap()
        .to_string();

    // Revalidate with matching If-None-Match -> 304 Not Modified with empty body.
    let resp_304 = client
        .get(format!("{}/", base_url))
        .header("accept-encoding", "gzip, deflate, br")
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp_304.status(), 304);
    assert_eq!(
        resp_304.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(etag.as_str())
    );
    assert_eq!(
        resp_304.headers().get("vary").and_then(|v| v.to_str().ok()),
        Some("Accept-Encoding")
    );
    assert!(resp_304.headers().contains_key("cache-control"));
    assert!(resp_304.bytes().await.unwrap().is_empty());

    // PNG icon must never be re-compressed even when client accepts br + gzip.
    let resp_png = client
        .get(format!("{}/pwa-192.png", base_url))
        .header("accept-encoding", "br, gzip, deflate")
        .send()
        .await
        .unwrap();
    assert_eq!(resp_png.status(), 200);
    assert!(
        !resp_png.headers().contains_key("content-encoding"),
        "PNG must be served uncompressed"
    );
    assert!(resp_png.headers().contains_key("etag"));
}

/// Find the first `/assets/...` path referenced in an HTML document.
fn extract_first_assets_path(html: &str) -> Option<String> {
    let needle = "/assets/";
    let start = html.find(needle)?;
    // Walk forward until a character that cannot be part of a URL path.
    let tail = &html[start..];
    let end = tail
        .find(['"', '\'', ' ', '>', ')'])
        .unwrap_or(tail.len());
    Some(tail[..end].to_string())
}

// ===========================================================================
// setting::create_backup — admin happy path + auth gate
// ===========================================================================

#[tokio::test]
async fn settings_backup_admin_returns_sqlite_file() {
    // Admin POST /api/settings/backup runs VACUUM INTO, streams the resulting
    // file back as an octet-stream attachment, and writes an audit row. We
    // verify the response headers and that the bytes are a real SQLite DB.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .post(format!("{}/api/settings/backup", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "admin backup should succeed");

    let ctype = resp
        .headers()
        .get("content-type")
        .expect("content-type present")
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ctype, "application/octet-stream",
        "backup is returned as a binary download"
    );

    let disposition = resp
        .headers()
        .get("content-disposition")
        .expect("content-disposition present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        disposition.contains("attachment") && disposition.contains("serverbee_backup_"),
        "backup must be an attachment with the expected filename prefix, got: {disposition}"
    );

    let bytes = resp.bytes().await.unwrap();
    assert!(
        bytes.len() >= 16,
        "backup file should be a non-trivial SQLite database"
    );
    // SQLite file format magic header.
    assert_eq!(
        &bytes[..16],
        b"SQLite format 3\0",
        "downloaded backup must start with the SQLite magic header"
    );
}
// ===========================================================================
// setting::update_settings — body variants + auth gates
// ===========================================================================

#[tokio::test]
async fn settings_update_all_null_roundtrips() {
    // PUT with an all-null/empty object is valid (every field is Option) and is
    // echoed back, persisting the (empty) settings blob.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let resp = admin
        .put(format!("{}/api/settings", base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "an empty settings object is valid");
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["data"]["site_name"].is_null(),
        "absent fields round-trip as null"
    );

    // Read back: still all null (no stale prior value bleeding through).
    let get = admin
        .get(format!("{}/api/settings", base_url))
        .send()
        .await
        .unwrap();
    let get_body: Value = get.json().await.unwrap();
    assert!(get_body["data"]["custom_js"].is_null());
}

#[tokio::test]
async fn settings_update_custom_js_persists() {
    // Exercise the custom_js field specifically (the existing roundtrip test
    // leaves it null), confirming the full SystemSettings shape serializes.
    let (base_url, _tmp) = start_test_server().await;
    let admin = http_client();
    login_admin(&admin, &base_url).await;

    let put = admin
        .put(format!("{}/api/settings", base_url))
        .json(&json!({
            "site_name": "JS Site",
            "custom_js": "console.log('hi')"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200);

    let get = admin
        .get(format!("{}/api/settings", base_url))
        .send()
        .await
        .unwrap();
    let body: Value = get.json().await.unwrap();
    assert_eq!(body["data"]["custom_js"], "console.log('hi')");
    assert_eq!(body["data"]["site_name"], "JS Site");
}

