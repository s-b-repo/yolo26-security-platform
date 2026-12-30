use std::path::{Component, Path as FsPath};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use soc_core::{
    normalize_upper_id, Detection, EvidenceUploadResponse, SocStore, SseMessage, TrailPoint,
};
use uuid::Uuid;

use crate::error::ApiError;
use crate::handlers::{read_limited_body, MAX_EVIDENCE_BODY_BYTES};
use crate::state::AppState;

const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8, 0xFF];
const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageFormat {
    Jpeg,
    Png,
}

impl ImageFormat {
    const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DetectionsMetadata<'a> {
    event_id: &'a str,
    camera_id: &'a str,
    #[serde(rename = "type")]
    event_type: &'a str,
    timestamp: chrono::DateTime<chrono::Utc>,
    model: &'a str,
    zone: Option<&'a str>,
    confidence: f64,
    frames_confirmed: u32,
    detections: &'a [Detection],
    trail: &'a [TrailPoint],
}

/// Validates an evidence artifact filename strictly against `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`
/// and rejects any `".."` sequence or multi-component path.
pub fn is_valid_evidence_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    if name.contains("..") {
        return false;
    }
    let mut comps = FsPath::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

fn detect_image_format(headers: &HeaderMap, bytes: &[u8]) -> Result<ImageFormat, ApiError> {
    if bytes.is_empty() {
        return Err(ApiError::bad_request("empty image payload"));
    }

    let declared = match headers.get(header::CONTENT_TYPE) {
        Some(val) => {
            let ct = val
                .to_str()
                .ok()
                .and_then(|s| s.split(';').next())
                .map(|s| s.trim().to_ascii_lowercase());
            match ct.as_deref() {
                Some("image/jpeg") => Some(ImageFormat::Jpeg),
                Some("image/png") => Some(ImageFormat::Png),
                _ => {
                    return Err(ApiError::unsupported_media_type(
                        "image/jpeg or image/png required",
                    ));
                }
            }
        }
        None => None,
    };

    let detected = if bytes.starts_with(JPEG_MAGIC) {
        ImageFormat::Jpeg
    } else if bytes.starts_with(PNG_MAGIC) {
        ImageFormat::Png
    } else {
        return Err(ApiError::bad_request("invalid JPEG or PNG image"));
    };

    if let Some(expected) = declared {
        if expected != detected {
            return Err(ApiError::bad_request(
                "content-type does not match image data",
            ));
        }
    }

    Ok(detected)
}

async fn atomic_write_file(dir: &FsPath, filename: &str, data: &[u8]) -> Result<(), ApiError> {
    tokio::fs::create_dir_all(dir).await.map_err(|err| {
        tracing::error!(dir = %dir.display(), error = %err, "failed to create evidence directory");
        ApiError::internal("internal server error")
    })?;

    let tmp_name = format!(".tmp-{}", Uuid::new_v4().simple());
    let tmp_path = dir.join(&tmp_name);
    let final_path = dir.join(filename);

    if let Err(err) = tokio::fs::write(&tmp_path, data).await {
        tracing::error!(path = %tmp_path.display(), error = %err, "failed to write temp evidence file");
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(ApiError::internal("internal server error"));
    }

    if let Err(err) = tokio::fs::rename(&tmp_path, &final_path).await {
        tracing::error!(path = %final_path.display(), error = %err, "failed to finalize evidence file");
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(ApiError::internal("internal server error"));
    }

    Ok(())
}

fn content_type_for_evidence(filename: &str) -> &'static str {
    let guessed = mime_guess::from_path(filename).first_raw();
    match guessed {
        Some("image/jpeg") => "image/jpeg",
        Some("image/png") => "image/png",
        Some("application/json") => "application/json; charset=utf-8",
        Some("video/mp4") => "video/mp4",
        Some("video/webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

async fn serve_evidence_file(dir: &FsPath, filename: &str) -> Result<Response, ApiError> {
    if !is_valid_evidence_filename(filename) {
        return Err(ApiError::bad_request("invalid filename"));
    }

    let path = dir.join(filename);
    let meta = match tokio::fs::symlink_metadata(&path).await {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("evidence artifact not found"));
        }
        Err(err) => {
            tracing::error!(path = %path.display(), error = %err, "failed to stat evidence artifact");
            return Err(ApiError::internal("internal server error"));
        }
    };

    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ApiError::not_found("evidence artifact not found"));
    }

    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("evidence artifact not found"));
        }
        Err(err) => {
            tracing::error!(path = %path.display(), error = %err, "failed to read evidence artifact");
            return Err(ApiError::internal("internal server error"));
        }
    };

    let content_type = content_type_for_evidence(filename);
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
        bytes,
    )
        .into_response())
}

/// `POST /api/ingest/evidence/{event_id}` (Bearer auth, max 5 MiB JPEG/PNG)
pub async fn upload_event_evidence<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_event_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<EvidenceUploadResponse>), ApiError> {
    let event_id = normalize_upper_id(&raw_event_id)?;
    let bytes = read_limited_body(&headers, body, MAX_EVIDENCE_BODY_BYTES).await?;
    let format = detect_image_format(&headers, &bytes)?;

    let lookup_id = event_id.clone();
    let event = state
        .run_blocking(move |store, _| {
            store
                .get_event(&lookup_id)?
                .ok_or_else(|| ApiError::not_found("event not found"))
        })
        .await?;

    let filename = format!("snapshot.{}", format.extension());
    let event_dir = state.config.evidence_dir.join(&event_id);
    atomic_write_file(&event_dir, &filename, &bytes).await?;

    let metadata = DetectionsMetadata {
        event_id: &event.id,
        camera_id: &event.camera_id,
        event_type: &event.event_type,
        timestamp: event.timestamp,
        model: &event.model,
        zone: event.zone.as_deref(),
        confidence: event.confidence,
        frames_confirmed: event.frames_confirmed,
        detections: &event.evidence.detections,
        trail: &event.evidence.trail,
    };
    let detections_json = serde_json::to_vec_pretty(&metadata).map_err(|err| {
        tracing::error!(error = %err, "failed to serialize detections.json");
        ApiError::internal("internal server error")
    })?;
    atomic_write_file(&event_dir, "detections.json", &detections_json).await?;

    let snapshot_url = format!("/api/evidence/{event_id}/{filename}");
    let attach_id = event_id.clone();
    let attach_url = snapshot_url.clone();
    let updated_event = state
        .run_blocking(move |store, _| Ok(store.attach_event_snapshot(&attach_id, &attach_url)?))
        .await?;

    state.broadcast(SseMessage::EventUpdated(Box::new(updated_event)));

    Ok((
        StatusCode::CREATED,
        Json(EvidenceUploadResponse {
            ok: true,
            snapshot: snapshot_url,
        }),
    ))
}

/// Derives a safe filename under `cameras/` for any valid normalized camera ID.
///
/// Uses `{cam_id}.{ext}` when it satisfies [`is_valid_evidence_filename`]; for valid IDs
/// containing `:` or `..`, derives a deterministic collision-free `cam-<sha256>.<ext>` name
/// (68-char lowercase prefix, impossible to collide with <=64-char uppercase camera IDs).
fn camera_snapshot_filename(cam_id: &str, ext: &str) -> String {
    let direct = format!("{cam_id}.{ext}");
    if is_valid_evidence_filename(&direct) {
        direct
    } else {
        let digest = soc_core::model_sha256_bytes(cam_id.as_bytes());
        let hex_part = digest.strip_prefix("sha256:").unwrap_or(&digest);
        format!("cam-{hex_part}.{ext}")
    }
}

/// `POST /api/ingest/cameras/{id}/snapshot` (Bearer auth, max 5 MiB JPEG/PNG)
pub async fn upload_camera_snapshot<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_cam_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<EvidenceUploadResponse>), ApiError> {
    let cam_id = normalize_upper_id(&raw_cam_id)?;
    let bytes = read_limited_body(&headers, body, MAX_EVIDENCE_BODY_BYTES).await?;
    let format = detect_image_format(&headers, &bytes)?;

    let check_id = cam_id.clone();
    state
        .run_blocking(move |store, _| {
            if store.get_camera(&check_id)?.is_none() {
                return Err(ApiError::not_found("camera not found"));
            }
            Ok(())
        })
        .await?;

    let filename = camera_snapshot_filename(&cam_id, format.extension());
    let cameras_dir = state.config.evidence_dir.join("cameras");
    atomic_write_file(&cameras_dir, &filename, &bytes).await?;

    let snapshot_url = format!("/api/evidence/cameras/{filename}");
    let update_id = cam_id.clone();
    let update_url = snapshot_url.clone();
    let summary = state
        .run_blocking(move |store, _| {
            store.update_camera_snapshot(&update_id, &update_url)?;
            Ok(store.get_camera(&update_id)?.map(|c| c.summary()))
        })
        .await?;

    if let Some(summary) = summary {
        state.broadcast(SseMessage::CameraUpdated(Box::new(summary)));
    }

    Ok((
        StatusCode::CREATED,
        Json(EvidenceUploadResponse {
            ok: true,
            snapshot: snapshot_url,
        }),
    ))
}

/// `GET /api/evidence/cameras/{filename}` (Basic Auth protected)
pub async fn get_camera_evidence<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(filename): Path<String>,
) -> Result<Response, ApiError> {
    if !is_valid_evidence_filename(&filename) {
        return Err(ApiError::bad_request("invalid filename"));
    }
    let dir = state.config.evidence_dir.join("cameras");
    serve_evidence_file(&dir, &filename).await
}

/// `GET /api/evidence/{event_id}/{filename}` (Basic Auth protected)
pub async fn get_event_evidence<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path((raw_event_id, filename)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let event_id = normalize_upper_id(&raw_event_id)?;
    if !is_valid_evidence_filename(&filename) {
        return Err(ApiError::bad_request("invalid filename"));
    }
    let dir = state.config.evidence_dir.join(event_id);
    serve_evidence_file(&dir, &filename).await
}
