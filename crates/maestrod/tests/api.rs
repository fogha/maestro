use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use maestro_core::{
    Config, EngineConfig, LimitsConfig, SchedulerConfig, ServerConfig,
    engine::registry::EngineRegistry,
    engine::{
        BoxStream, ChatRequest, Engine, EngineCapabilities, EngineError, EngineErrorCode,
        StreamEvent,
    },
    metrics::Metrics,
    model_store::{ModelStore, ResidencyConfig},
    planner::{Planner, PlannerThresholds},
    priority::PriorityQueue,
    resource::{PressureLevel, ResourceSnapshot},
    trace::TraceStore,
};
use maestrod::{build_router, sandbox::ResourceSandbox, state::AppState};
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

// ── Test helpers ────────────────────────────────────────────────────────

fn test_config() -> Config {
    Config {
        server: ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
        },
        engine: EngineConfig {
            kind: "fake".to_string(),
            base_url: "http://unused".to_string(),
            model: "test-model".to_string(),
            timeout_ms: None,
            hardware: None,
            n_gpu_layers: None,
            context_size: None,
        },
        limits: LimitsConfig {
            max_prompt_chars: 100,
            default_max_new_tokens: 10,
            max_new_tokens_hard: 50,
        },
        scheduler: SchedulerConfig {
            max_active_streams: 2,
            max_queue: 8,
        },
        planner: None,
        resource: None,
        residency: None,
        engines: vec![],
        routing: vec![],
        sandbox: Default::default(),
        hardware_routing: Default::default(),
    }
}

fn healthy_snapshot() -> ResourceSnapshot {
    ResourceSnapshot {
        captured_at: "2026-03-23T12:00:00Z".to_string(),
        mem_available_mb: 8000,
        mem_total_mb: 16384,
        swap_used_mb: 0,
        swap_delta_mb: 0,
        pressure_level: maestro_core::resource::PressureLevel::Green,
        native_pressure: None,
        gpu_available_mb: None,
    }
}

fn test_registry(engine: Arc<dyn Engine>) -> Arc<EngineRegistry> {
    Arc::new(
        EngineRegistry::builder("fake")
            .register("fake", engine)
            .build(),
    )
}

fn test_state_with_engine(engine: Arc<dyn Engine>) -> Arc<AppState> {
    let config = test_config();
    let registry = test_registry(engine.clone());
    Arc::new(AppState {
        semaphore: Arc::new(Semaphore::new(config.scheduler.max_active_streams)),
        priority_queue: Arc::new(PriorityQueue::new(config.scheduler.max_queue)),
        config,
        engine,
        engine_registry: registry,
        metrics: Arc::new(Metrics::new()),
        trace_store: Arc::new(TraceStore::new(128)),
        planner: Arc::new(Planner::new(PlannerThresholds::default())),
        model_store: Arc::new(ModelStore::new(ResidencyConfig::default())),
        resource_snapshot: Arc::new(RwLock::new(healthy_snapshot())),
        sandbox: ResourceSandbox::new("http://localhost:11434", 0, 0),
    })
}

fn test_state() -> Arc<AppState> {
    test_state_with_engine(Arc::new(maestro_core::engine::fake::FakeEngine::new()))
}

/// Engine that always emits EngineUnavailable on first event.
struct UnavailableEngine;

impl Engine for UnavailableEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: false,
            model_mgmt: false,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
            reports_loaded_models: false,
        }
    }

    fn chat_stream(&self, _req: ChatRequest, _cancel: CancellationToken) -> BoxStream<StreamEvent> {
        Box::pin(async_stream::stream! {
            yield StreamEvent::Error(EngineError {
                code: EngineErrorCode::EngineUnavailable,
                message: "engine is down".to_string(),
            });
            yield StreamEvent::Done;
        })
    }
}

/// Engine that reports no cooperative cancel support.
struct NoCoopCancelEngine;

impl Engine for NoCoopCancelEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: false,
            model_mgmt: false,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
            reports_loaded_models: false,
        }
    }

    fn chat_stream(&self, req: ChatRequest, _cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let limit = req.max_new_tokens.unwrap_or(3);
        Box::pin(async_stream::stream! {
            for _ in 0..limit {
                yield StreamEvent::Token("tok".to_string());
            }
            yield StreamEvent::Done;
        })
    }
}

/// Engine that emits an in-stream TIMEOUT error after one token.
struct TimeoutAfterOneEngine;

impl Engine for TimeoutAfterOneEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: false,
            model_mgmt: false,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
            reports_loaded_models: false,
        }
    }

    fn chat_stream(&self, _req: ChatRequest, _cancel: CancellationToken) -> BoxStream<StreamEvent> {
        Box::pin(async_stream::stream! {
            yield StreamEvent::Token("partial".to_string());
            yield StreamEvent::Error(EngineError {
                code: EngineErrorCode::Timeout,
                message: "timed out".to_string(),
            });
            yield StreamEvent::Done;
        })
    }
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn body_string(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn chat_request(body: serde_json::Value) -> Request<axum::body::Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

// ── Health / Version / Status ───────────────────────────────────────────

#[tokio::test]
async fn health_returns_ok() {
    let app = build_router(test_state());
    let req = Request::builder()
        .uri("/health")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn version_returns_name_and_version() {
    let app = build_router(test_state());
    let req = Request::builder()
        .uri("/version")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    assert_eq!(json["name"], "maestrod");
    assert!(json["version"].is_string());
}

#[tokio::test]
async fn status_returns_pressure_and_scheduler_info() {
    let app = build_router(test_state());
    let req = Request::builder()
        .uri("/status")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    assert_eq!(json["status"], "running");
    assert!(json["engines"].is_array());
    assert!(!json["engines"].as_array().unwrap().is_empty());
    assert!(json["pressure"]["level"].is_string());
    assert_eq!(json["scheduler"]["max_active_streams"], 2);
    assert_eq!(json["default_model"], "test-model");
}

// ── Metrics endpoint ──────────────────────────────────────────────────

#[tokio::test]
async fn metrics_returns_prometheus_format() {
    let state = test_state();
    state.metrics.requests_total.inc("ok");
    state.metrics.requests_inflight.inc();

    let app = build_router(state);
    let req = Request::builder()
        .uri("/metrics")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4; charset=utf-8"
    );

    let body = body_string(resp).await;
    assert!(body.contains("maestro_requests_total"));
    assert!(body.contains("maestro_requests_inflight 1"));
    assert!(body.contains("maestro_ttft_ms"));
}

// ── Trace endpoint ───────────────────────────────────────────────────

#[tokio::test]
async fn trace_not_found_returns_404() {
    let app = build_router(test_state());
    let req = Request::builder()
        .uri("/trace/nonexistent")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "TRACE_NOT_FOUND");
}

#[tokio::test]
async fn trace_created_after_successful_stream() {
    let state = test_state();
    let trace_store = state.trace_store.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Consume the body to trigger trace recording
    let _body = body_string(resp).await;

    let trace = trace_store.get(&trace_id);
    assert!(
        trace.is_some(),
        "trace should be recorded after stream completes"
    );

    let record = trace.unwrap();
    assert_eq!(record.trace_id, trace_id);
    assert!(record.tokens_generated > 0);
}

// ── Validation errors ──────────────────────────────────────────────────

#[tokio::test]
async fn chat_empty_messages_returns_400() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({ "messages": [] }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "INVALID_REQUEST");
    assert!(json["hint"].is_string());
    assert!(json["trace_id"].is_string());
}

#[tokio::test]
async fn chat_empty_content_returns_400() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "  "}]
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "INVALID_REQUEST");
}

#[tokio::test]
async fn chat_prompt_too_large_returns_400() {
    let app = build_router(test_state());
    let long_prompt = "x".repeat(200); // max_prompt_chars is 100
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": long_prompt}]
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "LIMIT_EXCEEDED");
}

// ── Backpressure ───────────────────────────────────────────────────────

#[tokio::test]
async fn chat_over_max_streams_returns_429() {
    let mut config = test_config();
    config.scheduler.max_queue = 0;
    let fake: Arc<dyn Engine> = Arc::new(maestro_core::engine::fake::FakeEngine::new());
    let registry = test_registry(fake.clone());
    let state = Arc::new(AppState {
        semaphore: Arc::new(Semaphore::new(1)),
        priority_queue: Arc::new(PriorityQueue::new(0)),
        config,
        engine: fake,
        engine_registry: registry,
        metrics: Arc::new(Metrics::new()),
        trace_store: Arc::new(TraceStore::new(128)),
        planner: Arc::new(Planner::new(PlannerThresholds::default())),
        model_store: Arc::new(ModelStore::new(ResidencyConfig::default())),
        resource_snapshot: Arc::new(RwLock::new(healthy_snapshot())),
        sandbox: ResourceSandbox::new("http://localhost:11434", 0, 0),
    });

    let _permit = state.semaphore.clone().try_acquire_owned().unwrap();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "QUEUE_FULL");
}

// ── Engine unavailable (fallback exhausted) ─────────────────────────────

#[tokio::test]
async fn chat_engine_unavailable_exhausts_fallback() {
    let state = test_state_with_engine(Arc::new(UnavailableEngine));
    let app = build_router(state);

    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}]
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "FALLBACK_EXHAUSTED");
    assert!(json["trace_id"].is_string());
}

// ── Successful SSE stream ──────────────────────────────────────────────

#[tokio::test]
async fn chat_success_streams_sse_tokens_and_done() {
    let app = build_router(test_state());

    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );
    assert_eq!(resp.headers().get("cache-control").unwrap(), "no-cache");
    assert!(resp.headers().get("x-maestro-trace-id").is_some());
    assert!(resp.headers().get("x-maestro-mode").is_some());
    assert!(resp.headers().get("x-maestro-engine").is_some());
    assert!(resp.headers().get("x-first-chunk-ms").is_some());

    let body = body_string(resp).await;

    let data_lines: Vec<&str> = body.lines().filter(|l| l.starts_with("data:")).collect();

    assert!(
        data_lines.len() >= 4,
        "expected >=4 data lines, got {}:\n{body}",
        data_lines.len()
    );

    let first_data = data_lines[0].strip_prefix("data:").unwrap().trim();
    let chunk: serde_json::Value = serde_json::from_str(first_data).unwrap();
    assert!(chunk["id"].as_str().unwrap().starts_with("chatcmpl_"));
    assert_eq!(chunk["object"], "chat.completion.chunk");
    assert!(chunk["choices"][0]["delta"]["content"].is_string());

    let last_data = data_lines
        .last()
        .unwrap()
        .strip_prefix("data:")
        .unwrap()
        .trim();
    assert_eq!(last_data, "[DONE]");
}

#[tokio::test]
async fn chat_success_uses_real_model_name_in_chunks() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 1
    }));

    let resp = app.oneshot(req).await.unwrap();
    let body = body_string(resp).await;

    let data_line = body
        .lines()
        .find(|l| l.starts_with("data:") && !l.contains("[DONE]"))
        .unwrap();
    let chunk: serde_json::Value =
        serde_json::from_str(data_line.strip_prefix("data:").unwrap().trim()).unwrap();
    assert_eq!(chunk["model"], "test-model");
}

#[tokio::test]
async fn chat_sse_includes_x_accel_buffering_header() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 1
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.headers().get("x-accel-buffering").unwrap(), "no");
}

#[tokio::test]
async fn chat_explainability_headers_present() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mode = resp
        .headers()
        .get("x-maestro-mode")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        mode == "normal" || mode == "safe",
        "mode should be normal or safe, got {mode}"
    );

    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        trace_id.starts_with("trc_"),
        "trace_id should start with trc_, got {trace_id}"
    );
}

// ── In-stream error events ─────────────────────────────────────────────

#[tokio::test]
async fn chat_timeout_engine_streams_error_event() {
    let state = test_state_with_engine(Arc::new(TimeoutAfterOneEngine));
    let app = build_router(state);

    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}]
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_string(resp).await;

    assert!(
        body.contains("event:error") || body.contains("event: error"),
        "expected error event in SSE stream:\n{body}"
    );
    assert!(
        body.contains("TIMEOUT"),
        "expected TIMEOUT code in body:\n{body}"
    );
}

// ── Engine stream chain sanity check ───────────────────────────────────

#[tokio::test]
async fn engine_stream_chain_works() {
    use futures_util::{StreamExt, stream};
    use maestro_core::engine::{
        ChatMessage as EngChatMessage, ChatRequest, Engine, StreamEvent, fake::FakeEngine,
    };
    use tokio_util::sync::CancellationToken;

    let engine = FakeEngine::new();
    let cancel = CancellationToken::new();
    let req = ChatRequest {
        model: "fake".to_string(),
        messages: vec![EngChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
        }],
        max_new_tokens: Some(3),
        sampling: Default::default(),
    };

    let mut s = engine.chat_stream(req, cancel);
    let first = s.next().await;
    assert!(
        matches!(&first, Some(StreamEvent::Token(_))),
        "first should be Token"
    );

    let chained = stream::once(async move { first.unwrap() }).chain(s);
    let all: Vec<_> = chained.collect().await;
    let token_count = all
        .iter()
        .filter(|e| matches!(e, StreamEvent::Token(_)))
        .count();
    assert_eq!(
        token_count, 3,
        "expected 3 tokens (1 peeked + 2 remaining), got {token_count}"
    );
}

// ── Missing / wrong routes ─────────────────────────────────────────────

#[tokio::test]
async fn unknown_route_returns_404() {
    let app = build_router(test_state());
    let req = Request::builder()
        .uri("/nonexistent")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn chat_get_method_returns_405() {
    let app = build_router(test_state());
    let req = Request::builder()
        .method("GET")
        .uri("/v1/chat/completions")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn chat_invalid_json_returns_422() {
    let app = build_router(test_state());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(axum::body::Body::from("not json"))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.status() == StatusCode::BAD_REQUEST
            || resp.status() == StatusCode::UNPROCESSABLE_ENTITY,
        "expected 400 or 422, got {}",
        resp.status()
    );
}

// ── Metrics increment on requests ──────────────────────────────────────

#[tokio::test]
async fn metrics_increment_on_successful_request() {
    let state = test_state();
    let metrics = state.metrics.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    let _body = body_string(resp).await;

    assert!(
        metrics.tokens_out_total.get() > 0,
        "tokens_out_total should be positive after streaming"
    );
}

// ── Planner-driven paths ──────────────────────────────────────────────

fn pressure_snapshot() -> ResourceSnapshot {
    ResourceSnapshot {
        captured_at: "2026-03-24T12:00:00Z".to_string(),
        mem_available_mb: 800,
        mem_total_mb: 16384,
        swap_used_mb: 500,
        swap_delta_mb: 200,
        pressure_level: PressureLevel::Red,
        native_pressure: None,
        gpu_available_mb: None,
    }
}

fn test_state_with_snapshot(snapshot: ResourceSnapshot) -> Arc<AppState> {
    let config = test_config();
    let fake: Arc<dyn Engine> = Arc::new(maestro_core::engine::fake::FakeEngine::new());
    let registry = test_registry(fake.clone());
    Arc::new(AppState {
        semaphore: Arc::new(Semaphore::new(config.scheduler.max_active_streams)),
        priority_queue: Arc::new(PriorityQueue::new(config.scheduler.max_queue)),
        config,
        engine: fake,
        engine_registry: registry,
        metrics: Arc::new(Metrics::new()),
        trace_store: Arc::new(TraceStore::new(128)),
        planner: Arc::new(Planner::new(PlannerThresholds {
            heavy_request_prompt_chars: 50,
            ..PlannerThresholds::default()
        })),
        model_store: Arc::new(ModelStore::new(ResidencyConfig::default())),
        resource_snapshot: Arc::new(RwLock::new(snapshot)),
        sandbox: ResourceSandbox::new("http://localhost:11434", 0, 0),
    })
}

#[tokio::test]
async fn chat_safe_mode_headers_under_pressure() {
    let state = test_state_with_snapshot(pressure_snapshot());
    let metrics = state.metrics.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let mode = resp
        .headers()
        .get("x-maestro-mode")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(mode, "safe", "should be in safe mode under pressure");

    let reasons = resp
        .headers()
        .get("x-maestro-reasons")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        reasons.contains("MEM_LOW"),
        "reasons should include MEM_LOW, got: {reasons}"
    );

    let _body = body_string(resp).await;

    assert!(
        metrics.safe_mode_activations_total.get() > 0,
        "safe_mode_activations_total should increment under pressure"
    );
}

#[tokio::test]
async fn chat_heavy_request_rejected_under_pressure() {
    let state = test_state_with_snapshot(pressure_snapshot());

    let app = build_router(state);
    let long_prompt = "x".repeat(80); // exceeds heavy_request_prompt_chars=50, and under pressure
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": long_prompt}],
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

    let json = body_json(resp).await;
    assert_eq!(json["code"], "HEAVY_REQUEST_REJECTED");
}

#[tokio::test]
async fn chat_fallback_metric_incremented_on_engine_retry() {
    let state = test_state_with_engine(Arc::new(UnavailableEngine));
    let metrics = state.metrics.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}]
    }));

    let resp = app.oneshot(req).await.unwrap();
    let _body = body_json(resp).await;

    assert!(
        metrics.fallback_total.get() > 0,
        "fallback_total should be positive after engine retry"
    );
}

#[tokio::test]
async fn trace_success_returns_full_record() {
    let state = test_state();

    let app = build_router(state.clone());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _body = body_string(resp).await;

    let app2 = build_router(state);
    let req2 = Request::builder()
        .uri(format!("/trace/{}", trace_id))
        .body(axum::body::Body::empty())
        .unwrap();

    let resp2 = app2.oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);

    let json = body_json(resp2).await;
    assert_eq!(json["trace_id"], trace_id);
    assert!(json["tokens_generated"].as_u64().unwrap() > 0);
    assert_eq!(json["outcome"], "completed");
    assert!(json["plan"]["mode"].is_string());
    assert!(json["plan"]["effective_max_new_tokens"].is_number());
    assert!(json["timings"]["total_ms"].is_number());
    assert_eq!(json["cancel_outcome"], "not_cancelled");
}

#[tokio::test]
async fn chat_queue_depth_tracks_waiting_requests() {
    let mut config = test_config();
    config.scheduler.max_active_streams = 1;
    config.scheduler.max_queue = 2;
    let fake: Arc<dyn Engine> = Arc::new(maestro_core::engine::fake::FakeEngine::new());
    let registry = test_registry(fake.clone());
    let state = Arc::new(AppState {
        semaphore: Arc::new(Semaphore::new(1)),
        priority_queue: Arc::new(PriorityQueue::new(2)),
        config,
        engine: fake,
        engine_registry: registry,
        metrics: Arc::new(Metrics::new()),
        trace_store: Arc::new(TraceStore::new(128)),
        planner: Arc::new(Planner::new(PlannerThresholds::default())),
        model_store: Arc::new(ModelStore::new(ResidencyConfig::default())),
        resource_snapshot: Arc::new(RwLock::new(healthy_snapshot())),
        sandbox: ResourceSandbox::new("http://localhost:11434", 0, 0),
    });

    let _permit = state.semaphore.clone().try_acquire_owned().unwrap();

    let metrics = state.metrics.clone();
    let state_clone = state.clone();

    let queued_handle = tokio::spawn(async move {
        let app = build_router(state_clone);
        let req = chat_request(serde_json::json!({
            "messages": [{"role": "user", "content": "queued"}],
            "max_new_tokens": 1
        }));
        app.oneshot(req).await.unwrap()
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let depth = metrics.queue_depth.get();
    assert!(
        depth > 0,
        "queue_depth should be positive while request is waiting, got {depth}"
    );

    // Dispatch from priority queue and release semaphore permit
    state.priority_queue.dispatch_next();
    drop(_permit);

    let resp = queued_handle.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        metrics.queue_depth.get(),
        0,
        "queue_depth should return to 0 after dequeue"
    );
}

#[tokio::test]
async fn chat_engine_no_cooperative_cancel_reason_code() {
    let state = test_state_with_engine(Arc::new(NoCoopCancelEngine));
    let trace_store = state.trace_store.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_new_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let reasons = resp
        .headers()
        .get("x-maestro-reasons")
        .expect("should have x-maestro-reasons header")
        .to_str()
        .unwrap();
    assert!(
        reasons.contains("ENGINE_NO_HARD_CANCEL"),
        "should include ENGINE_NO_HARD_CANCEL, got: {reasons}"
    );

    let _body = body_string(resp).await;

    let trace = trace_store.get(&trace_id).unwrap();
    assert!(
        trace
            .plan
            .reason_codes
            .iter()
            .any(|r| r.as_str() == "ENGINE_NO_HARD_CANCEL"),
        "trace should include ENGINE_NO_HARD_CANCEL reason code"
    );
}

// ── OpenAI API compatibility ───────────────────────────────────────────

#[tokio::test]
async fn chat_max_tokens_accepted_as_alias() {
    let state = test_state();
    let trace_store = state.trace_store.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 5
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _body = body_string(resp).await;

    let trace = trace_store.get(&trace_id).expect("trace should exist");
    assert_eq!(
        trace.request.requested_max_new_tokens,
        Some(5),
        "max_tokens should be used when max_new_tokens is absent"
    );
}

#[tokio::test]
async fn chat_max_tokens_preferred_over_max_new_tokens() {
    let state = test_state();
    let trace_store = state.trace_store.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 7,
        "max_new_tokens": 3
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _body = body_string(resp).await;

    let trace = trace_store.get(&trace_id).expect("trace should exist");
    assert_eq!(
        trace.request.requested_max_new_tokens,
        Some(7),
        "max_tokens takes precedence over max_new_tokens"
    );
}

#[tokio::test]
async fn chat_temperature_and_top_p_accepted() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 3,
        "temperature": 0.7,
        "top_p": 0.9
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_string(resp).await;
    assert!(
        body.contains("[DONE]"),
        "stream should complete normally with sampling params"
    );
}

#[tokio::test]
async fn chat_stop_sequences_accepted() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 3,
        "stop": ["\n", "END"]
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = body_string(resp).await;
    assert!(
        body.contains("[DONE]"),
        "stream should complete normally with stop sequences"
    );
}

#[tokio::test]
async fn chat_standard_openai_body_works_unchanged() {
    let app = build_router(test_state());
    let req = chat_request(serde_json::json!({
        "model": "test-model",
        "messages": [
            {"role": "system", "content": "You are helpful."},
            {"role": "user", "content": "hello"}
        ],
        "max_tokens": 4,
        "temperature": 0.8,
        "top_p": 0.95,
        "stream": true
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );

    let body = body_string(resp).await;
    let data_lines: Vec<&str> = body.lines().filter(|l| l.starts_with("data:")).collect();
    assert!(
        data_lines.len() >= 2,
        "expected at least 2 data lines, got {}",
        data_lines.len()
    );
    let last = data_lines
        .last()
        .unwrap()
        .strip_prefix("data:")
        .unwrap()
        .trim();
    assert_eq!(last, "[DONE]");
}

// ── Priority scheduling ────────────────────────────────────────────────

#[tokio::test]
async fn chat_priority_header_reflected_in_response() {
    let app = build_router(test_state());
    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("x-maestro-priority", "critical")
        .body(axum::body::Body::from(
            serde_json::to_vec(&serde_json::json!({
                "messages": [{"role": "user", "content": "hello"}],
                "max_tokens": 2
            }))
            .unwrap(),
        ))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let priority = resp
        .headers()
        .get("x-maestro-priority")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(priority, "critical");
}

#[tokio::test]
async fn chat_auto_priority_classification() {
    let state = test_state();
    let trace_store = state.trace_store.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let priority = resp
        .headers()
        .get("x-maestro-priority")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        priority, "high",
        "short prompt should auto-classify as high"
    );

    let trace_id = resp
        .headers()
        .get("x-maestro-trace-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _body = body_string(resp).await;

    let trace = trace_store.get(&trace_id).expect("trace should exist");
    assert_eq!(
        trace.plan.priority.to_string(),
        "high",
        "trace should record auto-classified priority"
    );
}

#[tokio::test]
async fn chat_priority_metric_incremented() {
    let state = test_state();
    let metrics = state.metrics.clone();

    let app = build_router(state);
    let req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("x-maestro-priority", "high")
        .body(axum::body::Body::from(
            serde_json::to_vec(&serde_json::json!({
                "messages": [{"role": "user", "content": "hello"}],
                "max_tokens": 2
            }))
            .unwrap(),
        ))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    let _body = body_string(resp).await;

    let rendered = metrics.render();
    assert!(
        rendered.contains("maestro_priority_dispatches_total"),
        "should render priority dispatches metric"
    );
}

// ── Model Residency ────────────────────────────────────────────────────

#[tokio::test]
async fn status_includes_models_section() {
    let state = test_state();
    let app = build_router(state);

    let req = Request::builder()
        .uri("/status")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let json = body_json(resp).await;

    assert!(
        json["models"].is_object(),
        "status should contain models section"
    );
    assert!(json["models"]["hot_count"].is_number());
    assert!(json["models"]["resident_size_mb"].is_number());
    assert!(json["models"]["max_resident_models"].is_number());
    assert!(json["models"]["max_resident_mb"].is_number());
}

#[tokio::test]
async fn chat_model_state_header_present() {
    let state = test_state();
    let app = build_router(state);

    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    let model_state = resp
        .headers()
        .get("x-maestro-model-state")
        .expect("x-maestro-model-state header should be present")
        .to_str()
        .unwrap();
    assert!(
        model_state == "hot" || model_state == "cold_start",
        "unexpected model state: {model_state}"
    );
}

#[tokio::test]
async fn chat_cold_start_increments_metric() {
    let state = test_state();
    let metrics = state.metrics.clone();

    let app = build_router(state);
    let req = chat_request(serde_json::json!({
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 2
    }));

    let resp = app.oneshot(req).await.unwrap();
    let _body = body_string(resp).await;

    assert!(
        metrics.model_cold_starts_total.get() > 0,
        "first request to unknown model should record cold start"
    );
}

#[tokio::test]
async fn metrics_contain_residency_counters() {
    let state = test_state();
    let app = build_router(state);

    let req = Request::builder()
        .uri("/metrics")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let body = body_string(resp).await;

    assert!(body.contains("maestro_model_cold_starts_total"));
    assert!(body.contains("maestro_models_resident"));
}

// ── Engine Registry ───────────────────────────────────────────────────

#[tokio::test]
async fn status_lists_engines_and_routing() {
    let state = test_state();
    let app = build_router(state);

    let req = Request::builder()
        .uri("/status")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    let json = body_json(resp).await;

    let engines = json["engines"].as_array().expect("engines should be array");
    assert!(!engines.is_empty(), "at least one engine registered");

    let default_count = engines
        .iter()
        .filter(|e| e["default"].as_bool() == Some(true))
        .count();
    assert_eq!(default_count, 1, "exactly one default engine");

    assert!(json["routing"].is_array(), "routing should be an array");
    assert!(
        json["default_model"].is_string(),
        "default_model should be present"
    );
}

#[tokio::test]
async fn status_engines_have_capabilities() {
    let state = test_state();
    let app = build_router(state);

    let req = Request::builder()
        .uri("/status")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    let json = body_json(resp).await;

    let engines = json["engines"].as_array().unwrap();
    for engine in engines {
        assert!(engine["name"].is_string());
        assert!(engine["capabilities"]["streaming"].is_boolean());
        assert!(engine["capabilities"]["model_mgmt"].is_boolean());
    }
}

// ── /v1/models endpoint ───────────────────────────────────────────────

#[tokio::test]
async fn v1_models_returns_openai_list_format() {
    let state = test_state();
    let app = build_router(state);

    let req = Request::builder()
        .uri("/v1/models")
        .body(axum::body::Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    assert_eq!(json["object"], "list");
    assert!(json["data"].is_array());
}
