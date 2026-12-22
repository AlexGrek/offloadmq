use std::sync::Arc;

use axum::{Json, extract::State};
use serde::Serialize;

use crate::{
    error::AppError, middleware::AuthenticatedUser, services::offload_factory, state::AppState,
};

#[derive(Debug, Serialize)]
pub struct CapabilityDetailsResponse {
    /// Base capability -> agent-pushed details document (opaque).
    pub details: serde_json::Map<String, serde_json::Value>,
}

/// GET /api/capability-details
pub async fn list(
    State(state): State<Arc<AppState>>,
    AuthenticatedUser(_): AuthenticatedUser,
) -> Result<Json<CapabilityDetailsResponse>, AppError> {
    let details = offload_factory::chat_client(&state)
        .await?
        .capability_details()
        .await?;
    Ok(Json(CapabilityDetailsResponse { details }))
}
