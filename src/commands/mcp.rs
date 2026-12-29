use serde::Serialize;

use crate::cli::{Cli, McpCommand, McpInstallArgs, McpStatusArgs, McpSubcommand};
use crate::client::BoxFabClient;
use crate::config::ResolvedConfig;
use crate::error::BoxFabError;
use crate::mcp_install::{McpMode, install_mcp_config};
use crate::output::{print_json, print_kv};
use crate::types::OAuthProtectedResourceMetadata;

pub async fn run(cli: &Cli, cmd: &McpCommand) -> Result<(), BoxFabError> {
    match &cmd.command {
        McpSubcommand::Install(args) => run_install(cli, args),
        McpSubcommand::Status(args) => run_status(cli, args).await,
    }
}

fn run_install(cli: &Cli, args: &McpInstallArgs) -> Result<(), BoxFabError> {
    let resolved_key = if matches!(args.mode, McpMode::ApiKey | McpMode::Stdio) {
        ResolvedConfig::load(&cli.config_overrides())
            .ok()
            .map(|cfg| cfg.api_key.expose().to_owned())
    } else {
        None
    };

    let res = install_mcp_config(
        args.client,
        args.mode,
        args.config_path.as_deref(),
        resolved_key.as_deref(),
        args.dry_run,
    )?;

    if cli.json {
        print_json(&res)?;
        return Ok(());
    }

    if res.dry_run {
        println!(
            "Dry run — would write BoxFab MCP ({}) to {}:",
            res.mode.as_str(),
            res.config_path
        );
        println!();
        print!("{}", res.rendered_config);
    } else {
        println!(
            "Configured BoxFab MCP for {} ({}) in {}.",
            res.client.as_str(),
            res.mode.as_str(),
            res.config_path
        );
        print_kv(&[
            ("Client", res.client.as_str().to_owned()),
            ("Mode", res.mode.as_str().to_owned()),
            ("Endpoint", res.endpoint.clone()),
            ("Config Path", res.config_path.clone()),
        ]);
    }

    for note in &res.notes {
        println!("Note: {note}");
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct McpStatusOutput {
    reachable: bool,
    mcp_url: String,
    discovery_url: String,
    latency_ms: u64,
    metadata: OAuthProtectedResourceMetadata,
}

async fn run_status(cli: &Cli, args: &McpStatusArgs) -> Result<(), BoxFabError> {
    let (metadata, latency_ms) = BoxFabClient::check_mcp_status(&args.mcp_url).await?;
    let base = args.mcp_url.trim_end_matches('/');
    let discovery_url = format!("{base}/.well-known/oauth-protected-resource");

    let out = McpStatusOutput {
        reachable: true,
        mcp_url: base.to_owned(),
        discovery_url,
        latency_ms,
        metadata,
    };

    if cli.json {
        print_json(&out)?;
    } else {
        println!("Hosted BoxFab MCP server is reachable.");
        print_kv(&[
            ("Resource", out.metadata.resource.clone()),
            ("Discovery URL", out.discovery_url.clone()),
            ("Latency", format!("{}ms", out.latency_ms)),
            (
                "Auth Servers",
                if out.metadata.authorization_servers.is_empty() {
                    "-".to_owned()
                } else {
                    out.metadata.authorization_servers.join(", ")
                },
            ),
            (
                "Bearer Methods",
                if out.metadata.bearer_methods_supported.is_empty() {
                    "-".to_owned()
                } else {
                    out.metadata.bearer_methods_supported.join(", ")
                },
            ),
        ]);
    }
    Ok(())
}
