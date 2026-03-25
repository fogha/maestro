//! Shared application state threaded through all Axum handlers via `State<Arc<AppState>>`.

use maestro_core::Config;
use maestro_core::engine::Engine;
use maestro_core::metrics::Metrics;
use maestro_core::planner::Planner;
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
    /// Controls max concurrent streams; waiters queue behind this.
    pub semaphore: Arc<Semaphore>,
    pub metrics: Arc<Metrics>,
    pub trace_store: Arc<TraceStore>,
    pub planner: Arc<Planner>,
    /// Periodically updated by the background `ResourceMonitor`.
    pub resource_snapshot: Arc<RwLock<ResourceSnapshot>>,
}
