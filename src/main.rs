#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use boxfab_cli::cli::Cli;
use boxfab_cli::commands::dispatch;
use boxfab_cli::init_tls_provider;

#[tokio::main]
async fn main() -> ExitCode {
    init_tls_provider();

    let cli = Cli::parse();
    init_tracing(cli.verbose);

    match dispatch(&cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !err.is_process_exit() {
                if cli.json {
                    let payload = serde_json::json!({
                        "error": err.to_string(),
                        "exit_code": err.exit_code(),
                    });
                    eprintln!("{payload}");
                } else {
                    eprintln!("Error: {err}");
                }
            }
            let code = u8::try_from(err.exit_code().clamp(1, 255)).unwrap_or(1);
            ExitCode::from(code)
        }
    }
}

fn init_tracing(verbose: bool) {
    let filter = if verbose {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("boxfab_cli=debug"))
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"))
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .without_time()
        .try_init();
}
