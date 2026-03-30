//! Handler for `POST /v1/chat/completions`.
//!
//! Request lifecycle:
//!   1. **Validate** — check messages, prompt length
//!   2. **Plan** — planner reads resource snapshot, produces ExecutionPlan
//!   3. **Admit** — semaphore-based concurrency gate with bounded queue
//!   4. **Dispatch** — stream (`stream: true`) → SSE;  buffer (`stream: false`) → JSON
//!   5. **Record** — trace + metrics on completion, error, or cancellation
//!
//! # OpenAI SDK compatibility
//!
//! Any client that speaks the OpenAI chat-completions API works out of the box:
//!
//! ```python
//! from openai import OpenAI
//! client = OpenAI(base_url="http://localhost:8080/v1", api_key="not-required")
//! # Non-streaming — returns a complete ChatCompletion object
//! resp = client.chat.completions.create(model="auto", messages=[...])
//! # Streaming — returns an iterator of ChatCompletionChunk objects
//! for chunk in client.chat.completions.create(model="auto", messages=[...], stream=True):
//!     print(chunk.choices[0].delta.content or "", end="", flush=True)
//! ```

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
    BoxStream, ChatMessage, ChatRequest, EngineErrorCode, SamplingParams, StreamEvent,
};
use maestro_core::errors::{ErrorCode, MaestroError};
use maestro_core::metrics::Metrics;
use maestro_core::planner::PlannerInput;
use maestro_core::priority::{self, PriorityTier};
use maestro_core::resource::{PressureLevel, ResourceSnapshot};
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
    /// Maestro-native field name.
    pub max_new_tokens: Option<usize>,
    /// OpenAI-compatible alias for `max_new_tokens`.
    pub max_tokens: Option<usize>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stop: Option<Vec<String>>,
    pub stream: Option<bool>,
}

impl ChatCompletionsRequest {
    /// Resolve the effective max tokens from either the OpenAI `max_tokens`
    /// field or the Maestro-native `max_new_tokens` field.
    pub fn effective_max_tokens(&self) -> Option<usize> {
        self.max_tokens.or(self.max_new_tokens)
    }

    pub fn sampling_params(&self) -> SamplingParams {
        SamplingParams {
            temperature: self.temperature,
            top_p: self.top_p,
            stop: self.stop.clone(),
        }
    }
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

    let effective_max = req.effective_max_tokens();

    let snapshot = state.resource_snapshot.read().clone();

    let model_name = resolve_model(&req, &state, &snapshot).await;

    let plan = state.planner.plan(
        &PlannerInput {
            prompt_chars: prompt.len(),
            requested_max_new_tokens: effective_max,
            engine_preference: Some(model_name.clone()),
            model_state: Some(state.model_store.get_state(&model_name)),
        },
        &snapshot,
        &state.config.limits,
        &model_name,
    );

    let priority = headers
        .get("x-maestro-priority")
        .and_then(|v| v.to_str().ok())
        .and_then(PriorityTier::from_header)
        .unwrap_or_else(|| priority::auto_classify(prompt.len()));

    let mut plan = plan;
    plan.priority = priority;

    state
        .metrics
        .priority_dispatches_total
        .inc(priority.to_string().as_str());

    let was_cold = state.model_store.is_cold(&model_name);
    if was_cold {
        plan.reason_codes.push(ReasonCode::ModelColdStart);
        state.metrics.model_cold_starts_total.inc();

        if state.engine.capabilities().model_mgmt {
            maestro_core::eviction::EvictionManager::ensure_capacity(
                &state.model_store,
                &state.engine,
                None,
            )
            .await;

            state.model_store.set_warming(&model_name);
            info!(%trace_id, model=%model_name, "eager-loading cold model");
            match state.engine.load_model(&model_name).await {
                Ok(()) => {
                    state.model_store.set_hot(&model_name, None);
                    info!(%trace_id, model=%model_name, "model warmed successfully");
                }
                Err(e) => {
                    warn!(%trace_id, model=%model_name, error=%e, "model warm failed, proceeding anyway");
                    state.model_store.set_cold(&model_name);
                }
            }
        }
    }
    state.model_store.touch(&model_name);

    if plan.mode == maestro_core::trace::ExecutionMode::Safe {
        state.metrics.safe_mode_activations_total.inc();
    }

    if plan
        .reason_codes
        .contains(&ReasonCode::HeavyRequestRejected)
    {
        state.metrics.requests_total.inc("rejected");
        state.trace_store.insert(build_trace(
            &trace_id,
            &req,
            &plan,
            start,
            None,
            CancelOutcome::NotCancelled,
            RequestOutcome::Rejected,
            0,
            None,
            &model_name,
        ));
        return error_response(
            ErrorCode::HeavyRequestRejected,
            "request is too heavy under current system pressure",
            &trace_id,
        );
    }

    // ── 3. Admit (priority queue + semaphore) ─────────────────────

    let permit =
        match acquire_permit(&state, &req, &plan, priority, &trace_id, start, &model_name).await {
            Ok(p) => p,
            Err(resp) => return resp,
        };

    let queued_ms = if start.elapsed().as_millis() > 5 {
        Some(start.elapsed().as_millis() as u64)
    } else {
        None
    };

    state.metrics.requests_inflight.inc();

    state
        .metrics
        .request_overhead_ms
        .observe(start.elapsed().as_secs_f64() * 1000.0);

    // ── 4. Hardware-aware engine selection ──────────────────────────
    //
    // Resolve the actual engine to use for this request.  Under normal
    // conditions this is the configured primary engine (or a model-specific
    // override).  When GPU memory falls below `hardware_routing.gpu_spill_threshold_mb`
    // and a CPU-tier engine is registered, requests are automatically rerouted
    // to the CPU engine so GPU work can still complete without OOM pressure.

    let gpu_available_mb = snapshot.gpu_available_mb.unwrap_or(u64::MAX);
    let spill_threshold = state.config.hardware_routing.gpu_spill_threshold_mb;
    let gpu_inflight = state.metrics.requests_inflight.get();
    let gpu_max_active = state.config.scheduler.max_active_streams;

    let (active_engine, active_engine_name, did_cpu_spill) =
        state.engine_registry.resolve_for_hardware(
            &model_name,
            priority,
            gpu_available_mb,
            spill_threshold,
            gpu_inflight,
            gpu_max_active,
        );
    let active_engine = active_engine.clone();

    // Reflect the actual engine used and note CPU spillover in the plan.
    plan.selected_engine = active_engine_name.to_string();
    if did_cpu_spill {
        plan.reason_codes.push(ReasonCode::CpuSpillover);
    }

    // ── 5. Stream (peek + retry + SSE) ──────────────────────────────

    let engine_caps = active_engine.capabilities();
    let cancel = CancellationToken::new();

    // Lower the inference engine's CPU scheduling priority so the rest of the
    // system (maestrod's HTTP server, TUI, terminal) stays responsive.
    state.sandbox.throttle();

    let drop_guard = StreamDropGuard {
        trace_id: trace_id.clone(),
        cancel: cancel.clone(),
        metrics: state.metrics.clone(),
        priority_queue: state.priority_queue.clone(),
        model_store: state.model_store.clone(),
        model_name: model_name.clone(),
        cooperative_cancel: engine_caps.cooperative_cancel,
        sandbox: state.sandbox.clone(),
    };

    let messages = to_engine_messages(&req.messages);
    let sampling = req.sampling_params();

    let peek = match peek_engine_with_retry(
        &active_engine,
        &state,
        &plan,
        &messages,
        &sampling,
        &cancel,
        &trace_id,
        &req,
        start,
        queued_ms,
        &model_name,
    )
    .await
    {
        Ok(p) => p,
        Err(resp) => {
            // `drop_guard` will call requests_inflight.dec() when it drops at return;
            // dropping the permit here keeps semaphore capacity correctly accounted.
            drop(permit);
            return resp;
        }
    };

    let mut active_plan = plan.clone();
    active_plan.reason_codes.extend(peek.extra_reason_codes);
    if !engine_caps.cooperative_cancel {
        active_plan
            .reason_codes
            .push(ReasonCode::EngineNoHardCancel);
    }

    let model_state_str = if was_cold { "cold_start" } else { "hot" };

    // ── 5. Dispatch: streaming SSE or buffered JSON ──────────────────
    //
    // `stream: true`  → SSE, each token arrives as a `data:` event  (default
    //                   for curl / TUI / custom integrations)
    // `stream: false` → buffer all tokens, return a single JSON object
    //                   compatible with the OpenAI `ChatCompletion` type
    //                   (default for the OpenAI Python / JS SDK)

    if req.stream != Some(false) {
        // ── Streaming path ──────────────────────────────────────────

        let sse_stream = build_sse_stream(
            peek.first_event,
            peek.engine_stream,
            peek.first_chunk_ms,
            queued_ms,
            trace_id.clone(),
            active_plan.clone(),
            req.model.clone(),
            req.messages,
            effective_max,
            state.metrics.clone(),
            state.trace_store.clone(),
            start,
            model_name.clone(),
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
        resp.headers_mut().insert(
            "x-maestro-model-state",
            model_state_str
                .parse()
                .expect("model state is valid header value"),
        );
        resp.headers_mut().insert(
            "x-maestro-model",
            model_name
                .parse()
                .expect("model name is valid header value"),
        );

        resp
    } else {
        // ── Non-streaming (buffered) path ───────────────────────────
        //
        // Consume the entire engine stream, concatenate all tokens, then
        // return a single OpenAI `ChatCompletion` JSON object.

        let mut resp = buffer_completion(
            peek.first_event,
            peek.engine_stream,
            peek.first_chunk_ms,
            queued_ms,
            trace_id.clone(),
            active_plan.clone(),
            req.model.clone(),
            req.messages,
            effective_max,
            state.metrics.clone(),
            state.trace_store.clone(),
            start,
            model_name.clone(),
        )
        .await;

        // permit and drop_guard must stay alive until after buffering completes;
        // they are dropped here naturally at end of the else block.
        drop(permit);
        drop(drop_guard);

        attach_explainability_headers(&mut resp, &trace_id, &active_plan, peek.first_chunk_ms);
        resp.headers_mut().insert(
            "x-maestro-model-state",
            model_state_str
                .parse()
                .expect("model state is valid header value"),
        );
        resp.headers_mut().insert(
            "x-maestro-model",
            model_name
                .parse()
                .expect("model name is valid header value"),
        );

        resp
    }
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

/// Try to acquire a semaphore permit. If all slots are busy, insert into the
/// priority queue and wait for dispatch. Returns the permit on success or an
/// HTTP error response.
async fn acquire_permit(
    state: &AppState,
    req: &ChatCompletionsRequest,
    plan: &ExecutionPlan,
    priority: PriorityTier,
    trace_id: &str,
    start: Instant,
    model_name: &str,
) -> Result<tokio::sync::OwnedSemaphorePermit, Response> {
    if let Ok(p) = state.semaphore.clone().try_acquire_owned() {
        return Ok(p);
    }

    let rx = match state.priority_queue.enqueue(priority) {
        Some(rx) => rx,
        None => {
            warn!(%trace_id, priority = %priority, "queue full: rejecting request");
            state.metrics.requests_total.inc("rejected");

            let mut reasons = plan.reason_codes.clone();
            reasons.push(ReasonCode::QueueFull);
            let reject_plan = ExecutionPlan {
                reason_codes: reasons,
                ..plan.clone()
            };

            state.trace_store.insert(build_trace(
                trace_id,
                req,
                &reject_plan,
                start,
                None,
                CancelOutcome::NotCancelled,
                RequestOutcome::Rejected,
                0,
                None,
                model_name,
            ));

            return Err(error_response(
                ErrorCode::QueueFull,
                &format!(
                    "Queue full (max_active_streams={}, max_queue={})",
                    state.config.scheduler.max_active_streams, state.config.scheduler.max_queue,
                ),
                trace_id,
            ));
        }
    };

    info!(%trace_id, %priority, queue_len = state.priority_queue.len(), "queuing request with priority");
    state.metrics.queue_depth.inc();
    let queued_at = Instant::now();

    // Wait for the priority queue to dispatch us
    if rx.await.is_err() {
        state.metrics.queue_depth.dec();
        state.metrics.requests_total.inc("rejected");
        state.trace_store.insert(build_trace(
            trace_id,
            req,
            plan,
            start,
            None,
            CancelOutcome::NotCancelled,
            RequestOutcome::Rejected,
            0,
            None,
            model_name,
        ));
        return Err(error_response(
            ErrorCode::Internal,
            "priority queue sender dropped",
            trace_id,
        ));
    }

    // Now acquire the semaphore permit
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
                trace_id,
                req,
                plan,
                start,
                None,
                CancelOutcome::NotCancelled,
                RequestOutcome::Rejected,
                0,
                None,
                model_name,
            ));
            Err(error_response(
                ErrorCode::Internal,
                "semaphore closed unexpectedly",
                trace_id,
            ))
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
    engine: &Arc<dyn maestro_core::engine::Engine>,
    state: &AppState,
    plan: &ExecutionPlan,
    messages: &[ChatMessage],
    sampling: &SamplingParams,
    cancel: &CancellationToken,
    trace_id: &str,
    req: &ChatCompletionsRequest,
    start: Instant,
    queued_ms: Option<u64>,
    model_name: &str,
) -> Result<PeekResult, Response> {
    let mut attempt = 0;
    let mut extra_reasons: Vec<ReasonCode> = Vec::new();

    loop {
        let chat_req = ChatRequest {
            model: model_name.to_string(),
            messages: messages.to_vec(),
            max_new_tokens: Some(plan.effective_max_new_tokens),
            sampling: sampling.clone(),
        };

        let mut stream = engine.chat_stream(chat_req, cancel.clone());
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
            let final_plan = ExecutionPlan {
                reason_codes: final_reasons,
                ..plan.clone()
            };

            let final_code = if attempt > 0 {
                ErrorCode::FallbackExhausted
            } else {
                error_code
            };

            state.trace_store.insert(build_trace(
                trace_id,
                req,
                &final_plan,
                start,
                None,
                CancelOutcome::NotCancelled,
                RequestOutcome::Error,
                0,
                queued_ms,
                model_name,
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
        EngineErrorCode::EngineUnavailable => {
            ("ENGINE_UNAVAILABLE", ErrorCode::EngineUnavailable, true)
        }
        EngineErrorCode::Timeout => ("TIMEOUT", ErrorCode::EngineTimeout, true),
        EngineErrorCode::StreamParse => ("STREAM_PARSE", ErrorCode::EngineStreamParseError, false),
        EngineErrorCode::Internal => ("INTERNAL", ErrorCode::Internal, false),
    }
}

// ── Shared completion context ────────────────────────────────────────────
//
// Both the streaming (SSE) and non-streaming (buffered JSON) response paths
// need to: track token counts, record errors, observe metrics, and write a
// trace record on completion.  `CompletionCtx` holds the shared state so
// that logic exists exactly once.

struct CompletionCtx {
    trace_id: String,
    model_name: String,
    plan: ExecutionPlan,
    engine_preference: Option<String>,
    req_messages: Vec<ChatMessageReq>,
    req_max_new_tokens: Option<usize>,
    metrics: Arc<Metrics>,
    trace_store: Arc<maestro_core::trace::TraceStore>,
    start: Instant,
    first_chunk_ms: Option<u128>,
    queued_ms: Option<u64>,
    token_count: u64,
    had_error: bool,
}

impl CompletionCtx {
    #[allow(clippy::too_many_arguments)]
    fn new(
        trace_id: String,
        model_name: String,
        plan: ExecutionPlan,
        engine_preference: Option<String>,
        req_messages: Vec<ChatMessageReq>,
        req_max_new_tokens: Option<usize>,
        metrics: Arc<Metrics>,
        trace_store: Arc<maestro_core::trace::TraceStore>,
        start: Instant,
        first_chunk_ms: Option<u128>,
        queued_ms: Option<u64>,
    ) -> Self {
        Self {
            trace_id,
            model_name,
            plan,
            engine_preference,
            req_messages,
            req_max_new_tokens,
            metrics,
            trace_store,
            start,
            first_chunk_ms,
            queued_ms,
            token_count: 0,
            had_error: false,
        }
    }

    fn on_token(&mut self) {
        self.token_count += 1;
        self.metrics.tokens_out_total.inc();
    }

    fn on_error(&mut self, code: &EngineErrorCode) {
        self.had_error = true;
        let (label, _, _) = classify_engine_error(code);
        self.metrics.engine_errors_total.inc(label);
    }

    fn on_done(&self) {
        let elapsed = self.start.elapsed().as_millis() as u64;
        self.metrics.stream_duration_ms.observe(elapsed as f64);
        if let Some(ttft) = self.first_chunk_ms {
            self.metrics.ttft_ms.observe(ttft as f64);
        }

        let outcome = if self.had_error {
            self.metrics.requests_total.inc("error");
            RequestOutcome::Error
        } else {
            self.metrics.requests_total.inc("ok");
            RequestOutcome::Completed
        };

        let prompt_chars = self
            .req_messages
            .last()
            .map(|m| m.content.trim().len())
            .unwrap_or(0);

        self.trace_store.insert(TraceRecord {
            trace_id: self.trace_id.clone(),
            created_at: chrono::Utc::now().to_rfc3339(),
            model_name: self.model_name.clone(),
            request: RequestSummary {
                prompt_chars,
                requested_max_new_tokens: self.req_max_new_tokens,
                engine_preference: self.engine_preference.clone(),
            },
            plan: self.plan.clone(),
            timings: TraceTiming {
                queued_ms: self.queued_ms,
                ttft_ms: self.first_chunk_ms.map(|v| v as u64),
                total_ms: elapsed,
            },
            cancel_outcome: CancelOutcome::NotCancelled,
            outcome,
            tokens_generated: self.token_count,
        });
    }
}

/// Prepend `first_event` (if any) to `engine_stream`.
fn merge_first_event(
    first: Option<StreamEvent>,
    rest: BoxStream<StreamEvent>,
) -> BoxStream<StreamEvent> {
    match first {
        Some(ev) => stream::once(async move { ev }).chain(rest).boxed(),
        None => rest,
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
    model_name: String,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    let rid = trace_id.clone();
    let model = model_name.clone();

    let mut ctx = CompletionCtx::new(
        trace_id,
        model_name,
        plan,
        engine_preference,
        req_messages,
        req_max_new_tokens,
        metrics,
        trace_store,
        start,
        first_chunk_ms,
        queued_ms,
    );

    let base = merge_first_event(first_event, engine_stream);

    base.map(move |ev| {
        match &ev {
            StreamEvent::Token(_) => ctx.on_token(),
            StreamEvent::Error(e) => ctx.on_error(&e.code),
            StreamEvent::Done => ctx.on_done(),
            StreamEvent::Usage(_) => {}
        }
        Ok::<Event, Infallible>(map_event_to_sse(&rid, &model, ev))
    })
}

// ── Buffered (non-streaming) completion ────────────────────────────────

/// Consume the entire engine stream, join all tokens into a single string,
/// record metrics and a trace record, then return an OpenAI-compatible
/// `ChatCompletion` JSON response.
#[allow(clippy::too_many_arguments)]
async fn buffer_completion(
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
    model_name: String,
) -> Response {
    let model = model_name.clone();

    let mut ctx = CompletionCtx::new(
        trace_id,
        model_name,
        plan,
        engine_preference,
        req_messages,
        req_max_new_tokens,
        metrics,
        trace_store,
        start,
        first_chunk_ms,
        queued_ms,
    );

    let combined = merge_first_event(first_event, engine_stream);
    tokio::pin!(combined);

    let mut content = String::new();
    while let Some(ev) = combined.next().await {
        match ev {
            StreamEvent::Token(tok) => {
                content.push_str(&tok);
                ctx.on_token();
            }
            StreamEvent::Error(e) => ctx.on_error(&e.code),
            StreamEvent::Done | StreamEvent::Usage(_) => {}
        }
    }
    ctx.on_done();

    let body = serde_json::json!({
        "id": format!("chatcmpl-{}", ctx.trace_id),
        "object": "chat.completion",
        "created": unix_ts(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": ctx.req_messages.last().map(|m| m.content.trim().len()).unwrap_or(0),
            "completion_tokens": ctx.token_count,
            "total_tokens": ctx.req_messages.last().map(|m| m.content.trim().len()).unwrap_or(0) as u64 + ctx.token_count
        }
    });

    (StatusCode::OK, Json(body)).into_response()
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

    h.insert(
        "x-maestro-trace-id",
        trace_id.parse().expect("trace_id is valid header value"),
    );
    h.insert(
        "x-maestro-mode",
        plan.mode
            .to_string()
            .parse()
            .expect("mode string is valid header value"),
    );

    let reasons_str = plan
        .reason_codes
        .iter()
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(",");
    if !reasons_str.is_empty() {
        h.insert(
            "x-maestro-reasons",
            reasons_str
                .parse()
                .expect("reason codes are valid header value"),
        );
    }

    h.insert(
        "x-maestro-engine",
        plan.selected_engine
            .parse()
            .expect("engine name is valid header value"),
    );
    h.insert(
        "x-maestro-priority",
        plan.priority
            .to_string()
            .parse()
            .expect("priority tier is valid header value"),
    );
    h.insert(
        "cache-control",
        "no-cache"
            .parse()
            .expect("'no-cache' is valid header value"),
    );
    h.insert(
        "x-accel-buffering",
        "no".parse().expect("'no' is valid header value"),
    );

    if let Some(ms) = first_chunk_ms {
        h.insert(
            "x-first-chunk-ms",
            ms.to_string()
                .parse()
                .expect("numeric string is valid header value"),
        );
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

/// Resolve which model to use for this request.
///
/// If the user specified a concrete model name, use it. If they said "auto"
/// or left it blank, pick the best available model based on residency and
/// current system pressure.
async fn resolve_model(
    req: &ChatCompletionsRequest,
    state: &AppState,
    snapshot: &ResourceSnapshot,
) -> String {
    let explicit = req.model.as_deref().unwrap_or("auto");

    if explicit != "auto" {
        return explicit.to_string();
    }

    let available: Vec<String> = state
        .engine
        .list_models()
        .await
        .into_iter()
        .map(|m| m.id)
        .collect();

    if available.is_empty() {
        return state.config.engine.model.clone();
    }

    let pressure_is_high = matches!(
        snapshot.pressure_level,
        PressureLevel::Yellow | PressureLevel::Red
    );

    state
        .model_store
        .select_best_model(&available, pressure_is_high)
        .unwrap_or_else(|| state.config.engine.model.clone())
}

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
    model_name: &str,
) -> TraceRecord {
    let prompt_chars = req
        .messages
        .last()
        .map(|m| m.content.trim().len())
        .unwrap_or(0);

    TraceRecord {
        trace_id: trace_id.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        model_name: model_name.to_string(),
        request: RequestSummary {
            prompt_chars,
            requested_max_new_tokens: req.effective_max_tokens(),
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
    priority_queue: Arc<maestro_core::priority::PriorityQueue>,
    model_store: Arc<maestro_core::model_store::ModelStore>,
    model_name: String,
    cooperative_cancel: bool,
    sandbox: crate::sandbox::ResourceSandbox,
}

impl Drop for StreamDropGuard {
    fn drop(&mut self) {
        if !self.cancel.is_cancelled() {
            self.cancel.cancel();
            let label = if self.cooperative_cancel {
                "soft_cancelled"
            } else {
                "hard_cancelled"
            };
            self.metrics.cancellations_total.inc(label);
            tracing::info!(
                trace_id=%self.trace_id,
                cooperative=self.cooperative_cancel,
                "stream dropped -> cancellation triggered"
            );
        }
        self.model_store.release(&self.model_name);
        self.metrics.requests_inflight.dec();
        // Restore engine CPU priority once no more requests are in flight.
        if self.metrics.requests_inflight.get() == 0 {
            self.sandbox.restore();
        }
        self.priority_queue.dispatch_next();
    }
}

fn unix_ts() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time is after UNIX_EPOCH")
        .as_secs() as i64
}
