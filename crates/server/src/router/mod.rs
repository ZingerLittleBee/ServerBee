pub mod api;
mod static_files;
pub mod utils;
pub mod ws;

use std::sync::Arc;

use axum::Router;
use axum::body::HttpBody;
use axum::http::{HeaderValue, Request, Response, header};
use tower_http::compression::{CompressionLayer, DefaultPredicate, Predicate};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::openapi::ApiDoc;
use crate::state::AppState;

/// Predicate for dynamic API/docs compression: defers to `DefaultPredicate`
/// (which skips responses <= 32 bytes, `image/*`, gRPC, and SSE) while also
/// skipping responses that already carry `Content-Encoding` or already-compressed
/// binary formats (`.woff2`, `.woff`, `.zip`, `.gz`, `.zst`, `video/*`, `audio/*`).
#[derive(Clone, Default)]
struct ApiCompressionPredicate {
    default: DefaultPredicate,
}

impl Predicate for ApiCompressionPredicate {
    fn should_compress<B>(&self, response: &Response<B>) -> bool
    where
        B: HttpBody,
    {
        if response.headers().contains_key(header::CONTENT_ENCODING) {
            return false;
        }
        if let Some(ct) = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            let mime = ct.split(';').next().unwrap_or("").trim();
            if mime.eq_ignore_ascii_case("font/woff2")
                || mime.eq_ignore_ascii_case("font/woff")
                || mime.eq_ignore_ascii_case("application/zip")
                || mime.eq_ignore_ascii_case("application/gzip")
                || mime.eq_ignore_ascii_case("application/x-gzip")
                || mime.eq_ignore_ascii_case("application/zstd")
                || mime.starts_with("video/")
                || mime.starts_with("audio/")
            {
                return false;
            }
        }
        self.default.should_compress(response)
    }
}

pub fn create_router(state: Arc<AppState>) -> Router {
    let ws_routes = Router::new()
        .nest("/api", ws::agent::router())
        .nest("/api", ws::browser::router())
        .nest("/api", ws::terminal::router())
        .nest("/api", ws::docker_logs::router());

    let api_and_docs_routes = Router::new()
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .route(
            "/.well-known/serverbee",
            axum::routing::get(api::tailscale::well_known_serverbee),
        )
        .nest("/api", api::router(state.clone()))
        .route(
            "/api/{*path}",
            axum::routing::any(|| async { axum::http::StatusCode::NOT_FOUND }),
        )
        .merge(SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", ApiDoc::openapi()))
        .layer(CompressionLayer::new().compress_when(ApiCompressionPredicate::default()));

    Router::new()
        .merge(api_and_docs_routes)
        .merge(ws_routes)
        // Embedded SPA static assets negotiate build-time .br/.gz directly in
        // `spa_handler` and intentionally bypass live `CompressionLayer`.
        .fallback(static_files::spa_handler)
        // Security headers
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            axum::http::header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::HeaderName::from_static("x-permitted-cross-domain-policies"),
            HeaderValue::from_static("none"),
        ))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    path = %request.uri().path()
                )
            }),
        )
        .with_state(state)
}

pub fn create_tailscale_knock_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/.well-known/serverbee",
            axum::routing::get(api::tailscale::well_known_serverbee),
        )
        .route(
            "/api/agent/tailscale-knock",
            axum::routing::post(api::agent::tailscale_knock),
        )
        .route(
            "/api/agent/tailscale-knock/{knock_id}/wait",
            axum::routing::get(api::agent::tailscale_knock_wait),
        )
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    path = %request.uri().path()
                )
            }),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::StatusCode;

    #[test]
    fn api_compression_predicate_skips_precompressed_and_binary_formats() {
        let pred = ApiCompressionPredicate::default();

        // Compressible JSON response > 32 bytes should be compressed.
        let json_resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{\"data\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}"))
            .unwrap();
        assert!(pred.should_compress(&json_resp));

        // Response already carrying Content-Encoding must never be re-compressed.
        let encoded_resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_ENCODING, "br")
            .body(Body::from("{\"data\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}"))
            .unwrap();
        assert!(!pred.should_compress(&encoded_resp));

        // Already-compressed binary formats must not be re-compressed.
        for mime in [
            "font/woff2",
            "font/woff",
            "image/png",
            "image/webp",
            "application/zip",
            "application/gzip",
        ] {
            let resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .body(Body::from(vec![0u8; 1024]))
                .unwrap();
            assert!(
                !pred.should_compress(&resp),
                "predicate must skip already-compressed mime {mime}"
            );
        }
    }
}
