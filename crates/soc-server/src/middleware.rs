use axum::extract::{Request, State};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use soc_core::{
    sanitize_actor, verify_basic_auth, verify_ingest_auth, verify_operator_mutation, ApiErrorBody,
    AuthError, SocStore,
};

use crate::state::AppState;

/// Trusted authenticated operator username attached by [`auth_middleware`].
///
/// Always derived from the verified `SOC_USERNAME` credential — never from client headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedUser(pub String);

pub const CSP_VALUE: &str = "default-src 'self'; img-src 'self' https: http: data:; style-src 'self'; script-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'self'";
pub const PERMISSIONS_POLICY_VALUE: &str = "camera=(), microphone=(), geolocation=()";
pub const HSTS_VALUE: &str = "max-age=31536000";
pub const WWW_AUTHENTICATE_VALUE: &str = "Basic realm=\"SOC\", charset=\"UTF-8\"";

const X_SOC_USER_HEADER: HeaderName = HeaderName::from_static("x-soc-user");
const PERMISSIONS_POLICY_HEADER: HeaderName = HeaderName::from_static("permissions-policy");
const SEC_FETCH_SITE_HEADER: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Attaches hardened security response headers to EVERY HTTP response,
/// including error responses (`401`, `403`, `404`, `413`, `415`, `500`, `503`).
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        PERMISSIONS_POLICY_HEADER,
        HeaderValue::from_static(PERMISSIONS_POLICY_VALUE),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP_VALUE),
    );
    res
}

/// Returns `true` for machine-to-machine ingest routes (`/api/ingest` and `/api/ingest/*`).
pub fn is_ingest_path(path: &str) -> bool {
    path == "/api/ingest" || path.starts_with("/api/ingest/")
}

/// Enforces authentication, CSRF origin checks, `Sec-Fetch-Site`, and JSON `Content-Type`
/// across both machine ingest routes and operator UI/API routes.
pub async fn auth_middleware<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    mut req: Request,
    next: Next,
) -> Response {
    // Always strip any client-spoofed x-soc-user header immediately.
    req.headers_mut().remove(&X_SOC_USER_HEADER);

    if is_ingest_path(req.uri().path()) {
        let auth_header = single_str_header(&req, &header::AUTHORIZATION);
        let origin_present = if req.headers().contains_key(header::ORIGIN) {
            Some(
                req.headers()
                    .get(header::ORIGIN)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or(""),
            )
        } else {
            None
        };

        if let Err(err) = verify_ingest_auth(
            state.config.ingest_token.as_deref(),
            auth_header,
            origin_present,
        ) {
            return ingest_auth_error(err);
        }

        let mut res = next.run(req).await;
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return res;
    }

    let auth_cfg = match &state.config.operator_auth {
        Ok(cfg) => cfg,
        Err(err) => return operator_auth_error(err.clone()),
    };

    let auth_header = single_str_header(&req, &header::AUTHORIZATION);
    let username = match verify_basic_auth(auth_cfg, auth_header) {
        Ok(user) => user,
        Err(err) => return operator_auth_error(err),
    };

    let request_origin = single_str_header(&req, &header::ORIGIN);
    let sec_fetch_site = sec_fetch_site_header(&req);
    let content_type = single_str_header(&req, &header::CONTENT_TYPE);
    let fallback_origin = fallback_request_origin(&req);

    if let Err(err) = verify_operator_mutation(
        auth_cfg,
        req.method().as_str(),
        request_origin,
        &fallback_origin,
        sec_fetch_site,
        content_type,
    ) {
        return operator_auth_error(err);
    }

    let actor = sanitize_actor(Some(username));
    req.extensions_mut().insert(AuthenticatedUser(actor));

    let mut res = next.run(req).await;
    if !res.headers().contains_key(header::CACHE_CONTROL) {
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    if auth_cfg.production {
        res.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static(HSTS_VALUE),
        );
    }
    res
}

fn single_str_header<'a>(req: &'a Request, name: &HeaderName) -> Option<&'a str> {
    let mut values = req.headers().get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

fn sec_fetch_site_header<'a>(req: &'a Request) -> Option<&'a str> {
    let mut first_val: Option<&'a str> = None;
    for value in req.headers().get_all(&SEC_FETCH_SITE_HEADER) {
        match value.to_str() {
            Ok(s) => {
                if s.eq_ignore_ascii_case("cross-site") {
                    return Some("cross-site");
                }
                if first_val.is_none() {
                    first_val = Some(s);
                }
            }
            Err(_) => return Some("cross-site"),
        }
    }
    first_val
}

fn fallback_request_origin(req: &Request) -> String {
    if let (Some(scheme), Some(authority)) = (req.uri().scheme_str(), req.uri().authority()) {
        return format_normalized_origin(scheme, authority.as_str());
    }
    if let Some(host) = single_str_header(req, &header::HOST) {
        let trimmed = host.trim();
        if !trimmed.is_empty() && !trimmed.chars().any(|c| c.is_whitespace() || c == '/') {
            let scheme = req.uri().scheme_str().unwrap_or("http");
            return format_normalized_origin(scheme, trimmed);
        }
    }
    String::new()
}

fn format_normalized_origin(scheme: &str, authority: &str) -> String {
    let lower_scheme = scheme.to_ascii_lowercase();
    let lower_auth = authority.to_ascii_lowercase();
    let clean_auth = match lower_scheme.as_str() {
        "http" => lower_auth.strip_suffix(":80").unwrap_or(&lower_auth),
        "https" => lower_auth.strip_suffix(":443").unwrap_or(&lower_auth),
        _ => &lower_auth,
    };
    format!("{lower_scheme}://{clean_auth}")
}

fn ingest_auth_error(err: AuthError) -> Response {
    let status = StatusCode::from_u16(err.status_code()).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut res = (status, Json(ApiErrorBody::new(err.to_string()))).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn operator_auth_error(err: AuthError) -> Response {
    let status = StatusCode::from_u16(err.status_code()).unwrap_or(StatusCode::UNAUTHORIZED);
    let needs_www_auth = matches!(err, AuthError::Unauthorized(_));
    let mut res = (status, Json(ApiErrorBody::new(err.to_string()))).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if needs_www_auth {
        res.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(WWW_AUTHENTICATE_VALUE),
        );
    }
    res
}
