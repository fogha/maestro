use axum::{routing::get, Json, Router};
use clap::Parser;
use maestro_core::{Config, VERSION};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::info;

#[derive(Parser)]
#[command(name = "maestrod")]
#[command(about = "Maestro LLM control plane daemon")]
#[command(version)]

struct Cli {
    /// Path to the config file
    #[arg(short, long)]
    config: PathBuf,
}

struct AppState {
    config: Config,
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn version() -> Json<Value> {
    Json(json!({
        "version": VERSION,
        "name": "maestrod"
    }))
}

async fn status(state: axum::extract::State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "running",
        "engine": {
            "kind": state.config.engine.kind,
            "model": state.config.engine.model
        },
        "scheduler": {
            "max_active_streams": state.config.scheduler.max_active_streams,
            "max_queue": state.config.scheduler.max_queue
        }
    }))
}

#[tokio::main]
async fn main() {
    // Initialize tracing
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();

    // Load and validate config
    let config = match Config::from_file(&cli.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to load config: {}", e);
            std::process::exit(1);
        }
    };

    let errors = config.validate();
    if !errors.is_empty() {
        eprintln!("Config validation errors:");
        for err in &errors {
            eprintln!("  - {}", err);
        }
        std::process::exit(1);
    }

    let addr = format!("{}:{}", config.server.host, config.server.port);
    let state = Arc::new(AppState {
        config: config.clone(),
    });

    let app = Router::new()
        .route("/health", get(health))
        .route("/version", get(version))
        .route("/status", get(status))
        .with_state(state);

    info!("Starting maestrod on {}", addr);
    println!("Maestrod listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
