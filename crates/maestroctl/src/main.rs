use clap::{Parser, Subcommand};
use maestro_core::Config;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "maestroctl")]
#[command(about = "CLI tool for Maestro LLM control plane")]
#[command(version)]
struct Cli {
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Validate { config } => {
            println!("Validating config: {}", config.display());

            // Try to load the config
            let cfg = match Config::from_file(&config) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("ERROR: {}", e);
                    return ExitCode::FAILURE;
                }
            };

            println!("Loaded server.port = {}", cfg.server.port);

            // Validate the config
            let errors = cfg.validate();

            if errors.is_empty() {
                println!("OK - config is valid");
                ExitCode::SUCCESS
            } else {
                eprintln!("Validation errors:");
                for err in &errors {
                    eprintln!("  - {}", err);
                }
                ExitCode::FAILURE
            }
        }
    }
}
