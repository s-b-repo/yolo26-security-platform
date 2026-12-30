use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use soc_core::{InMemoryStore, OperatorAuthConfig};
use soc_db::SqliteStore;
use soc_server::middleware::{CSP_VALUE, HSTS_VALUE, PERMISSIONS_POLICY_VALUE, WWW_AUTHENTICATE_VALUE};
use soc_server::{build_router, AppState, ServerConfig};
use tower::ServiceExt;
use uuid::Uuid;

const TEST_USER: &str = "soc-operator";
const TEST_PASS: &str = "very-strong-soc-password-at-least-24-chars!";
const TEST_ORIGIN: &str = "http://localhost:3000";
const TEST_PROD_ORIGIN: &str = "https://soc.example.com";
const TEST_INGEST_TOKEN: &str = "ingest-secret-token-with-at-least-32-characters-012345";
const TEST_MODEL_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// Minimal valid JPEG SOI + APP0 header bytes and PNG signature bytes.
const SAMPLE_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9,
];
const SAMPLE_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
    b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00,
];

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("soc-server-{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn basic_header(user: &str, pass: &str) -> String {
    format!("Basic {}", base64_encode(format!("{user}:{pass}").as_bytes()))
}

fn test_config(evidence_dir: PathBuf, production: bool) -> ServerConfig {
    let origin = if production {
        TEST_PROD_ORIGIN
    } else {
        TEST_ORIGIN
    };
    ServerConfig {
        host: "127.0.0.1".into(),
        port: 3000,
        db_path: evidence_dir.join("test.db"),
        evidence_dir,
        web_dir: None,
        operator_auth: OperatorAuthConfig::from_parts(
            Some(TEST_USER),
            Some(TEST_PASS),
            Some(origin),
            production,
        ),
        ingest_token: Some(TEST_INGEST_TOKEN.into()),
        production,
        camera_degraded_secs: 30,
        camera_offline_secs: 90,
        retention_days: None,
        allow_private_webhooks: false,
        allow_private_http_streams: false,
    }
}

fn assert_security_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get("permissions-policy")
            .and_then(|v| v.to_str().ok()),
        Some(PERMISSIONS_POLICY_VALUE)
    );
    assert_eq!(
        headers
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some(CSP_VALUE)
    );
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).expect("valid JSON response")
}

fn operator_get(uri: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
        .body(Body::empty())
        .unwrap()
}

fn operator_json(method: Method, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
        .header(header::ORIGIN, TEST_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn operator_delete(uri: &str) -> Request<Body> {
    Request::builder()
        .method(Method::DELETE)
        .uri(uri)
        .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
        .header(header::ORIGIN, TEST_ORIGIN)
        .body(Body::empty())
        .unwrap()
}

fn ingest_json(uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

// ─── 1. Zero Simulator, Empty Boot & Health ─────────────────────────────────

#[tokio::test]
async fn simulator_routes_return_404_and_fresh_store_starts_empty() {
    let tmp = TempDir::new("empty");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    // GET /api/simulator -> 404
    let resp = app.clone().oneshot(operator_get("/api/simulator")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_security_headers(resp.headers());
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let body = read_json(resp).await;
    assert_eq!(body["error"], "not found");

    // POST /api/simulator -> 404
    let resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/simulator",
            json!({ "action": "start" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_security_headers(resp.headers());

    // GET /api/health
    let resp = app.clone().oneshot(operator_get("/api/health")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_security_headers(resp.headers());
    let health = read_json(resp).await;
    assert_eq!(health, json!({ "ok": true, "service": "yolo26-soc-server" }));

    // Fresh store starts completely empty
    let resp = app.clone().oneshot(operator_get("/api/dashboard")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let dash = read_json(resp).await;
    assert_eq!(dash["cameras"]["total"], 0);
    assert_eq!(dash["tracks"]["active"], 0);
    assert_eq!(dash["events"]["last24h"], 0);
    assert_eq!(dash["systemLogs"].as_array().unwrap().len(), 0);
    assert!(dash["activeModel"].is_null());

    // GET /api/ingest/cameras returns 404 when no cameras exist
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/ingest/cameras")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_security_headers(resp.headers());
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

// ─── 2. Security Middleware: Auth, 503, 401, 403 CSRF, 415, HSTS ────────────

#[tokio::test]
async fn security_middleware_enforces_auth_csrf_content_type_and_hsts() {
    let tmp = TempDir::new("security");
    let store = Arc::new(InMemoryStore::new());

    // Unconfigured operator auth (password too short) -> 503 with security headers
    let bad_cfg = ServerConfig {
        operator_auth: OperatorAuthConfig::from_parts(Some(TEST_USER), Some("short"), None, false),
        ingest_token: Some("too-short".into()),
        ..test_config(tmp.path().clone(), false)
    };
    let unconfigured = build_router(AppState::new(Arc::clone(&store), bad_cfg));

    let resp = unconfigured
        .clone()
        .oneshot(operator_get("/api/health"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_security_headers(resp.headers());
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Unconfigured ingest token (< 32 chars) -> 503 with security headers
    let resp = unconfigured
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/ingest/cameras")
                .header(header::AUTHORIZATION, "Bearer too-short")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_security_headers(resp.headers());

    // Production without https:// APP_ORIGIN -> 503
    let prod_bad_origin = ServerConfig {
        operator_auth: OperatorAuthConfig::from_parts(
            Some(TEST_USER),
            Some(TEST_PASS),
            Some("http://soc.example.com"),
            true,
        ),
        ..test_config(tmp.path().clone(), true)
    };
    let prod_unconfigured = build_router(AppState::new(Arc::clone(&store), prod_bad_origin));
    let resp = prod_unconfigured
        .oneshot(operator_get("/api/health"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_security_headers(resp.headers());

    // Valid non-production app
    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));

    // Missing Basic Auth -> 401 + WWW-Authenticate
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_security_headers(resp.headers());
    assert_eq!(
        resp.headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some(WWW_AUTHENTICATE_VALUE)
    );
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Non-production valid request -> no HSTS header
    let resp = app.clone().oneshot(operator_get("/api/health")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get(header::STRICT_TRANSPORT_SECURITY).is_none());

    // CSRF: missing Origin -> 403
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_security_headers(resp.headers());

    // CSRF: wrong Origin -> 403
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // CSRF: Sec-Fetch-Site: cross-site -> 403 even with matching Origin
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_ORIGIN)
                .header("sec-fetch-site", "cross-site")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Content-Type: non-JSON on POST -> 415
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_ORIGIN)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_security_headers(resp.headers());

    // Ingest auth: missing token -> 401 without WWW-Authenticate Basic
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ingest")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_security_headers(resp.headers());
    assert!(resp.headers().get(header::WWW_AUTHENTICATE).is_none());

    // Ingest auth: browser Origin header -> 403 machine endpoint only
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ingest")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::ORIGIN, TEST_ORIGIN)
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_security_headers(resp.headers());

    // Production mode with https:// APP_ORIGIN -> sets HSTS header
    let prod_app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), true),
    ));
    let resp = prod_app.oneshot(operator_get("/api/health")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .and_then(|v| v.to_str().ok()),
        Some(HSTS_VALUE)
    );
}

// ─── 3. Ingest 64 KiB Body Cap (413) ────────────────────────────────────────

#[tokio::test]
async fn ingest_enforces_64kib_body_limit() {
    let tmp = TempDir::new("body-limit");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    let oversized = vec![b' '; soc_core::MAX_INGEST_BODY_BYTES + 1];
    for uri in ["/api/ingest", "/api/ingest/cameras"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(oversized.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE, "uri={uri}");
        assert_security_headers(resp.headers());
        assert_eq!(read_json(resp).await["error"], "payload too large");
    }

    // Exactly 65536 bytes is accepted by the size check (fails JSON validation -> 400, not 413)
    let mut exact = vec![b' '; soc_core::MAX_INGEST_BODY_BYTES];
    exact[0] = b'{';
    exact[soc_core::MAX_INGEST_BODY_BYTES - 1] = b'}';
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ingest")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(exact))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ─── 4. Static UI Assets, Spec & SOC_WEB_DIR Override ───────────────────────

#[tokio::test]
async fn static_assets_architecture_and_web_dir_override() {
    let tmp = TempDir::new("static");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));

    let checks = [
        ("/", "text/html; charset=utf-8"),
        ("/styles.css", "text/css; charset=utf-8"),
        ("/app.js", "application/javascript; charset=utf-8"),
        ("/logo.svg", "image/svg+xml"),
        (
            "/spec/yolo26-security-platform.schema.json",
            "application/json; charset=utf-8",
        ),
        ("/api/architecture", "application/json; charset=utf-8"),
    ];

    for (path, expected_ct) in checks {
        let resp = app.clone().oneshot(operator_get(path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
        assert_security_headers(resp.headers());
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(expected_ct),
            "path={path}"
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(!bytes.is_empty(), "empty body for {path}");
        if expected_ct.starts_with("application/json") {
            let _: Value = serde_json::from_slice(&bytes).expect("valid json asset");
        }
    }

    // SOC_WEB_DIR override serves custom index.html and falls back for missing files
    let web_override = tmp.path().join("custom-web");
    std::fs::create_dir_all(&web_override).unwrap();
    std::fs::write(
        web_override.join("index.html"),
        b"<!doctype html><title>Custom Override</title>",
    )
    .unwrap();

    let override_cfg = ServerConfig {
        web_dir: Some(web_override),
        ..test_config(tmp.path().clone(), false)
    };
    let override_app = build_router(AppState::new(store, override_cfg));

    let resp = override_app.clone().oneshot(operator_get("/")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        body.as_ref(),
        b"<!doctype html><title>Custom Override</title>"
    );

    let css_resp = override_app.oneshot(operator_get("/styles.css")).await.unwrap();
    assert_eq!(css_resp.status(), StatusCode::OK);
    assert!(!css_resp.into_body().collect().await.unwrap().to_bytes().is_empty());
}

// ─── 5. Operator CRUD, Stream Redaction, Models & Rule Cache Invalidation ───

#[tokio::test]
async fn operator_crud_redaction_models_and_rules_cache() {
    let tmp = TempDir::new("crud");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    // Create camera with sensitive RTSP credentials -> redacted on operator API
    let secret_rtsp = "rtsp://admin:supersecret@10.0.0.15:554/stream1";
    let resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/cameras",
            json!({
                "id": "cam-01",
                "name": "Lobby Entrance",
                "location": "North Wing",
                "streamUrl": secret_rtsp,
                "fps": 25,
                "orientation": "fixed-dome",
                "modelTier": "yolo26n-edge"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = read_json(resp).await;
    assert_eq!(created["camera"]["id"], "CAM-01");
    assert_eq!(created["camera"]["streamUrl"], "");
    assert_eq!(created["camera"]["status"], "offline");
    assert!(created["camera"]["lastHeartbeat"].is_null());

    // Duplicate camera ID -> 409
    let resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/cameras",
            json!({ "id": "CAM-01", "name": "Dup" }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // Operator GET /api/cameras and /api/cameras/cam-01 redact streamUrl
    let list = read_json(app.clone().oneshot(operator_get("/api/cameras")).await.unwrap()).await;
    assert_eq!(list["cameras"][0]["streamUrl"], "");

    let detail = read_json(
        app.clone()
            .oneshot(operator_get("/api/cameras/cam-01"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(detail["camera"]["streamUrl"], "");

    // Machine GET /api/ingest/cameras exposes raw streamUrl
    let ingest_cams = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/ingest/cameras")
                    .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ingest_cams["cameras"][0]["cameraId"], "CAM-01");
    assert_eq!(ingest_cams["cameras"][0]["streamUrl"], secret_rtsp);

    // PATCH camera zones + modelTier
    let patch_resp = app
        .clone()
        .oneshot(operator_json(
            Method::PATCH,
            "/api/cameras/CAM-01",
            json!({
                "modelTier": "yolo26s-server",
                "zones": [{
                    "id": "vault-zone",
                    "name": "Vault Perimeter",
                    "type": "restricted",
                    "color": "#ef4444",
                    "polygon": [[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]
                }]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched = read_json(patch_resp).await;
    assert_eq!(patched["camera"]["modelTier"], "yolo26s-server");
    assert_eq!(patched["camera"]["zones"][0]["id"], "vault-zone");
    assert_eq!(patched["camera"]["streamUrl"], "");

    // Rules CRUD invalidates soc_core rules cache on POST, PATCH, DELETE
    let v0 = soc_core::rules_cache_version();
    let rule_resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/rules",
            json!({
                "name": "knife_watch",
                "description": "Alert on confirmed knife",
                "enabled": true,
                "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                "action": "escalate_immediately",
                "severity": "critical",
                "priority": 3
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rule_resp.status(), StatusCode::CREATED);
    let rule_id = read_json(rule_resp).await["rule"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let v1 = soc_core::rules_cache_version();
    assert!(v1 > v0, "POST /api/rules must invalidate rules cache");

    let patch_rule = app
        .clone()
        .oneshot(operator_json(
            Method::PATCH,
            &format!("/api/rules/{rule_id}"),
            json!({ "enabled": false }),
        ))
        .await
        .unwrap();
    assert_eq!(patch_rule.status(), StatusCode::OK);
    let v2 = soc_core::rules_cache_version();
    assert!(v2 > v1, "PATCH /api/rules must invalidate rules cache");

    let del_rule = app
        .clone()
        .oneshot(operator_delete(&format!("/api/rules/{rule_id}")))
        .await
        .unwrap();
    assert_eq!(del_rule.status(), StatusCode::OK);
    let v3 = soc_core::rules_cache_version();
    assert!(v3 > v2, "DELETE /api/rules must invalidate rules cache");

    // Models CRUD & atomic active promotion
    let m1 = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/models",
            json!({
                "id": "yolo26s-sec-v1",
                "variant": "yolo26s",
                "tier": "server",
                "formats": ["onnx", "tensorrt"],
                "datasetSize": 25000,
                "metrics": { "mAP50": 0.912 }
            }),
        ))
        .await
        .unwrap();
    assert_eq!(m1.status(), StatusCode::CREATED);
    assert_eq!(read_json(m1).await["model"]["status"], "shadow");

    let m2 = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/models",
            json!({
                "id": "yolo26s-sec-v2",
                "variant": "yolo26s",
                "tier": "server",
                "formats": ["onnx"]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(m2.status(), StatusCode::CREATED);

    let promote1 = app
        .clone()
        .oneshot(operator_json(
            Method::PATCH,
            "/api/models/yolo26s-sec-v1",
            json!({ "status": "active" }),
        ))
        .await
        .unwrap();
    assert_eq!(promote1.status(), StatusCode::OK);

    let promote2 = app
        .clone()
        .oneshot(operator_json(
            Method::PATCH,
            "/api/models/yolo26s-sec-v2",
            json!({ "status": "active" }),
        ))
        .await
        .unwrap();
    assert_eq!(promote2.status(), StatusCode::OK);

    let models_body =
        read_json(app.clone().oneshot(operator_get("/api/models")).await.unwrap()).await;
    assert_eq!(models_body["exportPipeline"].as_array().unwrap().len(), 5);
    let models_arr = models_body["models"].as_array().unwrap();
    let v1_model = models_arr.iter().find(|m| m["id"] == "yolo26s-sec-v1").unwrap();
    let v2_model = models_arr.iter().find(|m| m["id"] == "yolo26s-sec-v2").unwrap();
    assert_eq!(v1_model["status"], "archived");
    assert_eq!(v2_model["status"], "active");

    // Tracks pagination & status validation parity
    let bad_nan = app
        .clone()
        .oneshot(operator_get("/api/tracks?limit=NaN"))
        .await
        .unwrap();
    assert_eq!(bad_nan.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(bad_nan).await["error"], "invalid request parameters");

    let dup_limit = app
        .clone()
        .oneshot(operator_get("/api/tracks?limit=10&limit=20"))
        .await
        .unwrap();
    assert_eq!(dup_limit.status(), StatusCode::BAD_REQUEST);

    let bad_status = app
        .clone()
        .oneshot(operator_get("/api/tracks?status=bogus"))
        .await
        .unwrap();
    assert_eq!(bad_status.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(bad_status).await["error"], "invalid status");
}

// ─── 6. Full 4-Frame Ingest, Triage, Evidence Upload/Download & Camera Delete

#[tokio::test]
async fn four_frame_ingest_evidence_artifacts_and_camera_reset() {
    let tmp = TempDir::new("e2e-ingest");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    // Worker registers camera via POST /api/ingest/cameras
    let reg = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "gate-1",
                "name": "South Gate",
                "location": "Perimeter",
                "streamUrl": "rtsp://127.0.0.1:8554/gate1",
                "resolution": "1280x720",
                "fps": 15
            }),
        ))
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::CREATED);
    assert_eq!(read_json(reg).await["cameraId"], "GATE-1");

    // Reject non-RTSP streamUrl on machine registration
    let bad_reg = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "gate-2",
                "name": "Bad Scheme",
                "streamUrl": "http://127.0.0.1/stream"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(bad_reg.status(), StatusCode::BAD_REQUEST);

    // Operator creates priority-3 weapon alert rule
    let rule_resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/rules",
            json!({
                "name": "weapon_seen_only",
                "description": "4-frame confirmed knife",
                "enabled": true,
                "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                "action": "escalate_immediately",
                "severity": "critical",
                "priority": 3
            }),
        ))
        .await
        .unwrap();
    assert_eq!(rule_resp.status(), StatusCode::CREATED);

    let session_id = Uuid::new_v4().to_string();
    let base_ts = Utc::now() - Duration::seconds(2);
    let obs = json!([{
        "trackId": 7,
        "objectType": "knife",
        "confidence": 0.92,
        "bbox": { "x": 0.4, "y": 0.35, "w": 0.12, "h": 0.18 }
    }]);

    // Frames 0..=2 accumulate without firing
    for frame in 0..3u64 {
        let ts = (base_ts + Duration::milliseconds((frame as i64) * 100)).to_rfc3339();
        let resp = app
            .clone()
            .oneshot(ingest_json(
                "/api/ingest",
                json!({
                    "kind": "observations",
                    "cameraId": "GATE-1",
                    "sessionId": session_id,
                    "frameId": frame,
                    "capturedAt": ts,
                    "model": TEST_MODEL_DIGEST,
                    "observations": obs
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;
        assert_eq!(body["ok"], true);
        assert_eq!(body["activeTracks"], 1);
        assert_eq!(body["eventsFired"].as_array().unwrap().len(), 0);
    }

    // Duplicate frame 2 -> 409
    let dup = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest",
            json!({
                "kind": "observations",
                "cameraId": "GATE-1",
                "sessionId": session_id,
                "frameId": 2,
                "capturedAt": (base_ts + Duration::milliseconds(250)).to_rfc3339(),
                "model": TEST_MODEL_DIGEST,
                "observations": obs
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::CONFLICT);

    // Frame 3 triggers confirmation (4 consecutive frames)
    let fourth = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest",
            json!({
                "kind": "observations",
                "cameraId": "GATE-1",
                "sessionId": session_id,
                "frameId": 3,
                "capturedAt": (base_ts + Duration::milliseconds(300)).to_rfc3339(),
                "model": TEST_MODEL_DIGEST,
                "observations": obs
            }),
        ))
        .await
        .unwrap();
    assert_eq!(fourth.status(), StatusCode::OK);
    let fourth_body = read_json(fourth).await;
    let fired = fourth_body["eventsFired"].as_array().unwrap();
    assert_eq!(fired.len(), 1);
    let event_id = fired[0].as_str().unwrap().to_string();

    // Verify escalated track & track detail
    let tracks_body = read_json(
        app.clone()
            .oneshot(operator_get("/api/tracks?status=escalated&cameraId=gate-1"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(tracks_body["total"], 1);
    let track_id = tracks_body["items"][0]["id"].as_str().unwrap().to_string();
    let track_detail = read_json(
        app.clone()
            .oneshot(operator_get(&format!("/api/tracks/{track_id}")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(track_detail["relatedEvents"][0]["id"], event_id);

    // Filter actionable events
    let evts = read_json(
        app.clone()
            .oneshot(operator_get(
                "/api/events?status=actionable&severity=critical&cameraId=gate-1",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(evts["total"], 1);
    assert_eq!(evts["items"][0]["id"], event_id);

    // Triage event with spoofed x-soc-user header -> must record authenticated SOC_USERNAME
    let ack_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/api/events/{event_id}"))
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-soc-user", "spoofed-attacker")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "status": "acknowledged",
                        "notes": "Security dispatched"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ack_resp.status(), StatusCode::OK);
    let ack_body = read_json(ack_resp).await;
    assert_eq!(ack_body["event"]["status"], "acknowledged");
    assert_eq!(ack_body["event"]["acknowledgedBy"], TEST_USER);
    assert!(ack_body["event"]["acknowledgedAt"].is_string());
    assert_eq!(ack_body["event"]["notes"], "Security dispatched");

    // Clear notes with explicit null
    let clear_resp = app
        .clone()
        .oneshot(operator_json(
            Method::PATCH,
            &format!("/api/events/{event_id}"),
            json!({ "notes": null }),
        ))
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), StatusCode::OK);
    assert!(read_json(clear_resp).await["event"]["notes"].is_null());

    // Upload real JPEG evidence for event
    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/ingest/evidence/{event_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "image/jpeg")
                .body(Body::from(SAMPLE_JPEG.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    assert_security_headers(upload.headers());
    let upload_body = read_json(upload).await;
    let expected_snapshot_url = format!("/api/evidence/{event_id}/snapshot.jpg");
    assert_eq!(upload_body["ok"], true);
    assert_eq!(upload_body["snapshot"], expected_snapshot_url);

    // Event detail now carries attached snapshot URL
    let detail = read_json(
        app.clone()
            .oneshot(operator_get(&format!("/api/events/{event_id}")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(detail["event"]["evidence"]["snapshot"], expected_snapshot_url);

    // Download snapshot.jpg and detections.json (Basic Auth required)
    let snap_resp = app
        .clone()
        .oneshot(operator_get(&expected_snapshot_url))
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    assert_security_headers(snap_resp.headers());
    assert_eq!(
        snap_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/jpeg")
    );
    let snap_bytes = snap_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(snap_bytes.as_ref(), SAMPLE_JPEG);

    let det_resp = app
        .clone()
        .oneshot(operator_get(&format!(
            "/api/evidence/{event_id}/detections.json"
        )))
        .await
        .unwrap();
    assert_eq!(det_resp.status(), StatusCode::OK);
    assert_eq!(
        det_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    let det_json = read_json(det_resp).await;
    assert_eq!(det_json["eventId"], event_id);
    assert_eq!(det_json["cameraId"], "GATE-1");
    assert_eq!(det_json["detections"][0]["object"], "knife");

    // Unauthenticated evidence fetch -> 401
    let unauth_ev = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&expected_snapshot_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_ev.status(), StatusCode::UNAUTHORIZED);

    // Reject path traversal & invalid filenames -> 400
    for bad_path in [
        format!("/api/evidence/{event_id}/..%2F..%2Fetc%2Fpasswd"),
        format!("/api/evidence/{event_id}/.hidden.jpg"),
        format!("/api/evidence/{event_id}/bad..name.jpg"),
        "/api/evidence/cameras/..%2Fsecret.jpg".to_string(),
    ] {
        let resp = app.clone().oneshot(operator_get(&bad_path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "path={bad_path}");
    }

    // Reject oversized (>5 MiB), wrong media type (415), invalid magic bytes (400), missing event (404)
    let too_big = vec![0u8; 5 * 1024 * 1024 + 1];
    let resp_413 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/ingest/evidence/{event_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "image/jpeg")
                .body(Body::from(too_big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_413.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let resp_415 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/ingest/evidence/{event_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "text/html")
                .body(Body::from("<script>alert(1)</script>"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_415.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let resp_bad_magic = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/ingest/evidence/{event_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "image/jpeg")
                .body(Body::from("not-a-jpeg"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bad_magic.status(), StatusCode::BAD_REQUEST);

    let resp_missing_evt = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ingest/evidence/EVT-MISSING")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "image/jpeg")
                .body(Body::from(SAMPLE_JPEG.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_missing_evt.status(), StatusCode::NOT_FOUND);

    // Upload camera snapshot (PNG) & retrieve
    let cam_snap = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/ingest/cameras/gate-1/snapshot")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from(SAMPLE_PNG.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cam_snap.status(), StatusCode::CREATED);
    let cam_snap_body = read_json(cam_snap).await;
    assert_eq!(cam_snap_body["snapshot"], "/api/evidence/cameras/GATE-1.png");

    let fetch_cam_snap = app
        .clone()
        .oneshot(operator_get("/api/evidence/cameras/GATE-1.png"))
        .await
        .unwrap();
    assert_eq!(fetch_cam_snap.status(), StatusCode::OK);
    assert_eq!(
        fetch_cam_snap
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        fetch_cam_snap
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        SAMPLE_PNG
    );

    // DELETE camera ends active/escalated tracks and resets coordinator
    let del_cam = app
        .clone()
        .oneshot(operator_delete("/api/cameras/GATE-1"))
        .await
        .unwrap();
    assert_eq!(del_cam.status(), StatusCode::OK);

    let active_after = read_json(
        app.clone()
            .oneshot(operator_get("/api/tracks?status=escalated"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(active_after["total"], 0);

    let ended_after = read_json(
        app.clone()
            .oneshot(operator_get("/api/tracks?status=ended"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ended_after["total"], 1);

    // Re-creating camera with historical evidence ID -> 409 conflict
    let reuse = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/cameras",
            json!({ "id": "GATE-1", "name": "Reused" }),
        ))
        .await
        .unwrap();
    assert_eq!(reuse.status(), StatusCode::CONFLICT);

    // Ingesting for deleted camera -> 404
    let post_del_ingest = app
        .oneshot(ingest_json(
            "/api/ingest",
            json!({
                "kind": "observations",
                "cameraId": "GATE-1",
                "sessionId": session_id,
                "frameId": 4,
                "capturedAt": (base_ts + Duration::milliseconds(400)).to_rfc3339(),
                "model": TEST_MODEL_DIGEST,
                "observations": obs
            }),
        ))
        .await
        .unwrap();
    assert_eq!(post_del_ingest.status(), StatusCode::NOT_FOUND);
}

// ─── 7. Real SQLite Persistence Across Server Restart ───────────────────────

#[tokio::test]
async fn sqlite_store_persists_state_across_restart() {
    let tmp = TempDir::new("sqlite-restart");
    let db_path = tmp.path().join("soc.db");

    // First server instance
    {
        let store = Arc::new(SqliteStore::open(&db_path).expect("open sqlite"));
        let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

        let cam = app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/cameras",
                json!({
                    "id": "PERIM-01",
                    "name": "East Fence",
                    "streamUrl": "rtsp://127.0.0.1:8554/east"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(cam.status(), StatusCode::CREATED);

        let rule = app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/rules",
                json!({
                    "name": "firearm_alert",
                    "conditions": [{ "field": "objectType", "op": "==", "value": "firearm" }],
                    "action": "escalate_immediately",
                    "severity": "critical",
                    "priority": 3
                }),
            ))
            .await
            .unwrap();
        assert_eq!(rule.status(), StatusCode::CREATED);

        let model = app
            .oneshot(operator_json(
                Method::POST,
                "/api/models",
                json!({
                    "id": "yolo26n-v1",
                    "variant": "yolo26n",
                    "tier": "edge",
                    "formats": ["onnx"]
                }),
            ))
            .await
            .unwrap();
        assert_eq!(model.status(), StatusCode::CREATED);
    }

    // Second server instance reopening the exact same SQLite file
    {
        let store = Arc::new(SqliteStore::open(&db_path).expect("reopen sqlite"));
        let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

        let cams = read_json(app.clone().oneshot(operator_get("/api/cameras")).await.unwrap()).await;
        assert_eq!(cams["cameras"].as_array().unwrap().len(), 1);
        assert_eq!(cams["cameras"][0]["id"], "PERIM-01");
        assert_eq!(cams["cameras"][0]["streamUrl"], "");

        let rules = read_json(app.clone().oneshot(operator_get("/api/rules")).await.unwrap()).await;
        assert_eq!(rules["rules"].as_array().unwrap().len(), 1);
        assert_eq!(rules["rules"][0]["name"], "firearm_alert");

        let models = read_json(app.oneshot(operator_get("/api/models")).await.unwrap()).await;
        assert_eq!(models["models"].as_array().unwrap().len(), 1);
        assert_eq!(models["models"][0]["id"], "yolo26n-v1");
    }
}

// ─── 8. Config Helpers, Fallback Origin, Strict Unknown-Field & Event Filters ─

#[tokio::test]
async fn config_helpers_fallback_origin_strict_validation_and_event_filters() {
    use soc_server::config::{is_production_env, strip_file_prefix};

    assert_eq!(
        strip_file_prefix("file:./data/soc.db"),
        PathBuf::from("./data/soc.db")
    );
    assert_eq!(
        strip_file_prefix("file:///tmp/soc.db"),
        PathBuf::from("/tmp/soc.db")
    );
    assert_eq!(
        strip_file_prefix("file:/tmp/soc.db?mode=rwc"),
        PathBuf::from("/tmp/soc.db")
    );
    assert_eq!(
        strip_file_prefix("/var/lib/soc/soc.db"),
        PathBuf::from("/var/lib/soc/soc.db")
    );
    assert!(is_production_env(Some("production"), None));
    assert!(is_production_env(None, Some("production")));
    assert!(!is_production_env(Some("development"), Some("test")));

    let tmp = TempDir::new("fallback-origin");
    let store = Arc::new(InMemoryStore::new());

    // Dev config with APP_ORIGIN = None -> derives expected Origin from Host header
    let dev_cfg = ServerConfig {
        operator_auth: OperatorAuthConfig::from_parts(Some(TEST_USER), Some(TEST_PASS), None, false),
        ..test_config(tmp.path().clone(), false)
    };
    let app = build_router(AppState::new(store, dev_cfg));

    // Matching Host + Origin works (including uppercase Host normalized to lowercase)
    let ok_cam = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::HOST, "LOCALHOST:3000")
                .header(header::ORIGIN, "http://localhost:3000")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({ "id": "DEV-1", "name": "Dev Cam" })).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_cam.status(), StatusCode::CREATED);

    // Mismatched Origin against Host -> 403
    let bad_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::HOST, "localhost:3000")
                .header(header::ORIGIN, "http://attacker.local:3000")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({ "id": "DEV-2", "name": "Bad" })).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // Unknown field rejected strictly (400) on operator & ingest endpoints
    let unknown_cam = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::HOST, "localhost:3000")
                .header(header::ORIGIN, "http://localhost:3000")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "id": "DEV-3",
                        "name": "Extra",
                        "unexpectedField": true
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_cam.status(), StatusCode::BAD_REQUEST);

    let unknown_ingest = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest",
            json!({
                "kind": "observations",
                "cameraId": "DEV-1",
                "sessionId": Uuid::new_v4().to_string(),
                "frameId": 0,
                "capturedAt": Utc::now().to_rfc3339(),
                "model": TEST_MODEL_DIGEST,
                "observations": [],
                "extra": 1
            }),
        ))
        .await
        .unwrap();
    assert_eq!(unknown_ingest.status(), StatusCode::BAD_REQUEST);

    // Events pagination & query validation
    let bad_evt_limit = app
        .clone()
        .oneshot(operator_get("/api/events?limit=NaN"))
        .await
        .unwrap();
    assert_eq!(bad_evt_limit.status(), StatusCode::BAD_REQUEST);

    let dup_evt_offset = app
        .clone()
        .oneshot(operator_get("/api/events?offset=0&offset=10"))
        .await
        .unwrap();
    assert_eq!(dup_evt_offset.status(), StatusCode::BAD_REQUEST);

    let empty_filters = app
        .oneshot(operator_get(
            "/api/events?severity=&status=&cameraId=&type=&q=&limit=50&offset=0",
        ))
        .await
        .unwrap();
    assert_eq!(empty_filters.status(), StatusCode::OK);
}

// ─── 9. Camera DELETE Resets IngestCoordinator & Symlink Evidence Guard ─────

#[tokio::test]
async fn camera_delete_resets_coordinator_and_evidence_rejects_symlinks() {
    let tmp = TempDir::new("reset-and-symlink");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    // Register camera & knife rule
    assert_eq!(
        app.clone()
            .oneshot(ingest_json(
                "/api/ingest/cameras",
                json!({
                    "cameraId": "CAM-R",
                    "name": "Reset Cam",
                    "streamUrl": "rtsp://127.0.0.1:8554/reset"
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/rules",
                json!({
                    "name": "weapon_seen_only",
                    "enabled": true,
                    "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                    "action": "raise_alert",
                    "severity": "high",
                    "priority": 2
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );

    let session_id = Uuid::new_v4().to_string();
    let base_ts = Utc::now() - Duration::seconds(2);
    let obs = json!([{
        "trackId": 1,
        "objectType": "knife",
        "confidence": 0.9,
        "bbox": { "x": 0.2, "y": 0.2, "w": 0.1, "h": 0.1 }
    }]);

    // Push 3 consecutive frames (not yet confirmed)
    for frame in 0..3u64 {
        let resp = app
            .clone()
            .oneshot(ingest_json(
                "/api/ingest",
                json!({
                    "kind": "observations",
                    "cameraId": "CAM-R",
                    "sessionId": session_id,
                    "frameId": frame,
                    "capturedAt": (base_ts + Duration::milliseconds((frame as i64) * 100)).to_rfc3339(),
                    "model": TEST_MODEL_DIGEST,
                    "observations": obs
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(read_json(resp).await["eventsFired"].as_array().unwrap().len(), 0);
    }

    // Delete camera -> must clear coordinator state
    assert_eq!(
        app.clone()
            .oneshot(operator_delete("/api/cameras/CAM-R"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Re-register camera via ingest upsert and re-send frame 0 of same session:
    // if coordinator was NOT reset, this would fail 409 (out-of-order / duplicate) or fire on 1st frame!
    assert_eq!(
        app.clone()
            .oneshot(ingest_json(
                "/api/ingest/cameras",
                json!({
                    "cameraId": "CAM-R",
                    "name": "Reset Cam",
                    "streamUrl": "rtsp://127.0.0.1:8554/reset"
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    let fresh_frame0 = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest",
            json!({
                "kind": "observations",
                "cameraId": "CAM-R",
                "sessionId": session_id,
                "frameId": 0,
                "capturedAt": (base_ts + Duration::milliseconds(50)).to_rfc3339(),
                "model": TEST_MODEL_DIGEST,
                "observations": obs
            }),
        ))
        .await
        .unwrap();
    assert_eq!(fresh_frame0.status(), StatusCode::OK);
    assert_eq!(
        read_json(fresh_frame0).await["eventsFired"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Populated dashboard check: 1 online camera, 1 active track, 24 hourly buckets, no streamUrl leak
    let dash = read_json(
        app.clone()
            .oneshot(operator_get("/api/dashboard"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(dash["cameras"]["total"], 1);
    assert_eq!(dash["cameras"]["online"], 1);
    assert_eq!(dash["tracks"]["active"], 1);
    assert_eq!(dash["events"]["hourly"].as_array().unwrap().len(), 24);
    assert!(dash["cameras"]["list"][0].get("streamUrl").is_none());

    // Symlink in evidence directory must be refused with 404
    #[cfg(unix)]
    {
        let target_secret = tmp.path().join("outside-secret.txt");
        std::fs::write(&target_secret, b"secret-data").unwrap();
        let evt_dir = tmp.path().join("EVT-SYMLINK");
        std::fs::create_dir_all(&evt_dir).unwrap();
        std::os::unix::fs::symlink(&target_secret, evt_dir.join("snapshot.jpg")).unwrap();

        let resp = app
            .oneshot(operator_get("/api/evidence/EVT-SYMLINK/snapshot.jpg"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}

// ─── 10. Real Loopback TCP Bind & Graceful Shutdown ─────────────────────────

#[tokio::test]
async fn real_tcp_listener_serves_authenticated_requests_and_shuts_down() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let tmp = TempDir::new("tcp-loopback");
    let store = Arc::new(SqliteStore::open_in_memory().expect("open in-memory sqlite"));
    let router = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().unwrap();

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });

    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to soc-server");
    let auth = basic_header(TEST_USER, TEST_PASS);
    let raw_req = format!(
        "GET /api/health HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();

    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.to_ascii_lowercase().contains("x-content-type-options: nosniff"));
    assert!(response.to_ascii_lowercase().contains("x-frame-options: deny"));
    assert!(response.contains("\"service\":\"yolo26-soc-server\""));

    let _ = tx.send(());
    server_task.await.unwrap();
}

// ─── 11. Regression: Camera Snapshot Upload/Download with ':' and '..' IDs ──

#[tokio::test]
async fn camera_snapshot_roundtrip_works_for_colon_and_double_dot_ids() {
    let tmp = TempDir::new("special-cam-ids");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    for cam_id in ["FLOOR1:CAM01", "CAM..01"] {
        let create = app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/cameras",
                json!({ "id": cam_id, "name": format!("Camera {cam_id}") }),
            ))
            .await
            .unwrap();
        assert_eq!(create.status(), StatusCode::CREATED, "cam_id={cam_id}");

        let upload = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/ingest/cameras/{cam_id}/snapshot"))
                    .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                    .header(header::CONTENT_TYPE, "image/jpeg")
                    .body(Body::from(SAMPLE_JPEG.to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upload.status(), StatusCode::CREATED, "cam_id={cam_id}");
        let body = read_json(upload).await;
        assert_eq!(body["ok"], true);
        let snapshot_url = body["snapshot"].as_str().unwrap().to_string();
        assert!(
            snapshot_url.starts_with("/api/evidence/cameras/cam-") && snapshot_url.ends_with(".jpg"),
            "unexpected snapshot_url={snapshot_url}"
        );

        let fetch = app
            .clone()
            .oneshot(operator_get(&snapshot_url))
            .await
            .unwrap();
        assert_eq!(fetch.status(), StatusCode::OK, "cam_id={cam_id} url={snapshot_url}");
        assert_security_headers(fetch.headers());
        assert_eq!(
            fetch
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        let bytes = fetch.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.as_ref(), SAMPLE_JPEG);

        // Camera detail reflects the exact downloadable snapshot URL
        let detail = read_json(
            app.clone()
                .oneshot(operator_get(&format!("/api/cameras/{cam_id}")))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(detail["camera"]["snapshot"], snapshot_url);
    }
}

// ─── 12. Static Asset Precomputed SHA-256 ETag, 304 & Live Override ─────────

#[tokio::test]
async fn static_assets_etag_304_weak_comparison_and_override_invalidation() {
    let tmp = TempDir::new("etag-304");
    let store = Arc::new(InMemoryStore::new());
    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));

    let endpoints = [
        "/",
        "/styles.css",
        "/app.js",
        "/logo.svg",
        "/spec/yolo26-security-platform.schema.json",
        "/api/architecture",
    ];

    for path in endpoints {
        let resp = app.clone().oneshot(operator_get(path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
        assert_security_headers(resp.headers());
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("ETag header present")
            .to_string();
        assert!(
            etag.starts_with("\"sha256-") && etag.ends_with('"') && etag.len() == 73,
            "unexpected ETag format for {path}: {etag}"
        );

        // Exact If-None-Match -> 304 Not Modified with empty body & security headers
        let resp_304 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                    .header(header::IF_NONE_MATCH, &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED, "path={path}");
        assert_security_headers(resp_304.headers());
        assert_eq!(
            resp_304
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag.as_str())
        );
        let empty = resp_304.into_body().collect().await.unwrap().to_bytes();
        assert!(empty.is_empty(), "304 body must be empty for {path}");

        // Comma-separated list with weak W/ prefix -> 304 Not Modified
        let multi_inm = format!("\"sha256-deadbeef\", W/{etag}, \"other,tag\"");
        let resp_weak = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                    .header(header::IF_NONE_MATCH, multi_inm)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_weak.status(), StatusCode::NOT_MODIFIED, "weak path={path}");
        assert_security_headers(resp_weak.headers());

        // Non-matching If-None-Match -> 200 OK with full body
        let resp_miss = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                    .header(header::IF_NONE_MATCH, "\"sha256-0000000000000000\"")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_miss.status(), StatusCode::OK, "miss path={path}");
        assert!(!resp_miss.into_body().collect().await.unwrap().to_bytes().is_empty());
    }

    // SOC_WEB_DIR disk override invalidates ETag immediately upon file edit
    let web_dir = tmp.path().join("live-web");
    std::fs::create_dir_all(&web_dir).unwrap();
    let index_path = web_dir.join("index.html");
    std::fs::write(&index_path, b"<!doctype html><title>V1</title>").unwrap();

    let override_cfg = ServerConfig {
        web_dir: Some(web_dir),
        ..test_config(tmp.path().clone(), false)
    };
    let override_app = build_router(AppState::new(store, override_cfg));

    let r1 = override_app.clone().oneshot(operator_get("/")).await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Edit file on disk -> old ETag must return 200 with a new ETag
    std::fs::write(&index_path, b"<!doctype html><title>V2</title>").unwrap();
    let r2 = override_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::IF_NONE_MATCH, &etag1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let etag2 = r2
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(etag1, etag2);
    assert_eq!(
        r2.into_body().collect().await.unwrap().to_bytes().as_ref(),
        b"<!doctype html><title>V2</title>"
    );

    // Matching new ETag -> 304 Not Modified
    let r3 = override_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::IF_NONE_MATCH, &etag2)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::NOT_MODIFIED);
}

// ─── 13. Real-Time SSE Stream (/api/stream): Auth, Live EventCreated & Lag ──

#[tokio::test]
async fn sse_stream_enforces_auth_delivers_live_ingest_events_and_handles_lag() {
    use tokio::time::timeout;

    let tmp = TempDir::new("sse");
    let store = Arc::new(InMemoryStore::new());
    let state = AppState::new(store, test_config(tmp.path().clone(), false));
    let app = build_router(state.clone());

    // Unauthenticated GET /api/stream -> 401
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/stream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_security_headers(unauth.headers());
    assert_eq!(
        unauth
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some(WWW_AUTHENTICATE_VALUE)
    );

    // Register camera & weapon rule
    assert_eq!(
        app.clone()
            .oneshot(ingest_json(
                "/api/ingest/cameras",
                json!({
                    "cameraId": "SSE-CAM",
                    "name": "SSE Gate",
                    "streamUrl": "rtsp://127.0.0.1:8554/sse"
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/rules",
                json!({
                    "name": "sse_knife_rule",
                    "enabled": true,
                    "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                    "action": "escalate_immediately",
                    "severity": "critical",
                    "priority": 3
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );

    // Open authenticated SSE stream
    let resp = app.clone().oneshot(operator_get("/api/stream")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_security_headers(resp.headers());
    assert!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("text/event-stream"))
    );
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-store")
    );
    assert_eq!(
        resp.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );

    let mut body = resp.into_body();
    // Initial connection frame arrives immediately
    let first_frame = timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("initial SSE frame")
        .expect("stream open")
        .expect("valid frame");
    let first_text = String::from_utf8(first_frame.into_data().unwrap().to_vec()).unwrap();
    assert!(first_text.contains("connected"), "first frame={first_text}");

    // Drive 4-frame ingest with worker telemetry to trigger live EventCreated
    let session_id = Uuid::new_v4().to_string();
    let base_ts = Utc::now() - Duration::seconds(2);
    let obs = json!([{
        "trackId": 11,
        "objectType": "knife",
        "confidence": 0.94,
        "bbox": { "x": 0.3, "y": 0.3, "w": 0.12, "h": 0.2 }
    }]);

    let mut fired_event_id = String::new();
    for frame in 0..4u64 {
        let resp = app
            .clone()
            .oneshot(ingest_json(
                "/api/ingest",
                json!({
                    "kind": "observations",
                    "cameraId": "SSE-CAM",
                    "sessionId": session_id,
                    "frameId": frame,
                    "capturedAt": (base_ts + Duration::milliseconds((frame as i64) * 100)).to_rfc3339(),
                    "model": TEST_MODEL_DIGEST,
                    "observations": obs,
                    "telemetry": {
                        "inferenceMs": 11.5,
                        "fps": 24.0,
                        "framesDropped": 2
                    }
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let parsed = read_json(resp).await;
        if let Some(id) = parsed["eventsFired"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
        {
            fired_event_id = id.to_string();
        }
    }
    assert!(!fired_event_id.is_empty(), "4th frame must fire event");

    // Read SSE chunks until we observe track_batch, event_created, and camera_updated
    let mut saw_track_batch = false;
    let mut saw_event_created = false;
    let mut saw_camera_telemetry = false;
    for _ in 0..32 {
        let frame = timeout(std::time::Duration::from_secs(2), body.frame())
            .await
            .expect("SSE event timely")
            .expect("stream still open")
            .expect("valid frame");
        let chunk = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
        if chunk.contains("event: track_batch") {
            saw_track_batch = true;
        }
        if chunk.contains("event: event_created") && chunk.contains(&fired_event_id) {
            saw_event_created = true;
        }
        if chunk.contains("event: camera_updated") && chunk.contains("\"inferenceMs\":11.5") {
            saw_camera_telemetry = true;
        }
        if saw_track_batch && saw_event_created && saw_camera_telemetry {
            break;
        }
    }
    assert!(saw_track_batch, "expected track_batch SSE event");
    assert!(saw_event_created, "expected event_created SSE event");
    assert!(saw_camera_telemetry, "expected camera_updated with telemetry");

    // Overflow broadcast channel (> 256 messages) -> stream emits lagged notice and continues!
    for idx in 0..(soc_server::state::SSE_CHANNEL_CAPACITY + 20) {
        state.broadcast(soc_core::SseMessage::RuleChanged {
            rule_id: format!("rule-lag-{idx}"),
            action: "updated".into(),
        });
    }

    let mut saw_lagged = false;
    let mut saw_post_lag_event = false;
    for _ in 0..400 {
        let frame = timeout(std::time::Duration::from_secs(2), body.frame())
            .await
            .expect("post-lag frame")
            .expect("stream stays alive after lag")
            .expect("valid frame");
        let chunk = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
        if chunk.contains("event: lagged") {
            saw_lagged = true;
        }
        if saw_lagged && chunk.contains("rule-lag-275") {
            saw_post_lag_event = true;
            break;
        }
    }
    assert!(saw_lagged, "expected lagged SSE notice on overflow");
    assert!(
        saw_post_lag_event,
        "stream must continue delivering events after lag"
    );
}

// ─── 14. Webhooks CRUD, Secret Redaction, SSRF Blocking & Live HMAC Delivery

#[tokio::test]
async fn webhooks_crud_ssrf_blocking_and_live_hmac_delivery() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    #[derive(Debug, Clone)]
    struct CapturedWebhook {
        event_header: Option<String>,
        signature_header: Option<String>,
        user_agent: Option<String>,
        body: Vec<u8>,
    }

    let tmp = TempDir::new("webhooks");
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite"));

    // 1. SSRF blocking with default allow_private_webhooks = false
    let strict_app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));
    let ssrf_urls = [
        "http://127.0.0.1:9999/hook",
        "https://127.0.0.1/hook",
        "https://169.254.169.254/latest/meta-data",
        "https://[::1]/hook",
        "https://[::ffff:127.0.0.1]/hook",
        "https://localhost/hook",
        "https://metadata.google.internal/computeMetadata/v1",
    ];
    for url in ssrf_urls {
        let resp = strict_app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/webhooks",
                json!({ "name": "SSRF Probe", "url": url }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "must block SSRF url={url}");
    }

    // 2. Production mode ALWAYS forces allow_private_webhooks = false
    let prod_cfg = ServerConfig {
        allow_private_webhooks: true,
        ..test_config(tmp.path().clone(), true)
    };
    assert!(!prod_cfg.effective_allow_private_webhooks());
    let prod_app = build_router(AppState::new(Arc::clone(&store), prod_cfg));
    let prod_ssrf = prod_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/webhooks")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_PROD_ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "name": "Prod Loopback",
                        "url": "https://127.0.0.1/hook"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prod_ssrf.status(), StatusCode::BAD_REQUEST);

    // 3. Dispatcher itself blocks SSRF targets before connecting when allow_private = false
    let fake_wh = soc_core::Webhook {
        id: "whk-ssrf".into(),
        name: "Blocked".into(),
        url: "https://169.254.169.254/latest/meta-data".into(),
        enabled: true,
        min_severity: soc_core::Severity::Info,
        event_types: Vec::new(),
        secret: Some("s3cr3t".into()),
        last_status: None,
        last_error: None,
        last_triggered: None,
        delivery_count: 0,
        failure_count: 0,
        created_at: Utc::now(),
    };
    let (blocked_outcome, retryable) = soc_server::webhooks::deliver_webhook_once(
        &fake_wh,
        "webhook_test",
        &soc_core::WebhookDeliveryPayload::for_test(Utc::now()),
        false,
    )
    .await;
    assert!(!blocked_outcome.ok);
    assert!(!retryable);
    assert!(blocked_outcome.status_code.is_none());

    // 4. Start real local loopback receiver that verifies HMAC signatures & tests 5xx retry
    let captured: Arc<Mutex<Vec<CapturedWebhook>>> = Arc::new(Mutex::new(Vec::new()));
    let event_attempts = Arc::new(AtomicUsize::new(0));
    let receiver_captured = Arc::clone(&captured);
    let receiver_attempts = Arc::clone(&event_attempts);

    let receiver_router = axum::Router::new().route(
        "/hook",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: bytes::Bytes| {
                let captured = Arc::clone(&receiver_captured);
                let attempts = Arc::clone(&receiver_attempts);
                async move {
                    let event_header = headers
                        .get("x-soc-event")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let signature_header = headers
                        .get("x-soc-signature")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    let user_agent = headers
                        .get(header::USER_AGENT)
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);

                    let is_test = event_header.as_deref() == Some("webhook_test");
                    captured.lock().await.push(CapturedWebhook {
                        event_header,
                        signature_header,
                        user_agent,
                        body: body.to_vec(),
                    });

                    if !is_test && attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        // Return 503 on first live event delivery to verify single retry
                        return StatusCode::SERVICE_UNAVAILABLE;
                    }
                    StatusCode::OK
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind webhook receiver");
    let recv_addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let receiver_task = tokio::spawn(async move {
        axum::serve(listener, receiver_router)
            .with_graceful_shutdown(async {
                let _ = stop_rx.await;
            })
            .await
            .unwrap();
    });

    // 5. Non-prod server with allow_private_webhooks = true
    let mut dev_cfg = test_config(tmp.path().clone(), false);
    dev_cfg.allow_private_webhooks = true;
    let app = build_router(AppState::new(Arc::clone(&store), dev_cfg));

    let secret = "whsec-super-secret-signing-key-2026!";
    let hook_url = format!("http://{recv_addr}/hook");

    // POST /api/webhooks -> 201 (secret redacted!)
    let create_resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/webhooks",
            json!({
                "name": "SOC Pager",
                "url": hook_url,
                "enabled": true,
                "minSeverity": "high",
                "eventTypes": ["weapon_detection"],
                "secret": secret
            }),
        ))
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created = read_json(create_resp).await;
    let wh_id = created["webhook"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["webhook"]["hasSecret"], true);
    assert!(created["webhook"].get("secret").is_none());
    assert_eq!(created["webhook"]["eventTypes"], json!(["weapon_detection"]));

    // GET /api/webhooks never leaks secret
    let list = read_json(
        app.clone()
            .oneshot(operator_get("/api/webhooks"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(list["webhooks"].as_array().unwrap().len(), 1);
    assert_eq!(list["webhooks"][0]["hasSecret"], true);
    assert!(list["webhooks"][0].get("secret").is_none());

    // POST /api/webhooks/{id}/test -> synchronous signed delivery
    let test_resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            &format!("/api/webhooks/{wh_id}/test"),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_body = read_json(test_resp).await;
    assert_eq!(test_body["ok"], true);
    assert_eq!(test_body["statusCode"], 200);
    assert!(test_body["error"].is_null());

    {
        let items = captured.lock().await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].event_header.as_deref(), Some("webhook_test"));
        assert_eq!(items[0].user_agent.as_deref(), Some("yolo26-soc-server"));
        let sig = items[0]
            .signature_header
            .as_deref()
            .expect("X-SOC-Signature present");
        assert!(sig.starts_with("sha256="));
        assert!(
            soc_core::verify_hmac_sha256_hex(secret.as_bytes(), &items[0].body, sig),
            "HMAC signature must match exact test payload bytes"
        );
    }

    // Trigger a live 4-frame critical weapon_detected event via POST /api/ingest
    assert_eq!(
        app.clone()
            .oneshot(ingest_json(
                "/api/ingest/cameras",
                json!({
                    "cameraId": "WH-CAM",
                    "name": "Webhook Cam",
                    "streamUrl": "rtsp://127.0.0.1:8554/wh"
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/rules",
                json!({
                    "name": "weapon_seen_only",
                    "enabled": true,
                    "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                    "action": "escalate_immediately",
                    "severity": "critical",
                    "priority": 3
                }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );

    let session_id = Uuid::new_v4().to_string();
    let base_ts = Utc::now() - Duration::seconds(2);
    let obs = json!([{
        "trackId": 9,
        "objectType": "knife",
        "confidence": 0.95,
        "bbox": { "x": 0.4, "y": 0.4, "w": 0.1, "h": 0.15 }
    }]);

    let mut fired_id = String::new();
    for frame in 0..4u64 {
        let resp = app
            .clone()
            .oneshot(ingest_json(
                "/api/ingest",
                json!({
                    "kind": "observations",
                    "cameraId": "WH-CAM",
                    "sessionId": session_id,
                    "frameId": frame,
                    "capturedAt": (base_ts + Duration::milliseconds((frame as i64) * 100)).to_rfc3339(),
                    "model": TEST_MODEL_DIGEST,
                    "observations": obs
                }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;
        if let Some(id) = body["eventsFired"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
        {
            fired_id = id.to_string();
        }
    }
    assert!(!fired_id.is_empty());

    // Wait for async delivery + 1 retry after 503 (3 total hits: test + 1st 503 + retry 200)
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if captured.lock().await.len() >= 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for webhook delivery + retry"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Verify exact HMAC signature on delivered SecurityEvent payload
    {
        let items = captured.lock().await;
        let last = items.last().unwrap();
        assert_eq!(last.event_header.as_deref(), Some("weapon_detection"));
        assert_eq!(last.user_agent.as_deref(), Some("yolo26-soc-server"));
        let sig = last.signature_header.as_deref().unwrap();
        assert!(soc_core::verify_hmac_sha256_hex(
            secret.as_bytes(),
            &last.body,
            sig
        ));
        let payload_json: Value = serde_json::from_slice(&last.body).unwrap();
        assert_eq!(payload_json["kind"], "security_event");
        assert_eq!(payload_json["event"]["id"], fired_id);
    }

    // Wait briefly for record_webhook_delivery to commit
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let list = read_json(
            app.clone()
                .oneshot(operator_get("/api/webhooks"))
                .await
                .unwrap(),
        )
        .await;
        if list["webhooks"][0]["deliveryCount"].as_u64().unwrap_or(0) >= 2 {
            assert_eq!(list["webhooks"][0]["lastStatus"], 200);
            assert!(list["webhooks"][0]["lastTriggered"].is_string());
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }

    // PATCH clearing secret -> hasSecret: false
    let patched = read_json(
        app.clone()
            .oneshot(operator_json(
                Method::PATCH,
                &format!("/api/webhooks/{wh_id}"),
                json!({ "secret": null, "enabled": false }),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(patched["webhook"]["hasSecret"], false);
    assert_eq!(patched["webhook"]["enabled"], false);
    assert!(patched["webhook"].get("secret").is_none());

    // DELETE webhook
    let del = app
        .clone()
        .oneshot(operator_delete(&format!("/api/webhooks/{wh_id}")))
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    let after = read_json(app.oneshot(operator_get("/api/webhooks")).await.unwrap()).await;
    assert_eq!(after["webhooks"].as_array().unwrap().len(), 0);

    let _ = stop_tx.send(());
    receiver_task.await.unwrap();
}

// ─── 15. Safe CSV & JSON Event Export + Formula-Injection Protection ────────

#[tokio::test]
async fn event_export_csv_and_json_neutralizes_formula_injection_and_filters() {
    use soc_core::{EngineStore, Evidence, EventStatus, SecurityEvent, Severity};

    let tmp = TempDir::new("export");
    let store = Arc::new(InMemoryStore::new());
    let now = Utc::now();

    let mk_event = |id: &str, cam: &str, sev: Severity, status: EventStatus, notes: Option<&str>| {
        SecurityEvent {
            id: id.into(),
            camera_id: cam.into(),
            event_type: "weapon_detected".into(),
            severity: sev,
            object: Some("knife".into()),
            person_track: Some(1),
            confidence: 0.91,
            zone: Some("lobby".into()),
            model: TEST_MODEL_DIGEST.into(),
            timestamp: now,
            frames_confirmed: 4,
            summary: format!("=CMD() alert on {cam}"),
            evidence: Evidence::default(),
            status,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: notes.map(ToString::to_string),
            rule_id: None,
        }
    };

    store
        .create_event(mk_event(
            "EVT-EXP-1",
            "CAM-A",
            Severity::Critical,
            EventStatus::Open,
            Some("=CMD|' /C calc'!A0"),
        ))
        .unwrap();
    store
        .create_event(mk_event(
            "EVT-EXP-2",
            "CAM-B",
            Severity::Info,
            EventStatus::Resolved,
            Some(" =HYPERLINK(\"http://evil\")"),
        ))
        .unwrap();

    let app = build_router(AppState::new(store, test_config(tmp.path().clone(), false)));

    // Unauthenticated export -> 401
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/events/export")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Default CSV export
    let csv_resp = app
        .clone()
        .oneshot(operator_get("/api/events/export"))
        .await
        .unwrap();
    assert_eq!(csv_resp.status(), StatusCode::OK);
    assert_security_headers(csv_resp.headers());
    assert_eq!(
        csv_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8")
    );
    assert_eq!(
        csv_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"soc-events.csv\"")
    );
    let csv_text = String::from_utf8(
        csv_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(csv_text.starts_with("id,timestamp,cameraId,"));
    assert!(csv_text.contains("\r\n"));
    // Both leading `=CMD()` and whitespace-padded ` =HYPERLINK(...)` are neutralized with leading `'`
    assert!(csv_text.contains("'=CMD() alert on CAM-A"), "csv={csv_text}");
    assert!(
        csv_text.contains("'=CMD|' /C calc'!A0"),
        "formula notes must be neutralized: csv={csv_text}"
    );
    assert!(
        csv_text.contains("' =HYPERLINK(\"\"http://evil\"\")"),
        "whitespace-padded formula must be neutralized: csv={csv_text}"
    );

    // Filtered JSON export (status=actionable & severity=critical & cameraId=cam-a)
    let json_resp = app
        .clone()
        .oneshot(operator_get(
            "/api/events/export?format=json&status=actionable&severity=critical&cameraId=cam-a",
        ))
        .await
        .unwrap();
    assert_eq!(json_resp.status(), StatusCode::OK);
    assert_security_headers(json_resp.headers());
    assert_eq!(
        json_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        json_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"soc-events.json\"")
    );
    let exported_json = read_json(json_resp).await;
    let arr = exported_json.as_array().expect("JSON export array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "EVT-EXP-1");

    // Invalid format -> 400
    let bad_fmt = app
        .oneshot(operator_get("/api/events/export?format=xml"))
        .await
        .unwrap();
    assert_eq!(bad_fmt.status(), StatusCode::BAD_REQUEST);
}

// ─── 16. Operator Audit Trail (/api/audit): Verified Actor & Zero Secret Leak

#[tokio::test]
async fn audit_trail_records_verified_actor_and_never_leaks_secrets() {
    use soc_core::{EngineStore, Evidence, EventStatus, SecurityEvent, Severity};

    let tmp = TempDir::new("audit");
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite"));
    let rtsp_secret = "rtsp://admin:TOPSECRET_RTSP_PW@10.0.0.44:554/live";
    let wh_secret = "whsec-NEVER_LOG_THIS_SECRET";

    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));

    // Create camera with sensitive RTSP credentials & spoofed x-soc-user header
    let cam_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-soc-user", "spoofed-admin")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "id": "AUD-CAM-1",
                        "name": "Audit Cam",
                        "streamUrl": rtsp_secret
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cam_resp.status(), StatusCode::CREATED);

    // Update camera
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::PATCH,
                "/api/cameras/AUD-CAM-1",
                json!({ "name": "Audit Cam Renamed" }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Create rule, model, webhook (public https), and event update
    let rule_id = read_json(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/rules",
                json!({
                    "name": "audit_rule",
                    "conditions": [{ "field": "objectType", "op": "==", "value": "knife" }],
                    "severity": "high"
                }),
            ))
            .await
            .unwrap(),
    )
    .await["rule"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        app.clone()
            .oneshot(operator_delete(&format!("/api/rules/{rule_id}")))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/models",
                json!({ "id": "yolo26n-aud", "variant": "yolo26n", "tier": "edge" }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::PATCH,
                "/api/models/yolo26n-aud",
                json!({ "status": "active" }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let wh_id = read_json(
        app.clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/webhooks",
                json!({
                    "name": "Audit Webhook",
                    "url": "https://alerts.example.com/hook",
                    "secret": wh_secret
                }),
            ))
            .await
            .unwrap(),
    )
    .await["webhook"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        app.clone()
            .oneshot(operator_delete(&format!("/api/webhooks/{wh_id}")))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Seed an event and PATCH it
    store
        .create_event(SecurityEvent {
            id: "EVT-AUD-1".into(),
            camera_id: "AUD-CAM-1".into(),
            event_type: "weapon_detected".into(),
            severity: Severity::High,
            object: Some("knife".into()),
            person_track: None,
            confidence: 0.9,
            zone: None,
            model: TEST_MODEL_DIGEST.into(),
            timestamp: Utc::now(),
            frames_confirmed: 4,
            summary: "audit test".into(),
            evidence: Evidence::default(),
            status: EventStatus::Open,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: None,
            rule_id: None,
        })
        .unwrap();
    assert_eq!(
        app.clone()
            .oneshot(operator_json(
                Method::PATCH,
                "/api/events/EVT-AUD-1",
                json!({ "status": "acknowledged" }),
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Query GET /api/audit
    let audit_body = read_json(
        app.clone()
            .oneshot(operator_get("/api/audit?limit=50&offset=0"))
            .await
            .unwrap(),
    )
    .await;
    let raw_serialized = serde_json::to_string(&audit_body).unwrap();
    assert!(!raw_serialized.contains("TOPSECRET_RTSP_PW"));
    assert!(!raw_serialized.contains(wh_secret));
    assert!(!raw_serialized.contains("spoofed-admin"));

    let items = audit_body["items"].as_array().unwrap();
    assert!(items.len() >= 9, "expected >= 9 audit entries, got {}", items.len());
    for entry in items {
        assert_eq!(entry["actor"], TEST_USER);
    }

    let actions: Vec<&str> = items
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    for expected in [
        "camera.create",
        "camera.update",
        "rule.create",
        "rule.delete",
        "model.create",
        "model.update",
        "webhook.create",
        "webhook.delete",
        "event.update",
    ] {
        assert!(actions.contains(&expected), "missing audit action {expected}");
    }

    // Filter by resourceType=camera and actor
    let filtered = read_json(
        app.oneshot(operator_get(&format!(
            "/api/audit?resourceType=camera&actor={TEST_USER}&limit=10&offset=0"
        )))
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(filtered["total"], 2);
    for entry in filtered["items"].as_array().unwrap() {
        assert_eq!(entry["resourceType"], "camera");
    }
}

// ─── 17. Camera Heartbeat Watchdog (online -> degraded -> offline) ──────────

#[tokio::test]
async fn heartbeat_watchdog_transitions_camera_writes_logs_and_broadcasts_sse() {
    use soc_core::{CameraStatus, EngineStore, SocStore, SseMessage};
    use soc_server::maintenance::run_watchdog_tick;

    let tmp = TempDir::new("watchdog");
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite"));
    let cfg = ServerConfig {
        camera_degraded_secs: 30,
        camera_offline_secs: 90,
        ..test_config(tmp.path().clone(), false)
    };
    let state = AppState::new(Arc::clone(&store), cfg);

    let t0 = Utc::now() - Duration::seconds(120);
    store
        .create_camera(
            soc_core::validate_camera_create(soc_core::CameraCreateInput {
                id: "WD-01".into(),
                name: "Watchdog Cam".into(),
                location: None,
                stream_url: None,
                resolution: None,
                fps: None,
                orientation: None,
                model_tier: None,
                zones: None,
                calibration: None,
                edge_device: None,
                snapshot: None,
            })
            .unwrap(),
            t0,
        )
        .unwrap();
    store.touch_camera_heartbeat("WD-01", t0).unwrap();
    assert_eq!(
        store.get_camera("WD-01").unwrap().unwrap().status,
        CameraStatus::Online
    );

    let mut sse_rx = state.subscribe_sse();

    // At t0 + 15s: healthy, no transitions
    let tr0 = run_watchdog_tick(&state, t0 + Duration::seconds(15))
        .await
        .unwrap();
    assert!(tr0.is_empty());

    // At t0 + 35s: online -> degraded
    let tr1 = run_watchdog_tick(&state, t0 + Duration::seconds(35))
        .await
        .unwrap();
    assert_eq!(tr1.len(), 1);
    assert_eq!(tr1[0].camera_id, "WD-01");
    assert_eq!(tr1[0].from_status, CameraStatus::Online);
    assert_eq!(tr1[0].to_status, CameraStatus::Degraded);
    assert_eq!(
        store.get_camera("WD-01").unwrap().unwrap().status,
        CameraStatus::Degraded
    );

    // Expect SystemLogAdded + CameraUpdated(Degraded) on SSE
    let mut saw_degraded_sse = false;
    while let Ok(msg) = sse_rx.try_recv() {
        if let SseMessage::CameraUpdated(cam) = msg {
            if cam.id == "WD-01" && cam.status == CameraStatus::Degraded {
                saw_degraded_sse = true;
            }
        }
    }
    assert!(saw_degraded_sse, "watchdog must broadcast CameraUpdated(Degraded)");

    // At t0 + 95s: degraded -> offline
    let tr2 = run_watchdog_tick(&state, t0 + Duration::seconds(95))
        .await
        .unwrap();
    assert_eq!(tr2.len(), 1);
    assert_eq!(tr2[0].from_status, CameraStatus::Degraded);
    assert_eq!(tr2[0].to_status, CameraStatus::Offline);
    assert_eq!(
        store.get_camera("WD-01").unwrap().unwrap().status,
        CameraStatus::Offline
    );

    let mut saw_offline_sse = false;
    while let Ok(msg) = sse_rx.try_recv() {
        if let SseMessage::CameraUpdated(cam) = msg {
            if cam.id == "WD-01" && cam.status == CameraStatus::Offline {
                saw_offline_sse = true;
            }
        }
    }
    assert!(saw_offline_sse, "watchdog must broadcast CameraUpdated(Offline)");

    // SystemLog recorded both transitions under component "watchdog"
    let logs = store.list_recent_logs(10).unwrap();
    let watchdog_logs: Vec<_> = logs.iter().filter(|l| l.component == "watchdog").collect();
    assert_eq!(watchdog_logs.len(), 2);
}

// ─── 18. Retention Pruning (POST /api/maintenance/prune) + Symlink Safety ──

#[tokio::test]
async fn maintenance_prune_deletes_aged_closed_rows_and_evidence_safely() {
    use soc_core::{
        BBox, EngineStore, EventStatus, Evidence, NewTrack, SecurityEvent, Severity, SocStore,
        TrackStatus,
    };

    let tmp = TempDir::new("prune");
    let evidence_dir = tmp.path().join("evidence");
    std::fs::create_dir_all(evidence_dir.join("cameras")).unwrap();
    std::fs::write(evidence_dir.join("cameras").join("PRUNE-CAM.jpg"), SAMPLE_JPEG).unwrap();

    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite"));
    let now = Utc::now();
    let old_ts = now - Duration::days(45);
    let fresh_ts = now - Duration::days(2);

    store
        .create_camera(
            soc_core::validate_camera_create(soc_core::CameraCreateInput {
                id: "PRUNE-CAM".into(),
                name: "Prune Cam".into(),
                location: None,
                stream_url: None,
                resolution: None,
                fps: None,
                orientation: None,
                model_tier: None,
                zones: None,
                calibration: None,
                edge_device: None,
                snapshot: None,
            })
            .unwrap(),
            old_ts,
        )
        .unwrap();

    // Aged ended track (should be pruned)
    store
        .create_track(NewTrack {
            id: "trk-old-ended".into(),
            camera_id: "PRUNE-CAM".into(),
            track_num: 1,
            object_type: "person".into(),
            confidence: 0.9,
            frames_confirmed: 5,
            status: TrackStatus::Ended,
            current_zone: None,
            bbox: BBox {
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.3,
            },
            trail: Vec::new(),
            first_seen: old_ts,
            last_seen: old_ts,
        })
        .unwrap();

    // Aged audit log (should be pruned)
    store
        .append_audit_log("old-op", "camera.update", "camera", "PRUNE-CAM", None, old_ts)
        .unwrap();

    let mk_evt = |id: &str, ts: chrono::DateTime<Utc>, status: EventStatus| SecurityEvent {
        id: id.into(),
        camera_id: "PRUNE-CAM".into(),
        event_type: "weapon_detected".into(),
        severity: Severity::High,
        object: Some("knife".into()),
        person_track: None,
        confidence: 0.92,
        zone: None,
        model: TEST_MODEL_DIGEST.into(),
        timestamp: ts,
        frames_confirmed: 4,
        summary: format!("event {id}"),
        evidence: Evidence::default(),
        status,
        acknowledged_by: None,
        acknowledged_at: None,
        notes: None,
        rule_id: None,
    };

    // 1. Old resolved event + real evidence dir (SHOULD BE DELETED)
    store
        .create_event(mk_evt("EVT-OLD-CLOSED", old_ts, EventStatus::Resolved))
        .unwrap();
    let old_closed_dir = evidence_dir.join("EVT-OLD-CLOSED");
    std::fs::create_dir_all(&old_closed_dir).unwrap();
    std::fs::write(old_closed_dir.join("snapshot.jpg"), SAMPLE_JPEG).unwrap();
    std::fs::write(old_closed_dir.join("detections.json"), b"{}").unwrap();

    // 2. Old open event + real evidence dir (MUST BE PRESERVED)
    store
        .create_event(mk_evt("EVT-OLD-OPEN", old_ts, EventStatus::Open))
        .unwrap();
    let old_open_dir = evidence_dir.join("EVT-OLD-OPEN");
    std::fs::create_dir_all(&old_open_dir).unwrap();
    std::fs::write(old_open_dir.join("snapshot.jpg"), SAMPLE_JPEG).unwrap();

    // 3. Fresh resolved event + real evidence dir (MUST BE PRESERVED)
    store
        .create_event(mk_evt("EVT-FRESH-CLOSED", fresh_ts, EventStatus::Resolved))
        .unwrap();
    let fresh_dir = evidence_dir.join("EVT-FRESH-CLOSED");
    std::fs::create_dir_all(&fresh_dir).unwrap();
    std::fs::write(fresh_dir.join("snapshot.jpg"), SAMPLE_JPEG).unwrap();

    // 4. Old dismissed event whose evidence dir is a symlink to external directory
    store
        .create_event(mk_evt("EVT-OLD-SYMLINK", old_ts, EventStatus::Dismissed))
        .unwrap();
    let outside_dir = tmp.path().join("outside-protected");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("keep-me.txt");
    std::fs::write(&outside_file, b"must-not-be-deleted").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_dir, evidence_dir.join("EVT-OLD-SYMLINK")).unwrap();

    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(evidence_dir.clone(), false),
    ));

    // Invalid retentionDays rejected (0 and 3651)
    for bad_days in [0u32, 3651u32] {
        let bad = app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/maintenance/prune",
                json!({ "retentionDays": bad_days }),
            ))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }

    // Run valid prune (30 days)
    let resp = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/maintenance/prune",
            json!({ "retentionDays": 30 }),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_security_headers(resp.headers());
    let report = read_json(resp).await;
    assert_eq!(report["eventsDeleted"], 2);
    assert_eq!(report["endedTracksDeleted"], 1);
    assert_eq!(report["auditLogsDeleted"], 1);
    let ids = report["evidenceEventIds"].as_array().unwrap();
    assert_eq!(ids.len(), 2);

    // Aged closed real evidence dir removed
    assert!(!old_closed_dir.exists(), "aged closed evidence dir must be deleted");
    // Aged open event & evidence preserved
    assert!(old_open_dir.join("snapshot.jpg").exists());
    assert!(store.get_event("EVT-OLD-OPEN").unwrap().is_some());
    // Fresh closed event & evidence preserved
    assert!(fresh_dir.join("snapshot.jpg").exists());
    assert!(store.get_event("EVT-FRESH-CLOSED").unwrap().is_some());
    // Camera snapshot dir preserved
    assert!(evidence_dir.join("cameras").join("PRUNE-CAM.jpg").exists());
    // External symlink target untouched!
    assert!(
        outside_file.exists(),
        "prune must NEVER follow symlinks or delete outside files"
    );

    // Verify maintenance.prune audit entry was recorded
    let audit = read_json(
        app.oneshot(operator_get("/api/audit?resourceType=maintenance"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(audit["total"], 1);
    assert_eq!(audit["items"][0]["action"], "maintenance.prune");
    assert_eq!(audit["items"][0]["actor"], TEST_USER);
}

// ─── 19. HTTP(S) Camera Stream SSRF Protection & Prod Policy Enforcement ────

#[tokio::test]
async fn http_stream_url_ssrf_enforcement_prod_override_and_redaction() {
    let tmp = TempDir::new("http-streams");
    let store = Arc::new(InMemoryStore::new());

    // 1. Default policy (allow_private_http_streams = false)
    let app = build_router(AppState::new(
        Arc::clone(&store),
        test_config(tmp.path().clone(), false),
    ));

    // Public HTTPS HLS stream accepted via POST /api/ingest/cameras
    let ok_hls = app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "cam-hls-pub",
                "name": "Public HLS Feed",
                "streamUrl": "https://streams.example.com/live/cam1.m3u8?token=secret123"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ok_hls.status(), StatusCode::CREATED);
    assert_eq!(read_json(ok_hls).await["cameraId"], "CAM-HLS-PUB");

    // Public HTTPS MJPEG stream accepted via POST /api/cameras and redacted on operator routes
    let ok_mjpeg = app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/cameras",
            json!({
                "id": "cam-mjpeg-pub",
                "name": "Public MJPEG Feed",
                "streamUrl": "https://streams.example.com/mjpeg?key=topsecret"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(ok_mjpeg.status(), StatusCode::CREATED);
    assert_eq!(read_json(ok_mjpeg).await["camera"]["streamUrl"], "");

    // Verify streamUrl stays redacted on operator GET routes and raw on /api/ingest/cameras
    let op_detail = read_json(
        app.clone()
            .oneshot(operator_get("/api/cameras/CAM-HLS-PUB"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(op_detail["camera"]["streamUrl"], "");

    let ingest_list = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/ingest/cameras")
                    .header(header::AUTHORIZATION, format!("Bearer {TEST_INGEST_TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let cams = ingest_list["cameras"].as_array().unwrap();
    assert!(cams.iter().any(|c| {
        c["cameraId"] == "CAM-HLS-PUB"
            && c["streamUrl"] == "https://streams.example.com/live/cam1.m3u8?token=secret123"
    }));

    // SSRF / plaintext HTTP / credential / fragment URLs MUST be rejected on BOTH endpoints
    let blocked_urls = [
        "https://169.254.169.254/cam.m3u8",
        "https://127.0.0.1/live.m3u8",
        "https://10.0.0.5/mjpeg",
        "https://[::ffff:127.0.0.1]/cam",
        "http://example.com/cam.m3u8",
        "http://127.0.0.1:8080/live.m3u8",
        "https://u:p@example.com/cam.m3u8",
        "https://example.com/cam.m3u8#frag",
        "file:///etc/passwd",
    ];
    for (idx, bad_url) in blocked_urls.iter().enumerate() {
        let r_ingest = app
            .clone()
            .oneshot(ingest_json(
                "/api/ingest/cameras",
                json!({
                    "cameraId": format!("CAM-BAD-I-{idx}"),
                    "name": "Blocked",
                    "streamUrl": bad_url
                }),
            ))
            .await
            .unwrap();
        assert_eq!(
            r_ingest.status(),
            StatusCode::BAD_REQUEST,
            "POST /api/ingest/cameras must reject {bad_url}"
        );

        let r_op = app
            .clone()
            .oneshot(operator_json(
                Method::POST,
                "/api/cameras",
                json!({
                    "id": format!("CAM-BAD-O-{idx}"),
                    "name": "Blocked",
                    "streamUrl": bad_url
                }),
            ))
            .await
            .unwrap();
        assert_eq!(
            r_op.status(),
            StatusCode::BAD_REQUEST,
            "POST /api/cameras must reject {bad_url}"
        );
    }

    // 2. Production mode ALWAYS forces SOC_ALLOW_PRIVATE_HTTP_STREAMS = false
    let prod_cfg = ServerConfig {
        allow_private_http_streams: true,
        ..test_config(tmp.path().clone(), true)
    };
    assert!(
        !prod_cfg.effective_allow_private_http_streams(),
        "production mode must force allow_private_http_streams = false"
    );
    let prod_app = build_router(AppState::new(Arc::clone(&store), prod_cfg));
    let prod_reject = prod_app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "CAM-PROD-LOOP",
                "name": "Loopback Denied In Prod",
                "streamUrl": "http://127.0.0.1:8080/live.m3u8"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(prod_reject.status(), StatusCode::BAD_REQUEST);

    let prod_op_reject = prod_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/cameras")
                .header(header::AUTHORIZATION, basic_header(TEST_USER, TEST_PASS))
                .header(header::ORIGIN, TEST_PROD_ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "id": "CAM-PROD-OP-LOOP",
                        "name": "Loopback Denied In Prod",
                        "streamUrl": "https://127.0.0.1:8443/live.m3u8"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prod_op_reject.status(), StatusCode::BAD_REQUEST);

    // 3. Non-prod dev mode with allow_private_http_streams = true permits loopback HTTP(S),
    //    while STILL rejecting non-loopback plaintext HTTP and embedded HTTP credentials.
    let dev_cfg = ServerConfig {
        allow_private_http_streams: true,
        ..test_config(tmp.path().clone(), false)
    };
    assert!(dev_cfg.effective_allow_private_http_streams());
    let dev_app = build_router(AppState::new(store, dev_cfg));

    let dev_ok_ingest = dev_app
        .clone()
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "CAM-DEV-HLS",
                "name": "Local HLS Test",
                "streamUrl": "http://127.0.0.1:8080/live.m3u8"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dev_ok_ingest.status(), StatusCode::CREATED);

    let dev_ok_op = dev_app
        .clone()
        .oneshot(operator_json(
            Method::POST,
            "/api/cameras",
            json!({
                "id": "CAM-DEV-MJPEG",
                "name": "Local MJPEG Test",
                "streamUrl": "http://localhost:8081/mjpeg"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dev_ok_op.status(), StatusCode::CREATED);
    assert_eq!(read_json(dev_ok_op).await["camera"]["streamUrl"], "");

    // Non-loopback plaintext HTTP is STILL rejected even in dev mode!
    let dev_bad_http = dev_app
        .oneshot(ingest_json(
            "/api/ingest/cameras",
            json!({
                "cameraId": "CAM-DEV-BAD-HTTP",
                "name": "Plaintext Remote HTTP",
                "streamUrl": "http://example.com/cam.m3u8"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(dev_bad_http.status(), StatusCode::BAD_REQUEST);
}
