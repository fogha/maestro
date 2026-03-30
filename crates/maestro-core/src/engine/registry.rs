use super::{
    AvailableModel, BoxStream, ChatRequest, Engine, EngineCapabilities, PullProgress, StreamEvent,
};
use crate::model_store::LoadedModelInfo;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::info;

// ── Hardware tier ────────────────────────────────────────────────────────

/// Compute backend classification for an engine instance.
///
/// Maestro uses this to implement automatic GPU→CPU spillover: when GPU
/// memory pressure exceeds a configured threshold, requests are rerouted
/// to the first registered `Cpu`-tier engine so GPU work keeps running
/// without OOM-killing the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HardwareTier {
    /// No hardware preference — used for the primary engine when no `hardware`
    /// key is present in the config. Treated as GPU-capable for spillover logic.
    #[default]
    Any,
    /// GPU-accelerated engine (Metal, CUDA, ROCm, …).
    /// Subject to GPU-pressure spillover to a `Cpu` engine.
    Gpu,
    /// CPU-only engine. Receives requests when GPU memory is under pressure.
    /// Slower but always available and doesn't compete for VRAM.
    Cpu,
}

impl HardwareTier {
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "gpu" => Self::Gpu,
            "cpu" => Self::Cpu,
            _ => Self::Any,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
            Self::Any => "any",
        }
    }
}

// ── Registry entry ───────────────────────────────────────────────────────

/// Internal storage entry for a registered engine backend.
struct RegistryEntry {
    engine: Arc<dyn Engine>,
    hardware: HardwareTier,
    /// For native engines: layers offloaded to GPU.
    n_gpu_layers: Option<u32>,
    /// For native engines: KV-cache context size.
    context_size: Option<u32>,
}

/// Named engine entry exposed via public API (e.g. status / models/detail endpoint).
#[derive(Clone)]
pub struct EngineEntry {
    pub name: String,
    pub engine: Arc<dyn Engine>,
    pub hardware: HardwareTier,
    /// Some(n) for native engines.
    pub n_gpu_layers: Option<u32>,
    /// Some(n) for native engines.
    pub context_size: Option<u32>,
}

// ── Registry ─────────────────────────────────────────────────────────────

/// Registry that holds multiple named engine backends and routes requests
/// to the appropriate one based on model name.
///
/// Implements the `Engine` trait itself so it can be used as a drop-in
/// replacement for a single engine throughout the codebase.
pub struct EngineRegistry {
    entries: HashMap<String, RegistryEntry>,
    model_routes: HashMap<String, String>,
    default_engine: String,
}

impl EngineRegistry {
    pub fn builder(default_engine: &str) -> RegistryBuilder {
        RegistryBuilder {
            entries: HashMap::new(),
            model_routes: HashMap::new(),
            default_engine: default_engine.to_string(),
        }
    }

    // ── Resolution ───────────────────────────────────────────────────────

    /// Resolve which engine handles a given model name (model-route only, no
    /// hardware pressure considered).
    pub fn resolve(&self, model: &str) -> &Arc<dyn Engine> {
        let name = self.model_routes.get(model).unwrap_or(&self.default_engine);
        self.entries
            .get(name)
            .or_else(|| self.entries.get(&self.default_engine))
            .map(|e| &e.engine)
            .expect("default engine must exist")
    }

    /// Resolve the engine for a request using priority-aware hardware routing.
    ///
    /// ## Routing rules
    ///
    /// | Priority      | GPU available     | Result                            |
    /// |---------------|-------------------|-----------------------------------|
    /// | Critical/High | any               | always GPU — queues if busy       |
    /// | Normal        | free + memory OK  | GPU (fast path)                   |
    /// | Normal        | saturated OR low  | CPU engine (runs immediately)     |
    ///
    /// This ensures high-priority work always gets the fast path while
    /// Normal-priority overflow runs in parallel on CPU instead of queuing,
    /// giving the system higher total throughput under load.
    ///
    /// Returns `(engine, engine_name, did_spill)`.  `did_spill = true` means a
    /// `CpuSpillover` reason code should be added to the request's trace.
    pub fn resolve_for_hardware(
        &self,
        model: &str,
        priority: crate::priority::PriorityTier,
        gpu_available_mb: u64,
        spill_threshold_mb: u64,
        gpu_requests_inflight: u64,
        gpu_max_active: usize,
    ) -> (&Arc<dyn Engine>, &str, bool) {
        let name = self.model_routes.get(model).unwrap_or(&self.default_engine);
        let entry = self
            .entries
            .get(name)
            .or_else(|| self.entries.get(&self.default_engine))
            .expect("default engine must exist");

        // Critical and High priority always stay on GPU — they queue rather
        // than accept a slower CPU path.
        let is_high_priority = matches!(
            priority,
            crate::priority::PriorityTier::Critical | crate::priority::PriorityTier::High
        );
        if is_high_priority || entry.hardware == HardwareTier::Cpu {
            return (
                &entry.engine,
                self.model_routes
                    .get(model)
                    .map(|s| s.as_str())
                    .unwrap_or(&self.default_engine),
                false,
            );
        }

        // Normal priority: spill to CPU when GPU is saturated or under memory pressure.
        let gpu_saturated = gpu_max_active > 0 && gpu_requests_inflight >= gpu_max_active as u64;
        let memory_low = spill_threshold_mb > 0 && gpu_available_mb < spill_threshold_mb;
        let should_spill = gpu_saturated || memory_low;

        if should_spill
            && let Some((cpu_name, cpu_entry)) = self
                .entries
                .iter()
                .find(|(n, e)| e.hardware == HardwareTier::Cpu && n.as_str() != name)
        {
            let reason = if memory_low {
                "GPU memory pressure"
            } else {
                "GPU saturated"
            };
            info!(
                model,
                %priority,
                gpu_available_mb,
                gpu_requests_inflight,
                cpu_engine = cpu_name.as_str(),
                reason,
                "Normal-priority request routed to CPU engine"
            );
            return (&cpu_entry.engine, cpu_name.as_str(), true);
        }

        (
            &entry.engine,
            self.model_routes
                .get(model)
                .map(|s| s.as_str())
                .unwrap_or(&self.default_engine),
            false,
        )
    }

    // ── Accessors ────────────────────────────────────────────────────────

    /// Get an engine by its registered name.
    pub fn get(&self, engine_name: &str) -> Option<&Arc<dyn Engine>> {
        self.entries.get(engine_name).map(|e| &e.engine)
    }

    /// The name of the default engine.
    pub fn default_name(&self) -> &str {
        &self.default_engine
    }

    /// All registered engine names and their capabilities.
    pub fn all_capabilities(&self) -> Vec<(String, EngineCapabilities)> {
        self.entries
            .iter()
            .map(|(name, e)| (name.clone(), e.engine.capabilities()))
            .collect()
    }

    /// All registered engine names.
    pub fn engine_names(&self) -> Vec<&str> {
        self.entries.keys().map(|s| s.as_str()).collect()
    }

    /// Number of registered engines.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All routing rules as (model, engine_name) pairs.
    pub fn routes(&self) -> Vec<(&str, &str)> {
        self.model_routes
            .iter()
            .map(|(m, e)| (m.as_str(), e.as_str()))
            .collect()
    }

    /// All engine entries with hardware tier and native-engine metadata.
    pub fn all_entries(&self) -> Vec<EngineEntry> {
        self.entries
            .iter()
            .map(|(name, e)| EngineEntry {
                name: name.clone(),
                engine: e.engine.clone(),
                hardware: e.hardware,
                n_gpu_layers: e.n_gpu_layers,
                context_size: e.context_size,
            })
            .collect()
    }
}

impl Engine for EngineRegistry {
    fn capabilities(&self) -> EngineCapabilities {
        self.entries
            .get(&self.default_engine)
            .map(|e| e.engine.capabilities())
            .unwrap_or(EngineCapabilities {
                streaming: false,
                cooperative_cancel: false,
                model_mgmt: false,
                supports_beneficial_parallelism: false,
                supports_cross_model_concurrency: false,
                reports_loaded_models: false,
            })
    }

    fn chat_stream(&self, req: ChatRequest, cancel: CancellationToken) -> BoxStream<StreamEvent> {
        let engine = self.resolve(&req.model);
        engine.chat_stream(req, cancel)
    }

    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<AvailableModel>> + Send + '_>> {
        Box::pin(async {
            let mut all = Vec::new();
            for entry in self.entries.values() {
                all.extend(entry.engine.list_models().await);
            }
            all.sort_by(|a, b| a.id.cmp(&b.id));
            all.dedup_by(|a, b| a.id == b.id);
            all
        })
    }

    fn list_loaded_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Vec<LoadedModelInfo>> + Send + '_>> {
        Box::pin(async {
            let mut all = Vec::new();
            for entry in self.entries.values() {
                if entry.engine.capabilities().reports_loaded_models {
                    all.extend(entry.engine.list_loaded_models().await);
                }
            }
            all
        })
    }

    fn load_model(
        &self,
        model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let engine = self.resolve(model).clone();
        let model = model.to_string();
        Box::pin(async move { engine.load_model(&model).await })
    }

    fn unload_model(
        &self,
        model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let engine = self.resolve(model).clone();
        let model = model.to_string();
        Box::pin(async move { engine.unload_model(&model).await })
    }

    fn pull_model(
        &self,
        model: &str,
    ) -> Pin<
        Box<dyn std::future::Future<Output = Result<BoxStream<PullProgress>, String>> + Send + '_>,
    > {
        let engine = self.resolve(model).clone();
        let model = model.to_string();
        Box::pin(async move { engine.pull_model(&model).await })
    }

    fn delete_model(
        &self,
        model: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        let engine = self.resolve(model).clone();
        let model = model.to_string();
        Box::pin(async move { engine.delete_model(&model).await })
    }
}

// ── Builder ──────────────────────────────────────────────────────────────

/// Builder for constructing an `EngineRegistry`.
pub struct RegistryBuilder {
    entries: HashMap<String, RegistryEntry>,
    model_routes: HashMap<String, String>,
    default_engine: String,
}

impl RegistryBuilder {
    /// Register an engine with an optional hardware tier.
    pub fn register_with_hardware(
        mut self,
        name: &str,
        engine: Arc<dyn Engine>,
        hardware: HardwareTier,
    ) -> Self {
        info!(
            engine = name,
            hardware = hardware.as_str(),
            "registered engine backend"
        );
        self.entries.insert(
            name.to_string(),
            RegistryEntry {
                engine,
                hardware,
                n_gpu_layers: None,
                context_size: None,
            },
        );
        self
    }

    /// Register a native engine, storing its GPU/context metadata for introspection.
    pub fn register_native(
        mut self,
        name: &str,
        engine: Arc<dyn Engine>,
        hardware: HardwareTier,
        n_gpu_layers: u32,
        context_size: u32,
    ) -> Self {
        info!(
            engine = name,
            hardware = hardware.as_str(),
            n_gpu_layers,
            context_size,
            "registered native engine"
        );
        self.entries.insert(
            name.to_string(),
            RegistryEntry {
                engine,
                hardware,
                n_gpu_layers: Some(n_gpu_layers),
                context_size: Some(context_size),
            },
        );
        self
    }

    /// Register an engine with `HardwareTier::Any` (backward-compatible).
    pub fn register(self, name: &str, engine: Arc<dyn Engine>) -> Self {
        self.register_with_hardware(name, engine, HardwareTier::Any)
    }

    pub fn route(mut self, model: &str, engine_name: &str) -> Self {
        info!(model, engine = engine_name, "added model route");
        self.model_routes
            .insert(model.to_string(), engine_name.to_string());
        self
    }

    pub fn build(self) -> EngineRegistry {
        assert!(
            self.entries.contains_key(&self.default_engine),
            "default engine '{}' must be registered",
            self.default_engine
        );
        EngineRegistry {
            entries: self.entries,
            model_routes: self.model_routes,
            default_engine: self.default_engine,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fake::FakeEngine;

    fn fake_registry() -> EngineRegistry {
        EngineRegistry::builder("fake")
            .register("fake", Arc::new(FakeEngine::new()))
            .build()
    }

    #[test]
    fn resolve_unknown_model_falls_back_to_default() {
        let reg = fake_registry();
        let engine = reg.resolve("nonexistent-model");
        let caps = engine.capabilities();
        assert!(caps.streaming);
    }

    #[test]
    fn resolve_routed_model() {
        let reg = EngineRegistry::builder("fake")
            .register("fake", Arc::new(FakeEngine::new()))
            .register("also_fake", Arc::new(FakeEngine::new()))
            .route("special-model", "also_fake")
            .build();

        let names = reg.engine_names();
        assert!(names.contains(&"fake"));
        assert!(names.contains(&"also_fake"));

        let routes = reg.routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0], ("special-model", "also_fake"));
    }

    #[test]
    fn all_capabilities_returns_all_engines() {
        let reg = EngineRegistry::builder("a")
            .register("a", Arc::new(FakeEngine::new()))
            .register("b", Arc::new(FakeEngine::new()))
            .build();

        let caps = reg.all_capabilities();
        assert_eq!(caps.len(), 2);
    }

    #[test]
    fn len_and_is_empty() {
        let reg = fake_registry();
        assert_eq!(reg.len(), 1);
        assert!(!reg.is_empty());
    }

    #[test]
    fn default_name() {
        let reg = fake_registry();
        assert_eq!(reg.default_name(), "fake");
    }

    #[test]
    fn get_by_name() {
        let reg = fake_registry();
        assert!(reg.get("fake").is_some());
        assert!(reg.get("nonexistent").is_none());
    }

    #[test]
    #[should_panic(expected = "default engine 'missing' must be registered")]
    fn build_panics_without_default() {
        EngineRegistry::builder("missing").build();
    }

    #[tokio::test]
    async fn chat_stream_dispatches_to_resolved_engine() {
        use crate::engine::{ChatMessage, SamplingParams};
        use futures_util::StreamExt;

        let reg = fake_registry();
        let req = ChatRequest {
            model: "any-model".to_string(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: "hello".to_string(),
            }],
            max_new_tokens: Some(3),
            sampling: SamplingParams::default(),
        };
        let cancel = CancellationToken::new();
        let events: Vec<_> = reg.chat_stream(req, cancel).collect().await;
        let has_done = events.iter().any(|e| matches!(e, StreamEvent::Done));
        assert!(has_done, "stream should end with Done");
    }
}
