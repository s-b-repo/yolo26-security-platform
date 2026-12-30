//! Background camera heartbeat watchdog and safe retention pruning.

use std::path::{Component, Path};
use std::time::Duration;

use chrono::{DateTime, Utc};
use soc_core::{
    validate_id, CameraHealthTransition, CameraStatus, LogLevel, PruneReport, SocStore, SseMessage,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::ApiError;
use crate::state::AppState;

/// Interval between camera heartbeat watchdog ticks.
pub const WATCHDOG_INTERVAL_SECS: u64 = 10;

/// Interval between scheduled retention pruning runs when `SOC_RETENTION_DAYS` is configured.
pub const RETENTION_PRUNE_INTERVAL_SECS: u64 = 3600;

/// Runs a single camera heartbeat watchdog pass: marks stale cameras degraded/offline,
/// records a `SystemLog` entry per transition, and broadcasts `SystemLogAdded` + `CameraUpdated`.
pub async fn run_watchdog_tick<S: SocStore + 'static>(
    state: &AppState<S>,
    now: DateTime<Utc>,
) -> Result<Vec<CameraHealthTransition>, ApiError> {
    let degraded_secs = state.config.camera_degraded_secs;
    let offline_secs = state.config.camera_offline_secs;

    let (transitions, logs, summaries) = state
        .run_blocking(move |store, _| {
            let transitions = store.mark_stale_cameras(now, degraded_secs, offline_secs)?;
            let mut logs = Vec::with_capacity(transitions.len());
            let mut summaries = Vec::with_capacity(transitions.len());

            for tr in &transitions {
                let level = match tr.to_status {
                    CameraStatus::Offline => LogLevel::Error,
                    CameraStatus::Degraded => LogLevel::Warn,
                    CameraStatus::Online => LogLevel::Info,
                };
                let msg = format!(
                    "camera {} transitioned {} -> {} (heartbeat timeout)",
                    tr.camera_id,
                    tr.from_status.as_str(),
                    tr.to_status.as_str()
                );
                match store.append_log(level, "watchdog", &msg, now) {
                    Ok(entry) => logs.push(entry),
                    Err(err) => {
                        tracing::warn!(
                            camera_id = %tr.camera_id,
                            error = %err,
                            "failed to write watchdog system log"
                        );
                    }
                }
                if let Ok(Some(cam)) = store.get_camera(&tr.camera_id) {
                    summaries.push(cam.summary());
                }
            }

            Ok((transitions, logs, summaries))
        })
        .await?;

    for log in logs {
        state.broadcast(SseMessage::SystemLogAdded(Box::new(log)));
    }
    for summary in summaries {
        state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    }

    Ok(transitions)
}

/// Validates that `event_id` is a safe single-component evidence subdirectory name
/// (not `"cameras"`, no `".."`, no path separators, valid ID format).
fn is_safe_evidence_subdir_name(event_id: &str) -> bool {
    if event_id.is_empty()
        || event_id.eq_ignore_ascii_case("cameras")
        || event_id.contains("..")
        || event_id.contains('/')
        || event_id.contains('\\')
    {
        return false;
    }
    if validate_id(event_id).is_err() {
        return false;
    }
    let mut comps = Path::new(event_id).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// Safely removes `<evidence_dir>/<event_id>` ONLY when `event_id` is validated and the
/// target directory is a real non-symlink directory, without ever following symlinks.
pub async fn safe_remove_evidence_event_dir(evidence_dir: &Path, event_id: &str) -> bool {
    if !is_safe_evidence_subdir_name(event_id) {
        tracing::warn!(event_id, "refusing to prune unsafe evidence directory name");
        return false;
    }

    let target = evidence_dir.join(event_id);
    let meta = match tokio::fs::symlink_metadata(&target).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        Err(err) => {
            tracing::warn!(path = %target.display(), error = %err, "failed to stat evidence dir");
            return false;
        }
    };

    if meta.file_type().is_symlink() || !meta.is_dir() {
        tracing::warn!(
            path = %target.display(),
            "refusing to delete symlink or non-directory evidence entry"
        );
        return false;
    }

    let mut read_dir = match tokio::fs::read_dir(&target).await {
        Ok(rd) => rd,
        Err(err) => {
            tracing::warn!(path = %target.display(), error = %err, "failed to read evidence dir");
            return false;
        }
    };

    let mut skipped_unsafe = false;
    while let Ok(Some(entry)) = read_dir.next_entry().await {
        let entry_path = entry.path();
        match entry.file_type().await {
            Ok(ft) if ft.is_file() => {
                if let Err(err) = tokio::fs::remove_file(&entry_path).await {
                    tracing::warn!(
                        path = %entry_path.display(),
                        error = %err,
                        "failed to remove pruned evidence file"
                    );
                    skipped_unsafe = true;
                }
            }
            Ok(ft) if ft.is_symlink() => {
                tracing::warn!(
                    path = %entry_path.display(),
                    "refusing to follow or remove symlink inside evidence directory"
                );
                skipped_unsafe = true;
            }
            Ok(_) => {
                tracing::warn!(
                    path = %entry_path.display(),
                    "skipping unexpected non-file entry inside evidence directory"
                );
                skipped_unsafe = true;
            }
            Err(err) => {
                tracing::warn!(
                    path = %entry_path.display(),
                    error = %err,
                    "failed to inspect entry inside evidence directory"
                );
                skipped_unsafe = true;
            }
        }
    }

    if skipped_unsafe {
        return false;
    }

    match tokio::fs::remove_dir(&target).await {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(
                path = %target.display(),
                error = %err,
                "failed to remove pruned evidence directory"
            );
            false
        }
    }
}

/// Safely removes evidence directories for all deleted event IDs returned by `prune_old_data`.
pub async fn delete_pruned_evidence_dirs(evidence_dir: &Path, event_ids: &[String]) -> usize {
    let mut removed = 0usize;
    for event_id in event_ids {
        if safe_remove_evidence_event_dir(evidence_dir, event_id).await {
            removed += 1;
        }
    }
    removed
}

/// Executes database retention pruning plus safe on-disk evidence directory cleanup.
pub async fn execute_retention_prune<S: SocStore + 'static>(
    state: &AppState<S>,
    retention_days: u32,
    now: DateTime<Utc>,
) -> Result<PruneReport, ApiError> {
    let report = state
        .run_blocking(move |store, _| Ok(store.prune_old_data(retention_days, now)?))
        .await?;

    let removed_dirs =
        delete_pruned_evidence_dirs(&state.config.evidence_dir, &report.evidence_event_ids).await;
    if removed_dirs > 0 {
        tracing::info!(
            retention_days,
            removed_dirs,
            events_deleted = report.events_deleted,
            "removed pruned evidence directories"
        );
    }

    Ok(report)
}

/// Spawns the periodic 10-second camera heartbeat watchdog task, cleanly cancelled via `shutdown_rx`.
pub fn spawn_watchdog_task<S: SocStore + 'static>(
    state: AppState<S>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(WATCHDOG_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate first tick so startup does not fire prematurely.
        interval.tick().await;

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    match run_watchdog_tick(&state, Utc::now()).await {
                        Ok(transitions) if !transitions.is_empty() => {
                            tracing::info!(
                                transitions = transitions.len(),
                                "camera heartbeat watchdog recorded health transitions"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(
                                status = %err.status,
                                error = %err.message,
                                "camera heartbeat watchdog tick failed"
                            );
                        }
                    }
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        tracing::debug!("camera heartbeat watchdog shutting down");
                        break;
                    }
                }
            }
        }
    })
}

/// Spawns the hourly background retention pruning task when `SOC_RETENTION_DAYS` is configured,
/// cleanly cancelled via `shutdown_rx`.
pub fn spawn_retention_task<S: SocStore + 'static>(
    state: AppState<S>,
    retention_days: u32,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(RETENTION_PRUNE_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Wait a full hour before the first scheduled pass (operators can run manual prune anytime).
        interval.tick().await;

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let now = Utc::now();
                    match execute_retention_prune(&state, retention_days, now).await {
                        Ok(report) => {
                            if report.events_deleted > 0
                                || report.ended_tracks_deleted > 0
                                || report.audit_logs_deleted > 0
                            {
                                let msg = format!(
                                    "scheduled retention prune ({retention_days}d): deleted {} events, {} ended tracks, {} audit logs",
                                    report.events_deleted,
                                    report.ended_tracks_deleted,
                                    report.audit_logs_deleted
                                );
                                tracing::info!("{msg}");
                                let log_msg = msg.clone();
                                if let Ok(Some(log)) = state
                                    .run_blocking(move |store, _| {
                                        Ok(store.append_log(LogLevel::Info, "retention", &log_msg, now).ok())
                                    })
                                    .await
                                {
                                    state.broadcast(SseMessage::SystemLogAdded(Box::new(log)));
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                status = %err.status,
                                error = %err.message,
                                "scheduled retention prune failed"
                            );
                        }
                    }
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        tracing::debug!("retention prune task shutting down");
                        break;
                    }
                }
            }
        }
    })
}
