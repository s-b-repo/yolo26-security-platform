use axum::extract::{Path, Query, State};
use axum::Json;
use soc_core::{
    normalize_upper_id, validate_filter_token, validate_id, SocStore, TrackDetailResponse,
    TrackFilter, TrackStatus, TracksResponse,
};

use crate::error::ApiError;
use crate::handlers::{extract_pagination, first_query_param};
use crate::state::AppState;

/// `GET /api/tracks`
pub async fn list_tracks<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Query(params): Query<Vec<(String, String)>>,
) -> Result<Json<TracksResponse>, ApiError> {
    let pagination = extract_pagination(&params, 80)?;

    let status = match first_query_param(&params, "status") {
        Some(raw) if !raw.is_empty() && raw != "all" => match TrackStatus::parse_str(raw) {
            Some(st) => Some(st),
            None => return Err(ApiError::bad_request("invalid status")),
        },
        _ => None,
    };

    let camera_id = first_query_param(&params, "cameraId")
        .filter(|s| !s.is_empty())
        .and_then(|s| normalize_upper_id(s).ok());

    let object_type = first_query_param(&params, "objectType")
        .filter(|s| !s.is_empty())
        .and_then(|s| validate_filter_token(s).ok());

    let filter = TrackFilter {
        status,
        camera_id,
        object_type,
        limit: pagination.limit,
        offset: pagination.offset,
    };

    let response = state
        .run_blocking(move |store, _| Ok(store.list_tracks(&filter)?))
        .await?;

    Ok(Json(response))
}

/// `GET /api/tracks/{id}`
pub async fn get_track<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
) -> Result<Json<TrackDetailResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let detail = state
        .run_blocking(move |store, _| {
            store
                .get_track_detail(&id)?
                .ok_or_else(|| ApiError::not_found("track not found"))
        })
        .await?;
    Ok(Json(detail))
}
