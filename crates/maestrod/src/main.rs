mod handlers;
mod state;

use axum::{
    routing::{get, post},
    Router,
};
use clap::Parser;
use maestro_core::Config;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Semaphore;
use tracing::info;

use crate::handlers::{chat, health};
use crate::state::AppState;

#[derive(Parser)]
#[command(name = "maestrod")]
#[command(about = "Maestro LLM control plane daemon")]
#[command(version)]
struct Cli {
    /// Path to the config file
    #[arg(short, long)]
    config: PathBuf,
}

#[tokio::main]
async fn main() {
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
        semaphore: Arc::new(Semaphore::new(config.scheduler.max_active_streams)),
    });

    let app = Router::new()
        .route("/health", get(health::health))
        .route("/version", get(health::version))
        .route("/status", get(health::status))
        .route("/v1/chat/completions", post(chat::chat_completions))
        .with_state(state);

    info!("Starting maestrod on {}", addr);
    println!("Maestrod listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
