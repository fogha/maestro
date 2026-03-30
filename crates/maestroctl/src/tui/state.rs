use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};

/// Special model name for auto-routing.
pub const AUTO_MODEL: &str = "auto";

/// Max samples kept in dashboard ring buffers (one per poll tick).
const HISTORY_CAP: usize = 60;

/// Top-level view mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Chat,
    Dashboard,
    /// Per-model detail table: state, hardware, size, GPU config.
    Models,
}

/// Parsed subset of the Prometheus `/metrics` endpoint.
#[derive(Debug, Clone, Default)]
pub struct MetricsSnapshot {
    pub requests_total: u64,
    pub requests_inflight: u64,
    pub queue_depth: u64,
    pub tokens_out_total: u64,
    pub cold_starts_total: u64,
    pub safe_mode_activations: u64,
    pub fallback_total: u64,
    pub models_resident: u64,
    pub errors_total: u64,
    pub ttft_buckets: Vec<(String, u64)>,
    pub ttft_count: u64,
}

/// All app-level state for the TUI.
pub struct App {
    pub base_url: String,
    pub should_quit: bool,
    pub active_panel: Panel,
    pub view_mode: ViewMode,

    // Daemon status
    pub status: Option<DaemonStatus>,
    pub models: Vec<ModelEntry>,
    pub status_error: Option<String>,

    // Chat — per-model history
    pub input: String,
    pub chats: HashMap<String, Vec<ChatBubble>>,
    /// Set of stream keys that are currently generating.  Using a set instead
    /// of a single bool allows multiple models to stream simultaneously while
    /// keeping per-model blocking semantics (can't send to a model that's
    /// already generating, but can freely send to any other model).
    pub streaming_models: HashSet<String>,
    pub selected_model: Option<String>,
    pub model_index: usize,

    // Scroll
    pub chat_scroll: u16,
    pub chat_pinned_to_bottom: bool,

    // Model operations
    pub input_mode: InputMode,
    pub pull_input: String,
    pub model_op_status: Option<String>,

    // Dashboard ring buffers (one sample per poll tick)
    pub mem_history: VecDeque<u64>,
    pub swap_history: VecDeque<u64>,
    pub requests_history: VecDeque<u64>,
    pub tokens_history: VecDeque<u64>,
    pub tps_history: VecDeque<u64>,
    pub prev_requests_total: u64,
    pub prev_tokens_total: u64,
    pub metrics_snapshot: Option<MetricsSnapshot>,
    pub active_simulations: usize,
    pub recent_traces: Vec<TraceEntry>,
    /// Rich model detail from `/v1/models/detail` — drives the Models tab.
    pub models_detail: Vec<ModelDetailEntry>,
    /// Which row is highlighted in the Models tab.
    pub models_detail_cursor: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Chat,
    Models,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Chat,
    PullModel,
}

pub struct ChatBubble {
    pub role: Role,
    pub content: String,
    pub meta: Option<ChatMeta>,
    /// Which model actually responded (relevant for "auto" routing).
    pub responder_model: Option<String>,
}

pub struct ChatMeta {
    pub trace_id: String,
    pub mode: String,
    pub priority: String,
    pub ttft_ms: String,
    pub model_state: String,
    /// The model that actually served the request (from x-maestro-model header).
    pub model: Option<String>,
}

#[derive(Clone, Copy)]
pub enum Role {
    User,
    Assistant,
    System,
}

#[derive(Debug, Deserialize, Clone)]
pub struct DaemonStatus {
    pub status: String,
    pub mode: String,
    pub pressure: PressureInfo,
    pub scheduler: SchedulerInfo,
    pub models: ModelsInfo,
    pub default_model: String,
    #[serde(default)]
    pub engines: Vec<EngineInfo>,
}

#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct PressureInfo {
    pub level: String,
    #[serde(default)]
    pub native_pressure: Option<String>,
    pub mem_available_mb: u64,
    #[serde(default)]
    pub mem_total_mb: u64,
    pub swap_used_mb: u64,
    #[serde(default)]
    pub gpu_available_mb: Option<u64>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct SchedulerInfo {
    pub active: u64,
    pub max_active_streams: u64,
    pub queue_depth: u64,
    pub max_queue: u64,
}

#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct ModelsInfo {
    pub hot_count: u64,
    pub resident_size_mb: u64,
    pub max_resident_mb: u64,
    #[serde(default)]
    pub resident: Vec<ResidentModel>,
}

#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct ResidentModel {
    pub name: String,
    pub state: String,
    /// `Option` so that `null` (cold/unloaded models) and absent keys both deserialise cleanly.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub idle_secs: Option<u64>,
    #[serde(default)]
    pub active_requests: u64,
}

#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct ModelEntry {
    pub id: String,
    pub owned_by: String,
}

/// Engine info parsed from the `/status` response.
#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct EngineInfo {
    pub name: String,
    #[serde(default)]
    pub default: bool,
}

/// Rich model detail returned by `GET /v1/models/detail`.
#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct ModelDetailEntry {
    pub id: String,
    pub engine: String,
    pub hardware: String,
    pub state: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub size_display: Option<String>,
    #[serde(default)]
    pub size_vram: Option<u64>,
    #[serde(default)]
    pub size_vram_display: Option<String>,
    #[serde(default)]
    pub n_gpu_layers: Option<u32>,
    #[serde(default)]
    pub context_size: Option<u32>,
    #[serde(default)]
    pub is_default: bool,
}

/// Timing info for a trace record.
#[derive(Debug, Deserialize, Clone, Default)]
#[allow(dead_code)]
pub struct TraceTimings {
    pub queued_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
}

/// Execution plan info for a trace record.
#[derive(Debug, Deserialize, Clone, Default)]
#[allow(dead_code)]
pub struct TracePlan {
    pub mode: String,
    pub effective_max_new_tokens: u64,
    pub selected_engine: String,
    pub fallback_allowed: bool,
    #[serde(default)]
    pub reason_codes: Vec<String>,
    pub priority: String,
}

/// A trace record fetched from `GET /traces`.
#[derive(Debug, Deserialize, Clone)]
#[allow(dead_code)]
pub struct TraceEntry {
    pub trace_id: String,
    pub created_at: String,
    #[serde(default)]
    pub model_name: String,
    pub plan: TracePlan,
    pub timings: TraceTimings,
    pub outcome: String,
    pub cancel_outcome: String,
    pub tokens_generated: u64,
}

impl App {
    pub fn new(base_url: String, view_mode: ViewMode) -> Self {
        Self {
            base_url,
            should_quit: false,
            active_panel: Panel::Chat,
            view_mode,
            status: None,
            models: Vec::new(),
            status_error: None,
            input: String::new(),
            chats: HashMap::new(),
            streaming_models: HashSet::new(),
            selected_model: Some(AUTO_MODEL.to_string()),
            model_index: 0,
            chat_scroll: 0,
            chat_pinned_to_bottom: true,
            input_mode: InputMode::Chat,
            pull_input: String::new(),
            model_op_status: None,
            mem_history: VecDeque::with_capacity(HISTORY_CAP),
            swap_history: VecDeque::with_capacity(HISTORY_CAP),
            requests_history: VecDeque::with_capacity(HISTORY_CAP),
            tokens_history: VecDeque::with_capacity(HISTORY_CAP),
            tps_history: VecDeque::with_capacity(HISTORY_CAP),
            prev_requests_total: 0,
            prev_tokens_total: 0,
            metrics_snapshot: None,
            active_simulations: 0,
            recent_traces: Vec::new(),
            models_detail: Vec::new(),
            models_detail_cursor: 0,
        }
    }

    /// Push a sample into a ring buffer, evicting the oldest if at capacity.
    pub fn push_sample(buf: &mut VecDeque<u64>, value: u64) {
        if buf.len() >= HISTORY_CAP {
            buf.pop_front();
        }
        buf.push_back(value);
    }

    pub fn current_model(&self) -> &str {
        if let Some(ref m) = self.selected_model {
            return m;
        }
        if let Some(ref s) = self.status {
            return &s.default_model;
        }
        AUTO_MODEL
    }

    /// The chat key for the currently selected model.
    pub fn chat_key(&self) -> String {
        self.current_model().to_string()
    }

    /// Mutable reference to the current model's chat history.
    pub fn chat_history_mut(&mut self) -> &mut Vec<ChatBubble> {
        let key = self.chat_key();
        self.chats.entry(key).or_default()
    }

    /// Immutable reference to the current model's chat history.
    pub fn chat_history(&self) -> &[ChatBubble] {
        let key = self.current_model().to_string();
        self.chats.get(&key).map_or(&[], |v| v.as_slice())
    }

    /// Returns true if the currently-viewed model is actively generating.
    pub fn current_model_is_streaming(&self) -> bool {
        self.streaming_models.contains(self.current_model())
    }

    /// Returns true if any model is currently generating.
    pub fn any_streaming(&self) -> bool {
        !self.streaming_models.is_empty()
    }

    /// Returns true if some *other* model (not the currently viewed one) is generating.
    pub fn other_model_streaming(&self) -> bool {
        self.any_streaming() && !self.current_model_is_streaming()
    }

    /// Cycle through models. Includes "auto" as the first option.
    pub fn cycle_model(&mut self) {
        if self.models.is_empty() {
            return;
        }
        // model_index 0 = auto, 1..N = actual models
        let total = self.models.len() + 1;
        self.model_index = (self.model_index + 1) % total;
        if self.model_index == 0 {
            self.selected_model = Some(AUTO_MODEL.to_string());
        } else {
            self.selected_model = Some(self.models[self.model_index - 1].id.clone());
        }
    }
}
