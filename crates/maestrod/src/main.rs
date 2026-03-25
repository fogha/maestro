use anyhow::{Context, Result};
use clap::Parser;
use maestro_core::Config;
use maestro_core::engine::Engine;
use maestro_core::engine::fake::FakeEngine;
use maestro_core::engine::ollama::OllamaEngine;
use maestro_core::metrics::Metrics;
use maestro_core::planner::{Planner, PlannerThresholds};
use maestro_core::resource::{ResourceMonitor, ResourceThresholds};
use maestro_core::trace::TraceStore;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tracing::info;

use maestrod::state::AppState;

#[derive(Parser)]
#[command(name = "maestrod")]
#[command(about = "Maestro LLM control plane daemon")]
#[command(version)]
struct Cli {
    #[arg(short, long)]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();

    let config = Config::from_file(&cli.config)
        .with_context(|| format!("Failed to load config from {:?}", cli.config))?;

    let errors = config.validate();
    if !errors.is_empty() {
        anyhow::bail!(
            "Config validation failed:\n{}",
            errors
                .iter()
                .map(|e| format!("  - {}", e))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    let engine: Arc<dyn Engine> = match config.engine.kind.as_str() {
        "ollama" => {
            let timeout_ms = config.engine.timeout_ms.unwrap_or(30_000);
            Arc::new(OllamaEngine::new(
                config.engine.base_url.clone(),
                timeout_ms,
            ))
        }
        _ => Arc::new(FakeEngine::new()),
    };

    let metrics = Arc::new(Metrics::new());
    let trace_store = Arc::new(TraceStore::new(1024));

    let default_planner = PlannerThresholds::default();
    let planner_thresholds = PlannerThresholds {
        safe_mode_mem_available_mb: config
            .planner
            .as_ref()
            .and_then(|p| p.safe_mode_mem_available_mb)
            .map(|v| v as u64)
            .unwrap_or(default_planner.safe_mode_mem_available_mb),
        safe_mode_token_clamp_factor: config
            .planner
            .as_ref()
            .and_then(|p| p.safe_mode_token_clamp_factor)
            .unwrap_or(default_planner.safe_mode_token_clamp_factor),
        heavy_request_prompt_chars: config
            .planner
            .as_ref()
            .and_then(|p| p.heavy_request_prompt_chars)
            .unwrap_or(default_planner.heavy_request_prompt_chars),
    };
    let planner = Arc::new(Planner::new(planner_thresholds));

    let default_res = ResourceThresholds::default();
    let resource_thresholds = ResourceThresholds {
        yellow_mem_available_mb: config
            .resource
            .as_ref()
            .and_then(|r| r.yellow_mem_available_mb)
            .unwrap_or(default_res.yellow_mem_available_mb),
        red_mem_available_mb: config
            .resource
            .as_ref()
            .and_then(|r| r.red_mem_available_mb)
            .unwrap_or(default_res.red_mem_available_mb),
        swap_rising_threshold_mb: config
            .resource
            .as_ref()
            .and_then(|r| r.swap_rising_threshold_mb)
            .unwrap_or(default_res.swap_rising_threshold_mb),
    };
    let resource_monitor = Arc::new(ResourceMonitor::new(resource_thresholds));
    let resource_snapshot = resource_monitor.snapshot_handle();

    resource_monitor.sample();
    resource_monitor.spawn_polling(Duration::from_secs(5));

    let addr = format!("{}:{}", config.server.host, config.server.port);
    let state = Arc::new(AppState {
        config: config.clone(),
        engine,
        semaphore: Arc::new(Semaphore::new(config.scheduler.max_active_streams)),
        metrics,
        trace_store,
        planner,
        resource_snapshot,
    });

    let app = maestrod::build_router(state);

    info!("Starting maestrod on {}", addr);
    println!("Maestrod listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("Failed to bind to {}", addr))?;

    axum::serve(listener, app)
        .await
        .context("Server failed to run")?;

    Ok(())
}
