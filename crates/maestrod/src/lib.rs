//! `maestrod` — the Maestro HTTP daemon.
//!
//! Exposes an OpenAI-compatible `/v1/chat/completions` SSE endpoint plus
//! operational endpoints (`/health`, `/version`, `/status`, `/metrics`,
//! `/trace/{id}`).

pub mod handlers;
pub mod state;

use axum::{
    Router,
    routing::{get, post},
};
use std::sync::Arc;

use crate::handlers::{chat, health};
use crate::state::AppState;

/// Build the Axum router with all routes wired to `state`.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health::health))
        .route("/version", get(health::version))
        .route("/status", get(health::status))
        .route("/metrics", get(health::metrics))
        .route("/trace/{id}", get(health::trace_by_id))
        .route("/v1/chat/completions", post(chat::chat_completions))
        .with_state(state)
}
