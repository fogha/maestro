use axum::{extract::State, Json};
use maestro_core::VERSION;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::state::AppState;

pub async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

pub async fn version() -> Json<Value> {
    Json(json!({
        "version": VERSION,
        "name": "maestrod"
    }))
}

pub async fn status(state: State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "running",
        "engine": {
            "kind": state.config.engine.kind,
            "model": state.config.engine.model
        },
        "scheduler": {
            "max_active_streams": state.config.scheduler.max_active_streams,
            "max_queue": state.config.scheduler.max_queue
        }
    }))
}
