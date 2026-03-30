//! `maestrod` — the Maestro HTTP daemon.
//!
//! Exposes OpenAI-compatible endpoints (`/v1/chat/completions`, `/v1/models`)
//! plus operational endpoints (`/health`, `/version`, `/status`, `/metrics`,
//! `/trace/{id}`).

pub mod handlers;
pub mod sandbox;
pub mod state;

use axum::{
    Router,
    routing::{get, post},
};
use std::sync::Arc;

use crate::handlers::{chat, health, models};
use crate::state::AppState;

/// Build the Axum router with all routes wired to `state`.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health::health))
        .route("/version", get(health::version))
        .route("/status", get(health::status))
        .route("/metrics", get(health::metrics))
        .route("/trace/{id}", get(health::trace_by_id))
        .route("/traces", get(health::traces))
        .route("/v1/models", get(models::list_models).delete(models::delete_model))
        .route("/v1/models/detail", get(models::list_models_detail))
        .route("/v1/models/pull", post(models::pull_model))
        .route("/v1/models/load", post(models::load_model))
        .route("/v1/models/unload", post(models::unload_model))
        .route("/v1/chat/completions", post(chat::chat_completions))
        .with_state(state)
}
