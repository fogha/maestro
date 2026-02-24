use maestro_core::Config;
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub semaphore: Arc<Semaphore>,
}
