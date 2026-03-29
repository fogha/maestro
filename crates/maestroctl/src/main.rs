use clap::{Parser, Subcommand};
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Validate { config } => run_validate(config),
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
        Commands::Models => get_json(&client, &format!("{base}/v1/models")).await,
        Commands::Metrics => get_text(&client, &format!("{base}/metrics")).await,
        Commands::Trace { id } => get_json(&client, &format!("{base}/trace/{id}")).await,
        Commands::Validate { .. } => unreachable!(),
    }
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
