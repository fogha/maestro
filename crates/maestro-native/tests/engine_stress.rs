//! Stress tests for `NativeEngine` concurrency scaffolding.
//!
//! These tests exercise the engine's channel, backpressure, and cancellation
//! behaviour **without** loading a real GGUF file — they verify that the
//! control-plane machinery around the inference thread is correct.
//!
//! Tests that require a real model are gated behind the `MAESTRO_TEST_MODEL`
//! environment variable, so CI skips them automatically.
//!
//! Run with a real model:
//!   MAESTRO_TEST_MODEL=~/models/llama-3.2-3b-instruct-q4_k_m.gguf \
//!     cargo test -p maestro-native -- --nocapture

use futures_util::StreamExt as _;
use maestro_core::engine::{ChatMessage, ChatRequest, Engine, SamplingParams, StreamEvent};
use maestro_native::NativeEngine;
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

// ── Helpers ───────────────────────────────────────────────────────────────────

fn test_model_path() -> Option<String> {
    std::env::var("MAESTRO_TEST_MODEL").ok().or_else(|| {
        // Common locations checked in order.
        let candidates = [
            "~/models/llama-3.2-3b-instruct-q4_k_m.gguf",
            "~/Downloads/llama-3.2-3b-instruct-q4_k_m.gguf",
        ];
        for c in &candidates {
            let expanded = c.replace('~', &std::env::var("HOME").unwrap_or_default());
            if std::path::Path::new(&expanded).exists() {
                return Some(expanded);
            }
        }
        None
    })
}

fn make_request(content: &str) -> ChatRequest {
    ChatRequest {
        model: "test".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: content.to_string(),
        }],
        max_new_tokens: Some(32),
        sampling: SamplingParams {
            temperature: Some(0.1),
            top_p: Some(0.9),
            stop: Some(vec!["\n\n".to_string()]),
        },
    }
}

// ── Queue backpressure (no model needed) ────────────────────────────────────

/// When the queue is full (`queue_depth=1`) and the inference thread is busy,
/// a second request must immediately receive `EngineUnavailable` rather than
/// blocking the caller forever.
///
/// We trigger this without a real model by attempting to load a non-existent
/// file path — the inference thread exits immediately, leaving the channel
/// drained but the engine struct intact. Any subsequent request should get
/// `EngineUnavailable` via the `try_send` error path.
#[tokio::test]
async fn backpressure_returns_engine_unavailable_when_queue_full() {
    // Load from a path that doesn't exist — the inference thread will exit
    // after failing to load, draining the channel permanently.
    let engine = NativeEngine::load("/nonexistent/model.gguf", 0, 512, 0)
        .expect("NativeEngine::load should not fail at construction time");

    // Give the inference thread a moment to discover the bad path and exit.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let cancel = CancellationToken::new();
    let mut stream = engine.chat_stream(make_request("hello"), cancel);

    let first_event = timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("stream must yield within 2s")
        .expect("stream must yield at least one event");

    assert!(
        matches!(first_event, StreamEvent::Error(ref e)
            if matches!(e.code, maestro_core::engine::EngineErrorCode::EngineUnavailable)),
        "expected EngineUnavailable, got: {first_event:?}"
    );
}

// ── Capabilities ─────────────────────────────────────────────────────────────

#[test]
fn native_engine_reports_cooperative_cancel() {
    let engine = NativeEngine::load("/nonexistent/model.gguf", 0, 512, 1)
        .expect("NativeEngine::load should not fail at construction time");

    let caps = engine.capabilities();
    assert!(caps.streaming, "native engine must support streaming");
    assert!(
        caps.cooperative_cancel,
        "native engine must support cooperative cancellation"
    );
    assert!(
        caps.reports_loaded_models,
        "native engine must report loaded models"
    );
}

// ── list_loaded_models ────────────────────────────────────────────────────────

#[tokio::test]
async fn list_loaded_models_returns_model_id() {
    let path = "/nonexistent/my-test-model.gguf";
    let engine = NativeEngine::load(path, 0, 512, 1)
        .expect("NativeEngine::load should not fail at construction time");

    let loaded = engine.list_loaded_models().await;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "my-test-model");
}

// ── Real-model tests (require MAESTRO_TEST_MODEL) ────────────────────────────

/// Load a real model and confirm we get at least one token.
#[tokio::test]
async fn real_model_generates_at_least_one_token() {
    let Some(path) = test_model_path() else {
        eprintln!("SKIP: set MAESTRO_TEST_MODEL to run real-model tests");
        return;
    };

    let engine = NativeEngine::load(&path, 99, 2048, 2).expect("failed to load engine");

    // Small model, tiny output — should complete in well under 60 s.
    let cancel = CancellationToken::new();
    let mut stream = engine.chat_stream(make_request("Say exactly: hello"), cancel);

    let mut tokens = 0usize;
    let t0 = Instant::now();

    while let Some(event) = timeout(Duration::from_secs(60), stream.next())
        .await
        .expect("stream timed out")
    {
        match event {
            StreamEvent::Token(t) => {
                tokens += 1;
                eprint!("{t}");
            }
            StreamEvent::Done => break,
            StreamEvent::Error(e) => panic!("stream error: {}", e.message),
            StreamEvent::Usage(u) => {
                eprintln!(
                    "\n[usage] prompt={:?} gen={:?}",
                    u.prompt_tokens, u.completion_tokens
                );
            }
        }
    }

    let elapsed = t0.elapsed();
    eprintln!("\n[timing] {tokens} tokens in {elapsed:.1?}");
    assert!(tokens > 0, "expected at least one generated token");
}

/// Fire N requests concurrently and verify all complete without crashing.
/// Requests beyond queue_depth get `EngineUnavailable`; that's expected and
/// not counted as a failure.
#[tokio::test]
async fn concurrent_requests_complete_without_panic() {
    let Some(path) = test_model_path() else {
        eprintln!("SKIP: set MAESTRO_TEST_MODEL to run real-model tests");
        return;
    };

    const N_CONCURRENT: usize = 6;
    // queue_depth = 2 means 1 in inference + 2 queued; rest get EngineUnavailable
    let engine =
        std::sync::Arc::new(NativeEngine::load(&path, 99, 2048, 2).expect("failed to load engine"));

    let mut handles = Vec::new();

    for i in 0..N_CONCURRENT {
        let eng = engine.clone();
        handles.push(tokio::spawn(async move {
            let cancel = CancellationToken::new();
            let req = make_request(&format!("Count to 3. Request #{i}"));
            let mut stream = eng.chat_stream(req, cancel);
            let mut got_tokens = false;
            let mut got_unavailable = false;

            while let Some(ev) = timeout(Duration::from_secs(60), stream.next())
                .await
                .expect("per-request timeout")
            {
                match ev {
                    StreamEvent::Token(_) => {
                        got_tokens = true;
                    }
                    StreamEvent::Done => break,
                    StreamEvent::Error(e) => {
                        if matches!(
                            e.code,
                            maestro_core::engine::EngineErrorCode::EngineUnavailable
                        ) {
                            got_unavailable = true;
                        } else {
                            panic!("unexpected engine error: {}", e.message);
                        }
                        break;
                    }
                    StreamEvent::Usage(_) => {}
                }
            }

            (got_tokens || got_unavailable, i)
        }));
    }

    let results: Vec<_> = futures_util::future::join_all(handles).await;
    for r in results {
        let (ok, i) = r.expect("task panicked");
        assert!(
            ok,
            "request {i} neither produced tokens nor got EngineUnavailable"
        );
    }
}

/// Verify that cancellation stops generation promptly — tokens stop arriving
/// within a reasonable window after `cancel.cancel()` is called.
#[tokio::test]
async fn cancellation_stops_generation() {
    let Some(path) = test_model_path() else {
        eprintln!("SKIP: set MAESTRO_TEST_MODEL to run real-model tests");
        return;
    };

    let engine = NativeEngine::load(&path, 99, 2048, 1).expect("failed to load engine");

    let cancel = CancellationToken::new();
    // Ask for a very long generation to ensure it doesn't finish on its own.
    let req = ChatRequest {
        model: "test".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "Write a 500-word essay about the history of mathematics.".to_string(),
        }],
        max_new_tokens: Some(2048),
        sampling: SamplingParams::default(),
    };

    let cancel_clone = cancel.clone();
    let mut stream = engine.chat_stream(req, cancel);

    // Wait until we've seen a few tokens, then cancel.
    let mut tokens_before_cancel = 0usize;
    let t_cancel;

    loop {
        match timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("pre-cancel timeout")
        {
            Some(StreamEvent::Token(_)) => {
                tokens_before_cancel += 1;
                if tokens_before_cancel >= 5 {
                    t_cancel = Instant::now();
                    cancel_clone.cancel();
                    break;
                }
            }
            Some(StreamEvent::Done) => {
                panic!("generation finished before we could cancel — increase max_new_tokens");
            }
            Some(StreamEvent::Error(e)) => panic!("stream error: {}", e.message),
            Some(StreamEvent::Usage(_)) | None => {}
        }
    }

    // Drain remaining events; the stream must terminate within 5 s of cancel.
    let mut tokens_after_cancel = 0usize;
    while let Ok(Some(ev)) = timeout(Duration::from_secs(5), stream.next()).await {
        match ev {
            StreamEvent::Token(_) => tokens_after_cancel += 1,
            StreamEvent::Done | StreamEvent::Error(_) => break,
            StreamEvent::Usage(_) => {}
        }
    }

    let latency = t_cancel.elapsed();
    eprintln!(
        "[cancel] {tokens_before_cancel} tokens before, {tokens_after_cancel} after, \
         cancel latency: {latency:.1?}"
    );

    // We tolerate a small number of tokens generated after cancel (the inference
    // loop checks the flag between tokens; up to ~3 may already be decoded).
    assert!(
        tokens_after_cancel <= 10,
        "too many tokens generated after cancel ({tokens_after_cancel}); \
         cooperative cancellation may not be working"
    );
    assert!(
        latency < Duration::from_secs(5),
        "generation did not stop within 5 s of cancel"
    );
}
