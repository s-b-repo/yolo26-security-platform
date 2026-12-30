use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::error::AuthError;

/// Minimum length for `SOC_PASSWORD` (Basic authentication for operator routes).
pub const MIN_SOC_PASSWORD_LEN: usize = 24;

/// Minimum length for `INGEST_TOKEN` (Bearer authentication for machine ingest routes).
pub const MIN_INGEST_TOKEN_LEN: usize = 32;

/// Maximum accepted length of an `Authorization` header.
pub const MAX_AUTH_HEADER_LEN: usize = 4096;

/// Constant-time comparison of two secrets via their SHA-256 digests.
///
/// Comparing fixed-size SHA-256 digests with [`subtle::ConstantTimeEq`] prevents both
/// byte-prefix timing leaks and secret-length timing leaks.
pub fn constant_time_eq_sha256(actual: &str, expected: &str) -> bool {
    let a = Sha256::digest(actual.as_bytes());
    let b = Sha256::digest(expected.as_bytes());
    bool::from(a.as_slice().ct_eq(b.as_slice()))
}

/// Validates and normalizes `APP_ORIGIN` (e.g., `https://soc.example.com`).
///
/// Mirrors `src/proxy.ts`:
/// - Empty / whitespace-only input returns `Ok(None)`.
/// - Otherwise must parse as an `http` or `https` URL with a host, no credentials,
///   no path (except optional trailing slashes), no query, and no fragment, such that
///   the WHATWG canonical origin equals `trimmed.trim_end_matches('/')`.
pub fn normalize_app_origin(raw: &str) -> Result<Option<String>, AuthError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let parsed = Url::parse(trimmed).map_err(|_| AuthError::ServiceNotConfigured)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err(AuthError::ServiceNotConfigured);
    }

    let canonical = parsed.origin().ascii_serialization();
    let stripped = trimmed.trim_end_matches('/');
    if canonical != stripped {
        return Err(AuthError::ServiceNotConfigured);
    }

    Ok(Some(canonical))
}

/// Validated operator authentication configuration (HTTP Basic + CSRF Origin enforcement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorAuthConfig {
    pub username: String,
    pub password: String,
    pub app_origin: Option<String>,
    pub production: bool,
}

impl OperatorAuthConfig {
    /// Builds and validates operator authentication configuration from environment values.
    ///
    /// Returns [`AuthError::ServiceNotConfigured`] (HTTP 503) when:
    /// - `username` is missing or empty,
    /// - `password` is missing or shorter than 24 characters,
    /// - `raw_origin` is non-empty and invalid,
    /// - `production` is `true` and `app_origin` is missing or does not start with `https://`.
    pub fn from_parts(
        username: Option<&str>,
        password: Option<&str>,
        raw_origin: Option<&str>,
        production: bool,
    ) -> Result<Self, AuthError> {
        let username = username.unwrap_or_default();
        let password = password.unwrap_or_default();
        let raw_origin = raw_origin.unwrap_or_default();

        if username.is_empty() || password.chars().count() < MIN_SOC_PASSWORD_LEN {
            return Err(AuthError::ServiceNotConfigured);
        }

        let app_origin = normalize_app_origin(raw_origin)?;

        if production
            && !app_origin
                .as_deref()
                .is_some_and(|origin| origin.starts_with("https://"))
        {
            return Err(AuthError::ServiceNotConfigured);
        }

        Ok(Self {
            username: username.to_string(),
            password: password.to_string(),
            app_origin,
            production,
        })
    }
}

/// Verifies an operator HTTP `Basic` `Authorization` header in constant time.
///
/// On success, returns the authenticated username.
pub fn verify_basic_auth<'a>(
    config: &'a OperatorAuthConfig,
    auth_header: Option<&str>,
) -> Result<&'a str, AuthError> {
    let mut decoded_credentials = String::new();
    if let Some(header) = auth_header {
        if header.len() <= MAX_AUTH_HEADER_LEN {
            if let Some(encoded) = header.strip_prefix("Basic ") {
                if let Ok(bytes) = BASE64_STANDARD.decode(encoded.as_bytes()) {
                    if let Ok(text) = String::from_utf8(bytes) {
                        decoded_credentials = text;
                    }
                }
            }
        }
    }

    let expected = format!("{}:{}", config.username, config.password);
    if !constant_time_eq_sha256(&decoded_credentials, &expected) {
        return Err(AuthError::Unauthorized("authentication required"));
    }

    Ok(config.username.as_str())
}

/// Enforces same-origin CSRF checks, `Sec-Fetch-Site`, and `application/json` content type
/// on state-changing operator requests (non-`GET`/`HEAD`/`OPTIONS`).
pub fn verify_operator_mutation(
    config: &OperatorAuthConfig,
    method: &str,
    request_origin: Option<&str>,
    fallback_request_origin: &str,
    sec_fetch_site: Option<&str>,
    content_type: Option<&str>,
) -> Result<(), AuthError> {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return Ok(());
    }

    let expected_origin = config
        .app_origin
        .as_deref()
        .unwrap_or(fallback_request_origin);

    if request_origin != Some(expected_origin)
        || sec_fetch_site.is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
    {
        return Err(AuthError::CrossOriginDenied);
    }

    if method != "DELETE" {
        let media_type = content_type
            .and_then(|ct| ct.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase());
        if media_type.as_deref() != Some("application/json") {
            return Err(AuthError::UnsupportedMediaType);
        }
    }

    Ok(())
}

/// Verifies machine-to-machine `Bearer` ingest authentication in constant time.
///
/// Mirrors `authorizeIngest` in `src/lib/ingest-auth.ts`:
/// - Configured token must be at least 32 characters (else HTTP 503).
/// - `Authorization` header must be `<= 4096` bytes and constant-time match `Bearer <token>` (else HTTP 401).
/// - Any browser `Origin` header is rejected (HTTP 403 `machine endpoint only`).
pub fn verify_ingest_auth(
    configured_token: Option<&str>,
    auth_header: Option<&str>,
    origin_header: Option<&str>,
) -> Result<(), AuthError> {
    let token = match configured_token {
        Some(t) if t.chars().count() >= MIN_INGEST_TOKEN_LEN => t,
        _ => return Err(AuthError::IngestNotConfigured),
    };

    let actual = auth_header.unwrap_or_default();
    let expected = format!("Bearer {token}");
    if actual.len() > MAX_AUTH_HEADER_LEN || !constant_time_eq_sha256(actual, &expected) {
        return Err(AuthError::Unauthorized("unauthorized"));
    }

    if origin_header.is_some() {
        return Err(AuthError::MachineEndpointOnly);
    }

    Ok(())
}

/// Validates a trusted operator actor string (e.g. from authenticated principal),
/// falling back to `"op.shift-lead"` if empty, too long, or containing control chars.
pub fn sanitize_actor(raw: Option<&str>) -> String {
    if let Some(value) = raw {
        let trimmed = value.trim();
        let len = trimmed.chars().count();
        if (1..=128).contains(&len) && !trimmed.chars().any(|c| c.is_control()) {
            return trimmed.to_string();
        }
    }
    "op.shift-lead".to_string()
}
