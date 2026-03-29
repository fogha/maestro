use crate::engine::Engine;
use crate::model_store::ModelStore;
use std::sync::Arc;
use tracing::{info, warn};

/// Eviction manager that drives model unloading when the store is at capacity.
pub struct EvictionManager;

impl EvictionManager {
    /// Attempt to evict the LRU model to make room for a new one.
    ///
    /// Returns `true` if an eviction was performed, `false` if no candidate was available.
    pub async fn evict_lru(store: &ModelStore, engine: &Arc<dyn Engine>) -> bool {
        let candidate = match store.lru_eviction_candidate() {
            Some(c) => c,
            None => return false,
        };

        info!(model=%candidate, "evicting LRU model to free capacity");
        store.set_cooling(&candidate);

        match engine.unload_model(&candidate).await {
            Ok(()) => {
                store.set_cold(&candidate);
                info!(model=%candidate, "model evicted successfully");
                true
            }
            Err(e) => {
                warn!(model=%candidate, error=%e, "model eviction failed");
                store.set_cold(&candidate);
                false
            }
        }
    }

    /// Evict idle models that have exceeded the timeout.
    pub async fn evict_idle(store: &ModelStore, engine: &Arc<dyn Engine>) -> usize {
        let candidates = store.idle_candidates();
        let mut evicted = 0;
        for model in candidates {
            info!(model=%model, "evicting idle model");
            store.set_cooling(&model);
            match engine.unload_model(&model).await {
                Ok(()) => {
                    store.set_cold(&model);
                    evicted += 1;
                    info!(model=%model, "idle model evicted");
                }
                Err(e) => {
                    warn!(model=%model, error=%e, "idle model eviction failed");
                    store.set_cold(&model);
                }
            }
        }
        evicted
    }

    /// Ensure there is capacity for a new model, evicting if necessary.
    ///
    /// Returns `true` if there is space (or was made), `false` if eviction failed.
    pub async fn ensure_capacity(
        store: &ModelStore,
        engine: &Arc<dyn Engine>,
        needed_mb: Option<u64>,
    ) -> bool {
        if let Some(mb) = needed_mb
            && store.would_exceed_budget(mb)
            && !Self::evict_lru(store, engine).await
        {
            return false;
        }

        if store.at_model_capacity() {
            return Self::evict_lru(store, engine).await;
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{BoxStream, ChatRequest, EngineCapabilities, StreamEvent};
    use crate::model_store::ResidencyConfig;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    struct MockEngine {
        unload_result: Result<(), String>,
    }

    impl Engine for MockEngine {
        fn capabilities(&self) -> EngineCapabilities {
            EngineCapabilities {
                streaming: false,
                cooperative_cancel: false,
                model_mgmt: true,
                supports_beneficial_parallelism: false,
                supports_cross_model_concurrency: false,
                reports_loaded_models: false,
            }
        }

        fn chat_stream(
            &self,
            _req: ChatRequest,
            _cancel: CancellationToken,
        ) -> BoxStream<StreamEvent> {
            Box::pin(async_stream::stream! { yield StreamEvent::Done; })
        }

        fn unload_model(
            &self,
            _model: &str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>>
        {
            let result = self.unload_result.clone();
            Box::pin(async move { result })
        }
    }

    #[tokio::test]
    async fn evict_lru_removes_oldest_hot_model() {
        let store = ModelStore::new(ResidencyConfig {
            max_resident_models: 2,
            ..ResidencyConfig::default()
        });
        store.set_hot("a", Some(1_000_000_000));
        tokio::time::sleep(Duration::from_millis(5)).await;
        store.set_hot("b", Some(1_000_000_000));

        let engine: Arc<dyn Engine> = Arc::new(MockEngine {
            unload_result: Ok(()),
        });
        let evicted = EvictionManager::evict_lru(&store, &engine).await;
        assert!(evicted);
        assert!(store.is_cold("a"));
    }

    #[tokio::test]
    async fn evict_idle_removes_timed_out_models() {
        let store = ModelStore::new(ResidencyConfig {
            idle_timeout: Duration::from_millis(10),
            ..ResidencyConfig::default()
        });
        store.set_hot("idle", None);
        tokio::time::sleep(Duration::from_millis(20)).await;

        let engine: Arc<dyn Engine> = Arc::new(MockEngine {
            unload_result: Ok(()),
        });
        let count = EvictionManager::evict_idle(&store, &engine).await;
        assert_eq!(count, 1);
        assert!(store.is_cold("idle"));
    }

    #[tokio::test]
    async fn ensure_capacity_no_op_when_not_full() {
        let store = ModelStore::new(ResidencyConfig {
            max_resident_models: 5,
            ..ResidencyConfig::default()
        });
        store.set_hot("a", None);

        let engine: Arc<dyn Engine> = Arc::new(MockEngine {
            unload_result: Ok(()),
        });
        let ok = EvictionManager::ensure_capacity(&store, &engine, None).await;
        assert!(ok);
        assert_eq!(store.hot_count(), 1);
    }

    #[tokio::test]
    async fn ensure_capacity_evicts_when_full() {
        let store = ModelStore::new(ResidencyConfig {
            max_resident_models: 1,
            ..ResidencyConfig::default()
        });
        store.set_hot("a", None);

        let engine: Arc<dyn Engine> = Arc::new(MockEngine {
            unload_result: Ok(()),
        });
        let ok = EvictionManager::ensure_capacity(&store, &engine, None).await;
        assert!(ok);
        assert!(store.is_cold("a"));
    }
}
