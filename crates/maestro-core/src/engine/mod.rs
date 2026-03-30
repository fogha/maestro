//! Engine abstraction: pluggable LLM backends behind a uniform streaming trait.
//!
//! Each backend (Ollama, Fake, future llama.cpp / vLLM) implements [`Engine`]
//! and converts the vendor wire format into a normalized [`StreamEvent`] stream.

pub mod fake;
pub mod llamacpp;
pub mod ollama;
pub mod registry;

use crate::model_store::LoadedModelInfo;
use futures_core::Stream;
use serde::Serialize;
use std::pin::Pin;
use tokio_util::sync::CancellationToken;

/// A model available in an engine (not necessarily loaded).
#[derive(Debug, Clone, Serialize)]
pub struct AvailableModel {
    pub id: String,
    pub owned_by: String,
    pub size_bytes: Option<u64>,
}

/// Pinned, `Send`-safe stream type used for all engine output.
pub type BoxStream<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

/// Progress event emitted while pulling/downloading a model.
#[derive(Debug, Clone, Serialize)]
pub struct PullProgress {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<u64>,
}

/// Feature flags reported by an engine backend.
#[derive(Clone, Debug)]
pub struct EngineCapabilities {
    /// Can the engine stream tokens incrementally?
    pub streaming: bool,
    /// Does the engine honour a cancellation token (e.g. Ollama does not)?
    pub cooperative_cancel: bool,
    /// Can the engine list / pull / delete models?
    pub model_mgmt: bool,
    /// Does the engine benefit from concurrent requests (e.g. continuous batching)?
    pub supports_beneficial_parallelism: bool,
    /// Can the engine serve multiple models simultaneously?
    pub supports_cross_model_concurrency: bool,
    /// Can the engine report which models are currently loaded?
    pub reports_loaded_models: bool,
}

/// Sampling parameters forwarded to the engine when supported.
#[derive(Debug, Clone, Default)]
pub struct SamplingParams {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stop: Option<Vec<String>>,
}

/// A chat completion request sent to the engine.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub max_new_tokens: Option<usize>,
    pub sampling: SamplingParams,
}

/// A single message in a chat conversation.
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// Token counts reported by the engine (when available).
#[derive(Debug, Clone)]
pub struct Usage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

/// Classifies the kind of engine failure for retry and metric decisions.
#[derive(Debug, Clone)]
pub enum EngineErrorCode {
    /// Engine process / HTTP endpoint is unreachable.
    EngineUnavailable,
    /// Request or stream timed out.
    Timeout,
    /// Could not parse a chunk from the engine's response stream.
    StreamParse,
    /// Catch-all for unexpected errors.
    Internal,
}

/// An error produced by an engine.
#[derive(Debug, Clone)]
pub struct EngineError {
    pub code: EngineErrorCode,
    pub message: String,
}

/// A single event emitted by an engine's streaming response.
#[derive(Debug)]
pub enum StreamEvent {
    /// An incremental token.
    Token(String),
    /// Token-count summary (may arrive mid-stream or at end).
    Usage(Usage),
    /// Stream completed successfully.
    Done,
    /// An error occurred (stream should be considered terminated).
    Error(EngineError),
}

/// Trait that every LLM backend must implement.
///
/// `chat_stream` returns a `BoxStream<StreamEvent>` which the handler
/// consumes and forwards as SSE. The `cancel` token allows cooperative
/// cancellation if the engine supports it.
pub trait Engine: Send + Sync {
    fn capabilities(&self) -> EngineCapabilities;
    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent>;

    /// List all models available in the engine (pulled / downloaded).
    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<AvailableModel>> + Send + '_>> {
        Box::pin(async { vec![] })
    }

    /// Query models currently loaded in the engine's memory.
    /// Returns an empty vec if the engine doesn't support reporting.
    fn list_loaded_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<LoadedModelInfo>> + Send + '_>> {
        Box::pin(async { vec![] })
    }

    /// Request the engine to load a model into memory.
    /// Returns `Ok(())` on success or an error message.
    fn load_model(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Err("not supported by this engine".to_string()) })
    }

    /// Request the engine to unload a model from memory.
    fn unload_model(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Err("not supported by this engine".to_string()) })
    }

    /// Pull/download a model from the engine's registry.
    /// Returns a stream of progress events (JSON lines).
    fn pull_model(
        &self,
        _model: &str,
    ) -> Pin<
        Box<dyn std::future::Future<Output = Result<BoxStream<PullProgress>, String>> + Send + '_>,
    > {
        Box::pin(async { Err("not supported by this engine".to_string()) })
    }

    /// Delete a model from the engine.
    fn delete_model(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Err("not supported by this engine".to_string()) })
    }
}

// ── Helpers shared by engines ───────────────────────────────────────────

/// FNV-1a hash for deterministic, non-cryptographic seed generation.
pub fn stable_u64_hash(s: &str) -> u64 {
    const FNV_OFFSET: u64 = 14695981039346656037;
    const FNV_PRIME: u64 = 1099511628211;

    s.as_bytes().iter().fold(FNV_OFFSET, |hash, &b| {
        (hash ^ (b as u64)).wrapping_mul(FNV_PRIME)
    })
}

/// Deterministic pseudo-random token generator used by `FakeEngine`.
#[derive(Clone)]
pub struct FakeTokenGen {
    state: u64,
}

impl FakeTokenGen {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_token(&mut self) -> String {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let x = self.state.wrapping_mul(2685821657736338717);

        const VOCAB: [&str; 16] = [
            "Hello", " ", "world", "!", " This", " is", " a", " fake", " token", " stream", ".",
            "\n", " More", " text", "…", " end",
        ];
        let idx = (x % VOCAB.len() as u64) as usize;
        VOCAB[idx].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_hash_deterministic() {
        let h1 = stable_u64_hash("hello world");
        let h2 = stable_u64_hash("hello world");
        assert_eq!(h1, h2);
    }

    #[test]
    fn stable_hash_differs_for_different_inputs() {
        let h1 = stable_u64_hash("hello");
        let h2 = stable_u64_hash("world");
        assert_ne!(h1, h2);
    }

    #[test]
    fn stable_hash_empty_string() {
        let h = stable_u64_hash("");
        assert_ne!(h, 0);
    }

    #[test]
    fn fake_token_gen_deterministic() {
        let mut g1 = FakeTokenGen::new(42);
        let mut g2 = FakeTokenGen::new(42);

        let tokens1: Vec<String> = (0..20).map(|_| g1.next_token()).collect();
        let tokens2: Vec<String> = (0..20).map(|_| g2.next_token()).collect();
        assert_eq!(tokens1, tokens2);
    }

    #[test]
    fn fake_token_gen_different_seeds_diverge() {
        let mut g1 = FakeTokenGen::new(1);
        let mut g2 = FakeTokenGen::new(2);

        let tokens1: Vec<String> = (0..10).map(|_| g1.next_token()).collect();
        let tokens2: Vec<String> = (0..10).map(|_| g2.next_token()).collect();
        assert_ne!(tokens1, tokens2);
    }

    #[test]
    fn fake_token_gen_produces_vocab_tokens() {
        const VOCAB: [&str; 16] = [
            "Hello", " ", "world", "!", " This", " is", " a", " fake", " token", " stream", ".",
            "\n", " More", " text", "…", " end",
        ];
        let mut g = FakeTokenGen::new(12345);
        for _ in 0..100 {
            let tok = g.next_token();
            assert!(VOCAB.contains(&tok.as_str()), "unexpected token: {tok:?}");
        }
    }
}

/// Shared test utilities for engine adapter tests.
#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;
    use axum::Router;

    pub fn make_req(content: &str) -> ChatRequest {
        ChatRequest {
            model: "test-model".to_string(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: content.to_string(),
            }],
            max_new_tokens: Some(10),
            sampling: SamplingParams::default(),
        }
    }

    pub async fn mock_server(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }
}
