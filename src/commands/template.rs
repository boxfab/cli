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
use crate::types::{BuildSseEvent, BuildTemplateRequest, Template, TemplateSource};

const MIN_TEMPLATE_VCPU: u32 = 1;
const MAX_TEMPLATE_VCPU: u32 = 64;
const MIN_TEMPLATE_MEM_MIB: u32 = 128;
const MAX_TEMPLATE_MEM_MIB: u32 = 131_072;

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
                format_template_compute(t),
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
            "COMPUTE",
            "SNAPSHOT",
            "SIZE",
            "CREATED",
        ],
        &rows,
    );
    Ok(())
}

pub(crate) fn format_template_compute(template: &Template) -> String {
    let default_part = match (template.default_vcpu, template.default_mem_mib) {
        (Some(vcpu), Some(mem)) => Some(format!("{vcpu} vCPU / {mem} MiB")),
        (Some(vcpu), None) => Some(format!("{vcpu} vCPU")),
        (None, Some(mem)) => Some(format!("{mem} MiB")),
        (None, None) => None,
    };
    let max_part = match (template.max_vcpu, template.max_mem_mib) {
        (Some(max_vcpu), Some(max_mem)) => Some(format!("max {max_vcpu} vCPU / {max_mem} MiB")),
        (Some(max_vcpu), None) => Some(format!("max {max_vcpu} vCPU")),
        (None, Some(max_mem)) => Some(format!("max {max_mem} MiB")),
        (None, None) => None,
    };
    match (default_part, max_part) {
        (Some(def), Some(max)) => format!("{def} ({max})"),
        (Some(def), None) => def,
        (None, Some(max)) => max,
        (None, None) => "-".to_owned(),
    }
}

pub(crate) fn validate_template_compute(args: &TemplateBuildArgs) -> Result<(), BoxFabError> {
    if let Some(vcpu) = args.default_vcpu
        && !(MIN_TEMPLATE_VCPU..=MAX_TEMPLATE_VCPU).contains(&vcpu)
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--default-vcpu` ({vcpu}) must be in {MIN_TEMPLATE_VCPU}..={MAX_TEMPLATE_VCPU}"
        )));
    }
    if let Some(max_vcpu) = args.max_vcpu
        && !(MIN_TEMPLATE_VCPU..=MAX_TEMPLATE_VCPU).contains(&max_vcpu)
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--max-vcpu` ({max_vcpu}) must be in {MIN_TEMPLATE_VCPU}..={MAX_TEMPLATE_VCPU}"
        )));
    }
    if let (Some(default_vcpu), Some(max_vcpu)) = (args.default_vcpu, args.max_vcpu)
        && default_vcpu > max_vcpu
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--default-vcpu` ({default_vcpu}) must be <= `--max-vcpu` ({max_vcpu})"
        )));
    }

    if let Some(mem) = args.default_mem_mib {
        if !(MIN_TEMPLATE_MEM_MIB..=MAX_TEMPLATE_MEM_MIB).contains(&mem) {
            return Err(BoxFabError::InvalidArgument(format!(
                "`--default-mem-mib` ({mem}) must be in {MIN_TEMPLATE_MEM_MIB}..={MAX_TEMPLATE_MEM_MIB}"
            )));
        }
        if !mem.is_multiple_of(2) {
            return Err(BoxFabError::InvalidArgument(format!(
                "`--default-mem-mib` ({mem}) must be a multiple of 2 MiB"
            )));
        }
    }
    if let Some(max_mem) = args.max_mem_mib {
        if !(MIN_TEMPLATE_MEM_MIB..=MAX_TEMPLATE_MEM_MIB).contains(&max_mem) {
            return Err(BoxFabError::InvalidArgument(format!(
                "`--max-mem-mib` ({max_mem}) must be in {MIN_TEMPLATE_MEM_MIB}..={MAX_TEMPLATE_MEM_MIB}"
            )));
        }
        if !max_mem.is_multiple_of(2) {
            return Err(BoxFabError::InvalidArgument(format!(
                "`--max-mem-mib` ({max_mem}) must be a multiple of 2 MiB"
            )));
        }
    }
    if let (Some(default_mem), Some(max_mem)) = (args.default_mem_mib, args.max_mem_mib)
        && default_mem > max_mem
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--default-mem-mib` ({default_mem}) must be <= `--max-mem-mib` ({max_mem})"
        )));
    }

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

    validate_template_compute(args)?;

    let req = BuildTemplateRequest {
        name: slug.to_owned(),
        source,
        ready_command: args.ready_cmd.clone(),
        wait_for_warm_snapshot: args.wait_for_warm_snapshot,
        visibility: args.visibility.map(|v| v.as_str().to_owned()),
        default_vcpu: args.default_vcpu,
        default_mem_mib: args.default_mem_mib,
        max_vcpu: args.max_vcpu,
        max_mem_mib: args.max_mem_mib,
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

#[cfg(test)]
mod tests {
    use crate::cli::{EgressPresetArg, TemplateBuildArgs};
    use crate::types::Template;

    use super::{format_template_compute, validate_template_compute};

    fn sample_template(
        default_vcpu: Option<u32>,
        default_mem_mib: Option<u32>,
        max_vcpu: Option<u32>,
        max_mem_mib: Option<u32>,
    ) -> Template {
        Template {
            template_id: "tpl_test".to_owned(),
            name: "test".to_owned(),
            digest: "sha256:abc".to_owned(),
            erofs_layer_digests: Vec::new(),
            total_erofs_bytes: 0,
            has_warm_snapshot: true,
            created_at_unix: 1767000000,
            visibility: "platform".to_owned(),
            slug: Some("test".to_owned()),
            version_digest: None,
            channel: None,
            total_size_bytes: None,
            cpu_profile: None,
            prewarm_status: None,
            default_vcpu,
            default_mem_mib,
            max_vcpu,
            max_mem_mib,
        }
    }

    fn base_build_args() -> TemplateBuildArgs {
        TemplateBuildArgs {
            slug: "ml-worker".to_owned(),
            file: None,
            image: Some("python:3.12-slim".to_owned()),
            default_vcpu: None,
            default_mem_mib: None,
            max_vcpu: None,
            max_mem_mib: None,
            egress: EgressPresetArg::Packages,
            ready_cmd: None,
            wait_for_warm_snapshot: false,
            visibility: None,
            no_follow: false,
        }
    }

    #[test]
    fn format_template_compute_handles_all_combinations() {
        assert_eq!(
            format_template_compute(&sample_template(Some(2), Some(1024), None, None)),
            "2 vCPU / 1024 MiB"
        );
        assert_eq!(
            format_template_compute(&sample_template(Some(2), Some(1024), Some(8), Some(32768))),
            "2 vCPU / 1024 MiB (max 8 vCPU / 32768 MiB)"
        );
        assert_eq!(
            format_template_compute(&sample_template(None, None, None, None)),
            "-"
        );
    }

    #[test]
    fn validate_template_compute_accepts_valid_and_omitted_bounds() {
        let mut args = base_build_args();
        assert!(validate_template_compute(&args).is_ok());

        args.default_vcpu = Some(4);
        args.default_mem_mib = Some(2048);
        args.max_vcpu = Some(16);
        args.max_mem_mib = Some(32768);
        assert!(validate_template_compute(&args).is_ok());
    }

    #[test]
    fn validate_template_compute_rejects_invalid_bounds() {
        let mut bad_vcpu = base_build_args();
        bad_vcpu.default_vcpu = Some(0);
        assert!(validate_template_compute(&bad_vcpu).is_err());

        let mut inverted_vcpu = base_build_args();
        inverted_vcpu.default_vcpu = Some(16);
        inverted_vcpu.max_vcpu = Some(8);
        assert!(validate_template_compute(&inverted_vcpu).is_err());

        let mut odd_mem = base_build_args();
        odd_mem.default_mem_mib = Some(1025);
        assert!(validate_template_compute(&odd_mem).is_err());

        let mut inverted_mem = base_build_args();
        inverted_mem.default_mem_mib = Some(4096);
        inverted_mem.max_mem_mib = Some(2048);
        assert!(validate_template_compute(&inverted_mem).is_err());
    }
}
