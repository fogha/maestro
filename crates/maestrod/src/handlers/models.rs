//! OpenAI-compatible `GET /v1/models` endpoint.

use axum::{Json, extract::State};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::state::AppState;

/// `GET /v1/models` — returns available models in OpenAI list format.
pub async fn list_models(state: State<Arc<AppState>>) -> Json<Value> {
    let models = state.engine.list_models().await;

    let data: Vec<Value> = models
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "created": 0,
                "owned_by": m.owned_by,
            })
        })
        .collect();

    Json(json!({
        "object": "list",
        "data": data,
    }))
}
