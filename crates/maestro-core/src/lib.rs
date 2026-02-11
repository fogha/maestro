use serde::Deserialize;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("validation error: {0}")]
    Validation(String),
}

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub server: ServerConfig,
    pub engine: EngineConfig,
    pub limits: LimitsConfig,
    pub scheduler: SchedulerConfig,
    #[serde(default)]
    pub planner: Option<PlannerConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u32,
}

#[derive(Debug, Deserialize, Clone)]
pub struct EngineConfig {
    pub kind: String,
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct LimitsConfig {
    pub max_prompt_chars: usize,
    pub default_max_new_tokens: usize,
    pub max_new_tokens_hard: usize,
}

#[derive(Debug, Deserialize, Clone)]
pub struct SchedulerConfig {
    pub max_active_streams: usize,
    pub max_queue: usize,
}

#[derive(Debug, Deserialize, Clone)]
pub struct PlannerConfig {
    pub safe_mode_swap_trend: Option<String>,
    pub safe_mode_mem_available_mb: Option<usize>,
}

impl Config {
    /// Load config from a TOML file
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let content = std::fs::read_to_string(path)?;
        let config: Config = toml::from_str(&content)?;
        Ok(config)
    }

    /// Validate the config and return a list of errors (empty if valid)
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();

        // Server validation
        if self.server.host.is_empty() {
            errors.push("server.host cannot be empty".to_string());
        }
        // port must be within 1..=65535
        if self.server.port == 0 || self.server.port > 65535 {
            errors.push("server.port must be between 1 and 65535".to_string());
        }

        // Engine validation
        let valid_engines = ["ollama", "llama_cpp", "vllm", "lazy"];
        if !valid_engines.contains(&self.engine.kind.as_str()) {
            errors.push(format!(
                "engine.kind '{}' is not valid. Must be one of: {:?}",
                self.engine.kind, valid_engines
            ));
        }
        if self.engine.base_url.is_empty() {
            errors.push("engine.base_url cannot be empty".to_string());
        }
        if self.engine.model.is_empty() {
            errors.push("engine.model cannot be empty".to_string());
        }

        // Limits validation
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

        // Scheduler validation
        if self.scheduler.max_active_streams == 0 {
            errors.push("scheduler.max_active_streams must be > 0".to_string());
        }
        if self.scheduler.max_queue == 0 {
            errors.push("scheduler.max_queue must be > 0".to_string());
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
