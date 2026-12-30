use axum::body::Body;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{validate_prune_request, PruneReport, PruneRequest, SocStore};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body, MAX_OPERATOR_BODY_BYTES};
use crate::maintenance::execute_retention_prune;
use crate::middleware::AuthenticatedUser;
use crate::state::AppState;

/// `POST /api/maintenance/prune` -> `200 PruneReport`
pub async fn prune_data<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<PruneReport>, ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: PruneRequest =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_prune_request(raw)?;

    let report = execute_retention_prune(&state, validated.retention_days, Utc::now()).await?;

    let detail = format!(
        "retentionDays={} events={} endedTracks={} auditLogs={}",
        validated.retention_days,
        report.events_deleted,
        report.ended_tracks_deleted,
        report.audit_logs_deleted
    );
    state
        .record_audit(
            actor,
            "maintenance.prune",
            "maintenance",
            "retention".to_string(),
            Some(detail),
        )
        .await;

    Ok(Json(report))
}
