//! Embedded SPA static file serving with build-time pre-compression and ETag/304.
//!
//! The frontend is bundled into the server binary via `rust-embed` at compile
//! time. Build-time `.br` (Brotli quality 11) and `.gz` (gzip level 9) siblings
//! are negotiated via `Accept-Encoding` (`br` > `gzip` > identity) and served
//! directly without per-request compression overhead.
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

use super::utils::if_none_match_matches;

#[derive(Embed)]
#[folder = "../../apps/web/dist"]
#[exclude = "builtin-widgets/*"]
struct Assets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentEncoding {
    Br,
    Gzip,
}

impl ContentEncoding {
    fn extension(self) -> &'static str {
        match self {
            Self::Br => ".br",
            Self::Gzip => ".gz",
        }
    }

    fn header_value(self) -> &'static str {
        match self {
            Self::Br => "br",
            Self::Gzip => "gzip",
        }
    }

    fn etag_suffix(self) -> &'static str {
        match self {
            Self::Br => "-br",
            Self::Gzip => "-gz",
        }
    }
}

pub async fn spa_handler(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if !path.is_empty()
        && !is_precompressed_sibling(path)
        && let Some((encoding, file)) = resolve_embedded_asset(path, &headers)
    {
        return embedded_file_response(path, encoding, file, &headers);
    }
    match resolve_embedded_asset("index.html", &headers) {
        Some((encoding, file)) => embedded_file_response("index.html", encoding, file, &headers),
        None => (StatusCode::NOT_FOUND, "Frontend not embedded").into_response(),
    }
}

fn is_precompressed_sibling(path: &str) -> bool {
    path.ends_with(".br") || path.ends_with(".gz")
}

fn cache_control_for(path: &str) -> &'static str {
    if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else if path.starts_with("runtime/") {
        "no-cache, no-store, must-revalidate"
    } else {
        "public, max-age=60"
    }
}

fn format_etag(sha256: [u8; 32], encoding: Option<ContentEncoding>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let suffix = encoding.map_or("", ContentEncoding::etag_suffix);
    let mut out = String::with_capacity(2 + 32 + suffix.len());
    out.push('"');
    for &byte in &sha256[..16] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out.push_str(suffix);
    out.push('"');
    out
}

/// Negotiate preferred pre-compressed encodings from `Accept-Encoding` per
/// RFC 9110 §12.5.3, breaking equal-quality ties as `br` > `gzip`.
fn preferred_encodings(headers: &HeaderMap) -> [Option<ContentEncoding>; 2] {
    let mut br_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;
    let mut wildcard_q: Option<f32> = None;

    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';');
            let Some(coding_raw) = parts.next() else {
                continue;
            };
            let coding = coding_raw.trim();
            if coding.is_empty() {
                continue;
            }
            let mut q = 1.0_f32;
            for param in parts {
                let param = param.trim();
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    q = v
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                        .unwrap_or(0.0);
                }
            }

            if coding.eq_ignore_ascii_case("br") {
                br_q = Some(q);
            } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip")
            {
                gzip_q = Some(gzip_q.map_or(q, |prev| prev.max(q)));
            } else if coding == "*" {
                wildcard_q = Some(q);
            }
        }
    }

    let br_eff = br_q.or(wildcard_q).unwrap_or(0.0);
    let gzip_eff = gzip_q.or(wildcard_q).unwrap_or(0.0);

    match (br_eff > 0.0, gzip_eff > 0.0) {
        (true, true) => {
            if gzip_eff > br_eff {
                [Some(ContentEncoding::Gzip), Some(ContentEncoding::Br)]
            } else {
                [Some(ContentEncoding::Br), Some(ContentEncoding::Gzip)]
            }
        }
        (true, false) => [Some(ContentEncoding::Br), None],
        (false, true) => [Some(ContentEncoding::Gzip), None],
        (false, false) => [None, None],
    }
}

fn resolve_embedded_asset(
    path: &str,
    headers: &HeaderMap,
) -> Option<(Option<ContentEncoding>, rust_embed::EmbeddedFile)> {
    for candidate in preferred_encodings(headers).into_iter().flatten() {
        let compressed_path = format!("{path}{}", candidate.extension());
        if let Some(compressed) = Assets::get(&compressed_path) {
            return Some((Some(candidate), compressed));
        }
    }
    Assets::get(path).map(|raw| (None, raw))
}

fn embedded_file_response(
    path: &str,
    encoding: Option<ContentEncoding>,
    served_file: rust_embed::EmbeddedFile,
    req_headers: &HeaderMap,
) -> Response {
    let etag = format_etag(served_file.metadata.sha256_hash(), encoding);
    let cache_control = cache_control_for(path);

    if if_none_match_matches(req_headers, &etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, cache_control)
            .header(header::VARY, "Accept-Encoding")
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ETAG, etag)
        .header(header::VARY, "Accept-Encoding");
    if let Some(enc) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, enc.header_value());
    }

    builder
        .body(Body::from(served_file.data))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_ae(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, value.parse().unwrap());
        h
    }

    #[test]
    fn preferred_encodings_prefers_br_over_gzip_on_tie() {
        assert_eq!(
            preferred_encodings(&headers_with_ae("gzip, deflate, br, zstd")),
            [Some(ContentEncoding::Br), Some(ContentEncoding::Gzip)]
        );
        assert_eq!(
            preferred_encodings(&headers_with_ae("br, gzip, deflate")),
            [Some(ContentEncoding::Br), Some(ContentEncoding::Gzip)]
        );
    }

    #[test]
    fn preferred_encodings_respects_q_values_and_zero_rejection() {
        assert_eq!(
            preferred_encodings(&headers_with_ae("gzip;q=1.0, br;q=0.5")),
            [Some(ContentEncoding::Gzip), Some(ContentEncoding::Br)]
        );
        assert_eq!(
            preferred_encodings(&headers_with_ae("br;q=0, gzip")),
            [Some(ContentEncoding::Gzip), None]
        );
        assert_eq!(
            preferred_encodings(&headers_with_ae("br;q=0, *")),
            [Some(ContentEncoding::Gzip), None]
        );
        assert_eq!(
            preferred_encodings(&headers_with_ae("identity")),
            [None, None]
        );
        assert_eq!(preferred_encodings(&HeaderMap::new()), [None, None]);
    }

    #[test]
    fn format_etag_encodes_sha_and_encoding_suffix() {
        let sha = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            format_etag(sha, None),
            "\"0123456789abcdeffedcba9876543210\""
        );
        assert_eq!(
            format_etag(sha, Some(ContentEncoding::Br)),
            "\"0123456789abcdeffedcba9876543210-br\""
        );
        assert_eq!(
            format_etag(sha, Some(ContentEncoding::Gzip)),
            "\"0123456789abcdeffedcba9876543210-gz\""
        );
    }

    #[tokio::test]
    async fn spa_handler_negotiates_precompressed_and_returns_304() {
        let Some(_) = Assets::get("index.html") else {
            // Cold build without dist artifacts; handler must return 404 cleanly.
            let resp = spa_handler("/".parse().unwrap(), HeaderMap::new()).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
            return;
        };

        let resp_br = spa_handler("/".parse().unwrap(), headers_with_ae("gzip, deflate, br")).await;
        assert_eq!(resp_br.status(), StatusCode::OK);
        assert_eq!(
            resp_br.headers().get(header::VARY).unwrap(),
            "Accept-Encoding"
        );
        let etag = resp_br
            .headers()
            .get(header::ETAG)
            .expect("ETag must be present")
            .to_str()
            .unwrap()
            .to_string();

        if Assets::get("index.html.br").is_some() {
            assert_eq!(
                resp_br.headers().get(header::CONTENT_ENCODING).unwrap(),
                "br"
            );
            assert!(etag.ends_with("-br\""));
        }

        // Matching If-None-Match returns 304 Not Modified with ETag, Cache-Control, Vary.
        let mut cond_headers = headers_with_ae("gzip, deflate, br");
        cond_headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let resp_304 = spa_handler("/".parse().unwrap(), cond_headers).await;
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            resp_304.headers().get(header::ETAG).unwrap().to_str().unwrap(),
            etag
        );
        assert!(resp_304.headers().contains_key(header::CACHE_CONTROL));
        assert_eq!(
            resp_304.headers().get(header::VARY).unwrap(),
            "Accept-Encoding"
        );

        // Gzip negotiation when br is not offered.
        let resp_gz = spa_handler("/".parse().unwrap(), headers_with_ae("gzip")).await;
        assert_eq!(resp_gz.status(), StatusCode::OK);
        if Assets::get("index.html.gz").is_some() {
            assert_eq!(
                resp_gz.headers().get(header::CONTENT_ENCODING).unwrap(),
                "gzip"
            );
            assert!(resp_gz.headers().get(header::ETAG).unwrap().to_str().unwrap().ends_with("-gz\""));
        }

        // Identity when no Accept-Encoding is sent.
        let resp_id = spa_handler("/".parse().unwrap(), HeaderMap::new()).await;
        assert_eq!(resp_id.status(), StatusCode::OK);
        assert!(!resp_id.headers().contains_key(header::CONTENT_ENCODING));
    }

    #[tokio::test]
    async fn spa_handler_does_not_compress_woff2_or_png() {
        for candidate in Assets::iter() {
            let name = candidate.as_ref();
            if name.ends_with(".woff2") || name.ends_with(".png") {
                let uri: Uri = format!("/{name}").parse().unwrap();
                let resp = spa_handler(uri, headers_with_ae("br, gzip, deflate")).await;
                assert_eq!(resp.status(), StatusCode::OK);
                assert!(
                    !resp.headers().contains_key(header::CONTENT_ENCODING),
                    "already-compressed asset {name} must not have Content-Encoding"
                );
                assert!(resp.headers().contains_key(header::ETAG));
                return;
            }
        }
    }
}
