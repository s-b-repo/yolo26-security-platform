//! Entrypoint for the YOLO26 Security Platform SOC HTTP server (`soc-server`).

use std::sync::Arc;

use anyhow::{Context, Result};
use soc_db::SqliteStore;
use soc_server::maintenance::{spawn_retention_task, spawn_watchdog_task};
use soc_server::{serve_with_shutdown, shutdown_signal, AppState, ServerConfig};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("soc_server=info,info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let config = ServerConfig::from_env().context("failed to load server configuration")?;

    if let Err(ref err) = config.operator_auth {
        tracing::warn!(
            error = %err,
            "operator authentication is not fully configured; operator routes will return HTTP 503"
        );
    }
    if config
        .ingest_token
        .as_deref()
        .is_none_or(|t| t.chars().count() < soc_core::MIN_INGEST_TOKEN_LEN)
    {
        tracing::warn!(
            "INGEST_TOKEN is missing or shorter than 32 characters; ingest routes will return HTTP 503"
        );
    }

    let store = SqliteStore::open(&config.db_path)
        .with_context(|| format!("failed to open SQLite store at {}", config.db_path.display()))?;

    tracing::info!(db = %config.db_path.display(), "opened SQLite database");

    let retention_days = config.retention_days;
    let state = AppState::new(Arc::new(store), config);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watchdog_handle = spawn_watchdog_task(state.clone(), shutdown_rx.clone());
    let retention_handle = retention_days
        .map(|days| spawn_retention_task(state.clone(), days, shutdown_rx.clone()));

    let shutdown_tx_signal = shutdown_tx.clone();
    let serve_res = serve_with_shutdown(state, async move {
        shutdown_signal().await;
        let _ = shutdown_tx_signal.send(true);
    })
    .await;

    let _ = shutdown_tx.send(true);
    let _ = watchdog_handle.await;
    if let Some(handle) = retention_handle {
        let _ = handle.await;
    }

    serve_res
}
