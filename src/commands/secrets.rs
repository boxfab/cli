use std::io::Read;

use crate::cli::{Cli, SecretsCommand, SecretsDeleteArgs, SecretsSetArgs, SecretsSubcommand};
use crate::client::BoxFabClient;
use crate::config::RedactedSecret;
use crate::error::BoxFabError;
use crate::output::{print_json, print_kv, print_table};
use crate::terminal::read_masked_secret;

pub async fn run(
    cli: &Cli,
    client: &BoxFabClient,
    cmd: &SecretsCommand,
) -> Result<(), BoxFabError> {
    match &cmd.command {
        SecretsSubcommand::List => run_list(cli, client).await,
        SecretsSubcommand::Set(args) => run_set(cli, client, args).await,
        SecretsSubcommand::Delete(args) => run_delete(cli, client, args).await,
    }
}

async fn run_list(cli: &Cli, client: &BoxFabClient) -> Result<(), BoxFabError> {
    let secrets = client.list_secrets().await?;
    if cli.json {
        print_json(&serde_json::json!({ "secrets": secrets }))?;
        return Ok(());
    }
    if secrets.is_empty() {
        println!("No workspace secrets configured.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = secrets
        .iter()
        .map(|s| {
            vec![
                s.name.clone(),
                s.allowed_hosts.join(", "),
                s.header_name.clone().unwrap_or_else(|| "-".to_owned()),
                format!("v{}", s.version),
                s.updated_at.clone().unwrap_or_else(|| "-".to_owned()),
            ]
        })
        .collect();
    print_table(
        &["NAME", "ALLOWED HOSTS", "HEADER", "VERSION", "UPDATED"],
        &rows,
    );
    Ok(())
}

async fn run_set(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SecretsSetArgs,
) -> Result<(), BoxFabError> {
    let name = args.name.trim();
    if name.is_empty() {
        return Err(BoxFabError::InvalidArgument(
            "secret name must not be empty".to_owned(),
        ));
    }

    let allowed_hosts: Vec<String> = args
        .allowed_hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if allowed_hosts.is_empty() {
        return Err(BoxFabError::InvalidArgument(
            "provide at least one `--allowed-host` entry".to_owned(),
        ));
    }

    let secret_value = if args.value_stdin {
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw)?;
        let cleaned = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(&raw);
        if cleaned.is_empty() {
            return Err(BoxFabError::InvalidArgument(
                "secret value on stdin must not be empty".to_owned(),
            ));
        }
        RedactedSecret::new(cleaned)
    } else {
        let prompt = format!("Enter secret value for {name} (input hidden): ");
        let secret = read_masked_secret(&prompt)?;
        if secret.is_empty() {
            return Err(BoxFabError::InvalidArgument(
                "secret value must not be empty".to_owned(),
            ));
        }
        secret
    };

    let (saved, rotated) = client
        .upsert_secret(name, &secret_value, allowed_hosts, args.header.clone())
        .await?;

    if cli.json {
        print_json(&serde_json::json!({
            "secret": saved,
            "rotated": rotated,
        }))?;
    } else {
        let verb = if rotated { "Rotated" } else { "Stored" };
        println!(
            "{verb} write-only secret {} (value never echoed).",
            saved.name
        );
        print_kv(&[
            ("Name", saved.name),
            ("Allowed Hosts", saved.allowed_hosts.join(", ")),
            (
                "Header",
                saved.header_name.unwrap_or_else(|| "-".to_owned()),
            ),
            ("Version", format!("v{}", saved.version)),
        ]);
    }
    Ok(())
}

async fn run_delete(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SecretsDeleteArgs,
) -> Result<(), BoxFabError> {
    client.delete_secret(&args.name).await?;
    if cli.json {
        print_json(&serde_json::json!({
            "name": args.name,
            "deleted": true,
        }))?;
    } else {
        println!(
            "Deleted secret {} and revoked it across leased racks.",
            args.name
        );
    }
    Ok(())
}
