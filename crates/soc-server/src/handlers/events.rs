use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{
    events_to_csv, normalize_upper_id, validate_event_patch, validate_filter_token,
    EventDetailResponse, EventFilter, EventPatchInput, EventResponse, EventStatusFilter,
    EventsResponse, Severity, SocStore, SseMessage,
};

use crate::error::ApiError;
use crate::handlers::{
    extract_pagination, first_query_param, parse_json_body, read_limited_body,
    MAX_OPERATOR_BODY_BYTES,
};
use crate::middleware::AuthenticatedUser;
use crate::state::{record_audit_in_store, AppState};

/// Maximum number of security events exported in a single `/api/events/export` download.
pub const MAX_EXPORT_EVENTS: u32 = 5_000;

fn build_event_filter(params: &[(String, String)], limit: u32, offset: u32) -> EventFilter {
    let severity = first_query_param(params, "severity")
        .filter(|s| !s.is_empty())
        .and_then(Severity::parse_str);

    let status = first_query_param(params, "status")
        .filter(|s| !s.is_empty())
        .and_then(EventStatusFilter::parse_str);

    let camera_id = first_query_param(params, "cameraId")
        .filter(|s| !s.is_empty())
        .and_then(|s| normalize_upper_id(s).ok());

    let event_type = first_query_param(params, "type")
        .filter(|s| !s.is_empty())
        .and_then(|s| validate_filter_token(s).ok());

    let q = first_query_param(params, "q")
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>());

    EventFilter {
        severity,
        status,
        camera_id,
        event_type,
        q,
        limit,
        offset,
    }
}

/// `GET /api/events`
pub async fn list_events<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Query(params): Query<Vec<(String, String)>>,
) -> Result<Json<EventsResponse>, ApiError> {
    let pagination = extract_pagination(&params, 60)?;
    let filter = build_event_filter(&params, pagination.limit, pagination.offset);

    let response = state
        .run_blocking(move |store, _| Ok(store.list_events(&filter)?))
        .await?;

    Ok(Json(response))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Csv,
    Json,
}

/// `GET /api/events/export?format=csv|json` (Basic Auth protected, RFC 4180 formula-safe CSV or JSON)
pub async fn export_events<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Query(params): Query<Vec<(String, String)>>,
) -> Result<Response, ApiError> {
    let format = match first_query_param(&params, "format").map(str::trim) {
        None | Some("") => ExportFormat::Csv,
        Some(raw) if raw.eq_ignore_ascii_case("csv") => ExportFormat::Csv,
        Some(raw) if raw.eq_ignore_ascii_case("json") => ExportFormat::Json,
        Some(_) => return Err(ApiError::bad_request("format must be csv or json")),
    };

    let limit = match first_query_param(&params, "limit").map(str::trim) {
        None | Some("") => MAX_EXPORT_EVENTS,
        Some(raw) => {
            let parsed = raw
                .parse::<u32>()
                .map_err(|_| ApiError::bad_request("invalid export limit"))?;
            if parsed == 0 || parsed > MAX_EXPORT_EVENTS {
                return Err(ApiError::bad_request("export limit must be 1..=5000"));
            }
            parsed
        }
    };

    let filter = build_event_filter(&params, limit, 0);
    let items = state
        .run_blocking(move |store, _| Ok(store.list_events(&filter)?.items))
        .await?;

    match format {
        ExportFormat::Csv => {
            let csv = events_to_csv(&items);
            Ok((
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/csv; charset=utf-8"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"soc-events.csv\""),
                    ),
                ],
                csv,
            )
                .into_response())
        }
        ExportFormat::Json => {
            let json_bytes = serde_json::to_vec_pretty(&items).map_err(|err| {
                tracing::error!(error = %err, "failed to serialize JSON event export");
                ApiError::internal("internal server error")
            })?;
            Ok((
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"soc-events.json\""),
                    ),
                ],
                json_bytes,
            )
                .into_response())
        }
    }
}

/// `GET /api/events/{id}`
pub async fn get_event<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
) -> Result<Json<EventDetailResponse>, ApiError> {
    let id = normalize_upper_id(&raw_id)?;
    let detail = state
        .run_blocking(move |store, _| {
            store
                .get_event_detail(&id)?
                .ok_or_else(|| ApiError::not_found("event not found"))
        })
        .await?;
    Ok(Json(detail))
}

/// `PATCH /api/events/{id}`
pub async fn patch_event<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<EventResponse>, ApiError> {
    let id = normalize_upper_id(&raw_id)?;
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: EventPatchInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_event_patch(raw)?;

    let (event, audit) = state
        .run_blocking(move |store, _| {
            let updated = store.patch_event(&id, validated, &actor, Utc::now())?;
            let detail = format!("status={}", updated.status.as_str());
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "event.update",
                "event",
                &updated.id,
                Some(&detail),
            );
            Ok((updated, audit))
        })
        .await?;

    state.broadcast(SseMessage::EventUpdated(Box::new(event.clone())));
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(EventResponse { event }))
}
