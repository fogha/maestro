use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, sync::Arc, time::{Duration, Instant}};
use tokio::{sync::mpsc, time::sleep};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::state::AppState;

// ── Request / response types ───────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct ChatCompletionsRequest {
    pub model: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub max_new_tokens: Option<usize>,
    pub stream: Option<bool>,
}

impl Default for ChatCompletionsRequest {
    fn default() -> Self {
        Self {
            model: None,
            messages: vec![],
            max_new_tokens: None,
            stream: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatMessage {
    #[serde(rename = "role")]
    pub _role: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct ErrorBody {
    pub error: ErrorInner,
}

#[derive(Debug, Serialize)]
pub struct ErrorInner {
    pub message: String,
    pub r#type: String,
    pub code: String,
}

// ── Handler ────────────────────────────────────────────────────────────

pub async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionsRequest>,
) -> Response {
    let request_id = Uuid::new_v4().to_string();
    let start = Instant::now();

    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    info!(%request_id, %ua, "incoming /v1/chat/completions (stream-only)");

    // ── Validation ─────────────────────────────────────────────────

    if req.messages.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "messages must be a non-empty array",
            "invalid_request_error",
            "messages_empty",
        );
    }

    let prompt = req.messages.last().map(|m| m.content.trim()).unwrap_or("");
    if prompt.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "last message content must not be empty",
            "invalid_request_error",
            "empty_prompt",
        );
    }

    let max_prompt_chars = state.config.limits.max_prompt_chars;
    if prompt.len() > max_prompt_chars {
        return error_response(
            StatusCode::BAD_REQUEST,
            "prompt exceeds limits.max_prompt_chars",
            "invalid_request_error",
            "prompt_too_large",
        );
    }

    // ── Backpressure ───────────────────────────────────────────────

    let permit = match state.semaphore.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            warn!(%request_id, "overloaded: max_active_streams reached");
            return error_response(
                StatusCode::TOO_MANY_REQUESTS,
                &format!(
                    "Too many active streams (max_active_streams={})",
                    state.config.scheduler.max_active_streams
                ),
                "rate_limit_error",
                "too_many_active_streams",
            );
        }
    };

    // ── Stream setup ───────────────────────────────────────────────

    let cancel = CancellationToken::new();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(8);

    tokio::spawn(run_fake_token_stream(
        request_id.clone(),
        req,
        tx,
        cancel,
        start,
        permit,
        state.config.limits.default_max_new_tokens,
        state.config.limits.max_new_tokens_hard,
    ));

    let mut resp = Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();

    resp.headers_mut()
        .insert("x-request-id", request_id.parse().unwrap());
    resp.headers_mut()
        .insert("cache-control", "no-cache".parse().unwrap());
    resp.headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());

    resp
}

// ── SSE token producer ─────────────────────────────────────────────────

async fn run_fake_token_stream(
    request_id: String,
    req: ChatCompletionsRequest,
    tx: mpsc::Sender<Result<Event, Infallible>>,
    cancel: CancellationToken,
    start: Instant,
    _permit: tokio::sync::OwnedSemaphorePermit,
    default_max_new_tokens: usize,
    max_new_tokens_hard: usize,
) {
    let prompt = req
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let seed = stable_u64_hash(&prompt);
    let mut token_gen = FakeTokenGen::new(seed);

    let mut first_chunk_sent = false;
    let mut first_chunk_ms: u128 = 0;

    let limit = req
        .max_new_tokens
        .unwrap_or(default_max_new_tokens)
        .min(max_new_tokens_hard);

    // Meta event
    let _ = tx
        .send(Ok(Event::default().event("meta").data(json_string(
            &serde_json::json!({
                "request_id": request_id,
                "model": req.model.unwrap_or_else(|| "fake-deterministic".to_string()),
                "stream": req.stream.unwrap_or(true),
                "max_new_tokens": limit
            }),
        ))))
        .await;

    // Token loop
    for i in 0..limit {
        tokio::select! {
            _ = cancel.cancelled() => {
                info!(%request_id, emitted=i, "cancelled; stopping stream loop");
                break;
            }
            _ = sleep(Duration::from_millis(80)) => {
                let tok = token_gen.next_token();

                if !first_chunk_sent {
                    first_chunk_sent = true;
                    first_chunk_ms = start.elapsed().as_millis();
                    info!(%request_id, first_chunk_ms, "first chunk sent");
                }

                let payload = serde_json::json!({
                    "id": format!("chatcmpl_{}", &request_id),
                    "object": "chat.completion.chunk",
                    "created": unix_ts(),
                    "model": "fake-deterministic",
                    "choices": [{
                        "index": 0,
                        "delta": { "content": tok },
                        "finish_reason": null
                    }]
                });

                if tx.send(Ok(Event::default().data(json_string(&payload)))).await.is_err() {
                    warn!(%request_id, "receiver dropped while sending token; cancelling");
                    break;
                }
            }
        }
    }

    // Done marker
    let _ = tx.send(Ok(Event::default().data("[DONE]"))).await;

    let total_ms = start.elapsed().as_millis();
    info!(%request_id, first_chunk_ms, total_ms, "stream finished");
}

// ── Helpers ────────────────────────────────────────────────────────────

fn error_response(status: StatusCode, message: &str, error_type: &str, code: &str) -> Response {
    let body = Json(ErrorBody {
        error: ErrorInner {
            message: message.to_string(),
            r#type: error_type.to_string(),
            code: code.to_string(),
        },
    });
    (status, body).into_response()
}

fn json_string(v: &serde_json::Value) -> String {
    serde_json::to_string(v).unwrap()
}

fn stable_u64_hash(s: &str) -> u64 {
    const FNV_OFFSET: u64 = 14695981039346656037;
    const FNV_PRIME: u64 = 1099511628211;

    let mut hash = FNV_OFFSET;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn unix_ts() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// ── Deterministic fake token generator ─────────────────────────────────

struct FakeTokenGen {
    state: u64,
}

impl FakeTokenGen {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_token(&mut self) -> String {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let x = self.state.wrapping_mul(2685821657736338717);

        const VOCAB: [&str; 16] = [
            "Hello", " ", "world", "!", " This", " is", " a", " fake", " token",
            " stream", ".", "\n", " More", " text", "…", " end",
        ];
        let idx = (x % VOCAB.len() as u64) as usize;
        VOCAB[idx].to_string()
    }
}
