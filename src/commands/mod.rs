pub mod auth;
pub mod mcp;
pub mod sandbox;
pub mod secrets;
pub mod snapshot;
pub mod template;
pub mod usage;

use crate::cli::{Cli, Commands};
use crate::client::BoxFabClient;
use crate::config::ResolvedConfig;
use crate::error::BoxFabError;

/// Top-level command dispatcher.
pub async fn dispatch(cli: &Cli) -> Result<(), BoxFabError> {
    match &cli.command {
        Commands::Auth(cmd) => auth::run(cli, cmd).await,
        Commands::Mcp(cmd) => mcp::run(cli, cmd).await,
        Commands::Sandbox(cmd) => {
            let client = build_authenticated_client(cli)?;
            sandbox::run(cli, &client, cmd).await
        }
        Commands::Snapshot(cmd) => {
            let client = build_authenticated_client(cli)?;
            snapshot::run(cli, &client, cmd).await
        }
        Commands::Template(cmd) => {
            let client = build_authenticated_client(cli)?;
            template::run(cli, &client, cmd).await
        }
        Commands::Secrets(cmd) => {
            let client = build_authenticated_client(cli)?;
            secrets::run(cli, &client, cmd).await
        }
        Commands::Usage(args) => {
            let client = build_authenticated_client(cli)?;
            usage::run(cli, &client, args).await
        }
    }
}

fn build_authenticated_client(cli: &Cli) -> Result<BoxFabClient, BoxFabError> {
    let config = ResolvedConfig::load(&cli.config_overrides())?;
    BoxFabClient::new(config)
}
