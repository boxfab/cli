use std::fs;
use std::io::Read;

use crate::cli::{
    Cli, TemplateBuildArgs, TemplateCommand, TemplateDeleteArgs, TemplateListArgs,
    TemplateSubcommand,
};
use crate::client::{BoxFabClient, is_terminal_build_status};
use crate::error::BoxFabError;
use crate::output::{
    format_bytes, format_duration_ms, format_unix_ts, print_json, print_kv, print_table,
};
use crate::types::{BuildSseEvent, BuildTemplateRequest, TemplateSource};

pub async fn run(
    cli: &Cli,
    client: &BoxFabClient,
    cmd: &TemplateCommand,
) -> Result<(), BoxFabError> {
    match &cmd.command {
        TemplateSubcommand::List(args) => run_list(cli, client, args).await,
        TemplateSubcommand::Build(args) => run_build(cli, client, args).await,
        TemplateSubcommand::Builds => run_builds(cli, client).await,
        TemplateSubcommand::Delete(args) => run_delete(cli, client, args).await,
    }
}

async fn run_list(
    cli: &Cli,
    client: &BoxFabClient,
    args: &TemplateListArgs,
) -> Result<(), BoxFabError> {
    let templates = client
        .list_templates(args.visibility.map(|v| v.as_str()))
        .await?;
    if cli.json {
        print_json(&serde_json::json!({ "templates": templates }))?;
        return Ok(());
    }
    if templates.is_empty() {
        println!("No templates found.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = templates
        .iter()
        .map(|t| {
            let size = t.total_size_bytes.unwrap_or(t.total_erofs_bytes);
            vec![
                t.slug.clone().unwrap_or_else(|| t.name.clone()),
                t.template_id.clone(),
                t.visibility.clone(),
                if t.has_warm_snapshot { "warm" } else { "cold" }.to_owned(),
                format_bytes(size),
                format_unix_ts(t.created_at_unix),
            ]
        })
        .collect();
    print_table(
        &[
            "NAME",
            "TEMPLATE ID",
            "VISIBILITY",
            "SNAPSHOT",
            "SIZE",
            "CREATED",
        ],
        &rows,
    );
    Ok(())
}

async fn run_build(
    cli: &Cli,
    client: &BoxFabClient,
    args: &TemplateBuildArgs,
) -> Result<(), BoxFabError> {
    let slug = args.slug.trim();
    if slug.is_empty() {
        return Err(BoxFabError::InvalidArgument(
            "`--slug` must not be empty".to_owned(),
        ));
    }

    let source = if let Some(file_path) = &args.file {
        let dockerfile = if file_path.as_os_str() == "-" {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        } else {
            fs::read_to_string(file_path)?
        };
        if dockerfile.trim().is_empty() {
            return Err(BoxFabError::InvalidArgument(
                "Dockerfile content must not be empty".to_owned(),
            ));
        }
        TemplateSource::Dockerfile { dockerfile }
    } else if let Some(image) = &args.image {
        let trimmed = image.trim();
        if trimmed.is_empty() {
            return Err(BoxFabError::InvalidArgument(
                "`--image` must not be empty".to_owned(),
            ));
        }
        TemplateSource::OciImage {
            oci_image_ref: trimmed.to_owned(),
        }
    } else {
        return Err(BoxFabError::InvalidArgument(
            "provide either `-f <Dockerfile>` or `--image <oci-image>`".to_owned(),
        ));
    };

    let req = BuildTemplateRequest {
        name: slug.to_owned(),
        source,
        ready_command: args.ready_cmd.clone(),
        wait_for_warm_snapshot: args.wait_for_warm_snapshot,
        visibility: args.visibility.map(|v| v.as_str().to_owned()),
        default_vcpu: Some(args.vcpu),
        default_mem_mib: Some(args.mem),
        egress_preset: Some(args.egress.as_str().to_owned()),
    };

    let started = client.start_template_build(&req).await?;

    if args.no_follow || is_terminal_build_status(&started.status) {
        if cli.json {
            print_json(&started)?;
        } else {
            print_kv(&[
                ("Build ID", started.build_id.clone()),
                ("Template", started.template_name.clone()),
                ("Status", started.status.clone()),
                (
                    "Template ID",
                    started
                        .template_id
                        .clone()
                        .unwrap_or_else(|| "-".to_owned()),
                ),
            ]);
        }
        if started.status.eq_ignore_ascii_case("failed") {
            return Err(BoxFabError::BuildFailed {
                build_id: started.build_id,
                message: started
                    .error
                    .unwrap_or_else(|| "template build failed".to_owned()),
            });
        }
        return Ok(());
    }

    if !cli.json {
        eprintln!(
            "Started template build {} for `{}` — streaming live build logs...",
            started.build_id, started.template_name
        );
    }

    let json_mode = cli.json;
    let final_build = client
        .follow_template_build(&started.build_id, |ev| {
            if json_mode {
                return;
            }
            match ev {
                BuildSseEvent::Log(line) => {
                    println!("[{}] {}", line.stage, line.line);
                }
                BuildSseEvent::Status(st) => {
                    eprintln!("==> Build status: {}", st.status);
                }
            }
        })
        .await?;

    if cli.json {
        print_json(&final_build)?;
    } else if !final_build.status.eq_ignore_ascii_case("failed") {
        println!();
        print_kv(&[
            ("Build ID", final_build.build_id.clone()),
            ("Template", final_build.template_name.clone()),
            (
                "Template ID",
                final_build
                    .template_id
                    .clone()
                    .unwrap_or_else(|| "-".to_owned()),
            ),
            ("Status", final_build.status.clone()),
            ("Duration", format_duration_ms(final_build.duration_ms)),
        ]);
    }

    if final_build.status.eq_ignore_ascii_case("failed") {
        return Err(BoxFabError::BuildFailed {
            build_id: final_build.build_id,
            message: final_build
                .error
                .unwrap_or_else(|| "template build failed".to_owned()),
        });
    }

    Ok(())
}

async fn run_builds(cli: &Cli, client: &BoxFabClient) -> Result<(), BoxFabError> {
    let builds = client.list_template_builds().await?;
    if cli.json {
        print_json(&serde_json::json!({ "builds": builds }))?;
        return Ok(());
    }
    if builds.is_empty() {
        println!("No template builds found.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = builds
        .iter()
        .map(|b| {
            vec![
                b.build_id.clone(),
                b.template_name.clone(),
                b.status.clone(),
                b.template_id.clone().unwrap_or_else(|| "-".to_owned()),
                format_duration_ms(b.duration_ms),
                format_unix_ts(b.started_at_unix),
            ]
        })
        .collect();
    print_table(
        &[
            "BUILD ID",
            "TEMPLATE",
            "STATUS",
            "TEMPLATE ID",
            "DURATION",
            "STARTED",
        ],
        &rows,
    );
    Ok(())
}

async fn run_delete(
    cli: &Cli,
    client: &BoxFabClient,
    args: &TemplateDeleteArgs,
) -> Result<(), BoxFabError> {
    client.delete_template(&args.template_id).await?;
    if cli.json {
        print_json(&serde_json::json!({
            "template_id": args.template_id,
            "deleted": true,
        }))?;
    } else {
        println!("Deleted template {}.", args.template_id);
    }
    Ok(())
}
