//! HTTP API, security middleware, evidence storage, real-time SSE push, SSRF-safe webhooks,
//! audit logging, maintenance pruning, and static console server for the YOLO26 Security Platform.
//!
//! Zero simulation or demo endpoints exist in this server: all operational telemetry,
//! tracks, events, and visual evidence come exclusively from real camera ingest workers
//! and authenticated operator actions.

pub mod assets;
pub mod config;
pub mod error;
pub mod handlers;
pub mod maintenance;
pub mod middleware;
pub mod state;
pub mod webhooks;

use std::future::Future;

use anyhow::Context;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, patch, post};
use axum::Router;
use soc_core::SocStore;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower_http::trace::TraceLayer;

pub use config::ServerConfig;
pub use error::ApiError;
pub use state::AppState;

/// Builds the complete Axum router with all operator APIs, real-time SSE stream, webhooks,
/// audit log, maintenance pruning, machine ingest APIs, evidence artifact endpoints,
/// embedded static console assets, and security middleware.
pub fn build_router<S: SocStore + 'static>(state: AppState<S>) -> Router {
    Router::new()
        // Static SOC Console & JSON Schema
        .route("/", get(assets::index_html::<S>))
        .route("/styles.css", get(assets::styles_css::<S>))
        .route("/app.js", get(assets::app_js::<S>))
        .route("/logo.svg", get(assets::logo_svg::<S>))
        .route(
            "/spec/yolo26-security-platform.schema.json",
            get(assets::schema_json),
        )
        // Health, Architecture, Dashboard & Real-Time SSE Stream
        .route("/api/health", get(handlers::health::health))
        .route("/api/architecture", get(handlers::health::architecture))
        .route("/api/dashboard", get(handlers::health::dashboard::<S>))
        .route("/api/stream", get(handlers::stream::event_stream::<S>))
        // Cameras
        .route(
            "/api/cameras",
            get(handlers::cameras::list_cameras::<S>).post(handlers::cameras::create_camera::<S>),
        )
        .route(
            "/api/cameras/{id}",
            get(handlers::cameras::get_camera::<S>)
                .patch(handlers::cameras::patch_camera::<S>)
                .delete(handlers::cameras::delete_camera::<S>),
        )
        // Events (export MUST be registered cleanly alongside /api/events/{id})
        .route("/api/events", get(handlers::events::list_events::<S>))
        .route(
            "/api/events/export",
            get(handlers::events::export_events::<S>),
        )
        .route(
            "/api/events/{id}",
            get(handlers::events::get_event::<S>).patch(handlers::events::patch_event::<S>),
        )
        // Tracks
        .route("/api/tracks", get(handlers::tracks::list_tracks::<S>))
        .route("/api/tracks/{id}", get(handlers::tracks::get_track::<S>))
        // Rules
        .route(
            "/api/rules",
            get(handlers::rules::list_rules::<S>).post(handlers::rules::create_rule::<S>),
        )
        .route(
            "/api/rules/{id}",
            patch(handlers::rules::patch_rule::<S>).delete(handlers::rules::delete_rule::<S>),
        )
        // Models
        .route(
            "/api/models",
            get(handlers::models::list_models::<S>).post(handlers::models::create_model::<S>),
        )
        .route("/api/models/{id}", patch(handlers::models::patch_model::<S>))
        // Outbound Alert Webhooks
        .route(
            "/api/webhooks",
            get(handlers::webhooks::list_webhooks::<S>)
                .post(handlers::webhooks::create_webhook::<S>),
        )
        .route(
            "/api/webhooks/{id}",
            patch(handlers::webhooks::patch_webhook::<S>)
                .delete(handlers::webhooks::delete_webhook::<S>),
        )
        .route(
            "/api/webhooks/{id}/test",
            post(handlers::webhooks::test_webhook::<S>),
        )
        // Operator Audit Log & Retention Maintenance
        .route("/api/audit", get(handlers::audit::list_audit_logs::<S>))
        .route(
            "/api/maintenance/prune",
            post(handlers::maintenance::prune_data::<S>),
        )
        // Evidence Artifact Retrieval (Operator Basic Auth)
        .route(
            "/api/evidence/cameras/{filename}",
            get(handlers::evidence::get_camera_evidence::<S>),
        )
        .route(
            "/api/evidence/{event_id}/{filename}",
            get(handlers::evidence::get_event_evidence::<S>),
        )
        // Machine Ingest & Evidence Upload (Bearer INGEST_TOKEN, rejects Origin)
        .route("/api/ingest", post(handlers::ingest::post_ingest::<S>))
        .route(
            "/api/ingest/cameras",
            get(handlers::ingest::list_ingest_cameras::<S>)
                .post(handlers::ingest::register_ingest_camera::<S>),
        )
        .route(
            "/api/ingest/evidence/{event_id}",
            post(handlers::evidence::upload_event_evidence::<S>),
        )
        .route(
            "/api/ingest/cameras/{id}/snapshot",
            post(handlers::evidence::upload_camera_snapshot::<S>),
        )
        .fallback(handlers::not_found)
        .with_state(state.clone())
        // Explicit per-endpoint body limits are enforced in handlers (64 KiB ingest JSON,
        // 5 MiB evidence snapshots, 1 MiB operator JSON) returning JSON HTTP 413.
        .layer(DefaultBodyLimit::disable())
        .layer(axum::middleware::from_fn_with_state(
            state,
            middleware::auth_middleware::<S>,
        ))
        .layer(axum::middleware::from_fn(middleware::security_headers))
        .layer(TraceLayer::new_for_http())
}

/// Runs the HTTP server on the configured host/port until `shutdown` resolves,
/// without spawning background maintenance tasks (caller manages task lifecycles).
pub async fn serve_with_shutdown<S, F>(state: AppState<S>, shutdown: F) -> anyhow::Result<()>
where
    S: SocStore + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let bind_addr = format!("{}:{}", state.config.host, state.config.port);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind TCP listener on {bind_addr}"))?;

    let local_addr = listener.local_addr()?;
    tracing::info!(
        address = %local_addr,
        evidence_dir = %state.config.evidence_dir.display(),
        production = state.config.production,
        degraded_secs = state.config.camera_degraded_secs,
        offline_secs = state.config.camera_offline_secs,
        retention_days = ?state.config.retention_days,
        "yolo26-soc-server listening"
    );

    let router = build_router(state);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
        .context("HTTP server exited with error")
}

/// Runs the HTTP server along with the camera heartbeat watchdog and optional hourly
/// retention pruning task until SIGINT or SIGTERM is received.
pub async fn serve<S: SocStore + 'static>(state: AppState<S>) -> anyhow::Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watchdog_handle = maintenance::spawn_watchdog_task(state.clone(), shutdown_rx.clone());
    let retention_handle = state
        .config
        .retention_days
        .map(|days| maintenance::spawn_retention_task(state.clone(), days, shutdown_rx.clone()));

    let shutdown_tx_signal = shutdown_tx.clone();
    let result = serve_with_shutdown(state, async move {
        shutdown_signal().await;
        let _ = shutdown_tx_signal.send(true);
    })
    .await;

    let _ = shutdown_tx.send(true);
    let _ = watchdog_handle.await;
    if let Some(handle) = retention_handle {
        let _ = handle.await;
    }

    result
}

/// Waits for process `SIGINT` or `SIGTERM` to trigger graceful shutdown.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to install Ctrl+C signal handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to install SIGTERM signal handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {
            tracing::info!("received SIGINT, initiating graceful shutdown");
        }
        () = terminate => {
            tracing::info!("received SIGTERM, initiating graceful shutdown");
        }
    }
}
