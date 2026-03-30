//! `maestrod` — the Maestro HTTP daemon.
//!
//! Exposes OpenAI-compatible endpoints (`/v1/chat/completions`, `/v1/models`)
//! plus operational endpoints (`/health`, `/version`, `/status`, `/metrics`,
//! `/trace/{id}`).
//!
//! # External integration
//!
//! Any OpenAI-compatible client (Python `openai`, JS `openai`, `curl`, etc.)
//! can target Maestro by pointing `base_url` at `http://localhost:<port>/v1`.
//! The `Authorization` header is accepted but not required.  Use
//! `model: "auto"` to let Maestro pick the best loaded model automatically.

pub mod handlers;
pub mod sandbox;
pub mod state;

use axum::{
    Router,
    http::{HeaderName, Method},
    routing::{get, post},
};
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

use crate::handlers::{chat, health, models};
use crate::state::AppState;

/// Build the Axum router with all routes wired to `state`.
///
/// A permissive CORS layer is applied globally so that browser-based apps and
/// web UIs can call Maestro directly without a proxy.
pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers([
            HeaderName::from_static("content-type"),
            HeaderName::from_static("authorization"),
            HeaderName::from_static("x-maestro-priority"),
        ])
        .expose_headers([
            HeaderName::from_static("x-maestro-trace-id"),
            HeaderName::from_static("x-maestro-model"),
            HeaderName::from_static("x-maestro-engine"),
            HeaderName::from_static("x-maestro-mode"),
            HeaderName::from_static("x-maestro-reasons"),
            HeaderName::from_static("x-maestro-priority"),
            HeaderName::from_static("x-maestro-model-state"),
            HeaderName::from_static("x-first-chunk-ms"),
        ])
        .max_age(std::time::Duration::from_secs(86400));

    Router::new()
        .route("/health", get(health::health))
        .route("/version", get(health::version))
        .route("/status", get(health::status))
        .route("/metrics", get(health::metrics))
        .route("/trace/{id}", get(health::trace_by_id))
        .route("/traces", get(health::traces))
        .route(
            "/v1/models",
            get(models::list_models).delete(models::delete_model),
        )
        .route("/v1/models/detail", get(models::list_models_detail))
        .route("/v1/models/pull", post(models::pull_model))
        .route("/v1/models/load", post(models::load_model))
        .route("/v1/models/unload", post(models::unload_model))
        .route("/v1/chat/completions", post(chat::chat_completions))
        .layer(cors)
        .with_state(state)
}
