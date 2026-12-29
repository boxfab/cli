use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::BoxFabError;

pub const DEFAULT_CONTROL_URL: &str = "https://api.boxfab.io";
pub const DEFAULT_CONSOLE_KEYS_URL: &str = "https://console.boxfab.io/keys";
pub const DEFAULT_MCP_URL: &str = "https://mcp.boxfab.io";

/// Secret wrapper that never reveals its contents in `Debug` or `Display` output.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// Returns a safe masked preview (e.g. `fab_live_1234...abcd`) suitable for status displays.
    pub fn masked(&self) -> String {
        mask_secret(&self.0)
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Produces a redacted preview of a bearer token or API key without revealing its full value.
pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 10 {
        return "***".to_owned();
    }
    let prefix: String = chars.iter().take(12.min(chars.len() - 4)).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}...{suffix}")
}

/// Credentials persisted at `~/.config/boxfab/credentials.json` (`0600` on Unix).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentials {
    pub api_key: String,
    #[serde(default = "default_control_url_string")]
    pub control_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_rack_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_rack_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl fmt::Debug for StoredCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredentials")
            .field("api_key", &"[REDACTED]")
            .field("control_url", &self.control_url)
            .field("default_rack_url", &self.default_rack_url)
            .field("default_rack_id", &self.default_rack_id)
            .field("tenant_id", &self.tenant_id)
            .field("workspace_name", &self.workspace_name)
            .field("workspace_slug", &self.workspace_slug)
            .field("email", &self.email)
            .finish()
    }
}

fn default_control_url_string() -> String {
    DEFAULT_CONTROL_URL.to_owned()
}

/// Identifies where the active API key was loaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSource {
    Flag,
    Env,
    CredentialsFile,
}

impl AuthSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag (--api-key)",
            Self::Env => "env (BOXFAB_API_KEY)",
            Self::CredentialsFile => "credentials file",
        }
    }
}

/// CLI flag overrides passed into runtime configuration resolution.
#[derive(Debug, Clone, Default)]
pub struct ConfigOverrides {
    pub api_key: Option<String>,
    pub rack_url: Option<String>,
    pub control_url: Option<String>,
    pub rack_id: Option<String>,
    pub tenant_id: Option<String>,
    pub config_dir: Option<PathBuf>,
}

/// Resolved runtime configuration for an individual CLI invocation.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub api_key: RedactedSecret,
    pub auth_source: AuthSource,
    pub control_url: String,
    pub rack_url: Option<String>,
    pub rack_url_explicit: bool,
    pub rack_id: Option<String>,
    pub tenant_id: Option<String>,
    pub credentials_path: PathBuf,
    pub stored: Option<StoredCredentials>,
}

impl ResolvedConfig {
    /// Resolves effective configuration from CLI flags, environment variables, and stored credentials.
    pub fn load(overrides: &ConfigOverrides) -> Result<Self, BoxFabError> {
        let credentials_path = credentials_file_path(overrides.config_dir.as_deref())?;
        let stored = load_credentials_from(&credentials_path)?;

        let env_api_key = env_non_empty("BOXFAB_API_KEY");
        let (raw_key, auth_source) = if let Some(flag_key) = clean_opt(overrides.api_key.as_deref())
        {
            (flag_key, AuthSource::Flag)
        } else if let Some(env_key) = env_api_key {
            (env_key, AuthSource::Env)
        } else if let Some(cred) = stored.as_ref().filter(|c| !c.api_key.trim().is_empty()) {
            (cred.api_key.trim().to_owned(), AuthSource::CredentialsFile)
        } else {
            return Err(BoxFabError::Auth(
                "not authenticated: run `boxfab auth login` or set BOXFAB_API_KEY".to_owned(),
            ));
        };

        let raw_control = clean_opt(overrides.control_url.as_deref())
            .or_else(|| env_non_empty("BOXFAB_CONTROL_URL"))
            .or_else(|| {
                stored
                    .as_ref()
                    .and_then(|c| clean_opt(Some(c.control_url.as_str())))
            })
            .unwrap_or_else(|| DEFAULT_CONTROL_URL.to_owned());
        let control_url = normalize_http_url(&raw_control, "control_url")?;

        let explicit_rack_id =
            clean_opt(overrides.rack_id.as_deref()).or_else(|| env_non_empty("BOXFAB_RACK_ID"));

        let explicit_rack_url =
            clean_opt(overrides.rack_url.as_deref()).or_else(|| env_non_empty("BOXFAB_RACK_URL"));

        let using_stored_key = stored
            .as_ref()
            .is_some_and(|c| c.api_key.trim() == raw_key.trim());

        let (rack_url, rack_url_explicit) = if let Some(raw_rack) = explicit_rack_url {
            (Some(normalize_http_url(&raw_rack, "rack_url")?), true)
        } else if using_stored_key {
            let stored_matches_requested_rack = match (
                explicit_rack_id.as_deref(),
                stored.as_ref().and_then(|c| c.default_rack_id.as_deref()),
            ) {
                (None, _) => true,
                (Some(req), Some(cached)) => req == cached,
                (Some(_), None) => false,
            };
            if stored_matches_requested_rack {
                if let Some(cached_url) = stored
                    .as_ref()
                    .and_then(|c| clean_opt(c.default_rack_url.as_deref()))
                {
                    (Some(normalize_http_url(&cached_url, "rack_url")?), false)
                } else {
                    (None, false)
                }
            } else {
                (None, false)
            }
        } else {
            (None, false)
        };

        let rack_id = explicit_rack_id.or_else(|| {
            if using_stored_key {
                stored
                    .as_ref()
                    .and_then(|c| clean_opt(c.default_rack_id.as_deref()))
            } else {
                None
            }
        });

        let tenant_id = clean_opt(overrides.tenant_id.as_deref())
            .or_else(|| env_non_empty("BOXFAB_TENANT_ID"))
            .or_else(|| {
                if using_stored_key {
                    stored
                        .as_ref()
                        .and_then(|c| clean_opt(c.tenant_id.as_deref()))
                } else {
                    None
                }
            });

        Ok(Self {
            api_key: RedactedSecret::new(raw_key),
            auth_source,
            control_url,
            rack_url,
            rack_url_explicit,
            rack_id,
            tenant_id,
            credentials_path,
            stored,
        })
    }

    /// Updates cached default rack coordinates in `credentials.json` when using stored credentials
    /// without an explicit `--rack-id` override.
    pub fn persist_discovered_rack(&self, rack_id: Option<&str>, rack_url: &str) {
        if self.auth_source != AuthSource::CredentialsFile || self.rack_url_explicit {
            return;
        }
        let Some(mut creds) = self.stored.clone() else {
            return;
        };
        if creds.api_key.trim() != self.api_key.expose().trim() {
            return;
        }
        if creds.default_rack_url.as_deref() == Some(rack_url)
            && creds.default_rack_id.as_deref() == rack_id
        {
            return;
        }
        creds.default_rack_url = Some(rack_url.to_owned());
        if let Some(id) = rack_id {
            creds.default_rack_id = Some(id.to_owned());
        }
        let _ = save_credentials_to(&self.credentials_path, &creds);
    }
}

/// Resolves the BoxFab configuration directory (`~/.config/boxfab` on Unix by default).
pub fn config_dir_path(override_dir: Option<&Path>) -> Result<PathBuf, BoxFabError> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    if let Some(env_dir) = env_non_empty("BOXFAB_CONFIG_DIR") {
        return Ok(PathBuf::from(env_dir));
    }

    #[cfg(unix)]
    {
        if let Some(xdg) = env_non_empty("XDG_CONFIG_HOME") {
            return Ok(PathBuf::from(xdg).join("boxfab"));
        }
        let home = dirs::home_dir()
            .ok_or_else(|| BoxFabError::Config("unable to resolve user home directory".into()))?;
        Ok(home.join(".config").join("boxfab"))
    }

    #[cfg(not(unix))]
    {
        if let Some(cfg) = dirs::config_dir() {
            return Ok(cfg.join("boxfab"));
        }
        let home = dirs::home_dir()
            .ok_or_else(|| BoxFabError::Config("unable to resolve user home directory".into()))?;
        Ok(home.join(".config").join("boxfab"))
    }
}

/// Resolves `~/.config/boxfab/credentials.json` (or `BOXFAB_CONFIG_DIR/credentials.json`).
pub fn credentials_file_path(override_dir: Option<&Path>) -> Result<PathBuf, BoxFabError> {
    Ok(config_dir_path(override_dir)?.join("credentials.json"))
}

/// Loads stored credentials from `path`, returning `Ok(None)` when the file does not exist.
pub fn load_credentials_from(path: &Path) -> Result<Option<StoredCredentials>, BoxFabError> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            if contents.trim().is_empty() {
                return Ok(None);
            }
            let parsed: StoredCredentials = serde_json::from_str(&contents).map_err(|err| {
                BoxFabError::Config(format!(
                    "failed to parse credentials file {}: {err}",
                    path.display()
                ))
            })?;
            Ok(Some(parsed))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(BoxFabError::Io(err)),
    }
}

/// Atomically writes `credentials.json` with strict `0600` file permissions on Unix.
pub fn save_credentials_to(path: &Path, creds: &StoredCredentials) -> Result<(), BoxFabError> {
    let parent = path.parent().ok_or_else(|| {
        BoxFabError::Config(format!("invalid credentials path {}", path.display()))
    })?;
    fs::create_dir_all(parent)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let payload = serde_json::to_string_pretty(creds)
        .map_err(|err| BoxFabError::Config(format!("failed to serialize credentials: {err}")))?;
    let tmp_name = format!(
        ".credentials.json.tmp.{}.{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> Result<(), std::io::Error> {
        let mut file = open_private_file(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(BoxFabError::Io(err));
    }

    fs::rename(&tmp_path, path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        BoxFabError::Io(err)
    })?;

    Ok(())
}

/// Removes stored credentials file if present; returns `true` if a file was removed.
pub fn remove_credentials_at(path: &Path) -> Result<bool, BoxFabError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(BoxFabError::Io(err)),
    }
}

fn open_private_file(path: &Path) -> Result<fs::File, std::io::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }
}

/// Normalizes an HTTP/HTTPS URL or bare host (e.g. `us-west-1.boxfab.dev` -> `https://us-west-1.boxfab.dev`).
pub fn normalize_http_url(raw: &str, field_name: &str) -> Result<String, BoxFabError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BoxFabError::Config(format!(
            "invalid {field_name}: expected http(s)://host[:port]"
        )));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme).map_err(|err| {
        BoxFabError::Config(format!(
            "invalid {field_name} `{raw}`: expected http(s)://host[:port] ({err})"
        ))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(BoxFabError::Config(format!(
            "invalid {field_name} `{raw}`: expected http(s)://host[:port]"
        )));
    }
    let host = parsed.host_str().unwrap_or_default();
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let clean_path = parsed.path().trim_end_matches('/');
    Ok(format!("{}://{authority}{clean_path}", parsed.scheme()))
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .and_then(|v| clean_opt(Some(v.as_str())))
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls_and_bare_hosts() {
        assert_eq!(
            normalize_http_url("us-west-1.boxfab.dev/", "rack_url").unwrap(),
            "https://us-west-1.boxfab.dev"
        );
        assert_eq!(
            normalize_http_url("http://127.0.0.1:8080/", "rack_url").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(normalize_http_url("ftp://example.com", "rack_url").is_err());
        assert!(normalize_http_url("   ", "rack_url").is_err());
    }

    #[test]
    fn saves_and_loads_credentials_with_0600_perms() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let creds = StoredCredentials {
            api_key: "fab_live_test_secret_1234567890".to_owned(),
            control_url: DEFAULT_CONTROL_URL.to_owned(),
            default_rack_url: Some("https://us-west-1.boxfab.dev".to_owned()),
            default_rack_id: Some("us-west-1".to_owned()),
            tenant_id: Some("01950000-0000-7000-8000-000000000001".to_owned()),
            workspace_name: Some("Acme AI".to_owned()),
            workspace_slug: Some("acme-ai".to_owned()),
            email: Some("dev@acme.ai".to_owned()),
        };

        save_credentials_to(&path, &creds).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load_credentials_from(&path).unwrap().unwrap();
        assert_eq!(loaded, creds);
        assert!(!format!("{loaded:?}").contains("fab_live_test_secret"));
        assert!(remove_credentials_at(&path).unwrap());
        assert!(!remove_credentials_at(&path).unwrap());
    }

    #[test]
    fn redacted_secret_masks_cleanly() {
        let s = RedactedSecret::new("fab_live_abcdef1234567890wxyz");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        let masked = s.masked();
        assert!(masked.starts_with("fab_live_abc"));
        assert!(masked.ends_with("wxyz"));
        assert!(!masked.contains("1234567890"));
    }
}
