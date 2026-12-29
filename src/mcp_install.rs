use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use serde::Serialize;
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::error::BoxFabError;

pub const HOSTED_MCP_ENDPOINT: &str = "https://mcp.boxfab.io/mcp";
const PLACEHOLDER_API_KEY: &str = "fab_live_YOUR_API_KEY";

/// Supported AI coding clients for `boxfab mcp install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpClient {
    ClaudeCode,
    Cursor,
    Codex,
    Antigravity,
    Vscode,
    Windsurf,
}

impl McpClient {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Vscode => "vscode",
            Self::Windsurf => "windsurf",
        }
    }

    pub fn is_toml(self) -> bool {
        matches!(self, Self::Codex)
    }

    /// Resolves the default user configuration file path for this client.
    pub fn default_config_path(self) -> Result<PathBuf, BoxFabError> {
        let home = dirs::home_dir()
            .ok_or_else(|| BoxFabError::Config("unable to resolve user home directory".into()))?;
        let path = match self {
            Self::ClaudeCode => home.join(".claude.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::Antigravity => home
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            Self::Vscode => default_vscode_mcp_path(&home),
            Self::Windsurf => home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
        };
        Ok(path)
    }
}

fn default_vscode_mcp_path(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("mcp.json")
    }
    #[cfg(target_os = "windows")]
    {
        dirs::config_dir()
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Code")
            .join("User")
            .join("mcp.json")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("Code")
                    .join("User")
                    .join("mcp.json");
            }
        }
        home.join(".config")
            .join("Code")
            .join("User")
            .join("mcp.json")
    }
}

/// Transport & authentication mode configured by `boxfab mcp install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpMode {
    Oauth,
    ApiKey,
    Stdio,
}

impl McpMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oauth => "oauth",
            Self::ApiKey => "api-key",
            Self::Stdio => "stdio",
        }
    }
}

/// Result returned by `install_mcp_config`.
#[derive(Debug, Clone, Serialize)]
pub struct McpInstallResult {
    pub client: McpClient,
    pub mode: McpMode,
    pub config_path: String,
    pub dry_run: bool,
    pub created_file: bool,
    pub endpoint: String,
    pub rendered_config: String,
    pub notes: Vec<String>,
}

/// Merges the BoxFab MCP server entry into the client's JSON or TOML config atomically
/// without clobbering any existing servers or unrelated keys/comments.
pub fn install_mcp_config(
    client: McpClient,
    mode: McpMode,
    config_path: Option<&Path>,
    api_key: Option<&str>,
    dry_run: bool,
) -> Result<McpInstallResult, BoxFabError> {
    let target_path = match config_path {
        Some(p) => p.to_path_buf(),
        None => client.default_config_path()?,
    };

    let existing_raw = match fs::read_to_string(&target_path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(BoxFabError::Io(err)),
    };
    let created_file = existing_raw.is_none();

    let (effective_key, used_placeholder) = match api_key.map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => (k.to_owned(), false),
        None => (PLACEHOLDER_API_KEY.to_owned(), true),
    };

    let rendered = if client.is_toml() {
        merge_codex_toml(existing_raw.as_deref(), mode, &effective_key)?
    } else {
        merge_client_json(existing_raw.as_deref(), client, mode, &effective_key)?
    };

    if !dry_run {
        let restrict_perms = matches!(mode, McpMode::ApiKey | McpMode::Stdio) && !used_placeholder;
        atomic_write_file(&target_path, rendered.as_bytes(), restrict_perms)?;
    }

    let mut notes = Vec::new();
    if matches!(mode, McpMode::Oauth) {
        notes.push(
            "OAuth 2.1 mode requires no manual API keys: your AI client will prompt for browser sign-in on first tool call."
                .to_owned(),
        );
    } else if used_placeholder {
        notes.push(format!(
            "Replace `{PLACEHOLDER_API_KEY}` with your `fab_live_...` key or run `boxfab auth login` first."
        ));
    }

    if client == McpClient::ClaudeCode && mode == McpMode::Oauth {
        notes.push(format!(
            "CLI equivalent: claude mcp add --transport http boxfab {HOSTED_MCP_ENDPOINT}"
        ));
    }

    let endpoint = match mode {
        McpMode::Stdio => "npx -y @boxfab/mcp stdio".to_owned(),
        McpMode::Oauth | McpMode::ApiKey => HOSTED_MCP_ENDPOINT.to_owned(),
    };

    Ok(McpInstallResult {
        client,
        mode,
        config_path: target_path.display().to_string(),
        dry_run,
        created_file,
        endpoint,
        rendered_config: rendered,
        notes,
    })
}

/// Merges `boxfab` into a JSON client config while preserving all other keys and MCP servers.
pub fn merge_client_json(
    existing: Option<&str>,
    client: McpClient,
    mode: McpMode,
    api_key: &str,
) -> Result<String, BoxFabError> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed: Value = serde_json::from_str(raw).map_err(|err| {
                BoxFabError::Config(format!("existing MCP config is not valid JSON: {err}"))
            })?;
            match parsed {
                Value::Object(map) => map,
                _ => {
                    return Err(BoxFabError::Config(
                        "existing MCP config root must be a JSON object".to_owned(),
                    ));
                }
            }
        }
        _ => Map::new(),
    };

    let container_key = match client {
        McpClient::Vscode => "servers",
        _ => "mcpServers",
    };

    let servers_val = root
        .entry(container_key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers_val.as_object_mut().ok_or_else(|| {
        BoxFabError::Config(format!(
            "existing `{container_key}` field in MCP config is not a JSON object"
        ))
    })?;

    servers.insert(
        "boxfab".to_owned(),
        build_json_server_entry(client, mode, api_key),
    );

    let mut formatted = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|err| BoxFabError::Config(format!("failed to serialize MCP config: {err}")))?;
    formatted.push('\n');
    Ok(formatted)
}

fn build_json_server_entry(client: McpClient, mode: McpMode, api_key: &str) -> Value {
    let auth_header = format!("Bearer {api_key}");
    match mode {
        McpMode::Oauth => match client {
            McpClient::ClaudeCode | McpClient::Vscode => json!({
                "type": "http",
                "url": HOSTED_MCP_ENDPOINT,
            }),
            McpClient::Cursor => json!({
                "url": HOSTED_MCP_ENDPOINT,
            }),
            McpClient::Antigravity | McpClient::Windsurf => json!({
                "serverUrl": HOSTED_MCP_ENDPOINT,
            }),
            McpClient::Codex => unreachable!("Codex uses TOML config"),
        },
        McpMode::ApiKey => match client {
            McpClient::ClaudeCode | McpClient::Vscode => json!({
                "type": "http",
                "url": HOSTED_MCP_ENDPOINT,
                "headers": {
                    "Authorization": auth_header,
                }
            }),
            McpClient::Cursor => json!({
                "url": HOSTED_MCP_ENDPOINT,
                "headers": {
                    "Authorization": auth_header,
                }
            }),
            McpClient::Antigravity | McpClient::Windsurf => json!({
                "serverUrl": HOSTED_MCP_ENDPOINT,
                "headers": {
                    "Authorization": auth_header,
                }
            }),
            McpClient::Codex => unreachable!("Codex uses TOML config"),
        },
        McpMode::Stdio => match client {
            McpClient::Vscode => json!({
                "type": "stdio",
                "command": "npx",
                "args": ["-y", "@boxfab/mcp", "stdio"],
                "env": {
                    "BOXFAB_API_KEY": api_key,
                }
            }),
            _ => json!({
                "command": "npx",
                "args": ["-y", "@boxfab/mcp", "stdio"],
                "env": {
                    "BOXFAB_API_KEY": api_key,
                }
            }),
        },
    }
}

/// Losslessly merges `[mcp_servers.boxfab]` into Codex's `~/.codex/config.toml`.
pub fn merge_codex_toml(
    existing: Option<&str>,
    mode: McpMode,
    api_key: &str,
) -> Result<String, BoxFabError> {
    let mut doc: DocumentMut = match existing {
        Some(raw) if !raw.trim().is_empty() => raw.parse::<DocumentMut>().map_err(|err| {
            BoxFabError::Config(format!("existing Codex config is not valid TOML: {err}"))
        })?,
        _ => DocumentMut::new(),
    };

    if !doc.contains_key("mcp_servers") {
        let mut servers = Table::new();
        servers.set_implicit(true);
        doc["mcp_servers"] = Item::Table(servers);
    }

    let servers_table = doc["mcp_servers"].as_table_mut().ok_or_else(|| {
        BoxFabError::Config(
            "existing `mcp_servers` entry in Codex config is not a table".to_owned(),
        )
    })?;

    let mut boxfab_table = Table::new();
    match mode {
        McpMode::Oauth => {
            boxfab_table["url"] = value(HOSTED_MCP_ENDPOINT);
        }
        McpMode::ApiKey => {
            boxfab_table["url"] = value(HOSTED_MCP_ENDPOINT);
            let mut headers = Table::new();
            headers["Authorization"] = value(format!("Bearer {api_key}"));
            boxfab_table["http_headers"] = Item::Table(headers);
        }
        McpMode::Stdio => {
            boxfab_table["command"] = value("npx");
            let mut args = Array::new();
            args.push("-y");
            args.push("@boxfab/mcp");
            args.push("stdio");
            boxfab_table["args"] = value(args);
            let mut env = Table::new();
            env["BOXFAB_API_KEY"] = value(api_key);
            boxfab_table["env"] = Item::Table(env);
        }
    }

    servers_table["boxfab"] = Item::Table(boxfab_table);

    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn atomic_write_file(path: &Path, bytes: &[u8], restrict_perms: bool) -> Result<(), BoxFabError> {
    let parent = path
        .parent()
        .ok_or_else(|| BoxFabError::Config(format!("invalid target path {}", path.display())))?;
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp-config");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}.{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if restrict_perms {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(BoxFabError::Io(err));
    }

    fs::rename(&tmp_path, path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        BoxFabError::Io(err)
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_merge_preserves_existing_servers_and_keys() {
        let existing = r#"{
  "theme": "dark",
  "mcpServers": {
    "context7": {
      "command": "npx",
      "args": ["-y", "@upstash/context7-mcp"]
    }
  }
}"#;

        let merged =
            merge_client_json(Some(existing), McpClient::Cursor, McpMode::Oauth, "unused").unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["context7"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["boxfab"]["url"], HOSTED_MCP_ENDPOINT);
    }

    #[test]
    fn vscode_uses_servers_container_and_stdio_type() {
        let merged = merge_client_json(
            None,
            McpClient::Vscode,
            McpMode::Stdio,
            "fab_live_demo_1234",
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["servers"]["boxfab"]["type"], "stdio");
        assert_eq!(parsed["servers"]["boxfab"]["command"], "npx");
        assert_eq!(
            parsed["servers"]["boxfab"]["env"]["BOXFAB_API_KEY"],
            "fab_live_demo_1234"
        );
    }

    #[test]
    fn codex_toml_merge_preserves_comments_and_other_servers() {
        let existing = r#"# User Codex configuration
model = "o3"

[mcp_servers.context7]
command = "npx"
args = ["-y", "@upstash/context7-mcp"]
"#;

        let merged = merge_codex_toml(Some(existing), McpMode::Oauth, "unused").unwrap();
        assert!(merged.contains("# User Codex configuration"));
        assert!(merged.contains("model = \"o3\""));
        assert!(merged.contains("[mcp_servers.context7]"));
        assert!(merged.contains("[mcp_servers.boxfab]"));
        assert!(merged.contains("url = \"https://mcp.boxfab.io/mcp\""));
    }

    #[test]
    fn dry_run_does_not_create_or_modify_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let res = install_mcp_config(
            McpClient::Antigravity,
            McpMode::Oauth,
            Some(&path),
            None,
            true,
        )
        .unwrap();
        assert!(res.dry_run);
        assert!(!path.exists());
        assert!(
            res.rendered_config
                .contains("\"serverUrl\": \"https://mcp.boxfab.io/mcp\"")
        );
    }
}
