use std::sync::Arc;

use chrono::Utc;
use soc_core::{AuditLogEntry, IngestCoordinator, SocStore, SseMessage};
use tokio::sync::{broadcast, Semaphore};

use crate::config::ServerConfig;
use crate::error::ApiError;

/// Bounded capacity of the real-time SSE broadcast channel.
pub const SSE_CHANNEL_CAPACITY: usize = 256;

/// Maximum number of concurrent outbound alert webhook deliveries.
pub const MAX_CONCURRENT_WEBHOOK_DELIVERIES: usize = 16;

/// Shared application state injected into Axum routers, middleware, and background tasks.
pub struct AppState<S> {
    pub store: Arc<S>,
    pub coordinator: Arc<IngestCoordinator>,
    pub config: Arc<ServerConfig>,
    pub sse_tx: broadcast::Sender<SseMessage>,
    pub webhook_semaphore: Arc<Semaphore>,
}

impl<S> Clone for AppState<S> {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            coordinator: Arc::clone(&self.coordinator),
            config: Arc::clone(&self.config),
            sse_tx: self.sse_tx.clone(),
            webhook_semaphore: Arc::clone(&self.webhook_semaphore),
        }
    }
}

impl<S: SocStore + 'static> AppState<S> {
    pub fn new(store: Arc<S>, config: ServerConfig) -> Self {
        Self::with_coordinator(store, Arc::new(IngestCoordinator::new()), config)
    }

    pub fn with_coordinator(
        store: Arc<S>,
        coordinator: Arc<IngestCoordinator>,
        config: ServerConfig,
    ) -> Self {
        let (sse_tx, _) = broadcast::channel(SSE_CHANNEL_CAPACITY);
        Self {
            store,
            coordinator,
            config: Arc::new(config),
            sse_tx,
            webhook_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_WEBHOOK_DELIVERIES)),
        }
    }

    /// Publishes an [`SseMessage`] to all currently connected SSE clients.
    pub fn broadcast(&self, msg: SseMessage) {
        let _ = self.sse_tx.send(msg);
    }

    /// Creates a new subscriber receiver for `GET /api/stream`.
    pub fn subscribe_sse(&self) -> broadcast::Receiver<SseMessage> {
        self.sse_tx.subscribe()
    }

    /// Returns whether private/loopback HTTP(S) camera streams are permitted by effective server policy.
    pub fn allow_private_http_streams(&self) -> bool {
        self.config.effective_allow_private_http_streams()
    }

    /// Runs a synchronous persistence or engine operation on Tokio's blocking thread pool
    /// so async worker threads never block on SQLite locks or disk I/O.
    pub async fn run_blocking<F, T>(&self, op: F) -> Result<T, ApiError>
    where
        F: FnOnce(Arc<S>, Arc<IngestCoordinator>) -> Result<T, ApiError> + Send + 'static,
        T: Send + 'static,
    {
        let store = Arc::clone(&self.store);
        let coordinator = Arc::clone(&self.coordinator);
        tokio::task::spawn_blocking(move || op(store, coordinator))
            .await
            .map_err(|err| {
                tracing::error!(error = %err, "blocking task failed");
                ApiError::internal("internal server error")
            })?
    }

    /// Records an operator audit entry and broadcasts [`SseMessage::AuditRecorded`] on success.
    ///
    /// Failures are logged rather than failing an already-committed mutation.
    pub async fn record_audit(
        &self,
        actor: String,
        action: &'static str,
        resource_type: &'static str,
        resource_id: String,
        detail: Option<String>,
    ) {
        let entry = self
            .run_blocking(move |store, _| {
                Ok(record_audit_in_store(
                    &*store,
                    &actor,
                    action,
                    resource_type,
                    &resource_id,
                    detail.as_deref(),
                ))
            })
            .await
            .ok()
            .flatten();

        if let Some(entry) = entry {
            self.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
        }
    }
}

/// Synchronously appends an audit entry inside an existing `run_blocking` closure.
///
/// Logs a warning and returns `None` if persistence fails so committed mutations stay consistent.
pub fn record_audit_in_store<S: SocStore>(
    store: &S,
    actor: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    detail: Option<&str>,
) -> Option<AuditLogEntry> {
    match store.append_audit_log(actor, action, resource_type, resource_id, detail, Utc::now()) {
        Ok(entry) => Some(entry),
        Err(err) => {
            tracing::warn!(
                error = %err,
                action,
                resource_type,
                resource_id,
                "failed to append audit log entry"
            );
            None
        }
    }
}
