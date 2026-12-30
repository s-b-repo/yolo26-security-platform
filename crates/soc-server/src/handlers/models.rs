use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::Utc;
use soc_core::{
    default_export_pipeline, validate_id, validate_model_create, ModelCreateInput, ModelPatchInput,
    ModelResponse, ModelsResponse, SocStore, SseMessage,
};

use crate::error::ApiError;
use crate::handlers::{parse_json_body, read_limited_body, MAX_OPERATOR_BODY_BYTES};
use crate::middleware::AuthenticatedUser;
use crate::state::{record_audit_in_store, AppState};

/// `GET /api/models`
pub async fn list_models<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<ModelsResponse>, ApiError> {
    let models = state
        .run_blocking(|store, _| Ok(store.list_models()?))
        .await?;
    Ok(Json(ModelsResponse {
        models,
        export_pipeline: default_export_pipeline(),
    }))
}

/// `POST /api/models` -> `201 { model }`
pub async fn create_model<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<ModelResponse>), ApiError> {
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let raw: ModelCreateInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;
    let validated = validate_model_create(raw)?;

    let (model, audit) = state
        .run_blocking(move |store, _| {
            let created = store.create_model(validated, Utc::now())?;
            let detail = format!(
                "variant={} tier={} status={}",
                created.variant,
                created.tier,
                created.status.as_str()
            );
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "model.create",
                "model",
                &created.id,
                Some(&detail),
            );
            Ok((created, audit))
        })
        .await?;

    state.broadcast(SseMessage::ModelChanged {
        model_id: model.id.clone(),
        status: model.status,
    });
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok((StatusCode::CREATED, Json(ModelResponse { model })))
}

/// `PATCH /api/models/{id}` -> `{ model }`
pub async fn patch_model<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
    Path(raw_id): Path<String>,
    Extension(AuthenticatedUser(actor)): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<ModelResponse>, ApiError> {
    let id = validate_id(&raw_id)?;
    let bytes = read_limited_body(&headers, body, MAX_OPERATOR_BODY_BYTES).await?;
    let patch: ModelPatchInput =
        parse_json_body(&bytes, "invalid JSON body", "invalid request body")?;

    let (model, audit) = state
        .run_blocking(move |store, _| {
            let updated = store.patch_model_status(&id, patch.status)?;
            let detail = format!("status={}", updated.status.as_str());
            let audit = record_audit_in_store(
                &*store,
                &actor,
                "model.update",
                "model",
                &updated.id,
                Some(&detail),
            );
            Ok((updated, audit))
        })
        .await?;

    state.broadcast(SseMessage::ModelChanged {
        model_id: model.id.clone(),
        status: model.status,
    });
    if let Some(entry) = audit {
        state.broadcast(SseMessage::AuditRecorded(Box::new(entry)));
    }

    Ok(Json(ModelResponse { model }))
}
