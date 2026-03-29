use super::{AvailableModel, BoxStream, ChatRequest, Engine, EngineCapabilities, StreamEvent};
use crate::model_store::LoadedModelInfo;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::info;

/// Named engine entry in the registry.
#[derive(Clone)]
pub struct EngineEntry {
    pub name: String,
    pub engine: Arc<dyn Engine>,
}

/// Registry that holds multiple named engine backends and routes requests
/// to the appropriate one based on model name.
///
/// Implements the `Engine` trait itself so it can be used as a drop-in
/// replacement for a single engine throughout the codebase.
pub struct EngineRegistry {
    engines: HashMap<String, Arc<dyn Engine>>,
    model_routes: HashMap<String, String>,
    default_engine: String,
}

impl EngineRegistry {
    pub fn builder(default_engine: &str) -> RegistryBuilder {
        RegistryBuilder {
            engines: HashMap::new(),
            model_routes: HashMap::new(),
            default_engine: default_engine.to_string(),
        }
    }

    /// Resolve which engine handles a given model name.
    pub fn resolve(&self, model: &str) -> &Arc<dyn Engine> {
        let engine_name = self.model_routes.get(model).unwrap_or(&self.default_engine);
        self.engines.get(engine_name).unwrap_or_else(|| {
            self.engines
                .get(&self.default_engine)
                .expect("default engine must exist")
        })
    }

    /// Get an engine by its registered name.
    pub fn get(&self, engine_name: &str) -> Option<&Arc<dyn Engine>> {
        self.engines.get(engine_name)
    }

    /// The name of the default engine.
    pub fn default_name(&self) -> &str {
        &self.default_engine
    }

    /// All registered engine names and their capabilities.
    pub fn all_capabilities(&self) -> Vec<(String, EngineCapabilities)> {
        self.engines
            .iter()
            .map(|(name, engine)| (name.clone(), engine.capabilities()))
            .collect()
    }

    /// All registered engine names.
    pub fn engine_names(&self) -> Vec<&str> {
        self.engines.keys().map(|s| s.as_str()).collect()
    }

    /// Number of registered engines.
    pub fn len(&self) -> usize {
        self.engines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.engines.is_empty()
    }

    /// All routing rules as (model, engine_name) pairs.
    pub fn routes(&self) -> Vec<(&str, &str)> {
        self.model_routes
            .iter()
            .map(|(m, e)| (m.as_str(), e.as_str()))
            .collect()
    }
}

impl Engine for EngineRegistry {
    fn capabilities(&self) -> EngineCapabilities {
        self.engines
            .get(&self.default_engine)
            .map(|e| e.capabilities())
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
            for engine in self.engines.values() {
                all.extend(engine.list_models().await);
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
            for engine in self.engines.values() {
                if engine.capabilities().reports_loaded_models {
                    let models = engine.list_loaded_models().await;
                    all.extend(models);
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
}

/// Builder for constructing an `EngineRegistry`.
pub struct RegistryBuilder {
    engines: HashMap<String, Arc<dyn Engine>>,
    model_routes: HashMap<String, String>,
    default_engine: String,
}

impl RegistryBuilder {
    pub fn register(mut self, name: &str, engine: Arc<dyn Engine>) -> Self {
        info!(engine = name, "registered engine backend");
        self.engines.insert(name.to_string(), engine);
        self
    }

    pub fn route(mut self, model: &str, engine_name: &str) -> Self {
        info!(model, engine = engine_name, "added model route");
        self.model_routes
            .insert(model.to_string(), engine_name.to_string());
        self
    }

    pub fn build(self) -> EngineRegistry {
        assert!(
            self.engines.contains_key(&self.default_engine),
            "default engine '{}' must be registered",
            self.default_engine
        );
        EngineRegistry {
            engines: self.engines,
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
