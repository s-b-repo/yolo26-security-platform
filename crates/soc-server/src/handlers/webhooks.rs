use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{
    validate_id, validate_webhook_create, validate_webhook_patch, OkResponse, SocStore, SseMessage,
    WebhookCreateInput, WebhookDeliveryPayload, WebhookPatchInput, WebhookPublic, WebhookResponse,
    WebhooksResponse,
};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body, MAX_OPERATOR_BODY_BYTES};
use crate::middleware::AuthenticatedUser;
use crate::state::{record_audit_in_store, AppState};
use crate::webhooks::{deliver_webhook_once, WebhookDeliveryOutcome};

/// `GET /api/webhooks` -> `200 { webhooks: WebhookPublic[] }` (never leaks `secret`)
pub async fn list_webhooks<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<WebhooksResponse>, ApiError> {
    let webhooks = state
        .run_blocking(|store, _| {
            let list = store.list_webhooks()?;
            Ok(list.into_iter().map(WebhookPublic::from).collect())
        })
        .await?;

    Ok(Json(WebhooksResponse { webhooks }))
}

/// `POST /api/webhooks` -> `201 { webhook: WebhookPublic }`
pub async fn create_webhook<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<WebhookResponse>), ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: WebhookCreateInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let allow_private = state.config.effective_allow_private_webhooks();
    let validated = validate_webhook_create(raw, allow_private)?;

    let (webhook, audit) = state
        .run_blocking(move |store, _| {
            let created = store.create_webhook(validated, Utc::now())?;
            let detail = format!(
                "name={} minSeverity={} enabled={}",
                created.name,
                created.min_severity.as_str(),
                created.enabled
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "webhook.create",
                "webhook",
                &created.id,
                Some(&detail),
            );
            Ok((created.into(), audit))
        })
        .await?;

    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok((StatusCode::CREATED, Json(WebhookResponse { webhook })))
}

/// `PATCH /api/webhooks/{id}` -> `200 { webhook: WebhookPublic }`
pub async fn patch_webhook<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<WebhookResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: WebhookPatchInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let allow_private = state.config.effective_allow_private_webhooks();
    let validated = validate_webhook_patch(raw, allow_private)?;

    let (webhook, audit) = state
        .run_blocking(move |store, _| {
            let updated = store.patch_webhook(&id, validated)?;
            let detail = format!(
                "name={} minSeverity={} enabled={}",
                updated.name,
                updated.min_severity.as_str(),
                updated.enabled
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "webhook.update",
                "webhook",
                &updated.id,
                Some(&detail),
            );
            Ok((updated.into(), audit))
        })
        .await?;

    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(WebhookResponse { webhook }))
}

/// `DELETE /api/webhooks/{id}` -> `200 { ok: true }`
pub async fn delete_webhook<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
) -> Result<Json<OkResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let audit = state
        .run_blocking(move |store, _| {
            store.delete_webhook(&id)?;
            let audit =
                record_audit_in_store(&*store, &actor, "webhook.delete", "webhook", &id, None);
            Ok(audit)
        })
        .await?;

    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(OkResponse { ok: true }))
}

/// `POST /api/webhooks/{id}/test` -> `200 { ok, statusCode, error }`
pub async fn test_webhook<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<WebhookDeliveryOutcome>, ApiError> {
    let id = validate_id(&raw_id)?;
    // Enforce the standard operator body cap even though no request body fields are required.
    let _ = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let lookup_id = id.clone();
    let webhook = state
        .run_blocking(move |store, _| {
            store
                .get_webhook(&lookup_id)?
                .ok_or_else(|| ApiError::not_found("webhook not found"))
        })
        .await?;

    let payload = WebhookDeliveryPayload::for_test(Utc::now());
    let allow_private = state.config.effective_allow_private_webhooks();
    let (outcome, _) = deliver_webhook_once(&webhook, "webhook_test", &payload, allow_private).await;

    let status_code = outcome.status_code;
    let error_msg = outcome.error.clone();
    let ok_flag = outcome.ok;
    let wh_id = webhook.id.clone();

    let audit = state
        .run_blocking(move |store, _| {
            store.record_webhook_delivery(&wh_id, status_code, error_msg.as_deref(), Utc::now())?;
            let status_desc = status_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "none".to_string());
            let detail = format!("ok={ok_flag} status={status_desc}");
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "webhook.test",
                "webhook",
                &wh_id,
                Some(&detail),
            );
            Ok(audit)
        })
        .await?;

    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(outcome))
}
