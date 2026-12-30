use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{
    invalidate_rules_cache, validate_id, validate_rule_create, validate_rule_patch, OkResponse,
    RuleCreateInput, RulePatchInput, RuleResponse, RulesResponse, SocStore, SseMessage,
};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body, MAX_OPERATOR_BODY_BYTES};
use crate::middleware::AuthenticatedUser;
use crate::state::{record_audit_in_store, AppState};

/// `GET /api/rules`
pub async fn list_rules<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<RulesResponse>, ApiError> {
    let rules = state
        .run_blocking(|store, _| Ok(store.list_rules()?))
        .await?;
    Ok(Json(RulesResponse { rules }))
}

/// `POST /api/rules` -> `201 { rule }` (invalidates rules cache)
pub async fn create_rule<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<RuleResponse>), ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: RuleCreateInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_rule_create(raw)?;

    let (rule, audit) = state
        .run_blocking(move |store, _| {
            let created = store.create_rule(validated, Utc::now())?;
            invalidate_rules_cache();
            let detail = format!(
                "name={} severity={}",
                created.name,
                created.severity.as_str()
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "rule.create",
                "rule",
                &created.id,
                Some(&detail),
            );
            Ok((created, audit))
        })
        .await?;

    state.broadcast(SseMessage::RuleChanged {
        rule_id: rule.id.clone(),
        action: "created".to_string(),
    });
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok((StatusCode::CREATED, Json(RuleResponse { rule })))
}

/// `PATCH /api/rules/{id}` -> `{ rule }` (invalidates rules cache)
pub async fn patch_rule<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<RuleResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: RulePatchInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_rule_patch(raw)?;

    let (rule, audit) = state
        .run_blocking(move |store, _| {
            let updated = store.patch_rule(&id, validated)?;
            invalidate_rules_cache();
            let detail = format!(
                "enabled={} severity={}",
                updated.enabled,
                updated.severity.as_str()
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "rule.update",
                "rule",
                &updated.id,
                Some(&detail),
            );
            Ok((updated, audit))
        })
        .await?;

    state.broadcast(SseMessage::RuleChanged {
        rule_id: rule.id.clone(),
        action: "updated".to_string(),
    });
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(RuleResponse { rule }))
}

/// `DELETE /api/rules/{id}` -> `{ ok: true }` (invalidates rules cache)
pub async fn delete_rule<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
) -> Result<Json<OkResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let rule_id = id.clone();
    let audit = state
        .run_blocking(move |store, _| {
            store.delete_rule(&id)?;
            invalidate_rules_cache();
            let audit = record_audit_in_store(&*store, &actor, "rule.delete", "rule", &id, None);
            Ok(audit)
        })
        .await?;

    state.broadcast(SseMessage::RuleChanged {
        rule_id,
        action: "deleted".to_string(),
    });
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(OkResponse { ok: true }))
}
