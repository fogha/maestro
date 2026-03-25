//! Handler for `POST /v1/chat/completions`.
//!
//! Request lifecycle:
//!   1. **Validate** — check messages, prompt length
//!   2. **Plan** — planner reads resource snapshot, produces ExecutionPlan
//!   3. **Admit** — semaphore-based concurrency gate with bounded queue
//!   4. **Stream** — peek first engine event (with retry), then SSE stream
//!   5. **Record** — trace + metrics on completion, error, or cancellation

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{StreamExt, stream};
use maestro_core::engine::{
    BoxStream, ChatMessage, ChatRequest, EngineErrorCode, StreamEvent,
};
use maestro_core::errors::{ErrorCode, MaestroError};
use maestro_core::metrics::Metrics;
use maestro_core::planner::PlannerInput;
use maestro_core::trace::{
    CancelOutcome, ExecutionPlan, ReasonCode, RequestOutcome, RequestSummary, TraceRecord,
    TraceTiming,
};
use serde::Deserialize;
use std::{convert::Infallible, sync::Arc, time::Instant};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::state::AppState;

// ── Wire types ──────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ChatCompletionsRequest {
    pub model: Option<String>,
    pub messages: Vec<ChatMessageReq>,
    pub max_new_tokens: Option<usize>,
    pub stream: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ChatMessageReq {
    pub role: String,
    pub content: String,
}

// ── Main handler ────────────────────────────────────────────────────────

pub async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionsRequest>,
) -> Response {
    let trace_id = format!("trc_{}", Uuid::new_v4());
    let start = Instant::now();

    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    info!(%trace_id, %ua, "incoming /v1/chat/completions");

    state.metrics.requests_total.inc("attempted");

    // ── 1. Validate ─────────────────────────────────────────────────

    if let Some(resp) = validate_request(&req, &state, &trace_id) {
        return resp;
    }

    let prompt = req.messages.last().map(|m| m.content.trim()).unwrap_or("");

    // ── 2. Plan ─────────────────────────────────────────────────────

    let snapshot = state.resource_snapshot.read().clone();
    let plan = state.planner.plan(
        &PlannerInput {
            prompt_chars: prompt.len(),
            requested_max_new_tokens: req.max_new_tokens,
            engine_preference: req.model.clone(),
        },
        &snapshot,
        &state.config.limits,
        &state.config.engine.model,
    );

    if plan.mode == maestro_core::trace::ExecutionMode::Safe {
        state.metrics.safe_mode_activations_total.inc();
    }

    if plan.reason_codes.contains(&ReasonCode::HeavyRequestRejected) {
        state.metrics.requests_total.inc("rejected");
        state.trace_store.insert(build_trace(
            &trace_id, &req, &plan, start,
            None, CancelOutcome::NotCancelled, RequestOutcome::Rejected, 0, None,
        ));
        return error_response(
            ErrorCode::HeavyRequestRejected,
            "request is too heavy under current system pressure",
            &trace_id,
        );
    }

    // ── 3. Admit (semaphore + bounded queue) ────────────────────────

    let permit = match acquire_permit(&state, &req, &plan, &trace_id, start).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let queued_ms = if start.elapsed().as_millis() > 5 {
        Some(start.elapsed().as_millis() as u64)
    } else {
        None
    };

    state.metrics.requests_inflight.inc();

    // ── 4. Stream (peek + retry + SSE) ──────────────────────────────

    let engine_caps = state.engine.capabilities();
    let cancel = CancellationToken::new();

    let drop_guard = StreamDropGuard {
        trace_id: trace_id.clone(),
        cancel: cancel.clone(),
        metrics: state.metrics.clone(),
        cooperative_cancel: engine_caps.cooperative_cancel,
    };

    let messages = to_engine_messages(&req.messages);

    let peek = match peek_engine_with_retry(
        &state, &plan, &messages, &cancel, &trace_id, &req, start, queued_ms,
    ).await {
        Ok(p) => p,
        Err(resp) => {
            drop(permit);
            state.metrics.requests_inflight.dec();
            return resp;
        }
    };

    let mut active_plan = plan.clone();
    active_plan.reason_codes.extend(peek.extra_reason_codes);
    if !engine_caps.cooperative_cancel {
        active_plan.reason_codes.push(ReasonCode::EngineNoHardCancel);
    }

    // ── 5. Build SSE response ───────────────────────────────────────

    let sse_stream = build_sse_stream(
        peek.first_event,
        peek.engine_stream,
        peek.first_chunk_ms,
        queued_ms,
        trace_id.clone(),
        active_plan.clone(),
        req.model.clone(),
        req.messages,
        req.max_new_tokens,
        state.metrics.clone(),
        state.trace_store.clone(),
        start,
    );

    // Capture permit + drop_guard in stream so they stay alive until stream ends
    let sse_stream = sse_stream.map(move |item| {
        let _ = &permit;
        let _ = &drop_guard;
        item
    });

    let mut resp = Sse::new(sse_stream)
        .keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15)))
        .into_response();

    attach_explainability_headers(&mut resp, &trace_id, &active_plan, peek.first_chunk_ms);

    resp
}

// ── Validation ──────────────────────────────────────────────────────────

/// Returns `Some(error response)` if the request is invalid, `None` if OK.
fn validate_request(
    req: &ChatCompletionsRequest,
    state: &AppState,
    trace_id: &str,
) -> Option<Response> {
    if req.messages.is_empty() {
        state.metrics.requests_total.inc("rejected");
        return Some(error_response(
            ErrorCode::InvalidRequest,
            "messages must be a non-empty array",
            trace_id,
        ));
    }

    let prompt = req.messages.last().map(|m| m.content.trim()).unwrap_or("");
    if prompt.is_empty() {
        state.metrics.requests_total.inc("rejected");
        return Some(error_response(
            ErrorCode::InvalidRequest,
            "last message content must not be empty",
            trace_id,
        ));
    }

    if prompt.len() > state.config.limits.max_prompt_chars {
        state.metrics.requests_total.inc("rejected");
        return Some(error_response(
            ErrorCode::LimitExceeded,
            "prompt exceeds limits.max_prompt_chars",
            trace_id,
        ));
    }

    None
}

// ── Admission (semaphore + bounded queue) ───────────────────────────────

/// Try to acquire a semaphore permit. If all slots are busy, queue up to
/// `max_queue` waiters. Returns the permit on success or an HTTP error response.
async fn acquire_permit(
    state: &AppState,
    req: &ChatCompletionsRequest,
    plan: &ExecutionPlan,
    trace_id: &str,
    start: Instant,
) -> Result<tokio::sync::OwnedSemaphorePermit, Response> {
    if let Ok(p) = state.semaphore.clone().try_acquire_owned() {
        return Ok(p);
    }

    let current_queue = state.metrics.queue_depth.get();
    let max_queue = state.config.scheduler.max_queue as u64;

    if current_queue >= max_queue {
        warn!(%trace_id, current_queue, max_queue, "queue full: rejecting request");
        state.metrics.requests_total.inc("rejected");

        let mut reasons = plan.reason_codes.clone();
        reasons.push(ReasonCode::QueueFull);
        let reject_plan = ExecutionPlan { reason_codes: reasons, ..plan.clone() };

        state.trace_store.insert(build_trace(
            trace_id, req, &reject_plan, start,
            None, CancelOutcome::NotCancelled, RequestOutcome::Rejected, 0, None,
        ));

        return Err(error_response(
            ErrorCode::QueueFull,
            &format!(
                "Queue full (max_active_streams={}, max_queue={})",
                state.config.scheduler.max_active_streams,
                state.config.scheduler.max_queue,
            ),
            trace_id,
        ));
    }

    info!(%trace_id, current_queue, "queuing request, waiting for permit");
    state.metrics.queue_depth.inc();
    let queued_at = Instant::now();

    let result = state.semaphore.clone().acquire_owned().await;
    state.metrics.queue_depth.dec();

    match result {
        Ok(p) => {
            info!(%trace_id, waited_ms = queued_at.elapsed().as_millis(), "dequeued, acquired permit");
            Ok(p)
        }
        Err(_) => {
            state.metrics.requests_total.inc("rejected");
            state.trace_store.insert(build_trace(
                trace_id, req, plan, start,
                None, CancelOutcome::NotCancelled, RequestOutcome::Rejected, 0, None,
            ));
            Err(error_response(ErrorCode::Internal, "semaphore closed unexpectedly", trace_id))
        }
    }
}

// ── Engine peek + retry ─────────────────────────────────────────────────

const MAX_RETRIES: usize = 1;

/// Result of successfully peeking the engine stream's first event.
struct PeekResult {
    first_event: Option<StreamEvent>,
    engine_stream: BoxStream<StreamEvent>,
    first_chunk_ms: Option<u128>,
    extra_reason_codes: Vec<ReasonCode>,
}

/// Peek the first event from the engine, retrying on transient errors.
///
/// This catches engine-down and timeout errors *before* committing to an SSE
/// response, so we can return a clean JSON error instead of a partial stream.
#[allow(clippy::too_many_arguments)]
async fn peek_engine_with_retry(
    state: &AppState,
    plan: &ExecutionPlan,
    messages: &[ChatMessage],
    cancel: &CancellationToken,
    trace_id: &str,
    req: &ChatCompletionsRequest,
    start: Instant,
    queued_ms: Option<u64>,
) -> Result<PeekResult, Response> {
    let mut attempt = 0;
    let mut extra_reasons: Vec<ReasonCode> = Vec::new();

    loop {
        let chat_req = ChatRequest {
            model: plan.selected_engine.clone(),
            messages: messages.to_vec(),
            max_new_tokens: Some(plan.effective_max_new_tokens),
        };

        let mut stream = state.engine.chat_stream(chat_req, cancel.clone());
        let first = stream.next().await;

        if let Some(StreamEvent::Error(ref e)) = first {
            let (metric_label, error_code, retryable) = classify_engine_error(&e.code);

            state.metrics.engine_errors_total.inc(metric_label);
            if matches!(e.code, EngineErrorCode::EngineUnavailable) {
                extra_reasons.push(ReasonCode::EngineUnavailable);
            }

            if retryable && plan.fallback_allowed && attempt < MAX_RETRIES {
                attempt += 1;
                state.metrics.fallback_total.inc();
                extra_reasons.push(ReasonCode::FallbackAttempted);
                warn!(%trace_id, attempt, "engine error, retrying (fallback): {}", e.message);
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                continue;
            }

            state.metrics.requests_total.inc("error");
            warn!(%trace_id, "engine error after {} attempt(s): {}", attempt + 1, e.message);

            let mut final_reasons = plan.reason_codes.clone();
            final_reasons.extend(extra_reasons);
            let final_plan = ExecutionPlan { reason_codes: final_reasons, ..plan.clone() };

            let final_code = if attempt > 0 { ErrorCode::FallbackExhausted } else { error_code };

            state.trace_store.insert(build_trace(
                trace_id, req, &final_plan, start,
                None, CancelOutcome::NotCancelled, RequestOutcome::Error, 0, queued_ms,
            ));

            return Err(error_response(final_code, &e.message, trace_id));
        }

        let first_chunk_ms = if first.is_some() {
            let ms = start.elapsed().as_millis();
            info!(%trace_id, first_chunk_ms = ms, "first engine event observed");
            Some(ms)
        } else {
            None
        };

        return Ok(PeekResult {
            first_event: first,
            engine_stream: stream,
            first_chunk_ms,
            extra_reason_codes: extra_reasons,
        });
    }
}

/// Map engine error codes to (metric label, HTTP error code, retryable?).
fn classify_engine_error(code: &EngineErrorCode) -> (&'static str, ErrorCode, bool) {
    match code {
        EngineErrorCode::EngineUnavailable => ("ENGINE_UNAVAILABLE", ErrorCode::EngineUnavailable, true),
        EngineErrorCode::Timeout => ("TIMEOUT", ErrorCode::EngineTimeout, true),
        EngineErrorCode::StreamParse => ("STREAM_PARSE", ErrorCode::EngineStreamParseError, false),
        EngineErrorCode::Internal => ("INTERNAL", ErrorCode::Internal, false),
    }
}

// ── SSE stream construction ─────────────────────────────────────────────

/// Build the SSE stream that maps engine events to OpenAI-compatible chunks,
/// records metrics per-token, and writes the trace record on completion.
#[allow(clippy::too_many_arguments)]
fn build_sse_stream(
    first_event: Option<StreamEvent>,
    engine_stream: BoxStream<StreamEvent>,
    first_chunk_ms: Option<u128>,
    queued_ms: Option<u64>,
    trace_id: String,
    plan: ExecutionPlan,
    engine_preference: Option<String>,
    req_messages: Vec<ChatMessageReq>,
    req_max_new_tokens: Option<usize>,
    metrics: Arc<Metrics>,
    trace_store: Arc<maestro_core::trace::TraceStore>,
    start: Instant,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    let model = plan.selected_engine.clone();
    let rid = trace_id.clone();

    let base = match first_event {
        Some(ev) => stream::once(async move { ev }).chain(engine_stream).boxed(),
        None => engine_stream,
    };

    let mut token_count: u64 = 0;
    let mut had_error = false;
    let ttft_ms = first_chunk_ms;

    base.map(move |ev| {
        match &ev {
            StreamEvent::Token(_) => {
                token_count += 1;
                metrics.tokens_out_total.inc();
            }
            StreamEvent::Error(e) => {
                had_error = true;
                let (label, _, _) = classify_engine_error(&e.code);
                metrics.engine_errors_total.inc(label);
            }
            StreamEvent::Done => {
                let elapsed = start.elapsed().as_millis() as u64;
                metrics.stream_duration_ms.observe(elapsed as f64);
                if let Some(ttft) = ttft_ms {
                    metrics.ttft_ms.observe(ttft as f64);
                }

                let outcome = if had_error {
                    metrics.requests_total.inc("error");
                    RequestOutcome::Error
                } else {
                    metrics.requests_total.inc("ok");
                    RequestOutcome::Completed
                };

                let prompt_chars = req_messages
                    .last()
                    .map(|m| m.content.trim().len())
                    .unwrap_or(0);

                trace_store.insert(TraceRecord {
                    trace_id: trace_id.clone(),
                    created_at: chrono::Utc::now().to_rfc3339(),
                    request: RequestSummary {
                        prompt_chars,
                        requested_max_new_tokens: req_max_new_tokens,
                        engine_preference: engine_preference.clone(),
                    },
                    plan: plan.clone(),
                    timings: TraceTiming {
                        queued_ms,
                        ttft_ms: ttft_ms.map(|v| v as u64),
                        total_ms: elapsed,
                    },
                    cancel_outcome: CancelOutcome::NotCancelled,
                    outcome,
                    tokens_generated: token_count,
                });
            }
            StreamEvent::Usage(_) => {}
        }
        Ok::<Event, Infallible>(map_event_to_sse(&rid, &model, ev))
    })
}

// ── SSE event mapping ───────────────────────────────────────────────────

/// Convert an engine `StreamEvent` into an OpenAI-compatible SSE `Event`.
fn map_event_to_sse(request_id: &str, model: &str, ev: StreamEvent) -> Event {
    match ev {
        StreamEvent::Token(tok) => {
            let payload = serde_json::json!({
                "id": format!("chatcmpl_{}", request_id),
                "object": "chat.completion.chunk",
                "created": unix_ts(),
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": { "content": tok },
                    "finish_reason": null
                }]
            });
            Event::default().data(
                serde_json::to_string(&payload)
                    .expect("programmatically constructed JSON is valid"),
            )
        }
        StreamEvent::Usage(usage) => {
            let payload = serde_json::json!({
                "type": "usage",
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens
            });
            Event::default().event("usage").data(
                serde_json::to_string(&payload)
                    .expect("programmatically constructed JSON is valid"),
            )
        }
        StreamEvent::Error(err) => {
            let (code, _, _) = classify_engine_error(&err.code);
            let payload = serde_json::json!({
                "type": "error",
                "code": code,
                "message": err.message
            });
            Event::default().event("error").data(
                serde_json::to_string(&payload)
                    .expect("programmatically constructed JSON is valid"),
            )
        }
        StreamEvent::Done => Event::default().data("[DONE]"),
    }
}

// ── Explainability headers ──────────────────────────────────────────────

/// Attach `x-maestro-*` headers that explain what Maestro decided and why.
fn attach_explainability_headers(
    resp: &mut Response,
    trace_id: &str,
    plan: &ExecutionPlan,
    first_chunk_ms: Option<u128>,
) {
    let h = resp.headers_mut();

    h.insert("x-maestro-trace-id", trace_id.parse().expect("trace_id is valid header value"));
    h.insert(
        "x-maestro-mode",
        plan.mode.to_string().parse().expect("mode string is valid header value"),
    );

    let reasons_str = plan.reason_codes.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(",");
    if !reasons_str.is_empty() {
        h.insert(
            "x-maestro-reasons",
            reasons_str.parse().expect("reason codes are valid header value"),
        );
    }

    h.insert(
        "x-maestro-engine",
        plan.selected_engine.parse().expect("engine name is valid header value"),
    );
    h.insert("cache-control", "no-cache".parse().expect("'no-cache' is valid header value"));
    h.insert("x-accel-buffering", "no".parse().expect("'no' is valid header value"));

    if let Some(ms) = first_chunk_ms {
        h.insert(
            "x-first-chunk-ms",
            ms.to_string().parse().expect("numeric string is valid header value"),
        );
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

/// Build a structured JSON error response with trace_id header.
fn error_response(code: ErrorCode, message: &str, trace_id: &str) -> Response {
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = MaestroError::new(code, message).with_trace_id(trace_id);

    let mut resp = (status, Json(serde_json::json!(body))).into_response();
    resp.headers_mut().insert(
        "x-maestro-trace-id",
        trace_id.parse().expect("trace_id is valid header value"),
    );
    resp
}

/// Convert API message types to engine message types.
fn to_engine_messages(msgs: &[ChatMessageReq]) -> Vec<ChatMessage> {
    msgs.iter()
        .map(|m| ChatMessage {
            role: m.role.clone(),
            content: m.content.clone(),
        })
        .collect()
}

/// Shorthand for building a `TraceRecord` from individual fields.
#[allow(clippy::too_many_arguments)]
fn build_trace(
    trace_id: &str,
    req: &ChatCompletionsRequest,
    plan: &ExecutionPlan,
    start: Instant,
    ttft_ms: Option<u128>,
    cancel_outcome: CancelOutcome,
    outcome: RequestOutcome,
    tokens_generated: u64,
    queued_ms: Option<u64>,
) -> TraceRecord {
    let prompt_chars = req
        .messages
        .last()
        .map(|m| m.content.trim().len())
        .unwrap_or(0);

    TraceRecord {
        trace_id: trace_id.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        request: RequestSummary {
            prompt_chars,
            requested_max_new_tokens: req.max_new_tokens,
            engine_preference: req.model.clone(),
        },
        plan: plan.clone(),
        timings: TraceTiming {
            queued_ms,
            ttft_ms: ttft_ms.map(|v| v as u64),
            total_ms: start.elapsed().as_millis() as u64,
        },
        cancel_outcome,
        outcome,
        tokens_generated,
    }
}

/// Keeps a semaphore permit and cancellation token alive for the lifetime of
/// the SSE stream. When the stream drops (client disconnects), triggers
/// cancellation and updates metrics.
struct StreamDropGuard {
    trace_id: String,
    cancel: CancellationToken,
    metrics: Arc<Metrics>,
    cooperative_cancel: bool,
}

impl Drop for StreamDropGuard {
    fn drop(&mut self) {
        if !self.cancel.is_cancelled() {
            self.cancel.cancel();
            let label = if self.cooperative_cancel { "soft_cancelled" } else { "hard_cancelled" };
            self.metrics.cancellations_total.inc(label);
            tracing::info!(
                trace_id=%self.trace_id,
                cooperative=self.cooperative_cancel,
                "stream dropped -> cancellation triggered"
            );
        }
        self.metrics.requests_inflight.dec();
    }
}

fn unix_ts() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time is after UNIX_EPOCH")
        .as_secs() as i64
}
