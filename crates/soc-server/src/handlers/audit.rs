use axum::extract::{Query, State};
use axum::Json;
use soc_core::{validate_filter_token, AuditLogFilter, AuditLogsResponse, SocStore};

use crate::error::ApiError;
use crate::handlers::{extract_pagination, first_query_param};
use crate::state::AppState;

/// `GET /api/audit?limit=50&offset=0&resourceType=&actor=`
pub async fn list_audit_logs<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Query(params): Query<Vec<(String, String)>>,
) -> Result<Json<AuditLogsResponse>, ApiError> {
    let pagination = extract_pagination(&params, 50)?;

    let resource_type = match first_query_param(&params, "resourceType") {
        Some(raw) if !raw.trim().is_empty() => Some(validate_filter_token(raw)?),
        _ => None,
    };

    let actor = match first_query_param(&params, "actor") {
        Some(raw) if !raw.trim().is_empty() => {
            let trimmed = raw.trim();
            if trimmed.chars().count() > 128 || trimmed.chars().any(|c| c.is_control()) {
                return Err(ApiError::bad_request("invalid actor filter"));
            }
            Some(trimmed.to_string())
        }
        _ => None,
    };

    let filter = AuditLogFilter {
        limit: pagination.limit,
        offset: pagination.offset,
        resource_type,
        actor,
    };

    let response = state
        .run_blocking(move |store, _| Ok(store.list_audit_logs(&filter)?))
        .await?;

    Ok(Json(response))
}
