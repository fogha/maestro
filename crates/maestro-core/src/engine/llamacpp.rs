use super::*;
use async_stream::stream;
use futures_util::StreamExt;
use serde::Deserialize;
use std::time::Duration;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

/// Engine adapter for llama.cpp's `server` binary.
///
/// llama.cpp server speaks the OpenAI-compatible SSE format:
/// `data: {"choices":[{"delta":{"content":"..."}}]}` lines, terminated
/// by `data: [DONE]`.
pub struct LlamaCppEngine {
    client: reqwest::Client,
    base_url: String,
}

impl LlamaCppEngine {
    pub fn new(base_url: String, timeout_ms: u64) -> Self {
        let timeout = Duration::from_millis(timeout_ms);
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("reqwest client build failed");

        Self { client, base_url }
    }
}

impl Engine for LlamaCppEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: true,
            model_mgmt: false,
            supports_beneficial_parallelism: true,
            supports_cross_model_concurrency: false,
            reports_loaded_models: false,
        }
    }

    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let client = self.client.clone();
        let url = format!("{}/v1/chat/completions", self.base_url);

        Box::pin(stream! {
            let mut body = serde_json::json!({
                "model": req.model,
                "messages": req.messages.iter().map(|m| serde_json::json!({
                    "role": m.role,
                    "content": m.content
                })).collect::<Vec<_>>(),
                "stream": true
            });

            if let Some(max) = req.max_new_tokens {
                body["max_tokens"] = serde_json::json!(max);
            }
            if let Some(t) = req.sampling.temperature {
                body["temperature"] = serde_json::json!(t);
            }
            if let Some(p) = req.sampling.top_p {
                body["top_p"] = serde_json::json!(p);
            }
            if let Some(ref stops) = req.sampling.stop {
                body["stop"] = serde_json::json!(stops);
            }

            let resp = tokio::select! {
                _ = cancel.cancelled() => {
                    yield StreamEvent::Done;
                    return;
                }
                r = client.post(&url).json(&body).send() => r
            };

            let resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    let code = if e.is_timeout() {
                        EngineErrorCode::Timeout
                    } else if e.is_connect() {
                        EngineErrorCode::EngineUnavailable
                    } else {
                        EngineErrorCode::Internal
                    };
                    yield StreamEvent::Error(EngineError {
                        code,
                        message: format!("llama.cpp request failed: {e}"),
                    });
                    yield StreamEvent::Done;
                    return;
                }
            };

            if !resp.status().is_success() {
                let status = resp.status();
                yield StreamEvent::Error(EngineError {
                    code: EngineErrorCode::Internal,
                    message: format!("llama.cpp HTTP error: {status}"),
                });
                yield StreamEvent::Done;
                return;
            }

            let byte_stream = resp.bytes_stream().map(|r| {
                r.map_err(std::io::Error::other)
            });

            let reader = StreamReader::new(byte_stream);
            let mut lines = FramedRead::new(reader, LinesCodec::new());

            while let Some(next_line) = tokio::select! {
                _ = cancel.cancelled() => None,
                v = lines.next() => v
            } {
                let line = match next_line {
                    Ok(l) => l,
                    Err(e) => {
                        yield StreamEvent::Error(EngineError {
                            code: EngineErrorCode::StreamParse,
                            message: format!("SSE decode error: {e}"),
                        });
                        yield StreamEvent::Done;
                        return;
                    }
                };

                let line = line.trim();
                if line.is_empty() || line.starts_with(':') {
                    continue;
                }

                let data = match line.strip_prefix("data: ").or_else(|| line.strip_prefix("data:")) {
                    Some(d) => d.trim(),
                    None => continue,
                };

                if data == "[DONE]" {
                    yield StreamEvent::Done;
                    return;
                }

                match serde_json::from_str::<OpenAiChunk>(data) {
                    Ok(chunk) => {
                        if let Some(usage) = chunk.usage {
                            yield StreamEvent::Usage(Usage {
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: usage.completion_tokens,
                                total_tokens: usage.total_tokens,
                            });
                        }

                        for choice in chunk.choices {
                            if let Some(content) = choice.delta.content
                                && !content.is_empty()
                            {
                                yield StreamEvent::Token(content);
                            }
                            if choice.finish_reason.is_some() {
                                yield StreamEvent::Done;
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        yield StreamEvent::Error(EngineError {
                            code: EngineErrorCode::StreamParse,
                            message: format!("Bad SSE JSON: {e}"),
                        });
                        yield StreamEvent::Done;
                        return;
                    }
                }
            }

            yield StreamEvent::Done;
        })
    }
}

// ── SSE wire types ─────────────────────────────────────────────────────

#[derive(Deserialize, Debug)]
struct OpenAiChunk {
    #[serde(default)]
    choices: Vec<OpenAiChoice>,
    usage: Option<OpenAiUsage>,
}

#[derive(Deserialize, Debug)]
struct OpenAiChoice {
    delta: OpenAiDelta,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Debug)]
struct OpenAiDelta {
    content: Option<String>,
}

#[derive(Deserialize, Debug)]
struct OpenAiUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use futures_util::StreamExt;

    fn make_req(content: &str) -> ChatRequest {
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

    async fn mock_server(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[test]
    fn capabilities_reports_parallelism() {
        let engine = LlamaCppEngine::new("http://unused".to_string(), 5000);
        let caps = engine.capabilities();
        assert!(caps.streaming);
        assert!(caps.cooperative_cancel);
        assert!(!caps.model_mgmt);
        assert!(caps.supports_beneficial_parallelism);
    }

    #[tokio::test]
    async fn connect_error_yields_engine_unavailable() {
        let engine = LlamaCppEngine::new("http://127.0.0.1:1".to_string(), 2000);
        let cancel = CancellationToken::new();

        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let has_unavailable = events.iter().any(|e| {
            matches!(
                e,
                StreamEvent::Error(EngineError {
                    code: EngineErrorCode::EngineUnavailable,
                    ..
                })
            )
        });
        assert!(
            has_unavailable,
            "expected EngineUnavailable, got {events:?}"
        );
    }

    #[tokio::test]
    async fn non_success_status_yields_error() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "nope") }),
        );
        let base = mock_server(app).await;

        let engine = LlamaCppEngine::new(base, 5000);
        let cancel = CancellationToken::new();

        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let has_error = events.iter().any(|e| {
            matches!(
                e,
                StreamEvent::Error(EngineError {
                    code: EngineErrorCode::Internal,
                    ..
                })
            )
        });
        assert!(has_error, "expected Internal error, got {events:?}");
    }

    #[tokio::test]
    async fn streams_openai_sse_tokens_and_done() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                [
                    r#"data: {"choices":[{"delta":{"content":"Hello"},"index":0,"finish_reason":null}]}"#,
                    r#"data: {"choices":[{"delta":{"content":" world"},"index":0,"finish_reason":null}]}"#,
                    r#"data: {"choices":[{"delta":{},"index":0,"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}"#,
                    "data: [DONE]",
                ]
                .join("\n\n")
            }),
        );
        let base = mock_server(app).await;

        let engine = LlamaCppEngine::new(base, 5000);
        let cancel = CancellationToken::new();

        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let tokens: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Token(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tokens, vec!["Hello", " world"]);

        assert!(matches!(events.last(), Some(StreamEvent::Done)));
    }

    #[tokio::test]
    async fn malformed_json_yields_error() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async { "data: this is not json\n" }),
        );
        let base = mock_server(app).await;

        let engine = LlamaCppEngine::new(base, 5000);
        let cancel = CancellationToken::new();
        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let has_error = events.iter().any(|e| {
            matches!(
                e,
                StreamEvent::Error(EngineError {
                    code: EngineErrorCode::StreamParse,
                    ..
                })
            )
        });
        assert!(has_error, "expected StreamParse error, got {events:?}");
    }

    #[tokio::test]
    async fn sse_comments_and_blank_lines_skipped() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                [
                    ": comment line",
                    "",
                    r#"data: {"choices":[{"delta":{"content":"ok"},"index":0,"finish_reason":null}]}"#,
                    "",
                    "data: [DONE]",
                ]
                .join("\n")
            }),
        );
        let base = mock_server(app).await;

        let engine = LlamaCppEngine::new(base, 5000);
        let cancel = CancellationToken::new();
        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let tokens: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Token(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tokens, vec!["ok"]);
    }

    #[tokio::test]
    async fn cancellation_stops_stream() {
        use axum::response::sse::{Event, KeepAlive, Sse};
        use std::convert::Infallible;

        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let stream = async_stream::stream! {
                    loop {
                        yield Ok::<_, Infallible>(
                            Event::default().data(r#"{"choices":[{"delta":{"content":"tok"},"index":0,"finish_reason":null}]}"#)
                        );
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                Sse::new(stream).keep_alive(KeepAlive::default())
            }),
        );
        let base = mock_server(app).await;

        let engine = LlamaCppEngine::new(base, 30_000);
        let cancel = CancellationToken::new();

        let mut stream = engine.chat_stream(make_req("hi"), cancel.clone());

        let _ = stream.next().await;
        let _ = stream.next().await;

        cancel.cancel();

        let rest: Vec<_> = stream.collect().await;
        assert!(
            rest.len() < 100,
            "stream should have stopped, got {} events",
            rest.len()
        );
    }
}
