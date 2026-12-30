use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use soc_core::{
    normalize_upper_id, validate_ingest_camera_register_with_policy, Camera,
    IngestCameraRegisterInput, IngestCameraRegisterResponse, IngestCamerasResponse, IngestPayload,
    IngestResponse, SocStore, SseMessage, MAX_INGEST_BODY_BYTES,
};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body};
use crate::state::AppState;
use crate::webhooks;

/// `GET /api/ingest/cameras` (returns raw `streamUrl` for authenticated workers; `404` if empty)
pub async fn list_ingest_cameras<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<IngestCamerasResponse>, ApiError> {
    let cameras = state
        .run_blocking(|store, _| {
            let cams = store.list_cameras()?;
            if cams.is_empty() {
                return Err(ApiError::not_found("no cameras registered"));
            }
            Ok(cams.iter().map(Camera::to_ingest_record).collect())
        })
        .await?;

    Ok(Json(IngestCamerasResponse { cameras }))
}

/// `POST /api/ingest/cameras` (max 64 KiB body; RTSP/RTSPS or SSRF-checked HTTPS, plus loopback HTTP when `SOC_ALLOW_PRIVATE_HTTP_STREAMS=true`) -> `201 { cameraId }`
pub async fn register_ingest_camera<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<IngestCameraRegisterResponse>), ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_INGEST_BODY_BYTES).await?;
    let raw: IngestCameraRegisterInput =
        parse_json_body(&bytes, "invalid JSON", "invalid request body")?;
    let validated =
        validate_ingest_camera_register_with_policy(raw, state.allow_private_http_streams())?;

    let (camera_id, summary) = state
        .run_blocking(move |store, _| {
            let cam = store.upsert_ingest_camera(validated, Utc::now())?;
            let summary = cam.summary();
            Ok((cam.id, summary))
        })
        .await?;

    state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));

    Ok((
        StatusCode::CREATED,
        Json(IngestCameraRegisterResponse { camera_id }),
    ))
}

/// `POST /api/ingest` (max 64 KiB body, delegates to `IngestCoordinator`) -> `200 { ok, activeTracks, eventsFired }`
pub async fn post_ingest<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<IngestResponse>, ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_INGEST_BODY_BYTES).await?;
    let payload: IngestPayload =
        parse_json_body(&bytes, "invalid JSON", "invalid ingest payload")?;
    let now = Utc::now();

    let (response, camera_id, camera_summary, fired_events) = state
        .run_blocking(move |store, coordinator| {
            let out = coordinator.ingest(&*store, &payload, now, None)?;
            let normalized_cam_id = normalize_upper_id(&payload.camera_id)
                .unwrap_or_else(|_| payload.camera_id.trim().to_ascii_uppercase());

            let camera_summary = store
                .get_camera(&normalized_cam_id)
                .ok()
                .flatten()
                .map(|c| c.summary());

            let mut fired_events = Vec::with_capacity(out.events_fired.len());
            for event_id in &out.events_fired {
                if let Ok(Some(evt)) = store.get_event(event_id) {
                    fired_events.push(evt);
                }
            }

            Ok((out, normalized_cam_id, camera_summary, fired_events))
        })
        .await?;

    state.broadcast(SseMessage::TrackBatch {
        camera_id,
        active_tracks: response.active_tracks,
        events_fired: response.events_fired.clone(),
        ts: now,
    });

    for event in &fired_events {
        state.broadcast(SseMessage::EventCreated(Box::new(event.clone())));
    }

    if let Some(summary) = camera_summary {
        state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    }

    if !fired_events.is_empty() {
        webhooks::dispatch_event_webhooks(state.clone(), fired_events);
    }

    Ok(Json(response))
}
