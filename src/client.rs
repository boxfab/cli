use std::sync::Arc;
use std::time::{Duration, Instant};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use tokio::sync::OnceCell;

use crate::config::{RedactedSecret, ResolvedConfig, normalize_http_url};
use crate::error::BoxFabError;
use crate::types::{
    BuildLogLine, BuildSseEvent, BuildStatusEvent, BuildTemplateRequest, Checkpoint,
    CreateSandboxRequest, CreateSnapshotRequest, CreateTenantSecretRequest, ExecRequest,
    ExecResponse, ExposePortRequest, ExposePortResponse, ForkSandboxRequest, ForkSandboxResponse,
    ListFilesResponse, ListSandboxesResponse, ListSecretsEnvelope, ListSnapshotsResponse,
    ListTemplateBuildsResponse, ListTemplatesResponse, MeResponse, OAuthProtectedResourceMetadata,
    RackDiscoveryResponse, ReadFileResponse, ResumeSandboxRequest, Sandbox, SandboxLogsResponse,
    SandboxSnapshot, ScaleSandboxRequest, SecretResponseEnvelope, Template, TemplateBuild,
    TenantBillingReport, TenantSecretMetadata, TenantUsageReport, UpdateTenantSecretRequest,
    WriteFileRequest, WriteFileResponse,
};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const EXEC_TIMEOUT_OVERHEAD_SECS: u64 = 15;
const MAX_IDEMPOTENT_RETRIES: usize = 2;
const MAX_RETRY_AFTER_SECS: u64 = 30;
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;

const UNRESERVED_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Validates and percent-encodes a single URL path segment, rejecting traversal characters.
pub fn encode_path_segment(raw: &str, field_name: &str) -> Result<String, BoxFabError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BoxFabError::InvalidArgument(format!(
            "`{field_name}` must not be empty"
        )));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(BoxFabError::InvalidArgument(format!(
            "`{field_name}` contains invalid path characters"
        )));
    }
    Ok(utf8_percent_encode(trimmed, UNRESERVED_ENCODE_SET).to_string())
}

/// Percent-encodes a query parameter value safely.
pub fn encode_query_value(raw: &str) -> String {
    utf8_percent_encode(raw, UNRESERVED_ENCODE_SET).to_string()
}

/// Builds the control-plane rack discovery URL (`GET {control_url}/v1/racks`).
pub fn build_control_url(base: &str, path_without_v1: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    let suffix = path_without_v1.trim_start_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/{suffix}")
    } else {
        format!("{trimmed}/v1/{suffix}")
    }
}

/// Selects the target rack `(rack_id, rack_url)` from a `GET /v1/racks` discovery payload.
pub fn select_discovered_rack(
    resp: &RackDiscoveryResponse,
    requested_rack_id: Option<&str>,
) -> Result<(Option<String>, String), BoxFabError> {
    if let Some(req_id) = requested_rack_id.map(str::trim).filter(|s| !s.is_empty()) {
        for entry in &resp.racks {
            if entry.rack_id == req_id {
                let url = resolve_rack_entry_url(entry)?;
                return Ok((Some(entry.rack_id.clone()), url));
            }
        }
        let available: Vec<&str> = resp.racks.iter().map(|r| r.rack_id.as_str()).collect();
        let avail_str = if available.is_empty() {
            "none".to_owned()
        } else {
            available.join(", ")
        };
        return Err(BoxFabError::Config(format!(
            "rack `{req_id}` was not found in leased racks (available: {avail_str})"
        )));
    }

    if let Some(def_url) = resp
        .default_rack_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = normalize_http_url(def_url, "default_rack_url")?;
        let def_id = resp
            .default_rack_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        return Ok((def_id, normalized));
    }

    if let Some(def_id) = resp
        .default_rack_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        for entry in &resp.racks {
            if entry.rack_id == def_id {
                let url = resolve_rack_entry_url(entry)?;
                return Ok((Some(entry.rack_id.clone()), url));
            }
        }
    }

    if let Some(entry) = resp.racks.iter().find(|r| r.connected) {
        let url = resolve_rack_entry_url(entry)?;
        return Ok((Some(entry.rack_id.clone()), url));
    }

    if let Some(entry) = resp.racks.first() {
        let url = resolve_rack_entry_url(entry)?;
        return Ok((Some(entry.rack_id.clone()), url));
    }

    Err(BoxFabError::Config(
        "no leased rack endpoints returned by control plane GET /v1/racks".to_owned(),
    ))
}

fn resolve_rack_entry_url(entry: &crate::types::RackDiscoveryEntry) -> Result<String, BoxFabError> {
    if !entry.rack_url.trim().is_empty() {
        return normalize_http_url(&entry.rack_url, "rack_url");
    }
    if !entry.endpoint_domain.trim().is_empty() {
        return normalize_http_url(&entry.endpoint_domain, "endpoint_domain");
    }
    Err(BoxFabError::Config(format!(
        "rack `{}` is missing an endpoint URL",
        entry.rack_id
    )))
}

/// Discovered rack endpoint coordinates cached once per client lifecycle.
#[derive(Debug, Clone)]
pub struct ResolvedRack {
    pub rack_id: Option<String>,
    pub rack_url: String,
}

/// High-level BoxFab client speaking both Control Plane (`api.boxfab.io`) and Rack Native API (`boxfab.v1`).
#[derive(Debug, Clone)]
pub struct BoxFabClient {
    http: Client,
    config: Arc<ResolvedConfig>,
    discovered_rack: Arc<OnceCell<ResolvedRack>>,
    resolved_tenant_id: Arc<OnceCell<String>>,
}

impl BoxFabClient {
    /// Constructs a new client from resolved CLI configuration.
    pub fn new(config: ResolvedConfig) -> Result<Self, BoxFabError> {
        let http = Client::builder()
            .user_agent(concat!("boxfab-cli/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS))
            .build()
            .map_err(|err| {
                BoxFabError::Transport(format!("failed to initialize HTTP client: {err}"))
            })?;

        let discovered_rack = Arc::new(OnceCell::new());
        if let Some(url) = config.rack_url.clone() {
            let _ = discovered_rack.set(ResolvedRack {
                rack_id: config.rack_id.clone(),
                rack_url: url,
            });
        }

        let resolved_tenant_id = Arc::new(OnceCell::new());
        if let Some(tid) = config.tenant_id.clone() {
            let _ = resolved_tenant_id.set(tid);
        }

        Ok(Self {
            http,
            config: Arc::new(config),
            discovered_rack,
            resolved_tenant_id,
        })
    }

    /// Constructs a standalone unauthenticated/custom-key HTTP client for `auth login` and `mcp status`.
    pub fn build_http_client(timeout_secs: u64) -> Result<Client, BoxFabError> {
        Client::builder()
            .user_agent(concat!("boxfab-cli/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .map_err(|err| {
                BoxFabError::Transport(format!("failed to initialize HTTP client: {err}"))
            })
    }

    pub fn config(&self) -> &ResolvedConfig {
        &self.config
    }

    pub fn api_key(&self) -> &RedactedSecret {
        &self.config.api_key
    }

    /// Resolves the target rack URL directly from config or once via `GET /v1/racks`.
    pub async fn resolve_rack(&self) -> Result<&ResolvedRack, BoxFabError> {
        self.discovered_rack
            .get_or_try_init(|| async {
                let discovery = self
                    .discover_racks(self.config.tenant_id.as_deref())
                    .await?;
                let (rack_id, rack_url) =
                    select_discovered_rack(&discovery, self.config.rack_id.as_deref())?;
                if self.config.rack_id.is_none() {
                    self.config
                        .persist_discovered_rack(rack_id.as_deref(), &rack_url);
                }
                Ok(ResolvedRack { rack_id, rack_url })
            })
            .await
    }

    /// Resolves the active tenant ID from config/flags/credentials or via `GET /v1/me`.
    pub async fn resolve_tenant_id(&self) -> Result<String, BoxFabError> {
        let tid = self
            .resolved_tenant_id
            .get_or_try_init(|| async {
                let me = self.get_me().await?;
                if let Some(first) = me.tenants.first() {
                    return Ok(first.id.clone());
                }
                let racks = self.discover_racks(None).await?;
                if !racks.tenant_id.trim().is_empty() {
                    return Ok(racks.tenant_id);
                }
                Err(BoxFabError::Config(
                    "unable to determine active workspace tenant ID; pass --tenant-id".to_owned(),
                ))
            })
            .await?;
        Ok(tid.clone())
    }

    // -----------------------------------------------------------------------
    // Control Plane Endpoints (`/v1/me`, `/v1/racks`, `/v1/tenants/...`)
    // -----------------------------------------------------------------------

    pub async fn get_me(&self) -> Result<MeResponse, BoxFabError> {
        let url = build_control_url(&self.config.control_url, "me");
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn discover_racks(
        &self,
        tenant_id: Option<&str>,
    ) -> Result<RackDiscoveryResponse, BoxFabError> {
        let mut url = build_control_url(&self.config.control_url, "racks");
        if let Some(tid) = tenant_id.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("?tenant_id=");
            url.push_str(&encode_query_value(tid));
        }
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    /// Validates an arbitrary API key against `GET /v1/me` and `GET /v1/racks` (used by `auth login`).
    pub async fn verify_credentials(
        control_url: &str,
        api_key: &RedactedSecret,
        tenant_id: Option<&str>,
    ) -> Result<(MeResponse, RackDiscoveryResponse), BoxFabError> {
        let http = Self::build_http_client(30)?;
        let me_url = build_control_url(control_url, "me");
        let me: MeResponse = send_request_json(
            &http,
            Method::GET,
            &me_url,
            Some(api_key),
            None::<&()>,
            None,
        )
        .await?;

        let selected_tid = tenant_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| me.tenants.first().map(|t| t.id.as_str()));

        let mut racks_url = build_control_url(control_url, "racks");
        if let Some(tid) = selected_tid {
            racks_url.push_str("?tenant_id=");
            racks_url.push_str(&encode_query_value(tid));
        }
        let racks: RackDiscoveryResponse = send_request_json(
            &http,
            Method::GET,
            &racks_url,
            Some(api_key),
            None::<&()>,
            None,
        )
        .await?;

        Ok((me, racks))
    }

    pub async fn list_secrets(&self) -> Result<Vec<TenantSecretMetadata>, BoxFabError> {
        let tenant_id = self.resolve_tenant_id().await?;
        let tid = encode_path_segment(&tenant_id, "tenant_id")?;
        let url = build_control_url(&self.config.control_url, &format!("tenants/{tid}/secrets"));
        let env: ListSecretsEnvelope = self.send_json(Method::GET, &url, None::<&()>, None).await?;
        Ok(env.into_secrets())
    }

    /// Creates a secret or rotates it automatically if it already exists (`409 Conflict`).
    pub async fn upsert_secret(
        &self,
        name: &str,
        value: &RedactedSecret,
        allowed_hosts: Vec<String>,
        header_name: Option<String>,
    ) -> Result<(TenantSecretMetadata, bool), BoxFabError> {
        let tenant_id = self.resolve_tenant_id().await?;
        let tid = encode_path_segment(&tenant_id, "tenant_id")?;
        let create_url =
            build_control_url(&self.config.control_url, &format!("tenants/{tid}/secrets"));
        let create_req = CreateTenantSecretRequest {
            name: name.to_owned(),
            value: value.expose().to_owned(),
            allowed_hosts: allowed_hosts.clone(),
            header_name: header_name.clone(),
        };

        match self
            .send_json::<_, SecretResponseEnvelope>(
                Method::POST,
                &create_url,
                Some(&create_req),
                None,
            )
            .await
        {
            Ok(env) => Ok((env.into_secret(), false)),
            Err(BoxFabError::Conflict(_)) => {
                let encoded_name = encode_path_segment(name, "name")?;
                let rotate_url = build_control_url(
                    &self.config.control_url,
                    &format!("tenants/{tid}/secrets/{encoded_name}"),
                );
                let update_req = UpdateTenantSecretRequest {
                    value: Some(value.expose().to_owned()),
                    allowed_hosts: Some(allowed_hosts),
                    header_name,
                };
                let env: SecretResponseEnvelope = self
                    .send_json(Method::PUT, &rotate_url, Some(&update_req), None)
                    .await?;
                Ok((env.into_secret(), true))
            }
            Err(err) => Err(err),
        }
    }

    pub async fn delete_secret(&self, name: &str) -> Result<(), BoxFabError> {
        let tenant_id = self.resolve_tenant_id().await?;
        let tid = encode_path_segment(&tenant_id, "tenant_id")?;
        let encoded_name = encode_path_segment(name, "name")?;
        let url = build_control_url(
            &self.config.control_url,
            &format!("tenants/{tid}/secrets/{encoded_name}"),
        );
        self.send_empty(Method::DELETE, &url, None::<&()>, None)
            .await
    }

    pub async fn get_usage(&self, month: Option<&str>) -> Result<TenantUsageReport, BoxFabError> {
        let tenant_id = self.resolve_tenant_id().await?;
        let tid = encode_path_segment(&tenant_id, "tenant_id")?;
        let mut url = build_control_url(&self.config.control_url, &format!("tenants/{tid}/usage"));
        if let Some(m) = month {
            url.push_str("?month=");
            url.push_str(&encode_query_value(m));
        }
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn get_billing_if_available(
        &self,
        month: Option<&str>,
    ) -> Option<TenantBillingReport> {
        let tenant_id = self.resolve_tenant_id().await.ok()?;
        let tid = encode_path_segment(&tenant_id, "tenant_id").ok()?;
        let mut url =
            build_control_url(&self.config.control_url, &format!("tenants/{tid}/billing"));
        if let Some(m) = month {
            url.push_str("?month=");
            url.push_str(&encode_query_value(m));
        }
        self.send_json(Method::GET, &url, None::<&()>, None)
            .await
            .ok()
    }

    /// Probes the hosted MCP server's RFC 9728 OAuth 2.1 Protected Resource discovery endpoint.
    pub async fn check_mcp_status(
        mcp_base_url: &str,
    ) -> Result<(OAuthProtectedResourceMetadata, u64), BoxFabError> {
        let base = normalize_http_url(mcp_base_url, "mcp_url")?;
        let url = format!("{base}/.well-known/oauth-protected-resource");
        let http = Self::build_http_client(15)?;
        let started = Instant::now();
        let meta: OAuthProtectedResourceMetadata =
            send_request_json(&http, Method::GET, &url, None, None::<&()>, None).await?;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok((meta, latency_ms))
    }

    // -----------------------------------------------------------------------
    // Rack Data Plane Native API Endpoints (`/v1/sandboxes`, `/v1/snapshots`, `/v1/templates`)
    // -----------------------------------------------------------------------

    async fn rack_url(&self, path: &str) -> Result<String, BoxFabError> {
        let resolved = self.resolve_rack().await?;
        Ok(format!("{}{path}", resolved.rack_url))
    }

    pub async fn create_sandbox(&self, req: &CreateSandboxRequest) -> Result<Sandbox, BoxFabError> {
        let url = self.rack_url("/v1/sandboxes").await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn list_sandboxes(&self, state: Option<&str>) -> Result<Vec<Sandbox>, BoxFabError> {
        let mut path = "/v1/sandboxes".to_owned();
        if let Some(st) = state.map(str::trim).filter(|s| !s.is_empty()) {
            path.push_str("?state=");
            path.push_str(&encode_query_value(st));
        }
        let url = self.rack_url(&path).await?;
        let resp: ListSandboxesResponse =
            self.send_json(Method::GET, &url, None::<&()>, None).await?;
        Ok(resp.sandboxes)
    }

    pub async fn get_sandbox(&self, sandbox_id: &str) -> Result<Sandbox, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}")).await?;
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn destroy_sandbox(&self, sandbox_id: &str) -> Result<(), BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}")).await?;
        self.send_empty(Method::DELETE, &url, None::<&()>, None)
            .await
    }

    pub async fn scale_sandbox(
        &self,
        sandbox_id: &str,
        req: &ScaleSandboxRequest,
    ) -> Result<Sandbox, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/scale")).await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn fork_sandbox(
        &self,
        sandbox_id: &str,
        req: &ForkSandboxRequest,
    ) -> Result<ForkSandboxResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/fork")).await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn pause_sandbox(&self, sandbox_id: &str) -> Result<Checkpoint, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/pause")).await?;
        self.send_json(Method::POST, &url, None::<&()>, None).await
    }

    pub async fn resume_sandbox(
        &self,
        sandbox_id: &str,
        req: &ResumeSandboxRequest,
    ) -> Result<Sandbox, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/resume")).await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn exec_sandbox(
        &self,
        sandbox_id: &str,
        req: &ExecRequest,
    ) -> Result<ExecResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/exec")).await?;
        let http_timeout = req.timeout_seconds.map(|secs| {
            Duration::from_secs(
                DEFAULT_TIMEOUT_SECS
                    .max(u64::from(secs).saturating_add(EXEC_TIMEOUT_OVERHEAD_SECS)),
            )
        });
        self.send_json(Method::POST, &url, Some(req), http_timeout)
            .await
    }

    pub async fn get_sandbox_logs(
        &self,
        sandbox_id: &str,
        tail: Option<usize>,
    ) -> Result<SandboxLogsResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let mut path = format!("/v1/sandboxes/{id}/logs");
        if let Some(limit) = tail {
            path.push_str(&format!("?limit={limit}"));
        }
        let url = self.rack_url(&path).await?;
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn expose_port(
        &self,
        sandbox_id: &str,
        port: u16,
    ) -> Result<ExposePortResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/ports")).await?;
        let req = ExposePortRequest { port };
        self.send_json(Method::POST, &url, Some(&req), None).await
    }

    pub async fn list_files(
        &self,
        sandbox_id: &str,
        remote_path: Option<&str>,
    ) -> Result<ListFilesResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let mut path = format!("/v1/sandboxes/{id}/files/list");
        if let Some(p) = remote_path {
            path.push_str("?path=");
            path.push_str(&encode_query_value(p));
        }
        let url = self.rack_url(&path).await?;
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn read_file(
        &self,
        sandbox_id: &str,
        remote_path: &str,
    ) -> Result<ReadFileResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self
            .rack_url(&format!(
                "/v1/sandboxes/{id}/files?path={}",
                encode_query_value(remote_path)
            ))
            .await?;
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn write_file(
        &self,
        sandbox_id: &str,
        req: &WriteFileRequest,
    ) -> Result<WriteFileResponse, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self.rack_url(&format!("/v1/sandboxes/{id}/files")).await?;
        self.send_json(Method::PUT, &url, Some(req), None).await
    }

    // -----------------------------------------------------------------------
    // Snapshots (`/v1/sandboxes/{id}/snapshots`, `/v1/snapshots`)
    // -----------------------------------------------------------------------

    pub async fn create_snapshot(
        &self,
        sandbox_id: &str,
        req: &CreateSnapshotRequest,
    ) -> Result<SandboxSnapshot, BoxFabError> {
        let id = encode_path_segment(sandbox_id, "sandbox_id")?;
        let url = self
            .rack_url(&format!("/v1/sandboxes/{id}/snapshots"))
            .await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn list_snapshots(
        &self,
        sandbox_id: Option<&str>,
        name: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<SandboxSnapshot>, BoxFabError> {
        let mut params = Vec::new();
        if let Some(sid) = sandbox_id.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("sandbox_id={}", encode_query_value(sid)));
        }
        if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(format!("name={}", encode_query_value(n)));
        }
        if let Some(lim) = limit {
            params.push(format!("limit={lim}"));
        }
        let path = if params.is_empty() {
            "/v1/snapshots".to_owned()
        } else {
            format!("/v1/snapshots?{}", params.join("&"))
        };
        let url = self.rack_url(&path).await?;
        let resp: ListSnapshotsResponse =
            self.send_json(Method::GET, &url, None::<&()>, None).await?;
        Ok(resp.snapshots)
    }

    pub async fn delete_snapshot(&self, snapshot_id: &str) -> Result<(), BoxFabError> {
        let id = encode_path_segment(snapshot_id, "snapshot_id")?;
        let url = self.rack_url(&format!("/v1/snapshots/{id}")).await?;
        self.send_empty(Method::DELETE, &url, None::<&()>, None)
            .await
    }

    // -----------------------------------------------------------------------
    // Templates & Live SSE Builds (`/v1/templates`, `/v1/templates/builds`)
    // -----------------------------------------------------------------------

    pub async fn list_templates(
        &self,
        visibility: Option<&str>,
    ) -> Result<Vec<Template>, BoxFabError> {
        let mut path = "/v1/templates".to_owned();
        if let Some(vis) = visibility.map(str::trim).filter(|s| !s.is_empty()) {
            path.push_str("?visibility=");
            path.push_str(&encode_query_value(vis));
        }
        let url = self.rack_url(&path).await?;
        let resp: ListTemplatesResponse =
            self.send_json(Method::GET, &url, None::<&()>, None).await?;
        Ok(resp.templates)
    }

    pub async fn start_template_build(
        &self,
        req: &BuildTemplateRequest,
    ) -> Result<TemplateBuild, BoxFabError> {
        let url = self.rack_url("/v1/templates/builds").await?;
        self.send_json(Method::POST, &url, Some(req), None).await
    }

    pub async fn list_template_builds(&self) -> Result<Vec<TemplateBuild>, BoxFabError> {
        let url = self.rack_url("/v1/templates/builds").await?;
        let resp: ListTemplateBuildsResponse =
            self.send_json(Method::GET, &url, None::<&()>, None).await?;
        Ok(resp.builds)
    }

    pub async fn get_template_build(&self, build_id: &str) -> Result<TemplateBuild, BoxFabError> {
        let id = encode_path_segment(build_id, "build_id")?;
        let url = self.rack_url(&format!("/v1/templates/builds/{id}")).await?;
        self.send_json(Method::GET, &url, None::<&()>, None).await
    }

    pub async fn delete_template(&self, template_id: &str) -> Result<(), BoxFabError> {
        let id = encode_path_segment(template_id, "template_id")?;
        let url = self.rack_url(&format!("/v1/templates/{id}")).await?;
        self.send_empty(Method::DELETE, &url, None::<&()>, None)
            .await
    }

    /// Streams live SSE build logs from `GET /v1/templates/builds/{build_id}/logs`, invoking
    /// `on_event` for each log line and status transition, and returns the final authoritative
    /// [`TemplateBuild`] record (with polling fallback if the stream ends early).
    pub async fn follow_template_build<F>(
        &self,
        build_id: &str,
        mut on_event: F,
    ) -> Result<TemplateBuild, BoxFabError>
    where
        F: FnMut(&BuildSseEvent),
    {
        let id = encode_path_segment(build_id, "build_id")?;
        let url = self
            .rack_url(&format!("/v1/templates/builds/{id}/logs"))
            .await?;

        let stream_client = Client::builder()
            .user_agent(concat!("boxfab-cli/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| {
                BoxFabError::Transport(format!("failed to initialize SSE client: {err}"))
            })?;

        let response = stream_client
            .get(&url)
            .bearer_auth(self.config.api_key.expose())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|err| BoxFabError::Transport(err.without_url().to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(BoxFabError::from_http(status, &body));
        }

        let mut resp = response;
        let mut parser = SseParser::default();
        let mut saw_terminal = false;

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| BoxFabError::Transport(err.without_url().to_string()))?
        {
            for event in parser.push_bytes(&chunk)? {
                let is_terminal = matches!(
                    &event,
                    BuildSseEvent::Status(s) if is_terminal_build_status(&s.status)
                );
                on_event(&event);
                if is_terminal {
                    saw_terminal = true;
                }
            }
            if saw_terminal {
                break;
            }
        }

        if !saw_terminal {
            for event in parser.finish()? {
                on_event(&event);
            }
        }

        let mut final_build = self.get_template_build(build_id).await?;
        let mut backoff_ms = 250u64;
        while !is_terminal_build_status(&final_build.status) {
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(2000);
            final_build = self.get_template_build(build_id).await?;
        }

        Ok(final_build)
    }

    // -----------------------------------------------------------------------
    // Internal Request Execution with Idempotent Retries
    // -----------------------------------------------------------------------

    async fn send_json<B, T>(
        &self,
        method: Method,
        url: &str,
        body: Option<&B>,
        timeout: Option<Duration>,
    ) -> Result<T, BoxFabError>
    where
        B: serde::Serialize + ?Sized,
        T: DeserializeOwned,
    {
        send_request_json(
            &self.http,
            method,
            url,
            Some(&self.config.api_key),
            body,
            timeout,
        )
        .await
    }

    async fn send_empty<B>(
        &self,
        method: Method,
        url: &str,
        body: Option<&B>,
        timeout: Option<Duration>,
    ) -> Result<(), BoxFabError>
    where
        B: serde::Serialize + ?Sized,
    {
        let _ = send_request_text(
            &self.http,
            method,
            url,
            Some(&self.config.api_key),
            body,
            timeout,
        )
        .await?;
        Ok(())
    }
}

pub fn is_terminal_build_status(status: &str) -> bool {
    status.eq_ignore_ascii_case("ready") || status.eq_ignore_ascii_case("failed")
}

fn is_idempotent(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE | Method::OPTIONS
    )
}

fn is_retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

fn parse_retry_after_delay(headers: &reqwest::header::HeaderMap, attempt: usize) -> Duration {
    if let Some(val) = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        && let Ok(secs) = val.trim().parse::<u64>()
    {
        return Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS));
    }
    let backoff_ms = 200u64.saturating_mul(1u64 << attempt.min(4));
    Duration::from_millis(backoff_ms.min(4000))
}

async fn send_request_text<B>(
    http: &Client,
    method: Method,
    url: &str,
    bearer: Option<&RedactedSecret>,
    body: Option<&B>,
    timeout: Option<Duration>,
) -> Result<String, BoxFabError>
where
    B: serde::Serialize + ?Sized,
{
    let attempts = if is_idempotent(&method) {
        MAX_IDEMPOTENT_RETRIES + 1
    } else {
        1
    };

    let mut last_err: Option<BoxFabError> = None;

    for attempt in 0..attempts {
        let mut builder: RequestBuilder = http.request(method.clone(), url);
        builder = builder.header(reqwest::header::ACCEPT, "application/json");
        if let Some(secret) = bearer {
            builder = builder.bearer_auth(secret.expose());
        }
        if let Some(payload) = body {
            builder = builder.json(payload);
        }
        if let Some(dur) = timeout {
            builder = builder.timeout(dur);
        }

        match builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if is_retryable_status(status) && attempt + 1 < attempts {
                    let delay = parse_retry_after_delay(resp.headers(), attempt);
                    tokio::time::sleep(delay).await;
                    continue;
                }
                let text = resp
                    .text()
                    .await
                    .map_err(|err| BoxFabError::Transport(err.without_url().to_string()))?;
                if !status.is_success() {
                    return Err(BoxFabError::from_http(status, &text));
                }
                return Ok(text);
            }
            Err(err) => {
                let transport_err = BoxFabError::Transport(err.without_url().to_string());
                if attempt + 1 < attempts {
                    let delay = Duration::from_millis(200u64.saturating_mul(1u64 << attempt));
                    tokio::time::sleep(delay).await;
                    last_err = Some(transport_err);
                    continue;
                }
                return Err(transport_err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| BoxFabError::Transport("request failed".to_owned())))
}

async fn send_request_json<B, T>(
    http: &Client,
    method: Method,
    url: &str,
    bearer: Option<&RedactedSecret>,
    body: Option<&B>,
    timeout: Option<Duration>,
) -> Result<T, BoxFabError>
where
    B: serde::Serialize + ?Sized,
    T: DeserializeOwned,
{
    let text = send_request_text(http, method, url, bearer, body, timeout).await?;
    serde_json::from_str(&text)
        .map_err(|err| BoxFabError::Decode(format!("failed to parse JSON response: {err}")))
}

// ---------------------------------------------------------------------------
// Incremental WHATWG Server-Sent Events (SSE) Parser for Build Log Streams
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SseParser {
    byte_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<BuildSseEvent>, BoxFabError> {
        let mut events = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                if self.byte_buf.last() == Some(&b'\r') {
                    self.byte_buf.pop();
                }
                let line = String::from_utf8_lossy(&self.byte_buf).into_owned();
                self.byte_buf.clear();
                if let Some(ev) = self.feed_line(&line)? {
                    events.push(ev);
                }
            } else if self.byte_buf.len() < MAX_SSE_LINE_BYTES {
                self.byte_buf.push(b);
            }
        }
        Ok(events)
    }

    pub fn finish(&mut self) -> Result<Vec<BuildSseEvent>, BoxFabError> {
        let mut events = Vec::new();
        if !self.byte_buf.is_empty() {
            if self.byte_buf.last() == Some(&b'\r') {
                self.byte_buf.pop();
            }
            let line = String::from_utf8_lossy(&self.byte_buf).into_owned();
            self.byte_buf.clear();
            if let Some(ev) = self.feed_line(&line)? {
                events.push(ev);
            }
        }
        if let Some(ev) = self.dispatch()? {
            events.push(ev);
        }
        Ok(events)
    }

    fn feed_line(&mut self, line: &str) -> Result<Option<BuildSseEvent>, BoxFabError> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event_name = Some(value.to_owned());
            }
            "data" => {
                self.data_lines.push(value.to_owned());
            }
            _ => {}
        }
        Ok(None)
    }

    fn dispatch(&mut self) -> Result<Option<BuildSseEvent>, BoxFabError> {
        let event_name = self
            .event_name
            .take()
            .unwrap_or_else(|| "message".to_owned());
        if self.data_lines.is_empty() {
            return Ok(None);
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        if payload.trim().is_empty() {
            return Ok(None);
        }
        match event_name.as_str() {
            "log" => {
                let line: BuildLogLine = serde_json::from_str(&payload).map_err(|err| {
                    BoxFabError::Decode(format!("invalid SSE build log frame: {err}"))
                })?;
                Ok(Some(BuildSseEvent::Log(line)))
            }
            "status" => {
                let status: BuildStatusEvent = serde_json::from_str(&payload).map_err(|err| {
                    BoxFabError::Decode(format!("invalid SSE build status frame: {err}"))
                })?;
                Ok(Some(BuildSseEvent::Status(status)))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RackDiscoveryEntry;

    #[test]
    fn path_segment_rejects_traversal() {
        assert!(encode_path_segment("../secret", "id").is_err());
        assert!(encode_path_segment("a/b", "id").is_err());
        assert!(encode_path_segment(" ", "id").is_err());
        assert_eq!(encode_path_segment("sb_019abc", "id").unwrap(), "sb_019abc");
    }

    #[test]
    fn rack_selection_follows_priority_order() {
        let resp = RackDiscoveryResponse {
            tenant_id: "ten-1".to_owned(),
            default_rack_id: Some("us-west-1".to_owned()),
            default_rack_url: Some("https://us-west-1.boxfab.dev".to_owned()),
            racks: vec![
                RackDiscoveryEntry {
                    rack_id: "us-west-1".to_owned(),
                    endpoint_domain: "us-west-1.boxfab.dev".to_owned(),
                    rack_url: "https://us-west-1.boxfab.dev".to_owned(),
                    connected: true,
                },
                RackDiscoveryEntry {
                    rack_id: "eu-central-1".to_owned(),
                    endpoint_domain: "eu-central-1.boxfab.dev".to_owned(),
                    rack_url: "https://eu-central-1.boxfab.dev".to_owned(),
                    connected: true,
                },
            ],
        };

        let (id, url) = select_discovered_rack(&resp, None).unwrap();
        assert_eq!(id.as_deref(), Some("us-west-1"));
        assert_eq!(url, "https://us-west-1.boxfab.dev");

        let (id, url) = select_discovered_rack(&resp, Some("eu-central-1")).unwrap();
        assert_eq!(id.as_deref(), Some("eu-central-1"));
        assert_eq!(url, "https://eu-central-1.boxfab.dev");

        assert!(select_discovered_rack(&resp, Some("ap-east-1")).is_err());
    }

    #[test]
    fn sse_parser_handles_chunked_crlf_and_status_events() {
        let mut parser = SseParser::default();
        let part1 =
            b": keepalive\r\nevent: log\r\ndata: {\"timestamp_unix\":10,\"stage\":\"build\",";
        let part2 = b"\"line\":\"STEP 1\"}\r\n\r\nevent: status\ndata: {\"status\":\"ready\",\"template_id\":\"tpl_1\",\"duration_ms\":520,\"error\":null}\n\n";
        let mut out = parser.push_bytes(part1).unwrap();
        assert!(out.is_empty());
        out.extend(parser.push_bytes(part2).unwrap());
        out.extend(parser.finish().unwrap());
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], BuildSseEvent::Log(l) if l.line == "STEP 1"));
        assert!(
            matches!(&out[1], BuildSseEvent::Status(s) if s.status == "ready" && s.template_id.as_deref() == Some("tpl_1"))
        );
    }
}
