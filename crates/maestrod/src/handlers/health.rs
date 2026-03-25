//! Operational endpoints: health, version, status, metrics, and trace retrieval.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use maestro_core::VERSION;
use maestro_core::errors::{ErrorCode, MaestroError};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::state::AppState;

/// `GET /health` — liveness probe, always returns `{"status": "ok"}`.
pub async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// `GET /version` — returns the crate version from `Cargo.toml`.
pub async fn version() -> Json<Value> {
    Json(json!({
        "version": VERSION,
        "name": "maestrod"
    }))
}

/// `GET /status` — rich readiness snapshot: pressure, engine, scheduler.
pub async fn status(state: State<Arc<AppState>>) -> Json<Value> {
    let snapshot = state.resource_snapshot.read().clone();
    let caps = state.engine.capabilities();

    Json(json!({
        "status": "running",
        "mode": format!("{}", snapshot.pressure_level),
        "pressure": {
            "level": snapshot.pressure_level,
            "mem_available_mb": snapshot.mem_available_mb,
            "swap_used_mb": snapshot.swap_used_mb,
            "swap_delta_mb": snapshot.swap_delta_mb,
            "captured_at": snapshot.captured_at
        },
        "engine": {
            "kind": state.config.engine.kind,
            "model": state.config.engine.model,
            "available": true,
            "capabilities": {
                "streaming": caps.streaming,
                "cooperative_cancel": caps.cooperative_cancel,
                "model_mgmt": caps.model_mgmt
            }
        },
        "scheduler": {
            "active": state.metrics.requests_inflight.get(),
            "max_active_streams": state.config.scheduler.max_active_streams,
            "queue_depth": state.metrics.queue_depth.get(),
            "max_queue": state.config.scheduler.max_queue
        }
    }))
}

/// `GET /metrics` — Prometheus exposition format.
pub async fn metrics(state: State<Arc<AppState>>) -> Response {
    let body = state.metrics.render();
    (
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

/// `GET /trace/{id}` — fetch a single trace record by ID.
pub async fn trace_by_id(state: State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state.trace_store.get(&id) {
        Some(record) => Json(json!(record)).into_response(),
        None => {
            let err =
                MaestroError::new(ErrorCode::TraceNotFound, format!("Trace '{id}' not found"));
            (StatusCode::NOT_FOUND, Json(json!(err))).into_response()
        }
    }
}
