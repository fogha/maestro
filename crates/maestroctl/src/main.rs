mod tui;

use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use maestro_core::Config;
use std::path::PathBuf;
use std::process::ExitCode;

const DEFAULT_URL: &str = "http://127.0.0.1:8080";

#[derive(Parser)]
#[command(name = "maestroctl")]
#[command(about = "CLI tool for Maestro LLM control plane")]
#[command(version)]
struct Cli {
    /// Base URL of the running maestrod instance
    #[arg(long, env = "MAESTRO_URL", default_value = DEFAULT_URL, global = true)]
    url: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Validate a Maestro configuration file
    Validate {
        /// Path to the config file
        #[arg(short, long)]
        config: PathBuf,
    },
    /// Show daemon status (pressure, scheduler, engines, models)
    Status,
    /// List available models from all engines
    Models,
    /// Dump Prometheus metrics in text format
    Metrics,
    /// Fetch a trace record by ID
    Trace {
        /// Trace ID to look up
        id: String,
    },
    /// Show daemon health
    Health,
    /// Interactive terminal dashboard with chat
    Tui,
    /// Full-screen resource and metrics dashboard
    Dashboard,
    /// Pull/download a model from the engine's registry
    Pull {
        /// Model name to pull (e.g. "llama3.2:3b", "qwen2.5:1.5b")
        model: String,
    },
    /// Load a model into engine memory (warm it up)
    Load {
        /// Model name to load
        model: String,
    },
    /// Unload a model from engine memory
    Unload {
        /// Model name to unload
        model: String,
    },
    /// Delete a model from the engine
    Delete {
        /// Model name to delete
        model: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Validate { config } => run_validate(config),
        Commands::Tui => run_tui(cli.url),
        Commands::Dashboard => run_dashboard(cli.url),
        _ => run_remote(cli),
    }
}

fn run_validate(config: PathBuf) -> ExitCode {
    println!("Validating config: {}", config.display());

    let cfg = match Config::from_file(&config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("Loaded server.port = {}", cfg.server.port);

    let errors = cfg.validate();
    if errors.is_empty() {
        println!("OK — config is valid");
        ExitCode::SUCCESS
    } else {
        eprintln!("Validation errors:");
        for err in &errors {
            eprintln!("  - {err}");
        }
        ExitCode::FAILURE
    }
}

fn run_tui(url: String) -> ExitCode {
    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    match rt.block_on(tui::run(url)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("TUI error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_dashboard(url: String) -> ExitCode {
    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    match rt.block_on(tui::run_dashboard(url)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Dashboard error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_remote(cli: Cli) -> ExitCode {
    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    rt.block_on(async { dispatch_remote(&cli).await })
}

async fn dispatch_remote(cli: &Cli) -> ExitCode {
    let base = cli.url.trim_end_matches('/');
    let client = reqwest::Client::new();

    match &cli.command {
        Commands::Health => get_json(&client, &format!("{base}/health")).await,
        Commands::Status => get_json(&client, &format!("{base}/status")).await,
        Commands::Models => list_models(&client, base).await,
        Commands::Metrics => get_text(&client, &format!("{base}/metrics")).await,
        Commands::Trace { id } => get_json(&client, &format!("{base}/trace/{id}")).await,
        Commands::Pull { model } => pull_model(&client, base, model).await,
        Commands::Load { model } => post_model_action(&client, base, "load", model).await,
        Commands::Unload { model } => post_model_action(&client, base, "unload", model).await,
        Commands::Delete { model } => delete_model(&client, base, model).await,
        Commands::Validate { .. } | Commands::Tui | Commands::Dashboard => unreachable!(),
    }
}

async fn list_models(client: &reqwest::Client, base: &str) -> ExitCode {
    let url = format!("{base}/v1/models/detail");
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Connection failed: {e}");
            eprintln!("Is maestrod running at {base}?");
            return ExitCode::FAILURE;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        eprintln!("HTTP {status}: {body}");
        return ExitCode::FAILURE;
    }

    let body: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Failed to parse response: {e}");
            return ExitCode::FAILURE;
        }
    };

    let models = body
        .get("models")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();

    if models.is_empty() {
        println!("No models found. Is Ollama running?");
        return ExitCode::SUCCESS;
    }

    // Header
    println!(
        "\n{:<32} {:<10} {:<6} {:<9} {:<10} {:<10}",
        "MODEL", "ENGINE", "HW", "STATE", "SIZE", "VRAM"
    );
    println!("{}", "─".repeat(82));

    for m in &models {
        let id = m["id"].as_str().unwrap_or("?");
        let engine = m["engine"].as_str().unwrap_or("?");
        let hw = m["hardware"].as_str().unwrap_or("?");
        let state = m["state"].as_str().unwrap_or("?");
        let size = m["size_display"].as_str().unwrap_or("—");
        let vram = m["size_vram_display"].as_str().unwrap_or("—");
        let is_default = m["is_default"].as_bool().unwrap_or(false);

        let state_icon = match state {
            "Hot" | "hot" => "● hot    ",
            "Warming" | "warming" => "◑ warming",
            "Cooling" | "cooling" => "◑ cooling",
            _ => "○ cold   ",
        };

        let default_tag = if is_default { " (default)" } else { "" };

        println!(
            "{:<32} {:<10} {:<6} {:<9} {:<10} {:<10}{}",
            &id[..id.len().min(31)],
            engine,
            hw,
            state_icon,
            size,
            vram,
            default_tag
        );
    }
    println!();

    ExitCode::SUCCESS
}

async fn get_json(client: &reqwest::Client, url: &str) -> ExitCode {
    match client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(body) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&body).unwrap_or_else(|_| body.to_string())
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Failed to parse response: {e}");
                ExitCode::FAILURE
            }
        },
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            eprintln!("HTTP {status}: {body}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Connection failed: {e}");
            eprintln!("Is maestrod running at {url}?");
            ExitCode::FAILURE
        }
    }
}

async fn get_text(client: &reqwest::Client, url: &str) -> ExitCode {
    match client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body = resp.text().await.unwrap_or_default();
            println!("{body}");
            ExitCode::SUCCESS
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            eprintln!("HTTP {status}: {body}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Connection failed: {e}");
            eprintln!("Is maestrod running at {url}?");
            ExitCode::FAILURE
        }
    }
}

async fn pull_model(_client: &reqwest::Client, base: &str, model: &str) -> ExitCode {
    println!("Pulling {model}...");

    let long_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3600))
        .build()
        .expect("failed to build HTTP client");

    let resp = match long_client
        .post(format!("{base}/v1/models/pull"))
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Connection failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        eprintln!("HTTP {status}: {body}");
        return ExitCode::FAILURE;
    }

    let mut stream = resp.bytes_stream();
    let mut last_status = String::new();

    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                eprintln!("\nStream error: {e}");
                return ExitCode::FAILURE;
            }
        };

        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || !line.starts_with("data:") {
                continue;
            }
            let data = line.strip_prefix("data:").unwrap_or("").trim();
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data) {
                let status = parsed["status"].as_str().unwrap_or("");
                let total = parsed["total"].as_u64();
                let completed = parsed["completed"].as_u64();

                if let (Some(total), Some(completed)) = (total, completed) {
                    if total > 0 {
                        let pct = (completed as f64 / total as f64 * 100.0) as u64;
                        let mb_done = completed / (1024 * 1024);
                        let mb_total = total / (1024 * 1024);
                        eprint!("\r  {status}: {mb_done}MB / {mb_total}MB ({pct}%)    ");
                    }
                } else if status != last_status {
                    if !last_status.is_empty() {
                        eprintln!();
                    }
                    eprint!("  {status}");
                    last_status = status.to_string();
                }
            }
        }
    }

    eprintln!();
    println!("Done — {model} pulled successfully");
    ExitCode::SUCCESS
}

async fn post_model_action(
    client: &reqwest::Client,
    base: &str,
    action: &str,
    model: &str,
) -> ExitCode {
    let url = format!("{base}/v1/models/{action}");
    match client
        .post(&url)
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            println!(
                "{}",
                serde_json::to_string_pretty(&body).unwrap_or_else(|_| body.to_string())
            );
            ExitCode::SUCCESS
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            eprintln!("HTTP {status}: {body}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Connection failed: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn delete_model(client: &reqwest::Client, base: &str, model: &str) -> ExitCode {
    match client
        .delete(format!("{base}/v1/models"))
        .json(&serde_json::json!({"model": model}))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            println!("Deleted {model}");
            ExitCode::SUCCESS
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            eprintln!("HTTP {status}: {body}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Connection failed: {e}");
            ExitCode::FAILURE
        }
    }
}
