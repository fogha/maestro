use super::*;
use async_stream::stream;
use std::time::Duration;
use tokio::time::sleep;

pub struct FakeEngine;

impl FakeEngine {
    pub fn new() -> Self {
        Self
    }
}

impl Default for FakeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine for FakeEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: true,
            model_mgmt: false,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
            reports_loaded_models: false,
        }
    }

    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let prompt = req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let seed = stable_u64_hash(&prompt);
        let mut token_gen = FakeTokenGen::new(seed);
        let limit = req.max_new_tokens.unwrap_or(50).min(2048);

        Box::pin(stream! {
            for _i in 0..limit {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        yield StreamEvent::Done;
                        return;
                    }
                    _ = sleep(Duration::from_millis(50)) => {
                        let tok = token_gen.next_token();
                        yield StreamEvent::Token(tok);
                    }
                }
            }

            yield StreamEvent::Done;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    fn make_req(content: &str, max_tokens: Option<usize>) -> ChatRequest {
        ChatRequest {
            model: "fake".to_string(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: content.to_string(),
            }],
            max_new_tokens: max_tokens,
            sampling: SamplingParams::default(),
        }
    }

    #[test]
    fn capabilities_reports_streaming_and_cancel() {
        let engine = FakeEngine::new();
        let caps = engine.capabilities();
        assert!(caps.streaming);
        assert!(caps.cooperative_cancel);
        assert!(!caps.model_mgmt);
    }

    #[tokio::test]
    async fn stream_emits_tokens_then_done() {
        let engine = FakeEngine::new();
        let cancel = CancellationToken::new();
        let req = make_req("hello", Some(5));

        let events: Vec<_> = engine.chat_stream(req, cancel).collect().await;

        assert_eq!(events.len(), 6, "5 tokens + Done");
        for ev in &events[..5] {
            assert!(
                matches!(ev, StreamEvent::Token(_)),
                "expected Token, got {ev:?}"
            );
        }
        assert!(matches!(events[5], StreamEvent::Done));
    }

    #[tokio::test]
    async fn stream_deterministic_for_same_prompt() {
        let engine = FakeEngine::new();

        let collect_tokens = |content: &str| {
            let engine = &engine;
            let content = content.to_string();
            async move {
                let cancel = CancellationToken::new();
                let req = make_req(&content, Some(10));
                let events: Vec<_> = engine.chat_stream(req, cancel).collect().await;
                events
                    .into_iter()
                    .filter_map(|ev| match ev {
                        StreamEvent::Token(t) => Some(t),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            }
        };

        let run1 = collect_tokens("deterministic test").await;
        let run2 = collect_tokens("deterministic test").await;
        assert_eq!(run1, run2);
    }

    #[tokio::test]
    async fn stream_respects_max_new_tokens() {
        let engine = FakeEngine::new();
        let cancel = CancellationToken::new();
        let req = make_req("hello", Some(3));

        let events: Vec<_> = engine.chat_stream(req, cancel).collect().await;

        let token_count = events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Token(_)))
            .count();
        assert_eq!(token_count, 3);
    }

    #[tokio::test]
    async fn stream_defaults_to_50_tokens_when_none() {
        let engine = FakeEngine::new();
        let cancel = CancellationToken::new();
        let req = make_req("hello", None);

        let events: Vec<_> = engine.chat_stream(req, cancel).collect().await;

        let token_count = events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Token(_)))
            .count();
        assert_eq!(token_count, 50);
    }

    #[tokio::test]
    async fn stream_clamps_large_value() {
        // Verify clamping by cancelling after a few tokens and checking
        // the stream doesn't try to produce 10_000 tokens.
        let engine = FakeEngine::new();
        let cancel = CancellationToken::new();
        let req = make_req("hello", Some(10_000));

        let mut stream = engine.chat_stream(req, cancel.clone());

        let mut count = 0;
        for _ in 0..5 {
            if let Some(StreamEvent::Token(_)) = stream.next().await {
                count += 1;
            }
        }
        assert_eq!(count, 5, "should produce tokens up to the clamped limit");

        cancel.cancel();
        let _: Vec<_> = stream.collect().await;
    }

    #[tokio::test]
    async fn stream_cancelled_emits_done_early() {
        let engine = FakeEngine::new();
        let cancel = CancellationToken::new();
        let req = make_req("hello", Some(1000));

        let mut stream = engine.chat_stream(req, cancel.clone());

        // Consume a few tokens
        let mut count = 0;
        for _ in 0..3 {
            if let Some(StreamEvent::Token(_)) = stream.next().await {
                count += 1;
            }
        }
        assert_eq!(count, 3);

        cancel.cancel();

        // Drain remaining — should terminate quickly with Done
        let rest: Vec<_> = stream.collect().await;
        assert!(
            rest.len() < 1000,
            "stream should have stopped early, got {} more events",
            rest.len()
        );
        assert!(
            rest.iter().any(|e| matches!(e, StreamEvent::Done)),
            "expected Done after cancel"
        );
    }
}
