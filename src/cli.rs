use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::ConfigOverrides;
use crate::mcp_install::{McpClient, McpMode};

/// BoxFab CLI — fast bare-metal microVM sandboxes for AI agents and untrusted code.
#[derive(Debug, Parser)]
#[command(
    name = "boxfab",
    version,
    about = "BoxFab CLI — bare-metal microVM sandboxes, snapshots, templates, secrets, usage, and MCP setup",
    long_about = "BoxFab CLI — manage bare-metal microVM sandboxes with sub-second warm boots, \
instant memory-snapshot branching, live vertical compute scaling, zero-secret host egress injection, \
custom OCI/Dockerfile templates, transparent hybrid usage, and one-command MCP client setup."
)]
pub struct Cli {
    /// Emit structured JSON output for scripting and automation.
    #[arg(long, global = true)]
    pub json: bool,

    /// Override the BoxFab API key (`fab_live_...`) for this command [env: BOXFAB_API_KEY].
    #[arg(long, global = true, hide_env_values = true)]
    pub api_key: Option<String>,

    /// Direct rack data-plane URL (bypasses control-plane discovery) [env: BOXFAB_RACK_URL].
    #[arg(long, global = true)]
    pub rack_url: Option<String>,

    /// Control plane API URL (default: https://api.boxfab.io) [env: BOXFAB_CONTROL_URL].
    #[arg(long, global = true)]
    pub control_url: Option<String>,

    /// Target a specific leased rack ID when multiple racks are available [env: BOXFAB_RACK_ID].
    #[arg(long, global = true)]
    pub rack_id: Option<String>,

    /// Target a specific workspace tenant ID [env: BOXFAB_TENANT_ID].
    #[arg(long, global = true)]
    pub tenant_id: Option<String>,

    /// Enable verbose diagnostic logging to stderr.
    #[arg(short, long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Commands,
}

impl Cli {
    pub fn config_overrides(&self) -> ConfigOverrides {
        ConfigOverrides {
            api_key: self.api_key.clone(),
            rack_url: self.rack_url.clone(),
            control_url: self.control_url.clone(),
            rack_id: self.rack_id.clone(),
            tenant_id: self.tenant_id.clone(),
            config_dir: None,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Sign in, inspect active workspace/rack credentials, or sign out.
    Auth(AuthCommand),

    /// Create, execute in, attach shell to, scale, fork, pause, resume, and destroy sandboxes.
    #[command(alias = "sbx")]
    Sandbox(SandboxCommand),

    /// Create, list, and delete reusable memory & disk sandbox snapshots.
    #[command(alias = "snap")]
    Snapshot(SnapshotCommand),

    /// List templates and build custom layered templates with live streaming logs.
    #[command(aliases = ["tpl", "templates"])]
    Template(TemplateCommand),

    /// Manage write-only host-injected egress secrets (never placed in sandbox RAM).
    #[command(alias = "secret")]
    Secrets(SecretsCommand),

    /// View monthly consumed/provisioned vCPU, RAM, storage usage, and estimated USD spend.
    Usage(UsageArgs),

    /// Install BoxFab MCP into AI coding clients and verify hosted MCP connectivity.
    Mcp(McpCommand),
}

// ---------------------------------------------------------------------------
// `boxfab auth`
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct AuthCommand {
    #[command(subcommand)]
    pub command: AuthSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum AuthSubcommand {
    /// Authenticate with a BoxFab API key and save credentials locally (0600 permissions).
    Login(AuthLoginArgs),
    /// Show active authentication source, workspace, tenant ID, and leased racks.
    Status,
    /// Remove locally stored BoxFab credentials.
    Logout,
}

#[derive(Debug, Args)]
pub struct AuthLoginArgs {
    /// Read the API key cleanly from stdin instead of an interactive prompt.
    #[arg(long)]
    pub api_key_stdin: bool,

    /// Skip automatically opening the browser when prompting interactively.
    #[arg(long)]
    pub no_browser: bool,
}

// ---------------------------------------------------------------------------
// `boxfab sandbox` / `boxfab sbx`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EgressPresetArg {
    Deny,
    Packages,
    #[value(name = "ai_apis")]
    AiApis,
    Web,
    Open,
}

impl EgressPresetArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Packages => "packages",
            Self::AiApis => "ai_apis",
            Self::Web => "web",
            Self::Open => "open",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlacementArg {
    Shared,
    Dedicated,
}

impl PlacementArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
        }
    }
}

#[derive(Debug, Args)]
pub struct SandboxCommand {
    #[command(subcommand)]
    pub command: SandboxSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SandboxSubcommand {
    /// Boot a new isolated sandbox from a template or reusable snapshot.
    Create(SandboxCreateArgs),
    /// List active and paused sandboxes.
    #[command(alias = "ls")]
    List(SandboxListArgs),
    /// Fetch detailed status and compute metrics for a sandbox.
    Get(SandboxIdArg),
    /// Execute a command inside a running sandbox.
    Exec(SandboxExecArgs),
    /// Attach an interactive raw-mode terminal shell to a running sandbox.
    Shell(SandboxShellArgs),
    /// Live-scale vCPU and/or RAM without restarting the sandbox.
    Scale(SandboxScaleArgs),
    /// Fork 1..32 parallel copy-on-write sandbox branches instantaneously.
    Fork(SandboxForkArgs),
    /// Pause a running sandbox into a memory & disk checkpoint.
    Pause(SandboxIdArg),
    /// Resume a paused sandbox with demand paging.
    Resume(SandboxResumeArgs),
    /// Fetch lifecycle, exec, and serial console logs for a sandbox.
    Logs(SandboxLogsArgs),
    /// Expose a sandbox TCP port via HTTPS on its rack endpoint.
    Expose(SandboxExposeArgs),
    /// List, read, write, or remove files inside a sandbox.
    Files(SandboxFilesCommand),
    /// Destroy one or more sandboxes and release compute immediately.
    #[command(aliases = ["rm", "kill"])]
    Destroy(SandboxDestroyArgs),
}

#[derive(Debug, Args)]
pub struct SandboxIdArg {
    /// Target sandbox ID.
    pub id: String,
}

#[derive(Debug, Args)]
pub struct SandboxCreateArgs {
    /// Template slug/ID or reusable snapshot name/ID.
    #[arg(long, default_value = "base")]
    pub template: String,

    /// Live vCPU quota (supports fractional values, e.g. 0.5, 2, 4).
    #[arg(long, default_value_t = 2.0)]
    pub vcpu: f64,

    /// Live plugged RAM in MiB (multiple of 2 MiB).
    #[arg(long, default_value_t = 2048)]
    pub mem: u32,

    /// Maximum live-scaling vCPU ceiling (1..=64).
    #[arg(long, default_value_t = 8)]
    pub max_vcpu: u32,

    /// Maximum live-scaling RAM ceiling in MiB (multiple of 2 MiB).
    #[arg(long, default_value_t = 16384)]
    pub max_mem: u32,

    /// Writable workspace disk ceiling in MiB.
    #[arg(long)]
    pub disk: Option<u32>,

    /// Sandbox time-to-live in seconds.
    #[arg(long, default_value_t = 3600)]
    pub ttl: u32,

    /// Automatically pause instead of terminating on TTL expiry.
    #[arg(long)]
    pub auto_pause: bool,

    /// Outbound egress policy preset (packages, ai_apis, web, deny, open).
    #[arg(long, value_enum)]
    pub egress: Option<EgressPresetArg>,

    /// Additional allowed outbound domains (repeatable).
    #[arg(long = "allow-domain")]
    pub allow_domains: Vec<String>,

    /// Non-secret environment variable (`KEY=VALUE`, repeatable).
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub envs: Vec<String>,

    /// Host-injected secret binding (`NAME=HOST1,HOST2` or `ENV:SECRET=HOST1`, repeatable).
    #[arg(long = "secret", value_name = "NAME=HOST,...")]
    pub secrets: Vec<String>,

    /// Compute pool placement (`shared` or `dedicated`).
    #[arg(long, value_enum)]
    pub placement: Option<PlacementArg>,

    /// Custom metadata tag (`KEY=VALUE`, repeatable).
    #[arg(long = "meta", value_name = "KEY=VALUE")]
    pub metadata: Vec<String>,

    /// Immediately attach an interactive terminal shell once the sandbox boots.
    #[arg(long)]
    pub shell: bool,
}

#[derive(Debug, Args)]
pub struct SandboxListArgs {
    /// Filter sandboxes by state (e.g. `running`, `paused`).
    #[arg(long)]
    pub state: Option<String>,
}

#[derive(Debug, Args)]
pub struct SandboxExecArgs {
    /// Target sandbox ID.
    pub id: String,

    /// Working directory inside the sandbox.
    #[arg(long)]
    pub cwd: Option<String>,

    /// Environment variable (`KEY=VALUE`, repeatable).
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub envs: Vec<String>,

    /// Execution timeout in seconds.
    #[arg(long, default_value_t = 60)]
    pub timeout: u32,

    /// Guest OS user (defaults to `user`).
    #[arg(long)]
    pub user: Option<String>,

    /// Command and arguments to execute (pass after `--`).
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub cmd: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SandboxShellArgs {
    /// Target sandbox ID.
    pub id: String,

    /// Explicit initial terminal columns (auto-detected from TTY when omitted).
    #[arg(long)]
    pub cols: Option<u16>,

    /// Explicit initial terminal rows (auto-detected from TTY when omitted).
    #[arg(long)]
    pub rows: Option<u16>,

    /// Working directory inside the sandbox.
    #[arg(long)]
    pub cwd: Option<String>,

    /// Environment variable (`KEY=VALUE`, repeatable).
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub envs: Vec<String>,

    /// Optional command to launch inside the PTY instead of the default login shell.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub cmd: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SandboxScaleArgs {
    /// Target sandbox ID.
    pub id: String,

    /// New live vCPU target (supports fractional values, e.g. 4, 8.5).
    #[arg(long)]
    pub vcpu: Option<f64>,

    /// New live RAM target in MiB (multiple of 2 MiB).
    #[arg(long)]
    pub mem: Option<u32>,

    /// Synchronize online guest CPU count with the new vCPU quota.
    #[arg(long)]
    pub sync_guest_cpus: bool,
}

#[derive(Debug, Args)]
pub struct SandboxForkArgs {
    /// Source sandbox ID to fork.
    pub id: String,

    /// Number of parallel branches to spawn (1..=32).
    #[arg(long, default_value_t = 1)]
    pub count: u32,

    /// Optional TTL in seconds for forked branches.
    #[arg(long)]
    pub ttl: Option<u32>,

    /// Optional branch label injected as `BOXFAB_BRANCH_NAME` into each forked branch.
    #[arg(long)]
    pub name: Option<String>,

    /// Environment override applied to each forked branch (`KEY=VALUE`, repeatable).
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub envs: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SandboxResumeArgs {
    /// Paused sandbox ID.
    pub id: String,

    /// Optional new TTL in seconds upon resume.
    #[arg(long)]
    pub ttl: Option<u32>,
}

#[derive(Debug, Args)]
pub struct SandboxLogsArgs {
    /// Target sandbox ID.
    pub id: String,

    /// Maximum number of recent log entries to fetch.
    #[arg(long)]
    pub tail: Option<usize>,
}

#[derive(Debug, Args)]
pub struct SandboxExposeArgs {
    /// Target sandbox ID.
    pub id: String,

    /// Guest TCP port to expose (1..=65535).
    pub port: u16,
}

#[derive(Debug, Args)]
pub struct SandboxFilesCommand {
    #[command(subcommand)]
    pub command: SandboxFilesSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SandboxFilesSubcommand {
    /// List directory entries inside a sandbox.
    Ls(SandboxFilesLsArgs),
    /// Read a file from a sandbox to stdout or a local file.
    Read(SandboxFilesReadArgs),
    /// Write a file into a sandbox from a local file, inline string, or stdin.
    Write(SandboxFilesWriteArgs),
    /// Remove a file or directory inside a sandbox.
    Rm(SandboxFilesRmArgs),
}

#[derive(Debug, Args)]
pub struct SandboxFilesLsArgs {
    /// Target sandbox ID.
    pub id: String,
    /// Directory path inside the sandbox (defaults to sandbox workspace).
    pub path: Option<String>,
}

#[derive(Debug, Args)]
pub struct SandboxFilesReadArgs {
    /// Target sandbox ID.
    pub id: String,
    /// File path inside the sandbox.
    pub path: String,
    /// Write file contents directly to a local file path instead of stdout.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct SandboxFilesWriteArgs {
    /// Target sandbox ID.
    pub id: String,
    /// Destination path inside the sandbox.
    pub path: String,
    /// Local source file to upload (supports arbitrary binary files).
    #[arg(short = 'f', long = "from", conflicts_with = "content")]
    pub from: Option<PathBuf>,
    /// Inline UTF-8 content to write (reads stdin if neither `--from` nor `--content` is given).
    #[arg(short = 'c', long = "content", conflicts_with = "from")]
    pub content: Option<String>,
    /// Optional POSIX file mode in octal (e.g. `0644` or `0755`).
    #[arg(long)]
    pub mode: Option<String>,
}

#[derive(Debug, Args)]
pub struct SandboxFilesRmArgs {
    /// Target sandbox ID.
    pub id: String,
    /// File or directory path inside the sandbox.
    pub path: String,
    /// Remove directories and their contents recursively.
    #[arg(short = 'r', long)]
    pub recursive: bool,
    /// Ignore nonexistent files and never prompt.
    #[arg(short = 'f', long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct SandboxDestroyArgs {
    /// One or more sandbox IDs to destroy.
    #[arg(required = true)]
    pub ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// `boxfab snapshot` / `boxfab snap`
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct SnapshotCommand {
    #[command(subcommand)]
    pub command: SnapshotSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SnapshotSubcommand {
    /// Capture a reusable snapshot of a live or paused sandbox.
    Create(SnapshotCreateArgs),
    /// List reusable snapshots in the active workspace.
    #[command(alias = "ls")]
    List(SnapshotListArgs),
    /// Delete a reusable snapshot by ID or alias name.
    #[command(alias = "rm")]
    Delete(SnapshotDeleteArgs),
}

#[derive(Debug, Args)]
pub struct SnapshotCreateArgs {
    /// Source sandbox ID.
    pub sandbox_id: String,

    /// Human-friendly alias name (unique per workspace; rebinds if already assigned).
    #[arg(short = 'n', long)]
    pub name: Option<String>,

    /// Capture disk state only without live RAM state (cold boot when spawned).
    #[arg(long)]
    pub no_memory: bool,
}

#[derive(Debug, Args)]
pub struct SnapshotListArgs {
    /// Filter snapshots by source sandbox ID.
    #[arg(long)]
    pub sandbox: Option<String>,

    /// Filter snapshots by alias name.
    #[arg(long)]
    pub name: Option<String>,

    /// Maximum number of snapshots to return.
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Debug, Args)]
pub struct SnapshotDeleteArgs {
    /// Snapshot ID or alias name to delete.
    pub snapshot_id: String,
}

// ---------------------------------------------------------------------------
// `boxfab template` / `boxfab tpl`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TemplateVisibilityArg {
    Private,
    Platform,
}

impl TemplateVisibilityArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Platform => "platform",
        }
    }
}

#[derive(Debug, Args)]
pub struct TemplateCommand {
    #[command(subcommand)]
    pub command: TemplateSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum TemplateSubcommand {
    /// List available platform and private templates.
    #[command(alias = "ls")]
    List(TemplateListArgs),
    /// Build a custom layered template from a Dockerfile or OCI image with live SSE logs.
    Build(TemplateBuildArgs),
    /// List recent template build jobs and statuses.
    Builds,
    /// Delete a private template by ID.
    #[command(alias = "rm")]
    Delete(TemplateDeleteArgs),
}

#[derive(Debug, Args)]
pub struct TemplateListArgs {
    /// Filter templates by visibility (`private` or `platform`).
    #[arg(long, value_enum)]
    pub visibility: Option<TemplateVisibilityArg>,
}

#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("source")
        .required(true)
        .args(["file", "image"])
))]
pub struct TemplateBuildArgs {
    /// Template slug / name (e.g. `ml-worker`).
    #[arg(long = "slug", alias = "name")]
    pub slug: String,

    /// Path to a Dockerfile (use `-` to read Dockerfile from stdin).
    #[arg(short = 'f', long = "file", value_name = "DOCKERFILE")]
    pub file: Option<PathBuf>,

    /// OCI image reference to convert directly (e.g. `python:3.12-slim`).
    #[arg(long = "image", value_name = "OCI_IMAGE")]
    pub image: Option<String>,

    /// Default vCPU count when creating sandboxes from this template (1..=64).
    #[arg(long = "default-vcpu", alias = "vcpu", value_name = "VCPU")]
    pub default_vcpu: Option<u32>,

    /// Default RAM in MiB when creating sandboxes from this template.
    #[arg(long = "default-mem-mib", alias = "mem", value_name = "MIB")]
    pub default_mem_mib: Option<u32>,

    /// Maximum live-scaling vCPU ceiling (1..=64).
    #[arg(long = "max-vcpu", value_name = "VCPU")]
    pub max_vcpu: Option<u32>,

    /// Maximum live-scaling RAM ceiling in MiB.
    #[arg(long = "max-mem-mib", value_name = "MIB")]
    pub max_mem_mib: Option<u32>,

    /// Default egress preset for sandboxes launched from this template.
    #[arg(long, value_enum, default_value_t = EgressPresetArg::Packages)]
    pub egress: EgressPresetArg,

    /// Optional readiness command used to capture an instant warm snapshot.
    #[arg(long = "ready-cmd")]
    pub ready_cmd: Option<String>,

    /// Wait for the optional warm memory snapshot before marking build done.
    #[arg(long)]
    pub wait_for_warm_snapshot: bool,

    /// Template visibility (`private` or `platform`).
    #[arg(long, value_enum)]
    pub visibility: Option<TemplateVisibilityArg>,

    /// Return immediately after queueing the build without streaming SSE logs.
    #[arg(long)]
    pub no_follow: bool,
}

#[derive(Debug, Args)]
pub struct TemplateDeleteArgs {
    /// Template ID to delete.
    pub template_id: String,
}

// ---------------------------------------------------------------------------
// `boxfab secrets`
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct SecretsCommand {
    #[command(subcommand)]
    pub command: SecretsSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum SecretsSubcommand {
    /// List write-only workspace secret metadata (values are never returned).
    #[command(alias = "ls")]
    List,
    /// Create or rotate a write-only host-injected secret (never echoes value).
    Set(SecretsSetArgs),
    /// Delete a workspace secret and revoke it across racks immediately.
    #[command(alias = "rm")]
    Delete(SecretsDeleteArgs),
}

#[derive(Debug, Args)]
pub struct SecretsSetArgs {
    /// Uppercase secret name (e.g. `OPENAI_API_KEY`).
    pub name: String,

    /// Allowed TLS destination host(s) for injection (repeatable or comma-separated, e.g. `api.openai.com`).
    #[arg(long = "allowed-host", required = true, value_delimiter = ',')]
    pub allowed_hosts: Vec<String>,

    /// Optional HTTP header restriction (e.g. `Authorization`).
    #[arg(long)]
    pub header: Option<String>,

    /// Read the secret value cleanly from stdin instead of an interactive masked prompt.
    #[arg(long)]
    pub value_stdin: bool,
}

#[derive(Debug, Args)]
pub struct SecretsDeleteArgs {
    /// Name of the secret to delete.
    pub name: String,
}

// ---------------------------------------------------------------------------
// `boxfab usage`
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct UsageArgs {
    /// Billing month in `YYYY-MM` format (defaults to current UTC month).
    #[arg(long)]
    pub month: Option<String>,
}

// ---------------------------------------------------------------------------
// `boxfab mcp`
// ---------------------------------------------------------------------------

#[derive(Debug, Args)]
pub struct McpCommand {
    #[command(subcommand)]
    pub command: McpSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum McpSubcommand {
    /// Safely configure BoxFab MCP in an AI coding client without clobbering existing servers.
    Install(McpInstallArgs),
    /// Verify connectivity and OAuth 2.1 discovery on the hosted BoxFab MCP server.
    Status(McpStatusArgs),
}

#[derive(Debug, Args)]
pub struct McpInstallArgs {
    /// Target AI coding client.
    #[arg(value_enum)]
    pub client: McpClient,

    /// Authentication and transport mode (`oauth` recommended for zero manual API keys).
    #[arg(long, value_enum, default_value_t = McpMode::Oauth)]
    pub mode: McpMode,

    /// Preview the merged configuration and target path without modifying disk.
    #[arg(long)]
    pub dry_run: bool,

    /// Custom config file path override (defaults to the client's standard config location).
    #[arg(long)]
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct McpStatusArgs {
    /// Hosted MCP base URL to check (default: https://mcp.boxfab.io).
    #[arg(long, default_value = crate::config::DEFAULT_MCP_URL)]
    pub mcp_url: String,
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Commands, TemplateSubcommand};

    #[test]
    fn clap_cli_definition_has_no_conflicts() {
        Cli::command().debug_assert();
    }

    #[test]
    fn template_build_compute_flags_default_to_none_when_omitted() {
        let cli = Cli::try_parse_from([
            "boxfab",
            "template",
            "build",
            "--slug",
            "ml-worker",
            "--image",
            "python:3.12-slim",
        ])
        .unwrap();

        match cli.command {
            Commands::Template(tpl) => match tpl.command {
                TemplateSubcommand::Build(args) => {
                    assert_eq!(args.slug, "ml-worker");
                    assert_eq!(args.default_vcpu, None);
                    assert_eq!(args.default_mem_mib, None);
                    assert_eq!(args.max_vcpu, None);
                    assert_eq!(args.max_mem_mib, None);
                }
                other => panic!("expected Build subcommand, got {other:?}"),
            },
            other => panic!("expected Template command, got {other:?}"),
        }
    }

    #[test]
    fn templates_build_parses_all_compute_flags() {
        let cli = Cli::try_parse_from([
            "boxfab",
            "templates",
            "build",
            "--slug",
            "gpu-prep",
            "-f",
            "./Dockerfile",
            "--default-vcpu",
            "4",
            "--default-mem-mib",
            "4096",
            "--max-vcpu",
            "16",
            "--max-mem-mib",
            "32768",
        ])
        .unwrap();

        match cli.command {
            Commands::Template(tpl) => match tpl.command {
                TemplateSubcommand::Build(args) => {
                    assert_eq!(args.slug, "gpu-prep");
                    assert_eq!(args.default_vcpu, Some(4));
                    assert_eq!(args.default_mem_mib, Some(4096));
                    assert_eq!(args.max_vcpu, Some(16));
                    assert_eq!(args.max_mem_mib, Some(32768));
                }
                other => panic!("expected Build subcommand, got {other:?}"),
            },
            other => panic!("expected Template command, got {other:?}"),
        }
    }

    #[test]
    fn template_build_legacy_vcpu_and_mem_aliases_parse() {
        let cli = Cli::try_parse_from([
            "boxfab",
            "tpl",
            "build",
            "--slug",
            "ml-worker",
            "--image",
            "python:3.12-slim",
            "--vcpu",
            "2",
            "--mem",
            "1024",
        ])
        .unwrap();

        match cli.command {
            Commands::Template(tpl) => match tpl.command {
                TemplateSubcommand::Build(args) => {
                    assert_eq!(args.default_vcpu, Some(2));
                    assert_eq!(args.default_mem_mib, Some(1024));
                    assert_eq!(args.max_vcpu, None);
                    assert_eq!(args.max_mem_mib, None);
                }
                other => panic!("expected Build subcommand, got {other:?}"),
            },
            other => panic!("expected Template command, got {other:?}"),
        }
    }

    #[test]
    fn templates_list_alias_parses() {
        let cli = Cli::try_parse_from(["boxfab", "templates", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Template(tpl) if matches!(tpl.command, TemplateSubcommand::List(_))
        ));
    }
}
