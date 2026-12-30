use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{
    normalize_upper_id, validate_camera_create_with_policy, validate_camera_patch, Camera,
    CameraCreateInput, CameraDetailResponse, CameraPatchInput, CameraResponse, CameraStatus,
    CamerasResponse, OkResponse, SocStore, SseMessage,
};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body, MAX_OPERATOR_BODY_BYTES};
use crate::middleware::AuthenticatedUser;
use crate::state::{record_audit_in_store, AppState};

/// `GET /api/cameras` (returns redacted cameras with `streamUrl: ""`)
pub async fn list_cameras<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<CamerasResponse>, ApiError> {
    let cameras = state
        .run_blocking(|store, _| {
            let cams = store.list_cameras()?;
            Ok(cams.into_iter().map(Camera::redacted).collect())
        })
        .await?;
    Ok(Json(CamerasResponse { cameras }))
}

/// `POST /api/cameras` -> `201 { camera }` (redacted)
pub async fn create_camera<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<CameraResponse>), ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: CameraCreateInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_camera_create_with_policy(raw, state.allow_private_http_streams())?;

    let (camera, summary, audit) = state
        .run_blocking(move |store, _| {
            let cam = store.create_camera(validated, Utc::now())?;
            let summary = cam.summary();
            // Never log RTSP/stream URLs in operator audit details.
            let detail = format!("name={} tier={}", cam.name, cam.model_tier.as_str());
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "camera.create",
                "camera",
                &cam.id,
                Some(&detail),
            );
            Ok((cam.redacted(), summary, audit))
        })
        .await?;

    state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok((StatusCode::CREATED, Json(CameraResponse { camera })))
}

/// `GET /api/cameras/{id}` -> `{ camera, activeTracks, recentEvents }` (redacted)
pub async fn get_camera<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
) -> Result<Json<CameraDetailResponse>, ApiError> {
    let id = normalize_upper_id(&raw_id)?;
    let detail = state
        .run_blocking(move |store, _| match store.get_camera_detail(&id)? {
            Some(mut detail) => {
                detail.camera = detail.camera.redacted();
                Ok(detail)
            }
            None => Err(ApiError::not_found("camera not found")),
        })
        .await?;
    Ok(Json(detail))
}

/// `PATCH /api/cameras/{id}` -> `{ camera }` (redacted)
pub async fn patch_camera<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<CameraResponse>, ApiError> {
    let id = normalize_upper_id(&raw_id)?;
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: CameraPatchInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_camera_patch(raw)?;

    let (camera, summary, audit) = state
        .run_blocking(move |store, _| {
            let cam = store.patch_camera(&id, validated)?;
            let summary = cam.summary();
            let detail = format!(
                "status={} zones={}",
                cam.status.as_str(),
                cam.zones.len()
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "camera.update",
                "camera",
                &cam.id,
                Some(&detail),
            );
            Ok((cam.redacted(), summary, audit))
        })
        .await?;

    state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(CameraResponse { camera }))
}

/// `DELETE /api/cameras/{id}` -> `{ ok: true }` (ends active tracks & resets ingest coordinator)
pub async fn delete_camera<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
) -> Result<Json<OkResponse>, ApiError> {
    let id = normalize_upper_id(&raw_id)?;
    let (deleted_summary, audit) = state
        .run_blocking(move |store, coordinator| {
            let existing = store.get_camera(&id)?;
            store.delete_camera(&id)?;
            coordinator.reset_camera(&id);
            let summary = existing.map(|cam| {
                let mut s = cam.summary();
                s.status = CameraStatus::Offline;
                s
            });
            let audit =
                record_audit_in_store(&*store, &actor, "camera.delete", "camera", &id, None);
            Ok((summary, audit))
        })
        .await?;

    if let Some(summary) = deleted_summary {
        state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    }
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(OkResponse { ok: true }))
}
