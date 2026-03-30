use parking_lot::RwLock;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::info;

/// Lifecycle state of a model in the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelState {
    Cold,
    Warming,
    Hot,
    Cooling,
}

impl std::fmt::Display for ModelState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cold => f.write_str("cold"),
            Self::Warming => f.write_str("warming"),
            Self::Hot => f.write_str("hot"),
            Self::Cooling => f.write_str("cooling"),
        }
    }
}

/// Information about a model reported by an engine.
#[derive(Debug, Clone)]
pub struct LoadedModelInfo {
    pub name: String,
    pub size_bytes: Option<u64>,
    /// VRAM actually used by this model (Ollama: `size_vram` from `/api/ps`).
    pub size_vram: Option<u64>,
    pub expires_at: Option<String>,
}

/// A tracked model entry with lifecycle state and usage metadata.
#[derive(Debug, Clone, Serialize)]
pub struct ModelEntry {
    pub name: String,
    pub state: ModelState,
    pub size_bytes: Option<u64>,
    #[serde(skip)]
    pub last_used: Option<Instant>,
    #[serde(skip)]
    pub loaded_at: Option<Instant>,
    pub active_requests: u32,
}

impl ModelEntry {
    fn cold(name: &str) -> Self {
        Self {
            name: name.to_string(),
            state: ModelState::Cold,
            size_bytes: None,
            last_used: None,
            loaded_at: None,
            active_requests: 0,
        }
    }

    fn hot(info: &LoadedModelInfo) -> Self {
        Self {
            name: info.name.clone(),
            state: ModelState::Hot,
            size_bytes: info.size_bytes,
            last_used: Some(Instant::now()),
            loaded_at: Some(Instant::now()),
            active_requests: 0,
        }
    }
}

/// Residency configuration controlling model lifecycle behaviour.
#[derive(Debug, Clone)]
pub struct ResidencyConfig {
    pub max_resident_models: usize,
    pub max_resident_mb: u64,
    pub idle_timeout: Duration,
}

impl Default for ResidencyConfig {
    fn default() -> Self {
        Self {
            max_resident_models: 3,
            max_resident_mb: 8192,
            idle_timeout: Duration::from_secs(300),
        }
    }
}

/// Tracks model lifecycle state across all engines.
pub struct ModelStore {
    models: RwLock<HashMap<String, ModelEntry>>,
    config: ResidencyConfig,
}

impl ModelStore {
    pub fn new(config: ResidencyConfig) -> Self {
        Self {
            models: RwLock::new(HashMap::new()),
            config,
        }
    }

    /// Get the state of a specific model, or `Cold` if unknown.
    pub fn get_state(&self, model: &str) -> ModelState {
        self.models
            .read()
            .get(model)
            .map(|e| e.state)
            .unwrap_or(ModelState::Cold)
    }

    /// Get a clone of a model entry, if it exists.
    pub fn get_entry(&self, model: &str) -> Option<ModelEntry> {
        self.models.read().get(model).cloned()
    }

    /// Check whether the requested model is cold (not loaded).
    pub fn is_cold(&self, model: &str) -> bool {
        self.get_state(model) == ModelState::Cold
    }

    /// Record that a request is about to use this model.
    pub fn touch(&self, model: &str) {
        let mut models = self.models.write();
        if let Some(entry) = models.get_mut(model) {
            entry.last_used = Some(Instant::now());
            entry.active_requests = entry.active_requests.saturating_add(1);
        }
    }

    /// Record that a request to this model has finished.
    pub fn release(&self, model: &str) {
        let mut models = self.models.write();
        if let Some(entry) = models.get_mut(model) {
            entry.active_requests = entry.active_requests.saturating_sub(1);
        }
    }

    /// Mark a model as warming (load in progress).
    pub fn set_warming(&self, model: &str) {
        // "auto" is a virtual routing key, not a real model name.
        if model == "auto" {
            return;
        }
        let mut models = self.models.write();
        let entry = models
            .entry(model.to_string())
            .or_insert_with(|| ModelEntry::cold(model));
        entry.state = ModelState::Warming;
        info!(model, "model state -> warming");
    }

    /// Mark a model as hot (loaded and ready).
    pub fn set_hot(&self, model: &str, size_bytes: Option<u64>) {
        if model == "auto" {
            return;
        }
        let mut models = self.models.write();
        let entry = models
            .entry(model.to_string())
            .or_insert_with(|| ModelEntry::cold(model));
        entry.state = ModelState::Hot;
        entry.loaded_at = Some(Instant::now());
        entry.last_used = Some(Instant::now());
        if let Some(sz) = size_bytes {
            entry.size_bytes = Some(sz);
        }
        info!(model, "model state -> hot");
    }

    /// Mark a model as cooling (unload in progress).
    pub fn set_cooling(&self, model: &str) {
        let mut models = self.models.write();
        if let Some(entry) = models.get_mut(model) {
            entry.state = ModelState::Cooling;
            info!(model, "model state -> cooling");
        }
    }

    /// Mark a model as cold (unloaded).
    pub fn set_cold(&self, model: &str) {
        let mut models = self.models.write();
        if let Some(entry) = models.get_mut(model) {
            entry.state = ModelState::Cold;
            entry.loaded_at = None;
            entry.size_bytes = None;
            info!(model, "model state -> cold");
        }
    }

    /// Synchronize the store with what the engine reports as loaded.
    ///
    /// Models reported by the engine become Hot; models previously Hot
    /// but no longer reported become Cold (unless they have active requests).
    pub fn sync_from_engine(&self, loaded: &[LoadedModelInfo]) {
        let mut models = self.models.write();
        let loaded_names: Vec<&str> = loaded.iter().map(|m| m.name.as_str()).collect();

        for info in loaded {
            let entry = models
                .entry(info.name.clone())
                .or_insert_with(|| ModelEntry::hot(info));
            if entry.state != ModelState::Warming {
                entry.state = ModelState::Hot;
            }
            entry.size_bytes = info.size_bytes.or(entry.size_bytes);
            entry.last_used = Some(Instant::now());
        }

        let to_cold: Vec<String> = models
            .iter()
            .filter(|(name, entry)| {
                entry.state == ModelState::Hot
                    && !loaded_names.contains(&name.as_str())
                    && entry.active_requests == 0
            })
            .map(|(name, _)| name.clone())
            .collect();

        for name in to_cold {
            if let Some(entry) = models.get_mut(&name) {
                entry.state = ModelState::Cold;
                entry.loaded_at = None;
            }
        }
    }

    /// Count of models currently in Hot state.
    pub fn hot_count(&self) -> usize {
        self.models
            .read()
            .values()
            .filter(|e| e.state == ModelState::Hot)
            .count()
    }

    /// Total resident size of all hot models in MB.
    pub fn resident_size_mb(&self) -> u64 {
        self.models
            .read()
            .values()
            .filter(|e| e.state == ModelState::Hot)
            .filter_map(|e| e.size_bytes)
            .sum::<u64>()
            / (1024 * 1024)
    }

    /// Find the least-recently-used hot model with no active requests, if any.
    pub fn lru_eviction_candidate(&self) -> Option<String> {
        self.models
            .read()
            .values()
            .filter(|e| e.state == ModelState::Hot && e.active_requests == 0)
            .min_by_key(|e| e.last_used)
            .map(|e| e.name.clone())
    }

    /// Check whether we're at capacity and should evict before loading.
    pub fn at_model_capacity(&self) -> bool {
        self.hot_count() >= self.config.max_resident_models
    }

    /// Check whether adding a model of the given size would exceed the memory budget.
    pub fn would_exceed_budget(&self, size_mb: u64) -> bool {
        self.resident_size_mb() + size_mb > self.config.max_resident_mb
    }

    /// Find models that have been idle beyond the configured timeout.
    pub fn idle_candidates(&self) -> Vec<String> {
        let models = self.models.read();
        let now = Instant::now();
        models
            .values()
            .filter(|e| {
                e.state == ModelState::Hot
                    && e.active_requests == 0
                    && e.last_used
                        .map(|t| now.duration_since(t) > self.config.idle_timeout)
                        .unwrap_or(false)
            })
            .map(|e| e.name.clone())
            .collect()
    }

    /// Snapshot of all models for the `/status` endpoint.
    pub fn snapshot(&self) -> Vec<ModelStatusEntry> {
        self.models
            .read()
            .values()
            // "auto" is a virtual routing key that may be lurking in older stores;
            // filter it so it never appears in the UI or API responses.
            .filter(|e| e.name != "auto")
            .map(|e| ModelStatusEntry {
                name: e.name.clone(),
                state: e.state,
                size_bytes: e.size_bytes,
                active_requests: e.active_requests,
                idle_secs: e.last_used.map(|t| t.elapsed().as_secs()),
            })
            .collect()
    }

    pub fn residency_config(&self) -> &ResidencyConfig {
        &self.config
    }

    /// Pick the best available model for auto-routing.
    ///
    /// Scoring heuristic (higher is better):
    ///   - Hot models are strongly preferred over cold ones (cold start is expensive).
    ///   - Under high pressure, prefer smaller models.
    ///   - Models with fewer active requests are preferred (load-balance).
    ///   - Warming/cooling models are deprioritized.
    ///
    /// Returns `None` if the store is empty.
    pub fn select_best_model(
        &self,
        available_names: &[String],
        pressure_is_high: bool,
    ) -> Option<String> {
        let models = self.models.read();

        let mut candidates: Vec<(&str, i64)> = available_names
            .iter()
            .map(|name| {
                let mut score: i64 = 0;
                if let Some(entry) = models.get(name.as_str()) {
                    match entry.state {
                        ModelState::Hot => score += 100,
                        ModelState::Warming => score += 30,
                        ModelState::Cooling => score += 10,
                        ModelState::Cold => score += 0,
                    }
                    // Prefer models with fewer active requests
                    score -= entry.active_requests as i64 * 15;

                    if pressure_is_high && let Some(size) = entry.size_bytes {
                        let gb = size / (1024 * 1024 * 1024);
                        score -= gb as i64 * 10;
                    }
                }
                // Cold/unknown models keep score=0
                (name.as_str(), score)
            })
            .collect();

        candidates.sort_by(|a, b| b.1.cmp(&a.1));
        candidates.first().map(|(name, _)| name.to_string())
    }
}

/// Serializable model status for the `/status` API.
#[derive(Debug, Clone, Serialize)]
pub struct ModelStatusEntry {
    pub name: String,
    pub state: ModelState,
    /// Omitted when unknown so the TUI's `#[serde(default)]` on `u64` doesn't choke on `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub active_requests: u32,
    /// Omitted when unknown (cold models with no `last_used`) for the same reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_secs: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_store() -> ModelStore {
        ModelStore::new(ResidencyConfig::default())
    }

    #[test]
    fn unknown_model_is_cold() {
        let store = default_store();
        assert_eq!(store.get_state("nonexistent"), ModelState::Cold);
        assert!(store.is_cold("nonexistent"));
    }

    #[test]
    fn set_warming_then_hot() {
        let store = default_store();
        store.set_warming("llama3");
        assert_eq!(store.get_state("llama3"), ModelState::Warming);

        store.set_hot("llama3", Some(4_000_000_000));
        assert_eq!(store.get_state("llama3"), ModelState::Hot);
        assert_eq!(store.hot_count(), 1);
    }

    #[test]
    fn touch_and_release() {
        let store = default_store();
        store.set_hot("llama3", None);
        store.touch("llama3");
        store.touch("llama3");

        let entry = store.get_entry("llama3").unwrap();
        assert_eq!(entry.active_requests, 2);

        store.release("llama3");
        let entry = store.get_entry("llama3").unwrap();
        assert_eq!(entry.active_requests, 1);
    }

    #[test]
    fn sync_from_engine_marks_hot_and_cold() {
        let store = default_store();
        store.set_hot("old-model", None);

        store.sync_from_engine(&[LoadedModelInfo {
            name: "new-model".to_string(),
            size_bytes: Some(2_000_000_000),
            size_vram: None,
            expires_at: None,
        }]);

        assert_eq!(store.get_state("new-model"), ModelState::Hot);
        assert_eq!(store.get_state("old-model"), ModelState::Cold);
    }

    #[test]
    fn sync_preserves_models_with_active_requests() {
        let store = default_store();
        store.set_hot("active-model", None);
        store.touch("active-model");

        store.sync_from_engine(&[]);

        assert_eq!(
            store.get_state("active-model"),
            ModelState::Hot,
            "should not cold a model with active requests"
        );
    }

    #[test]
    fn lru_eviction_candidate() {
        let store = default_store();
        store.set_hot("a", None);
        std::thread::sleep(Duration::from_millis(10));
        store.set_hot("b", None);

        let candidate = store.lru_eviction_candidate();
        assert_eq!(candidate, Some("a".to_string()));
    }

    #[test]
    fn at_model_capacity() {
        let store = ModelStore::new(ResidencyConfig {
            max_resident_models: 2,
            ..ResidencyConfig::default()
        });
        store.set_hot("a", None);
        store.set_hot("b", None);
        assert!(store.at_model_capacity());
    }

    #[test]
    fn would_exceed_budget() {
        let store = ModelStore::new(ResidencyConfig {
            max_resident_mb: 100,
            ..ResidencyConfig::default()
        });
        store.set_hot("a", Some(80 * 1024 * 1024));
        assert!(store.would_exceed_budget(30));
    }

    #[test]
    fn idle_candidates_empty_when_fresh() {
        let store = default_store();
        store.set_hot("fresh", None);
        assert!(store.idle_candidates().is_empty());
    }

    #[test]
    fn idle_candidates_detected() {
        let store = ModelStore::new(ResidencyConfig {
            idle_timeout: Duration::from_millis(10),
            ..ResidencyConfig::default()
        });
        store.set_hot("idle", None);
        std::thread::sleep(Duration::from_millis(20));
        let candidates = store.idle_candidates();
        assert_eq!(candidates, vec!["idle"]);
    }

    #[test]
    fn snapshot_returns_all_models() {
        let store = default_store();
        store.set_hot("a", Some(1000));
        store.set_warming("b");
        let snap = store.snapshot();
        assert_eq!(snap.len(), 2);
    }

    #[test]
    fn resident_size_mb() {
        let store = default_store();
        store.set_hot("a", Some(2 * 1024 * 1024 * 1024));
        store.set_hot("b", Some(1024 * 1024 * 1024));
        assert_eq!(store.resident_size_mb(), 3072);
    }

    #[test]
    fn select_best_model_prefers_hot() {
        let store = default_store();
        store.set_hot("alpha", None);
        // "beta" is cold (not in store)
        let names = vec!["alpha".to_string(), "beta".to_string()];
        let best = store.select_best_model(&names, false);
        assert_eq!(best, Some("alpha".to_string()));
    }

    #[test]
    fn select_best_model_load_balances() {
        let store = default_store();
        store.set_hot("a", None);
        store.set_hot("b", None);
        store.touch("a");
        store.touch("a");
        store.touch("a");
        let names = vec!["a".to_string(), "b".to_string()];
        let best = store.select_best_model(&names, false);
        assert_eq!(
            best,
            Some("b".to_string()),
            "should prefer model with fewer active requests"
        );
    }

    #[test]
    fn select_best_model_prefers_small_under_pressure() {
        let store = default_store();
        store.set_hot("big", Some(8 * 1024 * 1024 * 1024));
        store.set_hot("small", Some(1 * 1024 * 1024 * 1024));
        let names = vec!["big".to_string(), "small".to_string()];
        let best = store.select_best_model(&names, true);
        assert_eq!(
            best,
            Some("small".to_string()),
            "should prefer smaller model under pressure"
        );
    }

    #[test]
    fn select_best_model_returns_none_on_empty() {
        let store = default_store();
        let best = store.select_best_model(&[], false);
        assert_eq!(best, None);
    }
}
