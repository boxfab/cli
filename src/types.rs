use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Control Plane Wire Types (`https://api.boxfab.io/v1`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantRackEndpoint {
    pub rack_id: String,
    pub endpoint_domain: String,
    #[serde(default)]
    pub rack_url: Option<String>,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantSummary {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub kind: String,
    pub state: String,
    pub billing_mode: String,
    #[serde(default)]
    pub racks: Vec<TenantRackEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeResponse {
    pub user_id: String,
    pub email: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub tenants: Vec<TenantSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RackDiscoveryEntry {
    pub rack_id: String,
    pub endpoint_domain: String,
    pub rack_url: String,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RackDiscoveryResponse {
    pub tenant_id: String,
    #[serde(default)]
    pub default_rack_id: Option<String>,
    #[serde(default)]
    pub default_rack_url: Option<String>,
    #[serde(default)]
    pub racks: Vec<RackDiscoveryEntry>,
}

/// Metadata-only representation of a write-only tenant secret (secret values are never returned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantSecretMetadata {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub header_name: Option<String>,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ListSecretsEnvelope {
    Wrapped { secrets: Vec<TenantSecretMetadata> },
    Bare(Vec<TenantSecretMetadata>),
}

impl ListSecretsEnvelope {
    pub fn into_secrets(self) -> Vec<TenantSecretMetadata> {
        match self {
            Self::Wrapped { secrets } => secrets,
            Self::Bare(secrets) => secrets,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum SecretResponseEnvelope {
    Wrapped { secret: TenantSecretMetadata },
    Bare(TenantSecretMetadata),
}

impl SecretResponseEnvelope {
    pub fn into_secret(self) -> TenantSecretMetadata {
        match self {
            Self::Wrapped { secret } => secret,
            Self::Bare(secret) => secret,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct CreateTenantSecretRequest {
    pub name: String,
    pub value: String,
    pub allowed_hosts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
}

impl std::fmt::Debug for CreateTenantSecretRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateTenantSecretRequest")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .field("allowed_hosts", &self.allowed_hosts)
            .field("header_name", &self.header_name)
            .finish()
    }
}

#[derive(Clone, Serialize)]
pub struct UpdateTenantSecretRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
}

impl std::fmt::Debug for UpdateTenantSecretRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateTenantSecretRequest")
            .field("value", &self.value.as_ref().map(|_| "[REDACTED]"))
            .field("allowed_hosts", &self.allowed_hosts)
            .field("header_name", &self.header_name)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TenantUsageReport {
    pub tenant_id: String,
    pub month: String,
    pub allocated_vcpu_hours: f64,
    pub consumed_vcpu_hours: f64,
    pub allocated_mem_gib_hours: f64,
    pub active_mem_gib_hours: f64,
    pub storage_gib_months: f64,
    pub egress_bytes: u64,
    pub peak_running_sandboxes: u32,
    pub peak_paused_sandboxes: u32,
    pub shared_usage_usd: String,
    pub dedicated_usage_usd: String,
    pub dedicated_subscription_usd: String,
    pub tier_base_fee_usd: String,
    pub estimated_total_usd: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreditBalanceSummary {
    pub total_credits_usd: String,
    pub accrued_spend_usd: String,
    pub remaining_usd: String,
    pub utilization_pct: f64,
    pub alert_state: String,
    pub billing_hold: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TenantBillingReport {
    pub tenant_id: String,
    pub month: String,
    pub billing_mode: String,
    pub billing_visible: bool,
    pub shared_usage_usd: String,
    pub dedicated_subscription_usd: String,
    pub tier_base_fee_usd: String,
    pub estimated_month_spend_usd: String,
    pub burn_rate_usd_per_day: String,
    #[serde(default)]
    pub credits: Option<CreditBalanceSummary>,
}

// ---------------------------------------------------------------------------
// Rack Data Plane Native API Wire Types (`boxfab.v1`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputeSpec {
    pub vcpu_milli: u32,
    pub max_vcpus: u32,
    pub mem_mib: u32,
    pub max_mem_mib: u32,
    #[serde(default)]
    pub disk_mib: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialComputeSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcpu_milli: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_vcpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_mib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_mem_mib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<u32>,
}

impl PartialComputeSpec {
    pub fn is_empty(&self) -> bool {
        self.vcpu_milli.is_none()
            && self.max_vcpus.is_none()
            && self.mem_mib.is_none()
            && self.max_mem_mib.is_none()
            && self.disk_mib.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_domains: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretBinding {
    pub env_var: String,
    pub secret_ref: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSandboxRequest {
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute: Option<PartialComputeSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default)]
    pub auto_pause: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<EgressConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sandbox {
    pub sandbox_id: String,
    pub template: String,
    pub state: String,
    pub host_id: String,
    pub requested_compute: ComputeSpec,
    pub actual_plugged_mem_mib: u32,
    pub placement: String,
    pub created_at_unix: i64,
    pub expires_at_unix: i64,
    pub base_url: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSandboxesResponse {
    #[serde(default)]
    pub sandboxes: Vec<Sandbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaleSandboxRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_vcpu_milli: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_mem_mib: Option<u32>,
    #[serde(default)]
    pub sync_guest_cpus: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub checkpoint_id: String,
    pub sandbox_id: String,
    pub label: String,
    pub mem_bytes: u64,
    pub disk_bytes: u64,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSandboxRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute_override: Option<ComputeSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkSandboxRequest {
    pub count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branch_env_overrides: Vec<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkSandboxResponse {
    pub base_checkpoint: Checkpoint,
    #[serde(default)]
    pub branches: Vec<Sandbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLogEntry {
    pub timestamp_unix: i64,
    pub source: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLogsResponse {
    pub sandbox_id: String,
    #[serde(default)]
    pub entries: Vec<SandboxLogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposePortRequest {
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposePortResponse {
    pub sandbox_id: String,
    pub port: u16,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFileResponse {
    pub path: String,
    pub content: String,
    pub encoding: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFileRequest {
    pub path: String,
    pub content: String,
    pub encoding: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFileResponse {
    pub path: String,
    pub bytes_written: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListEntry {
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub mtime_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesResponse {
    pub path: String,
    #[serde(default)]
    pub entries: Vec<FileListEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSnapshotRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub memory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSnapshot {
    pub snapshot_id: String,
    pub tenant_id: String,
    pub source_sandbox_id: String,
    pub base_template: String,
    #[serde(default)]
    pub name: Option<String>,
    pub memory_captured: bool,
    pub compute: ComputeSpec,
    pub actual_plugged_mem_mib: u32,
    pub host_id: String,
    pub mem_bytes: u64,
    pub disk_bytes: u64,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSnapshotsResponse {
    #[serde(default)]
    pub snapshots: Vec<SandboxSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub template_id: String,
    pub name: String,
    pub digest: String,
    #[serde(default)]
    pub erofs_layer_digests: Vec<String>,
    pub total_erofs_bytes: u64,
    pub has_warm_snapshot: bool,
    pub created_at_unix: i64,
    #[serde(default)]
    pub visibility: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub version_digest: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub total_size_bytes: Option<u64>,
    #[serde(default)]
    pub cpu_profile: Option<String>,
    #[serde(default)]
    pub prewarm_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vcpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mem_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vcpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mem_mib: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTemplatesResponse {
    #[serde(default)]
    pub templates: Vec<Template>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source_type", rename_all = "snake_case")]
pub enum TemplateSource {
    OciImage { oci_image_ref: String },
    Dockerfile { dockerfile: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildTemplateRequest {
    pub name: String,
    #[serde(flatten)]
    pub source: TemplateSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready_command: Option<String>,
    #[serde(default)]
    pub wait_for_warm_snapshot: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vcpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mem_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_vcpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mem_mib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_preset: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildLogLine {
    pub timestamp_unix: i64,
    pub stage: String,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStatusEvent {
    pub status: String,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateBuild {
    pub build_id: String,
    pub template_name: String,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub visibility: String,
    pub status: String,
    pub started_at_unix: i64,
    #[serde(default)]
    pub finished_at_unix: Option<i64>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub logs: Vec<BuildLogLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTemplateBuildsResponse {
    #[serde(default)]
    pub builds: Vec<TemplateBuild>,
}

/// Server-Sent Event frame emitted by `GET /v1/templates/builds/{build_id}/logs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildSseEvent {
    Log(BuildLogLine),
    Status(BuildStatusEvent),
}

// ---------------------------------------------------------------------------
// Hosted MCP Discovery Wire Types (`https://mcp.boxfab.io`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthProtectedResourceMetadata {
    pub resource: String,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub bearer_methods_supported: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub resource_documentation: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{BuildTemplateRequest, Template, TemplateSource};

    #[test]
    fn build_template_request_omits_unset_compute_fields() {
        let req = BuildTemplateRequest {
            name: "ml-worker".to_owned(),
            source: TemplateSource::OciImage {
                oci_image_ref: "python:3.12-slim".to_owned(),
            },
            ready_command: None,
            wait_for_warm_snapshot: false,
            visibility: None,
            default_vcpu: None,
            default_mem_mib: None,
            max_vcpu: None,
            max_mem_mib: None,
            egress_preset: None,
        };

        let value: Value = serde_json::to_value(&req).unwrap();
        let obj = value.as_object().unwrap();
        assert_eq!(obj.get("name"), Some(&json!("ml-worker")));
        assert_eq!(obj.get("source_type"), Some(&json!("oci_image")));
        assert_eq!(obj.get("oci_image_ref"), Some(&json!("python:3.12-slim")));
        assert!(!obj.contains_key("default_vcpu"));
        assert!(!obj.contains_key("default_mem_mib"));
        assert!(!obj.contains_key("max_vcpu"));
        assert!(!obj.contains_key("max_mem_mib"));
    }

    #[test]
    fn build_template_request_serializes_exact_compute_keys_when_set() {
        let req = BuildTemplateRequest {
            name: "ml-worker".to_owned(),
            source: TemplateSource::Dockerfile {
                dockerfile: "FROM python:3.12-slim\n".to_owned(),
            },
            ready_command: None,
            wait_for_warm_snapshot: true,
            visibility: Some("private".to_owned()),
            default_vcpu: Some(4),
            default_mem_mib: Some(2048),
            max_vcpu: Some(16),
            max_mem_mib: Some(32768),
            egress_preset: Some("ai_apis".to_owned()),
        };

        let value: Value = serde_json::to_value(&req).unwrap();
        assert_eq!(value["default_vcpu"], json!(4));
        assert_eq!(value["default_mem_mib"], json!(2048));
        assert_eq!(value["max_vcpu"], json!(16));
        assert_eq!(value["max_mem_mib"], json!(32768));
    }

    #[test]
    fn template_deserializes_with_and_without_compute_defaults() {
        let with_compute: Template = serde_json::from_value(json!({
            "template_id": "tpl_base",
            "name": "base",
            "digest": "sha256:abc",
            "total_erofs_bytes": 1024,
            "has_warm_snapshot": true,
            "created_at_unix": 1767000000,
            "visibility": "platform",
            "default_vcpu": 2,
            "default_mem_mib": 1024,
            "max_vcpu": 8,
            "max_mem_mib": 32768
        }))
        .unwrap();
        assert_eq!(with_compute.default_vcpu, Some(2));
        assert_eq!(with_compute.default_mem_mib, Some(1024));
        assert_eq!(with_compute.max_vcpu, Some(8));
        assert_eq!(with_compute.max_mem_mib, Some(32768));

        let roundtrip: Value = serde_json::to_value(&with_compute).unwrap();
        assert_eq!(roundtrip["default_vcpu"], json!(2));
        assert_eq!(roundtrip["default_mem_mib"], json!(1024));
        assert_eq!(roundtrip["max_vcpu"], json!(8));
        assert_eq!(roundtrip["max_mem_mib"], json!(32768));

        let without_compute: Template = serde_json::from_value(json!({
            "template_id": "tpl_minimal",
            "name": "minimal",
            "digest": "sha256:def",
            "total_erofs_bytes": 512,
            "has_warm_snapshot": false,
            "created_at_unix": 1767000000
        }))
        .unwrap();
        assert_eq!(without_compute.default_vcpu, None);
        assert_eq!(without_compute.default_mem_mib, None);
        assert_eq!(without_compute.max_vcpu, None);
        assert_eq!(without_compute.max_mem_mib, None);
    }
}
