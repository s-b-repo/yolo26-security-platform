use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use soc_core::SocStore;

use crate::config::ServerConfig;
use crate::error::ApiError;
use crate::state::AppState;

pub const INDEX_HTML: &[u8] = include_bytes!("../../../web/index.html");
pub const STYLES_CSS: &[u8] = include_bytes!("../../../web/styles.css");
pub const APP_JS: &[u8] = include_bytes!("../../../web/app.js");
pub const LOGO_SVG: &[u8] = include_bytes!("../../../web/logo.svg");
pub const SCHEMA_JSON: &[u8] =
    include_bytes!("../../../spec/yolo26-security-platform.schema.json");
pub const ARCHITECTURE_JSON: &[u8] =
    include_bytes!("../../../spec/yolo26-security-platform.json");

static INDEX_ETAG: OnceLock<String> = OnceLock::new();
static STYLES_ETAG: OnceLock<String> = OnceLock::new();
static APP_JS_ETAG: OnceLock<String> = OnceLock::new();
static LOGO_ETAG: OnceLock<String> = OnceLock::new();
static SCHEMA_ETAG: OnceLock<String> = OnceLock::new();
static ARCHITECTURE_ETAG: OnceLock<String> = OnceLock::new();

/// Computes a strong RFC 9110 SHA-256 ETag (`"sha256-<64-hex>"`) for an asset payload.
pub fn compute_etag(bytes: &[u8]) -> String {
    let digest = soc_core::model_sha256_bytes(bytes);
    let hex_part = digest.strip_prefix("sha256:").unwrap_or(&digest);
    format!("\"sha256-{hex_part}\"")
}

/// Evaluates HTTP `If-None-Match` headers against `current_etag` using RFC 9110 weak comparison.
///
/// Supports wildcard `*`, multiple `If-None-Match` header lines, comma-separated tag lists
/// (quote-aware), and weak `W/"..."` entity tags.
pub fn matches_if_none_match(headers: &HeaderMap, current_etag: &str) -> bool {
    let current_opaque = strip_weak_prefix(current_etag.trim());

    for header_val in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for token in split_etag_list(raw) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "*" {
                return true;
            }
            if strip_weak_prefix(trimmed) == current_opaque {
                return true;
            }
        }
    }

    false
}

fn strip_weak_prefix(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

/// Splits a comma-separated `If-None-Match` header value without splitting commas inside quotes.
fn split_etag_list(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                in_quotes = !in_quotes;
                i += 1;
            }
            b',' if !in_quotes => {
                parts.push(&raw[start..i]);
                i += 1;
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }
    if start <= raw.len() {
        parts.push(&raw[start..]);
    }
    parts
}

fn build_asset_response(
    req_headers: &HeaderMap,
    body: Bytes,
    etag: &str,
    content_type: &'static str,
) -> Response {
    let etag_val =
        HeaderValue::from_str(etag).unwrap_or_else(|_| HeaderValue::from_static("\"\""));

    if matches_if_none_match(req_headers, etag) {
        return (
            StatusCode::NOT_MODIFIED,
            [(header::ETAG, etag_val)],
            Body::empty(),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::ETAG, etag_val),
        ],
        body,
    )
        .into_response()
}

fn serve_embedded_asset(
    req_headers: &HeaderMap,
    embedded: &'static [u8],
    etag_cache: &OnceLock<String>,
    content_type: &'static str,
) -> Response {
    let etag = etag_cache.get_or_init(|| compute_etag(embedded));
    build_asset_response(req_headers, Bytes::from_static(embedded), etag, content_type)
}

async fn serve_web_asset(
    config: &ServerConfig,
    req_headers: &HeaderMap,
    filename: &str,
    embedded: &'static [u8],
    etag_cache: &OnceLock<String>,
    content_type: &'static str,
) -> Result<Response, ApiError> {
    if let Some(ref web_dir) = config.web_dir {
        let path = web_dir.join(filename);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let etag = compute_etag(&bytes);
                return Ok(build_asset_response(
                    req_headers,
                    Bytes::from(bytes),
                    &etag,
                    content_type,
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "failed to read web override asset");
                return Err(ApiError::internal("internal server error"));
            }
        }
    }

    Ok(serve_embedded_asset(
        req_headers,
        embedded,
        etag_cache,
        content_type,
    ))
}

pub async fn index_html<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_web_asset(
        &state.config,
        &headers,
        "index.html",
        INDEX_HTML,
        &INDEX_ETAG,
        "text/html; charset=utf-8",
    )
    .await
}

pub async fn styles_css<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_web_asset(
        &state.config,
        &headers,
        "styles.css",
        STYLES_CSS,
        &STYLES_ETAG,
        "text/css; charset=utf-8",
    )
    .await
}

pub async fn app_js<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_web_asset(
        &state.config,
        &headers,
        "app.js",
        APP_JS,
        &APP_JS_ETAG,
        "application/javascript; charset=utf-8",
    )
    .await
}

pub async fn logo_svg<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_web_asset(
        &state.config,
        &headers,
        "logo.svg",
        LOGO_SVG,
        &LOGO_ETAG,
        "image/svg+xml",
    )
    .await
}

pub async fn schema_json(headers: HeaderMap) -> Response {
    serve_embedded_asset(
        &headers,
        SCHEMA_JSON,
        &SCHEMA_ETAG,
        "application/json; charset=utf-8",
    )
}

pub fn architecture_json(headers: &HeaderMap) -> Response {
    serve_embedded_asset(
        headers,
        ARCHITECTURE_JSON,
        &ARCHITECTURE_ETAG,
        "application/json; charset=utf-8",
    )
}
