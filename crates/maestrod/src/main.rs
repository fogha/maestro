use anyhow::{Context, Result};
use clap::Parser;
use maestro_core::Config;
use maestro_core::engine::Engine;
use maestro_core::engine::llamacpp::LlamaCppEngine;
use maestro_core::engine::ollama::OllamaEngine;
use maestro_core::engine::registry::{EngineRegistry, HardwareTier};
use maestro_core::metrics::Metrics;
use maestro_core::model_store::{ModelStore, ResidencyConfig};
use maestro_core::planner::{Planner, PlannerThresholds};
use maestro_core::priority::PriorityQueue;
use maestro_core::resource::{ResourceMonitor, ResourceThresholds};
use maestro_core::trace::TraceStore;
use maestro_native::NativeEngine;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tracing::info;

use maestrod::sandbox::ResourceSandbox;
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

    let primary_engine: Arc<dyn Engine> = build_primary_engine(&config)?;

    let primary_hw = config
        .engine
        .hardware
        .as_deref()
        .map(HardwareTier::parse)
        .unwrap_or_default();

    let mut registry_builder = EngineRegistry::builder(&config.engine.kind);

    // Register primary engine, preserving native GPU/context metadata for the
    // models/detail endpoint.
    registry_builder = if config.engine.kind == "native" {
        registry_builder.register_native(
            &config.engine.kind,
            primary_engine,
            primary_hw,
            config.engine.n_gpu_layers.unwrap_or(99),
            config.engine.context_size.unwrap_or(4096),
        )
    } else {
        registry_builder.register_with_hardware(&config.engine.kind, primary_engine, primary_hw)
    };

    for extra in &config.engines {
        let engine = build_extra_engine(extra)?;
        let hw = extra
            .hardware
            .as_deref()
            .map(HardwareTier::parse)
            .unwrap_or_default();
        registry_builder = if extra.kind == "native" {
            registry_builder.register_native(
                &extra.name,
                engine,
                hw,
                extra.n_gpu_layers.unwrap_or(99),
                extra.context_size.unwrap_or(4096),
            )
        } else {
            registry_builder.register_with_hardware(&extra.name, engine, hw)
        };
    }

    for rule in &config.routing {
        registry_builder = registry_builder.route(&rule.model, &rule.engine);
    }

    let engine_registry = Arc::new(registry_builder.build());
    let engine: Arc<dyn Engine> = engine_registry.clone();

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

    let default_residency = ResidencyConfig::default();
    let residency_config = ResidencyConfig {
        max_resident_models: config
            .residency
            .as_ref()
            .and_then(|r| r.max_resident_models)
            .unwrap_or(default_residency.max_resident_models),
        max_resident_mb: config
            .residency
            .as_ref()
            .and_then(|r| r.max_resident_mb)
            .unwrap_or(default_residency.max_resident_mb),
        idle_timeout: config
            .residency
            .as_ref()
            .and_then(|r| r.idle_timeout_secs)
            .map(Duration::from_secs)
            .unwrap_or(default_residency.idle_timeout),
    };
    let model_store = Arc::new(ModelStore::new(residency_config));

    let sandbox = ResourceSandbox::new(
        &config.engine.base_url,
        config.sandbox.engine_nice,
        config.sandbox.engine_nice_idle,
    );

    let addr = format!("{}:{}", config.server.host, config.server.port);
    let state = Arc::new(AppState {
        config: config.clone(),
        engine,
        engine_registry,
        semaphore: Arc::new(Semaphore::new(config.scheduler.max_active_streams)),
        priority_queue: Arc::new(PriorityQueue::new(config.scheduler.max_queue)),
        metrics: metrics.clone(),
        trace_store,
        planner,
        model_store: model_store.clone(),
        resource_snapshot,
        sandbox,
    });

    {
        let engine = state.engine.clone();
        let store = model_store;
        let m = metrics;
        let reports_loaded = engine.capabilities().reports_loaded_models;
        tokio::spawn(async move {
            loop {
                if reports_loaded {
                    let loaded = engine.list_loaded_models().await;
                    store.sync_from_engine(&loaded);
                }
                m.models_resident.set(store.hot_count() as u64);
                maestro_core::eviction::EvictionManager::evict_idle(&store, &engine).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
    }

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

/// Build the primary engine from `[engine]` config.
fn build_primary_engine(config: &maestro_core::Config) -> Result<Arc<dyn Engine>> {
    let ec = &config.engine;
    build_engine_from_parts(
        &ec.kind,
        &ec.base_url,
        ec.timeout_ms,
        ec.model.as_str(),
        ec.n_gpu_layers.unwrap_or(99),
        ec.context_size.unwrap_or(4096),
    )
}

/// Build an extra engine from `[[engines]]` config.
fn build_extra_engine(ec: &maestro_core::ExtraEngineConfig) -> Result<Arc<dyn Engine>> {
    build_engine_from_parts(
        &ec.kind,
        &ec.base_url,
        ec.timeout_ms,
        ec.model.as_deref().unwrap_or(""),
        ec.n_gpu_layers.unwrap_or(99),
        ec.context_size.unwrap_or(4096),
    )
}

fn build_engine_from_parts(
    kind: &str,
    base_url: &str,
    timeout_ms: Option<u64>,
    model_or_path: &str,
    n_gpu_layers: u32,
    context_size: u32,
) -> Result<Arc<dyn Engine>> {
    let timeout = timeout_ms.unwrap_or(30_000);
    match kind {
        "ollama" => Ok(Arc::new(OllamaEngine::new(base_url.to_string(), timeout))),
        "llama_cpp" => Ok(Arc::new(LlamaCppEngine::new(base_url.to_string(), timeout))),
        "native" => {
            if model_or_path.is_empty() {
                anyhow::bail!(
                    "native engine requires `model = \"/path/to/model.gguf\"` in config"
                );
            }
            let engine = NativeEngine::load(model_or_path, n_gpu_layers, context_size, 2)
                .with_context(|| {
                    format!("failed to load native engine model from '{model_or_path}'")
                })?;
            Ok(Arc::new(engine))
        }
        "fake" => {
            // Keep fake engine for tests — it lives in maestro-core.
            Ok(Arc::new(maestro_core::engine::fake::FakeEngine::default()))
        }
        other => anyhow::bail!(
            "unsupported engine kind '{}' — supported: ollama, llama_cpp, native, fake",
            other
        ),
    }
}
