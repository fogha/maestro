//! `maestro-core` — shared types, configuration, and domain logic for Maestro.
//!
//! This crate is engine-agnostic and HTTP-framework-agnostic; it is consumed
//! by `maestrod` (the daemon) and `maestroctl` (the CLI).

pub mod engine;
pub mod errors;
pub mod eviction;
pub mod metrics;
pub mod model_store;
pub mod planner;
pub mod priority;
pub mod resource;
pub mod trace;

use serde::Deserialize;
use std::path::Path;
use thiserror::Error;

/// Errors that can occur while loading or validating a config file.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("validation error: {0}")]
    Validation(String),
}

/// Top-level daemon configuration, loaded from a TOML file.
#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub server: ServerConfig,
    pub engine: EngineConfig,
    pub limits: LimitsConfig,
    pub scheduler: SchedulerConfig,
    /// Optional: override planner thresholds (safe mode, heavy-request cutoff).
    #[serde(default)]
    pub planner: Option<PlannerConfig>,
    /// Optional: override resource-monitor thresholds (yellow/red pressure).
    #[serde(default)]
    pub resource: Option<ResourceConfig>,
    /// Optional: model residency configuration.
    #[serde(default)]
    pub residency: Option<ResidencyTomlConfig>,
    /// Optional: resource sandbox — cap the inference engine's CPU priority.
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Optional: additional engine backends beyond the primary `[engine]`.
    #[serde(default)]
    pub engines: Vec<ExtraEngineConfig>,
    /// Optional: model-to-engine routing rules.
    #[serde(default)]
    pub routing: Vec<RoutingRule>,
    /// Optional: automatic GPU→CPU spillover thresholds.
    #[serde(default)]
    pub hardware_routing: HardwareRoutingConfig,
}

/// `[server]` — HTTP bind address.
#[derive(Debug, Deserialize, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u32,
}

/// `[engine]` — which LLM backend to use and how to reach it.
#[derive(Debug, Deserialize, Clone)]
pub struct EngineConfig {
    /// Backend identifier: `"ollama"`, `"llamacpp"`, `"native"`, or `"fake"`.
    pub kind: String,
    /// Base URL for HTTP-backed engines (ollama, llamacpp). Not used by `native`.
    pub base_url: String,
    /// Model name (ollama/llamacpp) **or** path to a GGUF file (`native` engine).
    pub model: String,
    /// Per-request timeout for HTTP-backed engines (default 30 000 ms).
    pub timeout_ms: Option<u64>,
    /// Hardware tier: `"gpu"`, `"cpu"`, or `"any"` (default).
    pub hardware: Option<String>,
    // ── Native engine options (kind = "native") ──────────────────────────
    /// Number of model layers to offload to GPU (Metal/CUDA).
    /// 0 = CPU only, 99 = all layers on GPU (default for native engine).
    pub n_gpu_layers: Option<u32>,
    /// KV-cache context window in tokens (default 4096).
    pub context_size: Option<u32>,
}

/// `[limits]` — request size and token-generation caps.
#[derive(Debug, Deserialize, Clone)]
pub struct LimitsConfig {
    pub max_prompt_chars: usize,
    pub default_max_new_tokens: usize,
    /// Absolute ceiling: even explicit user requests are clamped to this.
    pub max_new_tokens_hard: usize,
}

/// `[scheduler]` — concurrency and queue sizing.
#[derive(Debug, Deserialize, Clone)]
pub struct SchedulerConfig {
    pub max_active_streams: usize,
    /// 0 = no queuing: reject immediately when all stream slots are busy.
    pub max_queue: usize,
}

/// `[planner]` — optional overrides for the planner's decision thresholds.
#[derive(Debug, Deserialize, Clone)]
pub struct PlannerConfig {
    pub safe_mode_mem_available_mb: Option<usize>,
    pub safe_mode_token_clamp_factor: Option<f64>,
    pub heavy_request_prompt_chars: Option<usize>,
}

/// `[resource]` — optional overrides for the resource-monitor pressure bands.
#[derive(Debug, Deserialize, Clone)]
pub struct ResourceConfig {
    pub yellow_mem_available_mb: Option<u64>,
    pub red_mem_available_mb: Option<u64>,
    pub swap_rising_threshold_mb: Option<i64>,
}

/// `[residency]` — optional overrides for model residency behaviour.
#[derive(Debug, Deserialize, Clone)]
pub struct ResidencyTomlConfig {
    pub max_resident_models: Option<usize>,
    pub max_resident_mb: Option<u64>,
    pub idle_timeout_secs: Option<u64>,
}

/// `[[engines]]` — additional engine backends beyond the primary `[engine]`.
#[derive(Debug, Deserialize, Clone)]
pub struct ExtraEngineConfig {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub timeout_ms: Option<u64>,
    /// Hardware tier: `"gpu"`, `"cpu"`, or `"any"` (default).
    pub hardware: Option<String>,
    /// Path to GGUF file — only used when `kind = "native"`.
    pub model: Option<String>,
    /// GPU layer count for native engine (default 99).
    pub n_gpu_layers: Option<u32>,
    /// Context size for native engine in tokens (default 4096).
    pub context_size: Option<u32>,
}

/// `[hardware_routing]` — automatic GPU→CPU spillover under memory pressure.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct HardwareRoutingConfig {
    /// When GPU memory available falls below this (MB), route new requests to
    /// the first registered `cpu`-tier engine instead of the GPU engine.
    /// Set to `0` (default) to disable hardware-aware routing entirely.
    #[serde(default)]
    pub gpu_spill_threshold_mb: u64,
}

/// `[[routing]]` — maps a model name to a specific engine.
#[derive(Debug, Deserialize, Clone)]
pub struct RoutingRule {
    pub model: String,
    pub engine: String,
}

/// `[sandbox]` — caps the inference engine's OS scheduling priority so the
/// rest of the system remains responsive during heavy model inference.
/// Engine-agnostic: the engine process is found by the port in `base_url`,
/// so this works identically with llama.cpp, Ollama, or any future backend.
#[derive(Debug, Deserialize, Clone)]
pub struct SandboxConfig {
    /// `nice` value applied to the engine process while at least one request
    /// is in flight.  Range 0 (no change) – 19 (near-idle).
    /// 10 is a good default: the engine yields CPU to interactive processes
    /// (terminal, maestrod's HTTP server) without stalling generation.
    #[serde(default = "SandboxConfig::default_engine_nice")]
    pub engine_nice: i32,

    /// Restore the engine's nice to this value when all requests complete.
    /// Leave at 0 to return Ollama to normal priority between requests.
    #[serde(default)]
    pub engine_nice_idle: i32,
}

impl SandboxConfig {
    fn default_engine_nice() -> i32 {
        10
    }
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            engine_nice: Self::default_engine_nice(),
            engine_nice_idle: 0,
        }
    }
}

impl Config {
    /// Load config from a TOML file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&content)?;
        Ok(config)
    }

    /// Validate the config and return a list of errors (empty if valid).
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();

        if self.server.host.is_empty() {
            errors.push("server.host cannot be empty".to_string());
        }
        if self.server.port == 0 || self.server.port > 65535 {
            errors.push("server.port must be between 1 and 65535".to_string());
        }

        let production_engines = ["ollama", "llama_cpp"];
        let test_engines = ["fake"];
        let planned_engines = ["vllm", "lazy"];
        let all_engines: Vec<&str> = production_engines
            .iter()
            .chain(test_engines.iter())
            .chain(planned_engines.iter())
            .copied()
            .collect();
        if !all_engines.contains(&self.engine.kind.as_str()) {
            errors.push(format!(
                "engine.kind '{}' is not valid. Must be one of: {:?}",
                self.engine.kind, all_engines
            ));
        }
        if planned_engines.contains(&self.engine.kind.as_str()) {
            errors.push(format!(
                "engine.kind '{}' is recognized but not yet implemented. Use 'ollama' or 'llama_cpp'",
                self.engine.kind,
            ));
        }
        if self.engine.base_url.is_empty() {
            errors.push("engine.base_url cannot be empty".to_string());
        }
        if self.engine.model.is_empty() {
            errors.push("engine.model cannot be empty".to_string());
        }

        if self.limits.max_prompt_chars == 0 {
            errors.push("limits.max_prompt_chars must be > 0".to_string());
        }
        if self.limits.default_max_new_tokens == 0 {
            errors.push("limits.default_max_new_tokens must be > 0".to_string());
        }
        if self.limits.max_new_tokens_hard == 0 {
            errors.push("limits.max_new_tokens_hard must be > 0".to_string());
        }
        if self.limits.default_max_new_tokens > self.limits.max_new_tokens_hard {
            errors.push(
                "limits.default_max_new_tokens cannot exceed limits.max_new_tokens_hard"
                    .to_string(),
            );
        }

        if self.scheduler.max_active_streams == 0 {
            errors.push("scheduler.max_active_streams must be > 0".to_string());
        }

        for (i, extra) in self.engines.iter().enumerate() {
            if extra.name.is_empty() {
                errors.push(format!("engines[{i}].name cannot be empty"));
            }
            if !all_engines.contains(&extra.kind.as_str()) {
                errors.push(format!(
                    "engines[{i}].kind '{}' is not valid. Must be one of: {:?}",
                    extra.kind, all_engines
                ));
            }
            if extra.base_url.is_empty() {
                errors.push(format!("engines[{i}].base_url cannot be empty"));
            }
        }

        let mut known_engines: Vec<String> = vec![self.engine.kind.clone()];
        for extra in &self.engines {
            known_engines.push(extra.name.clone());
        }
        for (i, rule) in self.routing.iter().enumerate() {
            if rule.model.is_empty() {
                errors.push(format!("routing[{i}].model cannot be empty"));
            }
            if !known_engines.contains(&rule.engine) {
                errors.push(format!(
                    "routing[{i}].engine '{}' is not a registered engine. Known: {:?}",
                    rule.engine, known_engines
                ));
            }
        }

        errors
    }
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_config() {
        let toml = r#"
[server]
host = "127.0.0.1"
port = 8080

[engine]
kind = "ollama"
base_url = "http://localhost:11434"
model = "llama3.2:3b"

[limits]
max_prompt_chars = 12000
default_max_new_tokens = 256
max_new_tokens_hard = 1024

[scheduler]
max_active_streams = 1
max_queue = 16
"#;
        let config: Config = toml::from_str(toml).unwrap();
        let errors = config.validate();
        assert!(errors.is_empty(), "Expected no errors, got: {:?}", errors);
    }

    #[test]
    fn test_invalid_port() {
        let toml = r#"
[server]
host = "127.0.0.1"
port = 0

[engine]
kind = "ollama"
base_url = "http://localhost:11434"
model = "llama3.2:3b"

[limits]
max_prompt_chars = 12000
default_max_new_tokens = 256
max_new_tokens_hard = 1024

[scheduler]
max_active_streams = 1
max_queue = 16
"#;
        let config: Config = toml::from_str(toml).unwrap();
        let errors = config.validate();
        assert!(errors.iter().any(|e| e.contains("port")));
    }
}
