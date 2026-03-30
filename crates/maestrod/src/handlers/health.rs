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

/// `GET /status` — rich readiness snapshot: pressure, engine, scheduler, models.
pub async fn status(state: State<Arc<AppState>>) -> Json<Value> {
    let snapshot = state.resource_snapshot.read().clone();
    let model_snapshot = state.model_store.snapshot();
    let residency = state.model_store.residency_config();

    let engines_json: Vec<Value> = state
        .engine_registry
        .all_capabilities()
        .into_iter()
        .map(|(name, caps)| {
            let is_default = name == state.engine_registry.default_name();
            json!({
                "name": name,
                "default": is_default,
                "capabilities": {
                    "streaming": caps.streaming,
                    "cooperative_cancel": caps.cooperative_cancel,
                    "model_mgmt": caps.model_mgmt,
                    "supports_beneficial_parallelism": caps.supports_beneficial_parallelism,
                    "supports_cross_model_concurrency": caps.supports_cross_model_concurrency,
                    "reports_loaded_models": caps.reports_loaded_models
                }
            })
        })
        .collect();

    let routes_json: Vec<Value> = state
        .engine_registry
        .routes()
        .into_iter()
        .map(|(model, engine)| json!({"model": model, "engine": engine}))
        .collect();

    Json(json!({
        "status": "running",
        "mode": format!("{}", snapshot.pressure_level),
        "pressure": {
            "level": snapshot.pressure_level,
            "native_pressure": snapshot.native_pressure,
            "mem_available_mb": snapshot.mem_available_mb,
            "mem_total_mb": snapshot.mem_total_mb,
            "swap_used_mb": snapshot.swap_used_mb,
            "swap_delta_mb": snapshot.swap_delta_mb,
            "gpu_available_mb": snapshot.gpu_available_mb,
            "captured_at": snapshot.captured_at
        },
        "engines": engines_json,
        "routing": routes_json,
        "default_model": state.config.engine.model,
        "scheduler": {
            "active": state.metrics.requests_inflight.get(),
            "max_active_streams": state.config.scheduler.max_active_streams,
            "queue_depth": state.metrics.queue_depth.get(),
            "max_queue": state.config.scheduler.max_queue
        },
        "models": {
            "resident": model_snapshot,
            "hot_count": state.model_store.hot_count(),
            "resident_size_mb": state.model_store.resident_size_mb(),
            "max_resident_models": residency.max_resident_models,
            "max_resident_mb": residency.max_resident_mb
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

/// `GET /traces?limit=N` — return the most recent N trace records (default 30, max 100).
pub async fn traces(
    state: State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30)
        .min(100);
    let records = state.trace_store.recent(limit);
    Json(json!({ "traces": records, "count": records.len() }))
}
