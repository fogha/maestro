//! Shared application state threaded through all Axum handlers via `State<Arc<AppState>>`.

use crate::sandbox::ResourceSandbox;
use maestro_core::Config;
use maestro_core::engine::Engine;
use maestro_core::engine::registry::EngineRegistry;
use maestro_core::metrics::Metrics;
use maestro_core::model_store::ModelStore;
use maestro_core::planner::Planner;
use maestro_core::priority::PriorityQueue;
use maestro_core::resource::ResourceSnapshot;
use maestro_core::trace::TraceStore;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Central state shared across the daemon.
///
/// Constructed once at startup in `main()` and wrapped in `Arc` for Axum.
pub struct AppState {
    pub config: Config,
    pub engine: Arc<dyn Engine>,
    /// The typed registry for multi-engine introspection (same object as `engine`).
    pub engine_registry: Arc<EngineRegistry>,
    /// Controls max concurrent streams; waiters queue behind this.
    pub semaphore: Arc<Semaphore>,
    pub priority_queue: Arc<PriorityQueue>,
    pub metrics: Arc<Metrics>,
    pub trace_store: Arc<TraceStore>,
    pub planner: Arc<Planner>,
    pub model_store: Arc<ModelStore>,
    /// Periodically updated by the background `ResourceMonitor`.
    pub resource_snapshot: Arc<RwLock<ResourceSnapshot>>,
    /// OS-level sandbox: lowers the inference engine's CPU scheduling
    /// priority while a request is in flight.
    pub sandbox: ResourceSandbox,
}
