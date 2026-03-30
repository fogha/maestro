use super::state::{
    ChatMeta, DaemonStatus, MetricsSnapshot, ModelDetailEntry, ModelEntry, TraceEntry,
};
use futures_util::StreamExt;
use reqwest::Client;
use tokio::sync::mpsc;

/// Fetch daemon status from /status.
pub async fn fetch_status(client: &Client, base: &str) -> Result<DaemonStatus, String> {
    let resp = client
        .get(format!("{base}/status"))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    resp.json::<DaemonStatus>()
        .await
        .map_err(|e| format!("parse error: {e}"))
}

/// Fetch model list from /v1/models.
pub async fn fetch_models(client: &Client, base: &str) -> Result<Vec<ModelEntry>, String> {
    let resp = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let body: serde_json::Value = resp.json().await.map_err(|e| format!("parse error: {e}"))?;

    let data = body
        .get("data")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();

    let models = data
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ModelEntry>(v).ok())
        .collect();

    Ok(models)
}

/// Fetch rich model detail from /v1/models/detail.
pub async fn fetch_models_detail(
    client: &Client,
    base: &str,
) -> Result<Vec<ModelDetailEntry>, String> {
    let resp = client
        .get(format!("{base}/v1/models/detail"))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let body: serde_json::Value = resp.json().await.map_err(|e| format!("parse error: {e}"))?;

    let arr = body
        .get("models")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();

    Ok(arr
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ModelDetailEntry>(v).ok())
        .collect())
}

/// Streamed chat token or metadata.
///
/// Every stream-related variant carries the `stream_key` (the model key the user
/// selected) so events from concurrent streams can be routed to the correct
/// conversation without mixing up tokens.
pub enum ChatEvent {
    Token(String, String),  // (stream_key, content)
    Meta(String, ChatMeta), // (stream_key, meta)
    Error(String, String),  // (stream_key, message)
    Done(String),           // stream_key
    SimulationUpdate(i32),  // +1 or -1 active simulated agents
}

/// Start a streaming chat request, sending tagged events back via channel.
///
/// `stream_key` is the model key the user selected (may be `"auto"`).  It is
/// embedded in every event so the TUI can route tokens to the correct conversation
/// even when multiple models are running simultaneously.
pub async fn stream_chat(
    client: &Client,
    base: &str,
    model: &str,
    messages: Vec<serde_json::Value>,
    tx: mpsc::UnboundedSender<ChatEvent>,
    stream_key: String,
) {
    let body = serde_json::json!({
        "model": model,  // "auto" triggers smart routing on the daemon
        "messages": messages,
        "max_tokens": 1024,
        "stream": true,
    });

    let resp = match client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(ChatEvent::Error(
                stream_key.clone(),
                format!("Request failed: {e}"),
            ));
            let _ = tx.send(ChatEvent::Done(stream_key));
            return;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let _ = tx.send(ChatEvent::Error(
            stream_key.clone(),
            format!("HTTP {status}: {text}"),
        ));
        let _ = tx.send(ChatEvent::Done(stream_key));
        return;
    }

    let headers = resp.headers().clone();
    let meta = ChatMeta {
        trace_id: headers
            .get("x-maestro-trace-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string(),
        mode: headers
            .get("x-maestro-mode")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string(),
        priority: headers
            .get("x-maestro-priority")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string(),
        ttft_ms: headers
            .get("x-first-chunk-ms")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string(),
        model_state: headers
            .get("x-maestro-model-state")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string(),
        model: headers
            .get("x-maestro-model")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string()),
    };
    let _ = tx.send(ChatEvent::Meta(stream_key.clone(), meta));

    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();

    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                let _ = tx.send(ChatEvent::Error(
                    stream_key.clone(),
                    format!("Stream error: {e}"),
                ));
                break;
            }
        };

        buffer.push_str(&String::from_utf8_lossy(&bytes));

        while let Some(newline_pos) = buffer.find('\n') {
            let line = buffer[..newline_pos].trim().to_string();
            buffer = buffer[newline_pos + 1..].to_string();

            if line.is_empty() || !line.starts_with("data:") {
                continue;
            }

            let data = line.strip_prefix("data:").unwrap_or("").trim();

            if data == "[DONE]" {
                let _ = tx.send(ChatEvent::Done(stream_key));
                return;
            }

            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data)
                && let Some(content) = parsed
                    .pointer("/choices/0/delta/content")
                    .and_then(|v| v.as_str())
                && !content.is_empty()
            {
                let _ = tx.send(ChatEvent::Token(stream_key.clone(), content.to_string()));
            }
        }
    }

    let _ = tx.send(ChatEvent::Done(stream_key));
}

/// Load a model (POST /v1/models/load).
pub async fn load_model(client: &Client, base: &str, model: &str) -> Result<String, String> {
    let resp = client
        .post(format!("{base}/v1/models/load"))
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if resp.status().is_success() {
        Ok(format!("{model} loaded"))
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(format!("load failed: {body}"))
    }
}

/// Unload a model (POST /v1/models/unload).
pub async fn unload_model(client: &Client, base: &str, model: &str) -> Result<String, String> {
    let resp = client
        .post(format!("{base}/v1/models/unload"))
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if resp.status().is_success() {
        Ok(format!("{model} unloaded"))
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(format!("unload failed: {body}"))
    }
}

/// Fetch recent trace records from `/traces`.
pub async fn fetch_traces(client: &Client, base: &str) -> Result<Vec<TraceEntry>, String> {
    let resp = client
        .get(format!("{base}/traces?limit=25"))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let body: serde_json::Value = resp.json().await.map_err(|e| format!("parse error: {e}"))?;

    let traces = body
        .get("traces")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| serde_json::from_value::<TraceEntry>(v).ok())
        .collect();

    Ok(traces)
}

/// Fetch and parse the Prometheus `/metrics` endpoint into a `MetricsSnapshot`.
pub async fn fetch_metrics(client: &Client, base: &str) -> Result<MetricsSnapshot, String> {
    let resp = client
        .get(format!("{base}/metrics"))
        .send()
        .await
        .map_err(|e| format!("connection failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let text = resp.text().await.map_err(|e| format!("read error: {e}"))?;
    Ok(parse_prometheus(&text))
}

fn parse_prometheus(text: &str) -> MetricsSnapshot {
    let mut snap = MetricsSnapshot::default();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(rest) = line.strip_prefix("maestro_requests_inflight ") {
            snap.requests_inflight = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_queue_depth ") {
            snap.queue_depth = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_tokens_out_total ") {
            snap.tokens_out_total = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_model_cold_starts_total ") {
            snap.cold_starts_total = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_safe_mode_activations_total ") {
            snap.safe_mode_activations = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_fallback_total ") {
            snap.fallback_total = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_models_resident ") {
            snap.models_resident = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("maestro_ttft_ms_count ") {
            snap.ttft_count = rest.trim().parse().unwrap_or(0);
        } else if line.starts_with("maestro_ttft_ms_bucket{") {
            if let Some((label, value)) = parse_bucket_line(line)
                && label != "+Inf"
            {
                snap.ttft_buckets.push((label, value));
            }
        } else if line.starts_with("maestro_requests_total{") {
            // Sum all labeled request counters into one total.
            if let Some(val) = line
                .rsplit_once(' ')
                .and_then(|(_, v)| v.parse::<u64>().ok())
            {
                snap.requests_total += val;
            }
        } else if line.starts_with("maestro_engine_errors_total{")
            && let Some(val) = line
                .rsplit_once(' ')
                .and_then(|(_, v)| v.parse::<u64>().ok())
        {
            snap.errors_total += val;
        }
    }

    snap
}

/// Parse a Prometheus bucket line like `metric_bucket{le="100"} 42`.
fn parse_bucket_line(line: &str) -> Option<(String, u64)> {
    let le_start = line.find("le=\"")? + 4;
    let le_end = line[le_start..].find('"')? + le_start;
    let label = line[le_start..le_end].to_string();
    let value_str = line.rsplit_once(' ')?.1;
    let value = value_str.parse().ok()?;
    Some((label, value))
}

/// Pull a model — returns final status string. Progress is streamed internally.
pub async fn pull_model(_client: &Client, base: &str, model: &str) -> Result<String, String> {
    let long_client = Client::builder()
        .timeout(std::time::Duration::from_secs(3600))
        .build()
        .map_err(|e| format!("client error: {e}"))?;

    let resp = long_client
        .post(format!("{base}/v1/models/pull"))
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
        .map_err(|e| format!("pull failed: {e}"))?;

    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("pull failed: {body}"));
    }

    let mut stream = resp.bytes_stream();
    let mut last_status = String::new();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("stream error: {e}"))?;
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if let Some(data) = line.strip_prefix("data:")
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data.trim())
                && let Some(s) = parsed["status"].as_str()
            {
                last_status = s.to_string();
            }
        }
    }

    Ok(format!("{model} pulled — {last_status}"))
}
