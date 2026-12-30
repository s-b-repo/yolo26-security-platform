use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use chrono::Utc;
use serde::Serialize;
use soc_core::{DashboardData, SocStore};

use crate::assets;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub service: &'static str,
}

/// `GET /api/health`
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        service: "yolo26-soc-server",
    })
}

/// `GET /api/architecture` (precomputed SHA-256 ETag, zero-copy `Bytes::from_static`, `304`)
pub async fn architecture(headers: HeaderMap) -> Response {
    assets::architecture_json(&headers)
}

/// `GET /api/dashboard`
pub async fn dashboard<S: SocStore + 'static>(
    State(state): State<AppState<S>>,
) -> Result<Json<DashboardData>, ApiError> {
    let data = state
        .run_blocking(move |store, _| Ok(store.get_dashboard(Utc::now())?))
        .await?;
    Ok(Json(data))
}
