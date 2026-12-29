use std::collections::BTreeMap;
use std::fs;
use std::io::{IsTerminal, Read, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Serialize;

use crate::cli::{
    Cli, SandboxCommand, SandboxCreateArgs, SandboxDestroyArgs, SandboxExecArgs, SandboxExposeArgs,
    SandboxFilesCommand, SandboxFilesLsArgs, SandboxFilesReadArgs, SandboxFilesRmArgs,
    SandboxFilesSubcommand, SandboxFilesWriteArgs, SandboxForkArgs, SandboxListArgs,
    SandboxLogsArgs, SandboxResumeArgs, SandboxScaleArgs, SandboxShellArgs, SandboxSubcommand,
};
use crate::client::BoxFabClient;
use crate::error::BoxFabError;
use crate::output::{format_bytes, format_unix_ts, format_vcpu, print_json, print_kv, print_table};
use crate::terminal::{ShellOptions, run_interactive_shell};
use crate::types::{
    CreateSandboxRequest, EgressConfig, ExecRequest, ForkSandboxRequest, PartialComputeSpec,
    ResumeSandboxRequest, Sandbox, ScaleSandboxRequest, SecretBinding, WriteFileRequest,
};

pub async fn run(
    cli: &Cli,
    client: &BoxFabClient,
    cmd: &SandboxCommand,
) -> Result<(), BoxFabError> {
    match &cmd.command {
        SandboxSubcommand::Create(args) => run_create(cli, client, args).await,
        SandboxSubcommand::List(args) => run_list(cli, client, args).await,
        SandboxSubcommand::Get(arg) => run_get(cli, client, &arg.id).await,
        SandboxSubcommand::Exec(args) => run_exec(cli, client, args).await,
        SandboxSubcommand::Shell(args) => run_shell(client, args).await,
        SandboxSubcommand::Scale(args) => run_scale(cli, client, args).await,
        SandboxSubcommand::Fork(args) => run_fork(cli, client, args).await,
        SandboxSubcommand::Pause(arg) => run_pause(cli, client, &arg.id).await,
        SandboxSubcommand::Resume(args) => run_resume(cli, client, args).await,
        SandboxSubcommand::Logs(args) => run_logs(cli, client, args).await,
        SandboxSubcommand::Expose(args) => run_expose(cli, client, args).await,
        SandboxSubcommand::Files(files_cmd) => run_files(cli, client, files_cmd).await,
        SandboxSubcommand::Destroy(args) => run_destroy(cli, client, args).await,
    }
}

async fn run_create(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxCreateArgs,
) -> Result<(), BoxFabError> {
    if args.shell && cli.json {
        return Err(BoxFabError::InvalidArgument(
            "`--shell` cannot be combined with `--json`".to_owned(),
        ));
    }

    let vcpu_milli = parse_vcpu_to_milli(args.vcpu)?;
    let min_max_vcpus = vcpu_milli.div_ceil(1000).max(1);
    let max_vcpus = args.max_vcpu.max(min_max_vcpus);
    if max_vcpus > 64 {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--max-vcpu` ({max_vcpus}) must be in 1..=64"
        )));
    }
    if args.mem == 0 || !args.mem.is_multiple_of(2) {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--mem` ({}) must be a non-zero multiple of 2 MiB",
            args.mem
        )));
    }
    let max_mem = args.max_mem.max(args.mem);
    if !max_mem.is_multiple_of(2) {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--max-mem` ({max_mem}) must be a multiple of 2 MiB"
        )));
    }

    let egress = if args.egress.is_some() || !args.allow_domains.is_empty() {
        Some(EgressConfig {
            preset: args
                .egress
                .map(|p| p.as_str().to_owned())
                .unwrap_or_default(),
            allow_domains: args.allow_domains.clone(),
        })
    } else {
        None
    };

    let env = parse_kv_pairs(&args.envs, "--env")?;
    let metadata = parse_kv_pairs(&args.metadata, "--meta")?;
    let secrets = args
        .secrets
        .iter()
        .map(|raw| parse_secret_binding(raw))
        .collect::<Result<Vec<_>, _>>()?;

    let req = CreateSandboxRequest {
        template: args.template.clone(),
        compute: Some(PartialComputeSpec {
            vcpu_milli: Some(vcpu_milli),
            max_vcpus: Some(max_vcpus),
            mem_mib: Some(args.mem),
            max_mem_mib: Some(max_mem),
            disk_mib: args.disk,
        }),
        ttl_seconds: Some(args.ttl),
        auto_pause: args.auto_pause,
        egress,
        env,
        secrets,
        placement: args.placement.map(|p| p.as_str().to_owned()),
        metadata,
    };

    let sandbox = client.create_sandbox(&req).await?;

    if args.shell {
        eprintln!(
            "Created sandbox {} ({}) — attaching shell...",
            sandbox.sandbox_id, sandbox.template
        );
        let rack = client.resolve_rack().await?;
        let exit_code = run_interactive_shell(
            &rack.rack_url,
            client.api_key(),
            &sandbox.sandbox_id,
            ShellOptions::default(),
        )
        .await?;
        if exit_code != 0 {
            return Err(BoxFabError::ProcessExit(exit_code));
        }
        return Ok(());
    }

    if cli.json {
        print_json(&sandbox)?;
    } else {
        print_sandbox_detail(&sandbox);
    }
    Ok(())
}

async fn run_list(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxListArgs,
) -> Result<(), BoxFabError> {
    let sandboxes = client.list_sandboxes(args.state.as_deref()).await?;
    if cli.json {
        print_json(&serde_json::json!({ "sandboxes": sandboxes }))?;
        return Ok(());
    }
    if sandboxes.is_empty() {
        println!("No sandboxes found.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = sandboxes
        .iter()
        .map(|s| {
            let mem = if s.actual_plugged_mem_mib > 0 {
                s.actual_plugged_mem_mib
            } else {
                s.requested_compute.mem_mib
            };
            vec![
                s.sandbox_id.clone(),
                s.template.clone(),
                s.state.clone(),
                format!(
                    "{} vCPU / {} MiB",
                    format_vcpu(s.requested_compute.vcpu_milli),
                    mem
                ),
                s.placement.clone(),
                format_unix_ts(s.expires_at_unix),
                s.base_url.clone(),
            ]
        })
        .collect();
    print_table(
        &[
            "SANDBOX ID",
            "TEMPLATE",
            "STATE",
            "COMPUTE",
            "PLACEMENT",
            "EXPIRES",
            "BASE URL",
        ],
        &rows,
    );
    Ok(())
}

async fn run_get(cli: &Cli, client: &BoxFabClient, id: &str) -> Result<(), BoxFabError> {
    let sandbox = client.get_sandbox(id).await?;
    if cli.json {
        print_json(&sandbox)?;
    } else {
        print_sandbox_detail(&sandbox);
    }
    Ok(())
}

async fn run_exec(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxExecArgs,
) -> Result<(), BoxFabError> {
    let env = parse_kv_pairs(&args.envs, "--env")?;
    let req = ExecRequest {
        command: args.cmd.clone(),
        cwd: args.cwd.clone(),
        env,
        timeout_seconds: Some(args.timeout),
        user: args.user.clone(),
    };
    let resp = client.exec_sandbox(&args.id, &req).await?;

    if cli.json {
        print_json(&resp)?;
    } else {
        if !resp.stdout.is_empty() {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(resp.stdout.as_bytes())?;
            stdout.flush()?;
        }
        if !resp.stderr.is_empty() {
            let mut stderr = std::io::stderr().lock();
            stderr.write_all(resp.stderr.as_bytes())?;
            stderr.flush()?;
        }
        if resp.truncated {
            eprintln!("Warning: command output was truncated.");
        }
    }

    if resp.exit_code != 0 {
        return Err(BoxFabError::ProcessExit(resp.exit_code));
    }
    Ok(())
}

async fn run_shell(client: &BoxFabClient, args: &SandboxShellArgs) -> Result<(), BoxFabError> {
    let env = parse_kv_pairs(&args.envs, "--env")?;
    let rack = client.resolve_rack().await?;
    let exit_code = run_interactive_shell(
        &rack.rack_url,
        client.api_key(),
        &args.id,
        ShellOptions {
            cols: args.cols,
            rows: args.rows,
            cmd: args.cmd.clone(),
            cwd: args.cwd.clone(),
            env,
        },
    )
    .await?;

    if exit_code != 0 {
        return Err(BoxFabError::ProcessExit(exit_code));
    }
    Ok(())
}

async fn run_scale(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxScaleArgs,
) -> Result<(), BoxFabError> {
    if args.vcpu.is_none() && args.mem.is_none() {
        return Err(BoxFabError::InvalidArgument(
            "provide at least one of `--vcpu` or `--mem`".to_owned(),
        ));
    }
    let target_vcpu_milli = match args.vcpu {
        Some(v) => Some(parse_vcpu_to_milli(v)?),
        None => None,
    };
    if let Some(mem) = args.mem
        && (mem == 0 || !mem.is_multiple_of(2))
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--mem` ({mem}) must be a non-zero multiple of 2 MiB"
        )));
    }
    let req = ScaleSandboxRequest {
        target_vcpu_milli,
        target_mem_mib: args.mem,
        sync_guest_cpus: args.sync_guest_cpus,
    };
    let sandbox = client.scale_sandbox(&args.id, &req).await?;
    if cli.json {
        print_json(&sandbox)?;
    } else {
        println!(
            "Scaled sandbox {} live without restart.",
            sandbox.sandbox_id
        );
        print_sandbox_detail(&sandbox);
    }
    Ok(())
}

async fn run_fork(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxForkArgs,
) -> Result<(), BoxFabError> {
    if args.count == 0 || args.count > 32 {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--count` ({}) must be in 1..=32",
            args.count
        )));
    }
    let base_env = parse_kv_pairs(&args.envs, "--env")?;
    let branch_env_overrides = if args.name.is_some() || !base_env.is_empty() {
        (0..args.count)
            .map(|idx| {
                let mut m = base_env.clone();
                if let Some(ref label) = args.name {
                    let branch_label = if args.count == 1 {
                        label.clone()
                    } else {
                        format!("{label}-{}", idx + 1)
                    };
                    m.insert("BOXFAB_BRANCH_NAME".to_owned(), branch_label);
                }
                m
            })
            .collect()
    } else {
        Vec::new()
    };

    let req = ForkSandboxRequest {
        count: args.count,
        ttl_seconds: args.ttl,
        branch_env_overrides,
    };
    let resp = client.fork_sandbox(&args.id, &req).await?;

    if cli.json {
        print_json(&resp)?;
    } else {
        println!(
            "Forked {} branch(es) from {} (base checkpoint {}).",
            resp.branches.len(),
            args.id,
            resp.base_checkpoint.checkpoint_id
        );
        let rows: Vec<Vec<String>> = resp
            .branches
            .iter()
            .map(|b| {
                vec![
                    b.sandbox_id.clone(),
                    b.state.clone(),
                    b.host_id.clone(),
                    format_unix_ts(b.expires_at_unix),
                    b.base_url.clone(),
                ]
            })
            .collect();
        print_table(
            &["BRANCH ID", "STATE", "HOST", "EXPIRES", "BASE URL"],
            &rows,
        );
    }
    Ok(())
}

async fn run_pause(cli: &Cli, client: &BoxFabClient, id: &str) -> Result<(), BoxFabError> {
    let checkpoint = client.pause_sandbox(id).await?;
    if cli.json {
        print_json(&checkpoint)?;
    } else {
        println!("Paused sandbox {id}.");
        print_kv(&[
            ("Checkpoint ID", checkpoint.checkpoint_id),
            ("Sandbox ID", checkpoint.sandbox_id),
            ("Label", checkpoint.label),
            ("Memory", format_bytes(checkpoint.mem_bytes)),
            ("Disk", format_bytes(checkpoint.disk_bytes)),
            ("Created", format_unix_ts(checkpoint.created_at_unix)),
        ]);
    }
    Ok(())
}

async fn run_resume(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxResumeArgs,
) -> Result<(), BoxFabError> {
    let req = ResumeSandboxRequest {
        ttl_seconds: args.ttl,
        compute_override: None,
    };
    let sandbox = client.resume_sandbox(&args.id, &req).await?;
    if cli.json {
        print_json(&sandbox)?;
    } else {
        println!("Resumed sandbox {}.", sandbox.sandbox_id);
        print_sandbox_detail(&sandbox);
    }
    Ok(())
}

async fn run_logs(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxLogsArgs,
) -> Result<(), BoxFabError> {
    let logs = client.get_sandbox_logs(&args.id, args.tail).await?;
    if cli.json {
        print_json(&logs)?;
        return Ok(());
    }
    if logs.entries.is_empty() {
        println!("No logs recorded for sandbox {}.", logs.sandbox_id);
        return Ok(());
    }
    for entry in &logs.entries {
        println!(
            "{} [{}] [{}] {}",
            format_unix_ts(entry.timestamp_unix),
            entry.source,
            entry.level,
            entry.message
        );
    }
    Ok(())
}

async fn run_expose(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxExposeArgs,
) -> Result<(), BoxFabError> {
    if args.port == 0 {
        return Err(BoxFabError::InvalidArgument(
            "port must be in 1..=65535".to_owned(),
        ));
    }
    let resp = client.expose_port(&args.id, args.port).await?;
    if cli.json {
        print_json(&resp)?;
    } else {
        print_kv(&[
            ("Sandbox ID", resp.sandbox_id),
            ("Port", resp.port.to_string()),
            ("URL", resp.url),
        ]);
    }
    Ok(())
}

async fn run_files(
    cli: &Cli,
    client: &BoxFabClient,
    cmd: &SandboxFilesCommand,
) -> Result<(), BoxFabError> {
    match &cmd.command {
        SandboxFilesSubcommand::Ls(args) => run_files_ls(cli, client, args).await,
        SandboxFilesSubcommand::Read(args) => run_files_read(cli, client, args).await,
        SandboxFilesSubcommand::Write(args) => run_files_write(cli, client, args).await,
        SandboxFilesSubcommand::Rm(args) => run_files_rm(cli, client, args).await,
    }
}

async fn run_files_ls(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxFilesLsArgs,
) -> Result<(), BoxFabError> {
    let resp = client.list_files(&args.id, args.path.as_deref()).await?;
    if cli.json {
        print_json(&resp)?;
        return Ok(());
    }
    if resp.entries.is_empty() {
        println!("Directory {} is empty.", resp.path);
        return Ok(());
    }
    let rows: Vec<Vec<String>> = resp
        .entries
        .iter()
        .map(|e| {
            vec![
                if e.is_dir { "dir" } else { "file" }.to_owned(),
                format_bytes(e.size_bytes),
                format_unix_ts(e.mtime_unix),
                if e.is_dir {
                    format!("{}/", e.name)
                } else {
                    e.name.clone()
                },
            ]
        })
        .collect();
    print_table(&["TYPE", "SIZE", "MODIFIED", "NAME"], &rows);
    Ok(())
}

async fn run_files_read(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxFilesReadArgs,
) -> Result<(), BoxFabError> {
    let resp = client.read_file(&args.id, &args.path).await?;
    if cli.json {
        print_json(&resp)?;
        return Ok(());
    }

    let raw_bytes = if resp.encoding.eq_ignore_ascii_case("base64") {
        BASE64_STANDARD
            .decode(resp.content.trim().as_bytes())
            .map_err(|err| BoxFabError::Decode(format!("invalid base64 file content: {err}")))?
    } else {
        resp.content.into_bytes()
    };

    if let Some(out_path) = &args.out {
        fs::write(out_path, &raw_bytes)?;
        println!(
            "Wrote {} ({}) to {}",
            args.path,
            format_bytes(raw_bytes.len() as u64),
            out_path.display()
        );
    } else {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&raw_bytes)?;
        stdout.flush()?;
    }

    if resp.truncated {
        eprintln!("Warning: remote file content was truncated.");
    }
    Ok(())
}

async fn run_files_write(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxFilesWriteArgs,
) -> Result<(), BoxFabError> {
    let bytes = if let Some(src_path) = &args.from {
        fs::read(src_path)?
    } else if let Some(text) = &args.content {
        text.as_bytes().to_vec()
    } else if !std::io::stdin().is_terminal() {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf)?;
        buf
    } else {
        return Err(BoxFabError::InvalidArgument(
            "provide `--from <local-file>`, `--content <text>`, or pipe content via stdin"
                .to_owned(),
        ));
    };

    let mode = match &args.mode {
        Some(raw) => Some(parse_file_mode(raw)?),
        None => None,
    };

    let (content, encoding) = match String::from_utf8(bytes) {
        Ok(text) => (text, "utf8".to_owned()),
        Err(err) => (
            BASE64_STANDARD.encode(err.into_bytes()),
            "base64".to_owned(),
        ),
    };

    let req = WriteFileRequest {
        path: args.path.clone(),
        content,
        encoding,
        mode,
    };
    let resp = client.write_file(&args.id, &req).await?;

    if cli.json {
        print_json(&resp)?;
    } else {
        println!(
            "Wrote {} ({}) to sandbox {}.",
            resp.path,
            format_bytes(resp.bytes_written as u64),
            args.id
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct RemoveFileOutput {
    sandbox_id: String,
    path: String,
    removed: bool,
}

async fn run_files_rm(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxFilesRmArgs,
) -> Result<(), BoxFabError> {
    let mut command = vec!["rm".to_owned()];
    if args.recursive {
        command.push("-r".to_owned());
    }
    if args.force {
        command.push("-f".to_owned());
    }
    command.push("--".to_owned());
    command.push(args.path.clone());

    let exec_resp = client
        .exec_sandbox(
            &args.id,
            &ExecRequest {
                command,
                cwd: None,
                env: BTreeMap::new(),
                timeout_seconds: Some(30),
                user: None,
            },
        )
        .await?;

    if exec_resp.exit_code != 0 {
        let detail = if !exec_resp.stderr.trim().is_empty() {
            exec_resp.stderr.trim().to_owned()
        } else {
            format!("rm exited with status {}", exec_resp.exit_code)
        };
        return Err(BoxFabError::Api {
            status: 400,
            code: Some("file_remove_failed".to_owned()),
            message: detail,
        });
    }

    let out = RemoveFileOutput {
        sandbox_id: args.id.clone(),
        path: args.path.clone(),
        removed: true,
    };
    if cli.json {
        print_json(&out)?;
    } else {
        println!("Removed {} in sandbox {}.", args.path, args.id);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct DestroyEntry {
    sandbox_id: String,
    destroyed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn run_destroy(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SandboxDestroyArgs,
) -> Result<(), BoxFabError> {
    let mut results = Vec::with_capacity(args.ids.len());
    let mut first_err: Option<BoxFabError> = None;

    for id in &args.ids {
        match client.destroy_sandbox(id).await {
            Ok(()) => {
                results.push(DestroyEntry {
                    sandbox_id: id.clone(),
                    destroyed: true,
                    error: None,
                });
                if !cli.json {
                    println!("Destroyed sandbox {id}.");
                }
            }
            Err(err) => {
                let msg = err.to_string();
                results.push(DestroyEntry {
                    sandbox_id: id.clone(),
                    destroyed: false,
                    error: Some(msg.clone()),
                });
                if !cli.json {
                    eprintln!("Failed to destroy sandbox {id}: {msg}");
                }
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    if cli.json {
        print_json(&serde_json::json!({ "results": results }))?;
    }

    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

fn print_sandbox_detail(sb: &Sandbox) {
    let plugged = if sb.actual_plugged_mem_mib > 0 {
        format!("{} MiB", sb.actual_plugged_mem_mib)
    } else {
        format!("{} MiB", sb.requested_compute.mem_mib)
    };
    print_kv(&[
        ("Sandbox ID", sb.sandbox_id.clone()),
        ("Template", sb.template.clone()),
        ("State", sb.state.clone()),
        ("Host", sb.host_id.clone()),
        ("Placement", sb.placement.clone()),
        (
            "vCPU",
            format!(
                "{} / {} max",
                format_vcpu(sb.requested_compute.vcpu_milli),
                sb.requested_compute.max_vcpus
            ),
        ),
        (
            "Memory",
            format!(
                "{} MiB requested ({plugged} plugged) / {} MiB max",
                sb.requested_compute.mem_mib, sb.requested_compute.max_mem_mib
            ),
        ),
        ("Created", format_unix_ts(sb.created_at_unix)),
        ("Expires", format_unix_ts(sb.expires_at_unix)),
        ("Base URL", sb.base_url.clone()),
    ]);
}

/// Converts a fractional vCPU count (e.g. `2.0`, `0.5`) to `vcpu_milli` (`2000`, `500`).
pub fn parse_vcpu_to_milli(vcpu: f64) -> Result<u32, BoxFabError> {
    if !vcpu.is_finite() || vcpu < 0.1 || vcpu > 64.0 {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--vcpu` ({vcpu}) must be between 0.1 and 64.0"
        )));
    }
    let milli = (vcpu * 1000.0).round() as u32;
    if !(100..=64_000).contains(&milli) {
        return Err(BoxFabError::InvalidArgument(format!(
            "`--vcpu` ({vcpu}) resolves to {milli} milli-vCPU, outside 100..=64000"
        )));
    }
    Ok(milli)
}

/// Parses repeatable `KEY=VALUE` flags into a sorted map.
pub fn parse_kv_pairs(
    raw_items: &[String],
    flag_name: &str,
) -> Result<BTreeMap<String, String>, BoxFabError> {
    let mut map = BTreeMap::new();
    for item in raw_items {
        let Some((k, v)) = item.split_once('=') else {
            return Err(BoxFabError::InvalidArgument(format!(
                "invalid {flag_name} `{item}`: expected KEY=VALUE"
            )));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(BoxFabError::InvalidArgument(format!(
                "invalid {flag_name} `{item}`: key must not be empty"
            )));
        }
        map.insert(key.to_owned(), v.to_owned());
    }
    Ok(map)
}

/// Parses `--secret NAME=HOST1,HOST2`, `--secret ENV_VAR:SECRET_REF=HOST1,HOST2`, or bare `--secret NAME`.
pub fn parse_secret_binding(raw: &str) -> Result<SecretBinding, BoxFabError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BoxFabError::InvalidArgument(
            "`--secret` value must not be empty".to_owned(),
        ));
    }

    let (lhs, hosts_raw) = match trimmed.split_once('=') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (trimmed, None),
    };

    let (env_var, secret_ref) = match lhs.split_once(':') {
        Some((e, s)) => (e.trim(), s.trim()),
        None => (lhs, lhs),
    };

    if env_var.is_empty() || secret_ref.is_empty() {
        return Err(BoxFabError::InvalidArgument(format!(
            "invalid `--secret` `{raw}`: expected NAME=HOST1,HOST2 or ENV_VAR:SECRET_REF=HOST1"
        )));
    }

    let allowed_hosts: Vec<String> = match hosts_raw {
        Some(list) => list
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        None => Vec::new(),
    };

    if hosts_raw.is_some() && allowed_hosts.is_empty() {
        return Err(BoxFabError::InvalidArgument(format!(
            "invalid `--secret` `{raw}`: provide at least one allowed host after `=`"
        )));
    }

    Ok(SecretBinding {
        env_var: env_var.to_owned(),
        secret_ref: secret_ref.to_owned(),
        allowed_hosts,
        header_name: None,
    })
}

/// Parses a POSIX octal mode string (e.g. `"0644"`, `"755"`).
pub fn parse_file_mode(raw: &str) -> Result<u32, BoxFabError> {
    let trimmed = raw.trim().trim_start_matches("0o").trim_start_matches("0O");
    u32::from_str_radix(trimmed, 8).map_err(|_| {
        BoxFabError::InvalidArgument(format!(
            "invalid `--mode` `{raw}`: expected octal POSIX mode (e.g. 0644 or 0755)"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_secret_binding_variants() {
        let simple = parse_secret_binding("OPENAI_API_KEY=api.openai.com,*.openai.com").unwrap();
        assert_eq!(simple.env_var, "OPENAI_API_KEY");
        assert_eq!(simple.secret_ref, "OPENAI_API_KEY");
        assert_eq!(simple.allowed_hosts, vec!["api.openai.com", "*.openai.com"]);

        let mapped = parse_secret_binding("GH_TOKEN:GITHUB_PAT=api.github.com").unwrap();
        assert_eq!(mapped.env_var, "GH_TOKEN");
        assert_eq!(mapped.secret_ref, "GITHUB_PAT");
        assert_eq!(mapped.allowed_hosts, vec!["api.github.com"]);

        let bare = parse_secret_binding("ANTHROPIC_API_KEY").unwrap();
        assert_eq!(bare.env_var, "ANTHROPIC_API_KEY");
        assert!(bare.allowed_hosts.is_empty());

        assert!(parse_secret_binding("OPENAI_API_KEY=").is_err());
    }

    #[test]
    fn parses_vcpu_and_mode() {
        assert_eq!(parse_vcpu_to_milli(2.0).unwrap(), 2000);
        assert_eq!(parse_vcpu_to_milli(0.5).unwrap(), 500);
        assert!(parse_vcpu_to_milli(0.0).is_err());
        assert!(parse_vcpu_to_milli(65.0).is_err());
        assert_eq!(parse_file_mode("0755").unwrap(), 0o755);
        assert_eq!(parse_file_mode("644").unwrap(), 0o644);
        assert!(parse_file_mode("999").is_err());
    }
}
