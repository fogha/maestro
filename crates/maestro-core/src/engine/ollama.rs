use super::*;
use async_stream::stream;
use futures_util::StreamExt;
use serde::Deserialize;
use std::time::Duration;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

pub struct OllamaEngine {
    client: reqwest::Client,
    base_url: String,
}

impl OllamaEngine {
    pub fn new(base_url: String, timeout_ms: u64) -> Self {
        let timeout = Duration::from_millis(timeout_ms);
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("reqwest client build failed");

        Self { client, base_url }
    }
}

impl Engine for OllamaEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: true,
            model_mgmt: true,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
            reports_loaded_models: true,
        }
    }

    fn list_models(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<AvailableModel>> + Send + '_>> {
        Box::pin(async {
            let url = format!("{}/api/tags", self.base_url);
            let resp = match self.client.get(&url).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => return vec![],
            };
            let body = match resp.text().await {
                Ok(t) => t,
                Err(_) => return vec![],
            };
            let parsed: OllamaTagsResponse = match serde_json::from_str(&body) {
                Ok(p) => p,
                Err(_) => return vec![],
            };
            parsed
                .models
                .into_iter()
                .map(|m| AvailableModel {
                    id: m.name,
                    owned_by: "ollama".to_string(),
                    size_bytes: Some(m.size),
                })
                .collect()
        })
    }

    fn list_loaded_models(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Vec<crate::model_store::LoadedModelInfo>> + Send + '_>,
    > {
        Box::pin(async {
            let url = format!("{}/api/ps", self.base_url);
            let resp = match self.client.get(&url).send().await {
                Ok(r) if r.status().is_success() => r,
                _ => return vec![],
            };
            let body = match resp.text().await {
                Ok(t) => t,
                Err(_) => return vec![],
            };
            let parsed: OllamaPsResponse = match serde_json::from_str(&body) {
                Ok(p) => p,
                Err(_) => return vec![],
            };
            parsed
                .models
                .into_iter()
                .map(|m| crate::model_store::LoadedModelInfo {
                    name: m.name,
                    size_bytes: Some(m.size),
                    expires_at: Some(m.expires_at),
                })
                .collect()
        })
    }

    fn load_model(
        &self,
        model: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let model = model.to_string();
        Box::pin(async move {
            let url = format!("{}/api/generate", self.base_url);
            let body = serde_json::json!({
                "model": model,
                "keep_alive": "5m",
            });
            match self.client.post(&url).json(&body).send().await {
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(r) => Err(format!("load_model HTTP {}", r.status())),
                Err(e) => Err(format!("load_model failed: {e}")),
            }
        })
    }

    fn unload_model(
        &self,
        model: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let model = model.to_string();
        Box::pin(async move {
            let url = format!("{}/api/generate", self.base_url);
            let body = serde_json::json!({
                "model": model,
                "keep_alive": "0",
            });
            match self.client.post(&url).json(&body).send().await {
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(r) => Err(format!("unload_model HTTP {}", r.status())),
                Err(e) => Err(format!("unload_model failed: {e}")),
            }
        })
    }

    fn pull_model(
        &self,
        model: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<BoxStream<PullProgress>, String>> + Send + '_>,
    > {
        let model = model.to_string();
        Box::pin(async move {
            let url = format!("{}/api/pull", self.base_url);
            let body = serde_json::json!({ "name": model, "stream": true });

            let pull_client = reqwest::Client::builder()
                .timeout(Duration::from_secs(3600))
                .build()
                .map_err(|e| format!("client error: {e}"))?;

            let resp = pull_client
                .post(&url)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("pull request failed: {e}"))?;

            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                return Err(format!("pull HTTP {status}: {text}"));
            }

            let byte_stream = resp.bytes_stream().map(|r| r.map_err(std::io::Error::other));
            let reader = StreamReader::new(byte_stream);
            let lines = FramedRead::new(reader, LinesCodec::new());

            let progress_stream = lines.filter_map(|line_result| async move {
                let line = line_result.ok()?;
                if line.trim().is_empty() {
                    return None;
                }
                let parsed: OllamaPullChunk = serde_json::from_str(&line).ok()?;
                Some(PullProgress {
                    status: parsed.status,
                    total: parsed.total,
                    completed: parsed.completed,
                })
            });

            Ok(Box::pin(progress_stream) as BoxStream<PullProgress>)
        })
    }

    fn delete_model(
        &self,
        model: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let model = model.to_string();
        Box::pin(async move {
            let url = format!("{}/api/delete", self.base_url);
            let body = serde_json::json!({ "name": model });
            match self.client.delete(&url).json(&body).send().await {
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(r) => Err(format!("delete HTTP {}", r.status())),
                Err(e) => Err(format!("delete failed: {e}")),
            }
        })
    }

    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let client = self.client.clone();
        let url = format!("{}/api/chat", self.base_url);

        Box::pin(stream! {
            let mut options = serde_json::Map::new();
            if let Some(t) = req.sampling.temperature {
                options.insert("temperature".to_string(), serde_json::json!(t));
            }
            if let Some(p) = req.sampling.top_p {
                options.insert("top_p".to_string(), serde_json::json!(p));
            }
            if let Some(ref stops) = req.sampling.stop {
                options.insert("stop".to_string(), serde_json::json!(stops));
            }

            let mut body = serde_json::json!({
                "model": req.model,
                "messages": req.messages.iter().map(|m| serde_json::json!({
                    "role": m.role,
                    "content": m.content
                })).collect::<Vec<_>>(),
                "stream": true
            });
            if !options.is_empty() {
                body["options"] = serde_json::Value::Object(options);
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
                        message: format!("Ollama request failed: {e}"),
                    });
                    yield StreamEvent::Done;
                    return;
                }
            };

            if !resp.status().is_success() {
                let status = resp.status();
                yield StreamEvent::Error(EngineError {
                    code: EngineErrorCode::Internal,
                    message: format!("Ollama HTTP error: {status}"),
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
                            message: format!("NDJSON decode error: {e}"),
                        });
                        yield StreamEvent::Done;
                        return;
                    }
                };

                if line.trim().is_empty() {
                    continue;
                }

                match serde_json::from_str::<OllamaChatChunk>(&line) {
                    Ok(chunk) => {
                        if chunk.done {
                            let usage = Usage {
                                prompt_tokens: chunk.prompt_eval_count,
                                completion_tokens: chunk.eval_count,
                                total_tokens: match (chunk.prompt_eval_count, chunk.eval_count) {
                                    (Some(a), Some(b)) => Some(a + b),
                                    _ => None,
                                },
                            };
                            yield StreamEvent::Usage(usage);
                            yield StreamEvent::Done;
                            return;
                        }

                        let content = chunk
                            .message
                            .and_then(|m| m.content)
                            .unwrap_or_default();

                        if !content.is_empty() {
                            yield StreamEvent::Token(content);
                        }
                    }
                    Err(e) => {
                        yield StreamEvent::Error(EngineError {
                            code: EngineErrorCode::StreamParse,
                            message: format!("Bad NDJSON JSON: {e}"),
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

#[derive(Deserialize, Debug)]
struct OllamaChatChunk {
    message: Option<OllamaMessage>,
    done: bool,
    prompt_eval_count: Option<u64>,
    eval_count: Option<u64>,
}

#[derive(Deserialize, Debug)]
struct OllamaMessage {
    content: Option<String>,
}

#[derive(Deserialize, Debug)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaTagModel>,
}

#[derive(Deserialize, Debug)]
struct OllamaTagModel {
    name: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize, Debug)]
struct OllamaPullChunk {
    status: String,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default)]
    completed: Option<u64>,
}

#[derive(Deserialize, Debug)]
struct OllamaPsResponse {
    #[serde(default)]
    models: Vec<OllamaPsModel>,
}

#[derive(Deserialize, Debug)]
struct OllamaPsModel {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    expires_at: String,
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

    /// Spin up a real TCP listener serving `app` and return its base URL.
    async fn mock_server(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[test]
    fn capabilities_reports_model_mgmt() {
        let engine = OllamaEngine::new("http://unused".to_string(), 5000);
        let caps = engine.capabilities();
        assert!(caps.streaming);
        assert!(caps.cooperative_cancel);
        assert!(caps.model_mgmt);
        assert!(caps.reports_loaded_models);
    }

    #[tokio::test]
    async fn connect_error_yields_engine_unavailable() {
        // Point at a port nothing is listening on
        let engine = OllamaEngine::new("http://127.0.0.1:1".to_string(), 2000);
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
        assert!(matches!(events.last(), Some(StreamEvent::Done)));
    }

    #[tokio::test]
    async fn non_success_status_yields_error() {
        let app = Router::new().route(
            "/api/chat",
            post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "nope") }),
        );
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 5000);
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
    async fn streams_ndjson_tokens_and_done() {
        let app = Router::new().route(
            "/api/chat",
            post(|| async {
                [
                    r#"{"message":{"content":"Hello"},"done":false}"#,
                    r#"{"message":{"content":" world"},"done":false}"#,
                    r#"{"done":true,"prompt_eval_count":5,"eval_count":2}"#,
                ]
                .join("\n")
            }),
        );
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 5000);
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

        let usage = events.iter().find_map(|e| match e {
            StreamEvent::Usage(u) => Some(u),
            _ => None,
        });
        assert!(usage.is_some());
        let u = usage.unwrap();
        assert_eq!(u.prompt_tokens, Some(5));
        assert_eq!(u.completion_tokens, Some(2));
        assert_eq!(u.total_tokens, Some(7));

        assert!(matches!(events.last(), Some(StreamEvent::Done)));
    }

    #[tokio::test]
    async fn empty_content_chunks_are_skipped() {
        let app = Router::new().route(
            "/api/chat",
            post(|| async {
                [
                    r#"{"message":{"content":""},"done":false}"#,
                    r#"{"message":{"content":"real"},"done":false}"#,
                    r#"{"done":true}"#,
                ]
                .join("\n")
            }),
        );
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 5000);
        let cancel = CancellationToken::new();
        let events: Vec<_> = engine.chat_stream(make_req("hi"), cancel).collect().await;

        let tokens: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Token(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tokens, vec!["real"]);
    }

    #[tokio::test]
    async fn malformed_json_yields_error() {
        let app = Router::new().route("/api/chat", post(|| async { "this is not json\n" }));
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 5000);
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
    async fn blank_lines_are_skipped() {
        let app = Router::new().route(
            "/api/chat",
            post(|| async {
                [
                    "",
                    r#"{"message":{"content":"ok"},"done":false}"#,
                    "  ",
                    r#"{"done":true}"#,
                ]
                .join("\n")
            }),
        );
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 5000);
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
            "/api/chat",
            post(|| async {
                // Slow infinite stream — one chunk per 100ms
                let stream = async_stream::stream! {
                    loop {
                        yield Ok::<_, Infallible>(
                            Event::default().data(r#"{"message":{"content":"tok"},"done":false}"#)
                        );
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                Sse::new(stream).keep_alive(KeepAlive::default())
            }),
        );
        let base = mock_server(app).await;

        let engine = OllamaEngine::new(base, 30_000);
        let cancel = CancellationToken::new();

        let mut stream = engine.chat_stream(make_req("hi"), cancel.clone());

        // Read a couple events
        let _ = stream.next().await;
        let _ = stream.next().await;

        cancel.cancel();

        let rest: Vec<_> = stream.collect().await;
        // Should terminate with Done, not hang
        assert!(
            rest.len() < 100,
            "stream should have stopped, got {} events",
            rest.len()
        );
    }
}
