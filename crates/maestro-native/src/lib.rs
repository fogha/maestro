//! Embedded llama.cpp inference engine for Maestro.
//!
//! Runs GGUF models in-process — no external server process needed.
//! Uses Metal GPU acceleration on macOS (Apple Silicon) and CPU on all platforms.
//!
//! # Architecture
//!
//! Each [`NativeEngine`] owns a dedicated OS thread (`maestro-native-{stem}`)
//! that holds the llama.cpp backend, loaded model, and per-request contexts.
//! The async runtime communicates via a `std::sync::mpsc::SyncChannel`
//! (backpressure-aware) and receives streaming tokens back on a per-request
//! `tokio::sync::mpsc::UnboundedSender`.
//!
//! The lifetime isolation ensures:
//! - `LlamaModel` and `LlamaContext` never cross thread boundaries unsafely
//! - Cancellation is checked between every decoded token (~every few ms)
//!
//! # Config example
//!
//! ```toml
//! [engine]
//! kind          = "native"
//! model         = "/path/to/llama-3.2-3b-instruct-q4_k_m.gguf"
//! n_gpu_layers  = 99    # 0 = CPU only, 99 = all layers on Metal/CUDA
//! context_size  = 4096
//! hardware      = "gpu"
//! ```

use std::{
    path::Path,
    pin::Pin,
    sync::mpsc::{SyncSender, sync_channel},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use futures_util::StreamExt as _;
use maestro_core::{
    engine::{
        AvailableModel, BoxStream, ChatRequest, Engine, EngineCapabilities, EngineError,
        EngineErrorCode, StreamEvent, Usage,
    },
    model_store::LoadedModelInfo,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

#[allow(deprecated)]
use llama_cpp_2::model::Special;
use llama_cpp_2::{
    context::params::LlamaContextParams,
    llama_backend::LlamaBackend,
    llama_batch::LlamaBatch,
    model::{AddBos, LlamaModel, params::LlamaModelParams},
    sampling::LlamaSampler,
};

// ── Internal request type ─────────────────────────────────────────────────────

struct InferenceTask {
    messages: Vec<maestro_core::engine::ChatMessage>,
    max_new_tokens: usize,
    temperature: f32,
    top_p: f32,
    stop_sequences: Vec<String>,
    cancel: CancellationToken,
    event_tx: UnboundedSender<StreamEvent>,
}

// ── Public engine struct ──────────────────────────────────────────────────────

/// Embedded llama.cpp inference engine.
///
/// Load once at daemon startup via [`NativeEngine::load`].
pub struct NativeEngine {
    task_tx: SyncSender<InferenceTask>,
    model_id: String,
    model_path: String,
}

impl NativeEngine {
    /// Load a GGUF model and start the background inference thread.
    ///
    /// - `model_path`   — path to the `.gguf` file
    /// - `n_gpu_layers` — transformer layers to keep on GPU (`0` = CPU, `99` = all)
    /// - `context_size` — KV-cache window in tokens
    /// - `queue_depth`  — max requests buffered; excess gets `EngineUnavailable`
    pub fn load(
        model_path: &str,
        n_gpu_layers: u32,
        context_size: u32,
        queue_depth: usize,
    ) -> anyhow::Result<Self> {
        let model_id = Path::new(model_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        let (task_tx, task_rx) = sync_channel::<InferenceTask>(queue_depth.max(1));

        let path_owned = model_path.to_string();
        let id_clone = model_id.clone();

        thread::Builder::new()
            .name(format!("maestro-native-{id_clone}"))
            .spawn(move || {
                inference_loop(&path_owned, n_gpu_layers, context_size, task_rx);
            })?;

        info!(
            model = model_id,
            n_gpu_layers, context_size, "native engine started"
        );

        Ok(Self {
            task_tx,
            model_id,
            model_path: model_path.to_string(),
        })
    }
}

// ── Engine trait implementation ───────────────────────────────────────────────

impl Engine for NativeEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            streaming: true,
            cooperative_cancel: true,
            model_mgmt: true,
            reports_loaded_models: true,
            supports_beneficial_parallelism: false,
            supports_cross_model_concurrency: false,
        }
    }

    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();

        let task = InferenceTask {
            messages: req.messages,
            max_new_tokens: req.max_new_tokens.unwrap_or(512),
            temperature: req.sampling.temperature.unwrap_or(0.7) as f32,
            top_p: req.sampling.top_p.unwrap_or(0.95) as f32,
            stop_sequences: req.sampling.stop.unwrap_or_default(),
            cancel,
            event_tx: event_tx.clone(),
        };

        if self.task_tx.try_send(task).is_err() {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::EngineUnavailable,
                message: format!(
                    "native engine '{}' is busy or unavailable; try again shortly",
                    self.model_id
                ),
            }));
        }

        UnboundedReceiverStream::new(event_rx).boxed()
    }

    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<AvailableModel>> + Send + '_>> {
        let id = self.model_id.clone();
        let path = self.model_path.clone();
        Box::pin(async move {
            vec![AvailableModel {
                id,
                owned_by: "local".to_string(),
                size_bytes: std::fs::metadata(&path).ok().map(|m| m.len()),
            }]
        })
    }

    fn list_loaded_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<LoadedModelInfo>> + Send + '_>> {
        let name = self.model_id.clone();
        let path = self.model_path.clone();
        Box::pin(async move {
            vec![LoadedModelInfo {
                name,
                size_bytes: std::fs::metadata(&path).ok().map(|m| m.len()),
                size_vram: None,
                expires_at: None,
            }]
        })
    }

    fn load_model(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        // Model is already loaded at engine-startup time.
        Box::pin(async { Ok(()) })
    }

    fn unload_model(
        &self,
        _model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        // Unloading requires dropping the engine; not supported at runtime.
        Box::pin(async {
            Err(
                "native engine unload requires daemon restart; remove model from config"
                    .to_string(),
            )
        })
    }
}

// ── Inference thread ──────────────────────────────────────────────────────────

fn inference_loop(
    model_path: &str,
    n_gpu_layers: u32,
    context_size: u32,
    rx: std::sync::mpsc::Receiver<InferenceTask>,
) {
    let backend = match LlamaBackend::init() {
        Ok(b) => b,
        Err(e) => {
            error!("llama backend init failed: {e}");
            return;
        }
    };

    // Route llama.cpp verbose output through tracing.
    llama_cpp_2::send_logs_to_tracing(llama_cpp_2::LogOptions::default());

    info!(model_path, n_gpu_layers, "loading GGUF model");
    let t0 = std::time::Instant::now();

    let model_params = LlamaModelParams::default().with_n_gpu_layers(n_gpu_layers);

    let model = match LlamaModel::load_from_file(&backend, model_path, &model_params) {
        Ok(m) => {
            info!(
                model_path,
                elapsed_ms = t0.elapsed().as_millis(),
                "GGUF model loaded"
            );
            m
        }
        Err(e) => {
            error!(model_path, "failed to load GGUF model: {e}");
            return;
        }
    };

    while let Ok(task) = rx.recv() {
        run_inference(&backend, &model, context_size, task);
    }

    info!(model_path, "native inference thread exiting");
}

fn run_inference(
    backend: &LlamaBackend,
    model: &LlamaModel,
    context_size: u32,
    task: InferenceTask,
) {
    let InferenceTask {
        messages,
        max_new_tokens,
        temperature,
        top_p,
        stop_sequences,
        cancel,
        event_tx,
    } = task;

    // ── Build prompt ─────────────────────────────────────────────────────────
    let prompt = match apply_chat_template(model, &messages) {
        Ok(p) => p,
        Err(e) => {
            warn!("chat template failed ({e}), falling back to ChatML");
            format_chatml(&messages)
        }
    };

    // ── Create a fresh context (owns its own KV cache) ───────────────────────
    let n_ctx = std::num::NonZeroU32::new(context_size)
        .unwrap_or_else(|| std::num::NonZeroU32::new(4096).unwrap());

    let ctx_params = LlamaContextParams::default().with_n_ctx(Some(n_ctx));

    let mut ctx = match model.new_context(backend, ctx_params) {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::Internal,
                message: format!("context creation failed: {e}"),
            }));
            return;
        }
    };

    // ── Tokenise prompt ──────────────────────────────────────────────────────
    let tokens = match model.str_to_token(&prompt, AddBos::Always) {
        Ok(t) => t,
        Err(e) => {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::Internal,
                message: format!("tokenisation failed: {e}"),
            }));
            return;
        }
    };

    let n_prompt = tokens.len();
    if n_prompt == 0 {
        let _ = event_tx.send(StreamEvent::Error(EngineError {
            code: EngineErrorCode::Internal,
            message: "prompt produced zero tokens".into(),
        }));
        return;
    }

    // ── Prefill: decode all prompt tokens ────────────────────────────────────
    let mut batch = LlamaBatch::new(context_size as usize, 1);
    for (i, &tok) in tokens.iter().enumerate() {
        let logits = i == n_prompt - 1;
        if let Err(e) = batch.add(tok, i as i32, &[0], logits) {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::Internal,
                message: format!("batch.add failed during prefill: {e}"),
            }));
            return;
        }
    }

    if let Err(e) = ctx.decode(&mut batch) {
        let _ = event_tx.send(StreamEvent::Error(EngineError {
            code: EngineErrorCode::Internal,
            message: format!("prefill decode failed: {e}"),
        }));
        return;
    }

    // ── Sampler chain ────────────────────────────────────────────────────────
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0xDEAD_BEEF);

    let mut sampler = LlamaSampler::chain_simple([
        LlamaSampler::penalties(64, 1.1, 0.0, 0.0),
        LlamaSampler::temp(temperature),
        LlamaSampler::top_p(top_p, 1),
        LlamaSampler::dist(seed),
    ]);

    // ── Generation loop ──────────────────────────────────────────────────────
    let mut n_cur = n_prompt;
    let mut n_gen: u64 = 0;
    let mut tail = String::new(); // rolling buffer for stop-sequence detection

    loop {
        if cancel.is_cancelled() || n_gen >= max_new_tokens as u64 {
            break;
        }

        let token = sampler.sample(&ctx, batch.n_tokens() - 1);
        sampler.accept(token);

        if model.is_eog_token(token) {
            break;
        }

        // token_to_str is deprecated; fall back to it with Special::Tokenize
        // which is correct for generation (skips special tokens).
        #[allow(deprecated)]
        let piece = match model.token_to_str(token, Special::Tokenize) {
            Ok(s) => s,
            Err(_) => continue,
        };

        // Stop-sequence detection on a rolling tail buffer.
        tail.push_str(&piece);
        if check_stop_seqs(&tail, &stop_sequences) {
            break;
        }
        if tail.len() > 512 {
            let trim = tail.len() - 256;
            tail.drain(..trim);
        }

        if event_tx.send(StreamEvent::Token(piece)).is_err() {
            break; // client disconnected
        }
        n_gen += 1;

        batch.clear();
        if let Err(e) = batch.add(token, n_cur as i32, &[0], true) {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::Internal,
                message: format!("batch.add failed in loop: {e}"),
            }));
            return;
        }
        n_cur += 1;

        if let Err(e) = ctx.decode(&mut batch) {
            let _ = event_tx.send(StreamEvent::Error(EngineError {
                code: EngineErrorCode::Internal,
                message: format!("decode failed in loop: {e}"),
            }));
            return;
        }
    }

    let _ = event_tx.send(StreamEvent::Usage(Usage {
        prompt_tokens: Some(n_prompt as u64),
        completion_tokens: Some(n_gen),
        total_tokens: Some(n_prompt as u64 + n_gen),
    }));
    let _ = event_tx.send(StreamEvent::Done);
}

// ── Prompt formatting ─────────────────────────────────────────────────────────

fn apply_chat_template(
    model: &LlamaModel,
    messages: &[maestro_core::engine::ChatMessage],
) -> anyhow::Result<String> {
    use llama_cpp_2::model::LlamaChatMessage;

    // Use the template embedded in the GGUF metadata.  Returns an error if the
    // model has no chat template (older GGUF files), in which case the caller
    // falls back to ChatML formatting.
    let tmpl = model
        .chat_template(None)
        .map_err(|e| anyhow::anyhow!("model has no embedded chat template: {e:?}"))?;

    let llama_msgs: Result<Vec<LlamaChatMessage>, _> = messages
        .iter()
        .map(|m| LlamaChatMessage::new(m.role.clone(), m.content.clone()))
        .collect();

    let llama_msgs =
        llama_msgs.map_err(|e| anyhow::anyhow!("LlamaChatMessage construction failed: {e:?}"))?;

    model
        .apply_chat_template(&tmpl, &llama_msgs, true)
        .map_err(|e| anyhow::anyhow!("apply_chat_template: {e:?}"))
}

/// ChatML fallback — handles Qwen, Phi-3, command-r, and many others.
fn format_chatml(messages: &[maestro_core::engine::ChatMessage]) -> String {
    let mut s = String::with_capacity(512);
    for m in messages {
        s.push_str("<|im_start|>");
        s.push_str(&m.role);
        s.push('\n');
        s.push_str(&m.content);
        s.push_str("<|im_end|>\n");
    }
    s.push_str("<|im_start|>assistant\n");
    s
}

fn check_stop_seqs(text: &str, stop_seqs: &[String]) -> bool {
    stop_seqs.iter().any(|s| text.contains(s.as_str()))
}
