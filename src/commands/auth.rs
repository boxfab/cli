use std::io::{IsTerminal, Read};

use serde::Serialize;

use crate::cli::{AuthCommand, AuthLoginArgs, AuthSubcommand, Cli};
use crate::client::{BoxFabClient, select_discovered_rack};
use crate::config::{
    DEFAULT_CONSOLE_KEYS_URL, DEFAULT_CONTROL_URL, RedactedSecret, ResolvedConfig,
    StoredCredentials, credentials_file_path, normalize_http_url, remove_credentials_at,
    save_credentials_to,
};
use crate::error::BoxFabError;
use crate::output::{print_json, print_kv, print_table};
use crate::terminal::read_masked_secret;
use crate::types::RackDiscoveryEntry;

pub async fn run(cli: &Cli, cmd: &AuthCommand) -> Result<(), BoxFabError> {
    match &cmd.command {
        AuthSubcommand::Login(args) => run_login(cli, args).await,
        AuthSubcommand::Status => run_status(cli).await,
        AuthSubcommand::Logout => run_logout(cli),
    }
}

#[derive(Debug, Serialize)]
struct LoginOutput {
    authenticated: bool,
    credentials_path: String,
    api_key_preview: String,
    control_url: String,
    email: String,
    workspace_name: Option<String>,
    workspace_slug: Option<String>,
    tenant_id: String,
    default_rack_id: Option<String>,
    default_rack_url: Option<String>,
    racks: Vec<RackDiscoveryEntry>,
}

async fn run_login(cli: &Cli, args: &AuthLoginArgs) -> Result<(), BoxFabError> {
    let raw_control = cli
        .control_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("BOXFAB_CONTROL_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_CONTROL_URL.to_owned());
    let control_url = normalize_http_url(&raw_control, "control_url")?;

    let api_key = resolve_login_api_key(cli, args)?;
    if api_key.is_empty() {
        return Err(BoxFabError::InvalidArgument(
            "API key must not be empty".to_owned(),
        ));
    }

    let (me, racks) =
        BoxFabClient::verify_credentials(&control_url, &api_key, cli.tenant_id.as_deref()).await?;

    let selected_tenant = cli
        .tenant_id
        .as_deref()
        .and_then(|tid| me.tenants.iter().find(|t| t.id == tid))
        .or_else(|| me.tenants.iter().find(|t| t.id == racks.tenant_id))
        .or_else(|| me.tenants.first());

    let tenant_id = selected_tenant
        .map(|t| t.id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| racks.tenant_id.clone());

    let (default_rack_id, default_rack_url) = if let Some(explicit_rack) = cli
        .rack_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        (
            cli.rack_id.clone(),
            Some(normalize_http_url(explicit_rack, "rack_url")?),
        )
    } else {
        match select_discovered_rack(&racks, cli.rack_id.as_deref()) {
            Ok((rid, url)) => (rid, Some(url)),
            Err(_) if racks.racks.is_empty() => (None, None),
            Err(err) => return Err(err),
        }
    };

    let credentials_path = credentials_file_path(None)?;
    let creds = StoredCredentials {
        api_key: api_key.expose().to_owned(),
        control_url: control_url.clone(),
        default_rack_url: default_rack_url.clone(),
        default_rack_id: default_rack_id.clone(),
        tenant_id: (!tenant_id.is_empty()).then_some(tenant_id.clone()),
        workspace_name: selected_tenant.map(|t| t.name.clone()),
        workspace_slug: selected_tenant.map(|t| t.slug.clone()),
        email: (!me.email.trim().is_empty()).then_some(me.email.clone()),
    };
    save_credentials_to(&credentials_path, &creds)?;

    let out = LoginOutput {
        authenticated: true,
        credentials_path: credentials_path.display().to_string(),
        api_key_preview: api_key.masked(),
        control_url,
        email: me.email,
        workspace_name: creds.workspace_name.clone(),
        workspace_slug: creds.workspace_slug.clone(),
        tenant_id,
        default_rack_id,
        default_rack_url,
        racks: racks.racks,
    };

    if cli.json {
        print_json(&out)?;
    } else {
        println!("Authenticated with BoxFab.");
        print_kv(&[
            (
                "Workspace",
                format_workspace(&out.workspace_name, &out.workspace_slug),
            ),
            ("Tenant ID", out.tenant_id.clone()),
            ("Account", out.email.clone()),
            ("API Key", out.api_key_preview.clone()),
            (
                "Default Rack",
                format_rack_label(
                    out.default_rack_id.as_deref(),
                    out.default_rack_url.as_deref(),
                ),
            ),
            ("Saved To", out.credentials_path.clone()),
        ]);
    }
    Ok(())
}

fn resolve_login_api_key(cli: &Cli, args: &AuthLoginArgs) -> Result<RedactedSecret, BoxFabError> {
    if let Some(flag_key) = cli
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(RedactedSecret::new(flag_key));
    }

    if args.api_key_stdin {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        let key = buf.trim();
        if key.is_empty() {
            return Err(BoxFabError::InvalidArgument(
                "stdin was empty; pipe your `fab_live_...` API key when using --api-key-stdin"
                    .to_owned(),
            ));
        }
        return Ok(RedactedSecret::new(key));
    }

    if !std::io::stdin().is_terminal() {
        return Err(BoxFabError::InvalidArgument(
            "non-interactive shell detected; pass `--api-key <key>` or `--api-key-stdin`"
                .to_owned(),
        ));
    }

    eprintln!("Sign in to BoxFab Console to create or copy a `fab_live_...` API key:");
    eprintln!("  {DEFAULT_CONSOLE_KEYS_URL}");
    if !args.no_browser
        && let Err(err) = open::that(DEFAULT_CONSOLE_KEYS_URL)
    {
        tracing::debug!(error = %err, "browser handoff skipped");
    }
    eprintln!();
    let secret = read_masked_secret("Paste BoxFab API key: ")?;
    Ok(RedactedSecret::new(secret.expose().trim()))
}

#[derive(Debug, Serialize)]
struct AuthStatusOutput {
    authenticated: bool,
    auth_source: String,
    api_key_preview: String,
    control_url: String,
    credentials_path: String,
    workspace_name: Option<String>,
    workspace_slug: Option<String>,
    tenant_id: Option<String>,
    email: Option<String>,
    default_rack_id: Option<String>,
    default_rack_url: Option<String>,
    rack_url_override: bool,
    racks: Vec<RackDiscoveryEntry>,
}

async fn run_status(cli: &Cli) -> Result<(), BoxFabError> {
    let config = ResolvedConfig::load(&cli.config_overrides())?;
    let client = BoxFabClient::new(config.clone())?;

    let (me, discovery) = if config.rack_url_explicit {
        let me = client.get_me().await.ok();
        let racks = client
            .discover_racks(config.tenant_id.as_deref())
            .await
            .ok();
        (me, racks)
    } else {
        let me = client.get_me().await?;
        let tid = config
            .tenant_id
            .as_deref()
            .or_else(|| me.tenants.first().map(|t| t.id.as_str()));
        let racks = client.discover_racks(tid).await?;
        (Some(me), Some(racks))
    };

    let selected_tenant = me.as_ref().and_then(|m| {
        let target_tid = config
            .tenant_id
            .as_deref()
            .or_else(|| discovery.as_ref().map(|d| d.tenant_id.as_str()));
        target_tid
            .and_then(|tid| m.tenants.iter().find(|t| t.id == tid))
            .or_else(|| m.tenants.first())
    });

    let (discovered_rack_id, discovered_rack_url) = match &discovery {
        Some(d) => select_discovered_rack(d, config.rack_id.as_deref())
            .map(|(rid, url)| (rid, Some(url)))
            .unwrap_or_else(|_| (d.default_rack_id.clone(), d.default_rack_url.clone())),
        None => (None, None),
    };

    let effective_rack_url = if config.rack_url_explicit {
        config.rack_url.clone()
    } else {
        discovered_rack_url.or_else(|| config.rack_url.clone())
    };
    let effective_rack_id = config.rack_id.clone().or(discovered_rack_id);

    let out = AuthStatusOutput {
        authenticated: true,
        auth_source: config.auth_source.as_str().to_owned(),
        api_key_preview: config.api_key.masked(),
        control_url: config.control_url.clone(),
        credentials_path: config.credentials_path.display().to_string(),
        workspace_name: selected_tenant.map(|t| t.name.clone()).or_else(|| {
            config
                .stored
                .as_ref()
                .and_then(|c| c.workspace_name.clone())
        }),
        workspace_slug: selected_tenant.map(|t| t.slug.clone()).or_else(|| {
            config
                .stored
                .as_ref()
                .and_then(|c| c.workspace_slug.clone())
        }),
        tenant_id: selected_tenant
            .map(|t| t.id.clone())
            .or_else(|| discovery.as_ref().map(|d| d.tenant_id.clone()))
            .or_else(|| config.tenant_id.clone()),
        email: me
            .as_ref()
            .map(|m| m.email.clone())
            .or_else(|| config.stored.as_ref().and_then(|c| c.email.clone())),
        default_rack_id: effective_rack_id,
        default_rack_url: effective_rack_url,
        rack_url_override: config.rack_url_explicit,
        racks: discovery.map(|d| d.racks).unwrap_or_default(),
    };

    if cli.json {
        print_json(&out)?;
    } else {
        print_kv(&[
            ("Auth Source", out.auth_source.clone()),
            ("API Key", out.api_key_preview.clone()),
            (
                "Workspace",
                format_workspace(&out.workspace_name, &out.workspace_slug),
            ),
            (
                "Tenant ID",
                out.tenant_id.clone().unwrap_or_else(|| "-".to_owned()),
            ),
            (
                "Account",
                out.email.clone().unwrap_or_else(|| "-".to_owned()),
            ),
            ("Control Plane", out.control_url.clone()),
            (
                "Default Rack",
                format_rack_label(
                    out.default_rack_id.as_deref(),
                    out.default_rack_url.as_deref(),
                ),
            ),
        ]);
        if !out.racks.is_empty() {
            println!();
            let rows: Vec<Vec<String>> = out
                .racks
                .iter()
                .map(|r| {
                    vec![
                        r.rack_id.clone(),
                        r.rack_url.clone(),
                        if r.connected { "connected" } else { "offline" }.to_owned(),
                    ]
                })
                .collect();
            print_table(&["RACK ID", "ENDPOINT URL", "STATUS"], &rows);
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct LogoutOutput {
    logged_out: bool,
    removed_credentials: bool,
    credentials_path: String,
}

fn run_logout(cli: &Cli) -> Result<(), BoxFabError> {
    let path = credentials_file_path(None)?;
    let removed = remove_credentials_at(&path)?;
    let out = LogoutOutput {
        logged_out: true,
        removed_credentials: removed,
        credentials_path: path.display().to_string(),
    };

    if cli.json {
        print_json(&out)?;
    } else if removed {
        println!("Signed out and removed {}", out.credentials_path);
    } else {
        println!(
            "Already signed out (no credentials at {}).",
            out.credentials_path
        );
    }
    Ok(())
}

fn format_workspace(name: &Option<String>, slug: &Option<String>) -> String {
    match (name, slug) {
        (Some(n), Some(s)) if !s.is_empty() && n != s => format!("{n} ({s})"),
        (Some(n), _) => n.clone(),
        (None, Some(s)) => s.clone(),
        (None, None) => "-".to_owned(),
    }
}

fn format_rack_label(id: Option<&str>, url: Option<&str>) -> String {
    match (id, url) {
        (Some(rid), Some(u)) => format!("{rid} ({u})"),
        (None, Some(u)) => u.to_owned(),
        (Some(rid), None) => rid.to_owned(),
        (None, None) => "-".to_owned(),
    }
}
