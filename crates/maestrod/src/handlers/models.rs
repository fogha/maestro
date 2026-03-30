//! Model management endpoints: list, pull, load, unload, delete.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tracing::info;

use crate::state::AppState;

/// `GET /v1/models/detail` — per-model detail: engine, hardware tier, state, size, GPU config.
///
/// Unlike `/v1/models` (OpenAI list), this endpoint is Maestro-specific and is designed for
/// the TUI models tab and programmatic introspection.  It aggregates:
///   - All engine entries from the registry (hardware tier, native GPU config)
///   - `list_loaded_models()` from each engine (which models are actually in memory)
///   - `ModelStore` state (hot/warming/cold/cooling)
pub async fn list_models_detail(state: State<Arc<AppState>>) -> Json<Value> {
    let entries = state.engine_registry.all_entries();
    let default_name = state.engine_registry.default_name().to_string();

    let mut result: Vec<Value> = Vec::new();

    for entry in &entries {
        let loaded = entry.engine.list_loaded_models().await;
        for info in loaded {
            let store_state = state.model_store.get_state(&info.name).to_string();

            let size_display = info.size_bytes.map(format_bytes);

            result.push(json!({
                "id":           info.name,
                "engine":       entry.name,
                "hardware":     entry.hardware.as_str(),
                "state":        store_state,
                "size_bytes":   info.size_bytes,
                "size_display": size_display,
                "n_gpu_layers": entry.n_gpu_layers,
                "context_size": entry.context_size,
                "is_default":   entry.name == default_name,
            }));
        }
    }

    Json(json!({ "models": result }))
}

fn format_bytes(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.0} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", b / 1024)
    }
}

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

#[derive(Deserialize)]
pub struct ModelRequest {
    pub model: String,
}

/// `POST /v1/models/pull` — pull/download a model, streaming progress as SSE.
pub async fn pull_model(
    state: State<Arc<AppState>>,
    Json(body): Json<ModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    info!(model = %body.model, "pull_model requested");

    let progress_stream = state
        .engine
        .pull_model(&body.model)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))))?;

    let sse_stream = progress_stream.map(|p| {
        let data = serde_json::to_string(&p).unwrap_or_default();
        Ok::<_, std::convert::Infallible>(Event::default().data(data))
    });

    Ok(Sse::new(sse_stream))
}

/// `POST /v1/models/load` — warm a model into engine memory.
pub async fn load_model(
    state: State<Arc<AppState>>,
    Json(body): Json<ModelRequest>,
) -> (StatusCode, Json<Value>) {
    info!(model = %body.model, "load_model requested");

    state.model_store.set_warming(&body.model);

    match state.engine.load_model(&body.model).await {
        Ok(()) => {
            state.model_store.set_hot(&body.model, None);
            (
                StatusCode::OK,
                Json(json!({"status": "loaded", "model": body.model})),
            )
        }
        Err(e) => {
            state.model_store.set_cold(&body.model);
            (StatusCode::BAD_GATEWAY, Json(json!({"error": e})))
        }
    }
}

/// `POST /v1/models/unload` — evict a model from engine memory.
pub async fn unload_model(
    state: State<Arc<AppState>>,
    Json(body): Json<ModelRequest>,
) -> (StatusCode, Json<Value>) {
    info!(model = %body.model, "unload_model requested");

    match state.engine.unload_model(&body.model).await {
        Ok(()) => {
            state.model_store.set_cold(&body.model);
            (
                StatusCode::OK,
                Json(json!({"status": "unloaded", "model": body.model})),
            )
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))),
    }
}

/// `DELETE /v1/models` — delete a model from the engine.
pub async fn delete_model(
    state: State<Arc<AppState>>,
    Json(body): Json<ModelRequest>,
) -> (StatusCode, Json<Value>) {
    info!(model = %body.model, "delete_model requested");

    match state.engine.delete_model(&body.model).await {
        Ok(()) => {
            state.model_store.set_cold(&body.model);
            (
                StatusCode::OK,
                Json(json!({"status": "deleted", "model": body.model})),
            )
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))),
    }
}
