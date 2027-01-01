use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event as SseEvent, Sse};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, duplex};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use boxfab_cli::client::BoxFabClient;
use boxfab_cli::config::{ConfigOverrides, RedactedSecret, ResolvedConfig};
use boxfab_cli::terminal::{ShellOptions, run_pty_session_over_io};

const TEST_API_KEY: &str = "fab_live_testkey_0123456789abcdef";
const TEST_TENANT_ID: &str = "01950000-0000-7000-8000-000000000042";

#[derive(Clone)]
struct MockSecret {
    value: String,
    allowed_hosts: Vec<String>,
    header_name: Option<String>,
    version: u32,
}

#[derive(Default)]
struct MockState {
    rack_url: Mutex<String>,
    rack_discovery_hits: AtomicUsize,
    last_create_sandbox: Mutex<Option<Value>>,
    last_scale: Mutex<Option<Value>>,
    last_fork: Mutex<Option<Value>>,
    last_exec: Mutex<Option<Value>>,
    last_write_file: Mutex<Option<Value>>,
    last_create_snapshot: Mutex<Option<Value>>,
    last_build_req: Mutex<Option<Value>>,
    secrets: Mutex<BTreeMap<String, MockSecret>>,
    destroyed_sandboxes: Mutex<Vec<String>>,
    fail_next_build: Mutex<bool>,
}

fn check_bearer(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    let ok = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| h == format!("Bearer {TEST_API_KEY}"));
    if ok {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": { "code": "unauthorized", "message": "invalid bearer token" }
            })),
        ))
    }
}

fn sample_sandbox(id: &str, state: &str, vcpu_milli: u32, mem_mib: u32) -> Value {
    json!({
        "sandbox_id": id,
        "template": "base",
        "state": state,
        "host_id": "worker-01",
        "requested_compute": {
            "vcpu_milli": vcpu_milli,
            "max_vcpus": 8,
            "mem_mib": mem_mib,
            "max_mem_mib": 16384,
            "disk_mib": 8192
        },
        "actual_plugged_mem_mib": mem_mib,
        "placement": "shared",
        "created_at_unix": 1767000000,
        "expires_at_unix": 1767003600,
        "base_url": format!("https://{id}.us-west1.boxfab.dev"),
        "metadata": {}
    })
}

async fn start_mock_servers() -> (String, String, Arc<MockState>) {
    let state = Arc::new(MockState::default());

    let rack_router = Router::new()
        .route(
            "/v1/sandboxes",
            post(mock_create_sandbox).get(mock_list_sandboxes),
        )
        .route(
            "/v1/sandboxes/{id}",
            get(mock_get_sandbox).delete(mock_destroy_sandbox),
        )
        .route("/v1/sandboxes/{id}/scale", post(mock_scale_sandbox))
        .route("/v1/sandboxes/{id}/fork", post(mock_fork_sandbox))
        .route("/v1/sandboxes/{id}/pause", post(mock_pause_sandbox))
        .route("/v1/sandboxes/{id}/resume", post(mock_resume_sandbox))
        .route("/v1/sandboxes/{id}/exec", post(mock_exec_sandbox))
        .route("/v1/sandboxes/{id}/logs", get(mock_logs_sandbox))
        .route("/v1/sandboxes/{id}/ports", post(mock_expose_port))
        .route(
            "/v1/sandboxes/{id}/files",
            get(mock_read_file).put(mock_write_file),
        )
        .route("/v1/sandboxes/{id}/files/list", get(mock_list_files))
        .route("/v1/sandboxes/{id}/terminal", get(mock_terminal_ws))
        .route("/v1/sandboxes/{id}/snapshots", post(mock_create_snapshot))
        .route("/v1/snapshots", get(mock_list_snapshots))
        .route("/v1/snapshots/{id}", delete(mock_delete_snapshot))
        .route("/v1/templates", get(mock_list_templates))
        .route("/v1/templates/{id}", delete(mock_delete_template))
        .route(
            "/v1/templates/builds",
            post(mock_start_build).get(mock_list_builds),
        )
        .route("/v1/templates/builds/{build_id}", get(mock_get_build))
        .route(
            "/v1/templates/builds/{build_id}/logs",
            get(mock_stream_build_logs),
        )
        .with_state(Arc::clone(&state));

    let rack_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rack_addr: SocketAddr = rack_listener.local_addr().unwrap();
    let rack_url = format!("http://{rack_addr}");
    *state.rack_url.lock().unwrap() = rack_url.clone();

    tokio::spawn(async move {
        axum::serve(rack_listener, rack_router).await.unwrap();
    });

    let control_router = Router::new()
        .route("/v1/me", get(mock_get_me))
        .route("/v1/racks", get(mock_discover_racks))
        .route(
            "/v1/tenants/{tenant_id}/secrets",
            get(mock_list_secrets).post(mock_create_secret),
        )
        .route(
            "/v1/tenants/{tenant_id}/secrets/{name}",
            put(mock_rotate_secret).delete(mock_delete_secret),
        )
        .route("/v1/tenants/{tenant_id}/usage", get(mock_get_usage))
        .route("/v1/tenants/{tenant_id}/billing", get(mock_get_billing))
        .route(
            "/.well-known/oauth-protected-resource",
            get(mock_mcp_well_known),
        )
        .with_state(Arc::clone(&state));

    let control_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_addr: SocketAddr = control_listener.local_addr().unwrap();
    let control_url = format!("http://{control_addr}");

    tokio::spawn(async move {
        axum::serve(control_listener, control_router).await.unwrap();
    });

    (control_url, rack_url, state)
}

// ---------------------------------------------------------------------------
// Control Plane Handlers
// ---------------------------------------------------------------------------

async fn mock_get_me(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let rack_url = state.rack_url.lock().unwrap().clone();
    Ok(Json(json!({
        "user_id": "usr_01",
        "email": "ops@acme.ai",
        "roles": ["tenant_admin"],
        "tenants": [
            {
                "id": TEST_TENANT_ID,
                "name": "Acme AI",
                "slug": "acme-ai",
                "kind": "paid",
                "state": "active",
                "billing_mode": "prepaid",
                "racks": [
                    {
                        "rack_id": "us-west1",
                        "endpoint_domain": "us-west1.boxfab.dev",
                        "rack_url": rack_url,
                        "connected": true
                    }
                ]
            }
        ]
    })))
}

async fn mock_discover_racks(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    state.rack_discovery_hits.fetch_add(1, Ordering::SeqCst);
    let rack_url = state.rack_url.lock().unwrap().clone();
    Ok(Json(json!({
        "tenant_id": TEST_TENANT_ID,
        "default_rack_id": "us-west1",
        "default_rack_url": rack_url,
        "racks": [
            {
                "rack_id": "us-west1",
                "endpoint_domain": "us-west1.boxfab.dev",
                "rack_url": rack_url,
                "connected": true
            }
        ]
    })))
}

async fn mock_list_secrets(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let map = state.secrets.lock().unwrap();
    let secrets: Vec<Value> = map
        .iter()
        .map(|(name, sec)| {
            json!({
                "id": "01950000-0000-7000-8000-000000000099",
                "tenant_id": tenant_id,
                "name": name,
                "allowed_hosts": sec.allowed_hosts,
                "header_name": sec.header_name,
                "version": sec.version,
                "created_at": "2026-12-28T10:00:00Z",
                "updated_at": "2026-12-28T12:00:00Z"
            })
        })
        .collect();
    Ok(Json(json!({ "secrets": secrets })))
}

#[derive(Deserialize)]
struct CreateSecretBody {
    name: String,
    value: String,
    allowed_hosts: Vec<String>,
    header_name: Option<String>,
}

async fn mock_create_secret(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(body): Json<CreateSecretBody>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let mut map = state.secrets.lock().unwrap();
    if map.contains_key(&body.name) {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": { "code": "conflict", "message": "secret already exists" }
            })),
        ));
    }
    map.insert(
        body.name.clone(),
        MockSecret {
            value: body.value,
            allowed_hosts: body.allowed_hosts.clone(),
            header_name: body.header_name.clone(),
            version: 1,
        },
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "secret": {
                "id": "01950000-0000-7000-8000-000000000099",
                "tenant_id": tenant_id,
                "name": body.name,
                "allowed_hosts": body.allowed_hosts,
                "header_name": body.header_name,
                "version": 1,
                "created_at": "2026-12-28T10:00:00Z",
                "updated_at": "2026-12-28T10:00:00Z"
            }
        })),
    ))
}

#[derive(Deserialize)]
struct RotateSecretBody {
    value: Option<String>,
    allowed_hosts: Option<Vec<String>>,
    header_name: Option<String>,
}

async fn mock_rotate_secret(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path((tenant_id, name)): Path<(String, String)>,
    Json(body): Json<RotateSecretBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let mut map = state.secrets.lock().unwrap();
    let entry = map.get_mut(&name).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "code": "not_found", "message": "secret not found" } })),
        )
    })?;
    if let Some(v) = body.value {
        entry.value = v;
    }
    if let Some(h) = body.allowed_hosts {
        entry.allowed_hosts = h;
    }
    if body.header_name.is_some() {
        entry.header_name = body.header_name;
    }
    entry.version += 1;
    let updated = entry.clone();
    Ok(Json(json!({
        "secret": {
            "id": "01950000-0000-7000-8000-000000000099",
            "tenant_id": tenant_id,
            "name": name,
            "allowed_hosts": updated.allowed_hosts,
            "header_name": updated.header_name,
            "version": updated.version,
            "created_at": "2026-12-28T10:00:00Z",
            "updated_at": "2026-12-28T13:00:00Z"
        }
    })))
}

async fn mock_delete_secret(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path((_tenant_id, name)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let mut map = state.secrets.lock().unwrap();
    if map.remove(&name).is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "code": "not_found", "message": "secret not found" } })),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct MonthQuery {
    month: Option<String>,
}

async fn mock_get_usage(
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<MonthQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let month = query.month.unwrap_or_else(|| "2027-01".to_owned());
    Ok(Json(json!({
        "tenant_id": tenant_id,
        "month": month,
        "allocated_vcpu_hours": 120.5,
        "consumed_vcpu_hours": 42.25,
        "allocated_mem_gib_hours": 240.0,
        "active_mem_gib_hours": 95.5,
        "storage_gib_months": 12.5,
        "egress_bytes": 52428800,
        "peak_running_sandboxes": 8,
        "peak_paused_sandboxes": 3,
        "shared_usage_usd": "4.44",
        "dedicated_usage_usd": "0.00",
        "dedicated_subscription_usd": "0.00",
        "tier_base_fee_usd": "0.00",
        "estimated_total_usd": "4.44"
    })))
}

async fn mock_get_billing(
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<MonthQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let month = query.month.unwrap_or_else(|| "2027-01".to_owned());
    Ok(Json(json!({
        "tenant_id": tenant_id,
        "month": month,
        "billing_mode": "prepaid",
        "billing_visible": true,
        "shared_usage_usd": "4.44",
        "dedicated_subscription_usd": "0.00",
        "tier_base_fee_usd": "0.00",
        "estimated_month_spend_usd": "4.44",
        "burn_rate_usd_per_day": "0.55",
        "credits": {
            "total_credits_usd": "100.00",
            "accrued_spend_usd": "4.44",
            "remaining_usd": "95.56",
            "utilization_pct": 4.44,
            "alert_state": "ok",
            "billing_hold": false
        }
    })))
}

async fn mock_mcp_well_known() -> Json<Value> {
    Json(json!({
        "resource": "https://mcp.boxfab.io/mcp",
        "authorization_servers": ["https://auth.boxfab.io"],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["openid", "profile", "email"],
        "resource_documentation": "https://docs.boxfab.io/mcp"
    }))
}

// ---------------------------------------------------------------------------
// Rack Data Plane Handlers
// ---------------------------------------------------------------------------

async fn mock_create_sandbox(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_create_sandbox.lock().unwrap() = Some(body.clone());
    let vcpu = body["compute"]["vcpu_milli"].as_u64().unwrap_or(2000) as u32;
    let mem = body["compute"]["mem_mib"].as_u64().unwrap_or(2048) as u32;
    Ok(Json(sample_sandbox("sb_019created", "running", vcpu, mem)))
}

async fn mock_list_sandboxes(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "sandboxes": [sample_sandbox("sb_019created", "running", 2000, 2048)]
    })))
}

async fn mock_get_sandbox(
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(sample_sandbox(&id, "running", 2000, 2048)))
}

async fn mock_destroy_sandbox(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    state.destroyed_sandboxes.lock().unwrap().push(id);
    Ok(StatusCode::NO_CONTENT)
}

async fn mock_scale_sandbox(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_scale.lock().unwrap() = Some(body.clone());
    let vcpu = body["target_vcpu_milli"].as_u64().unwrap_or(4000) as u32;
    let mem = body["target_mem_mib"].as_u64().unwrap_or(4096) as u32;
    Ok(Json(sample_sandbox(&id, "running", vcpu, mem)))
}

async fn mock_fork_sandbox(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_fork.lock().unwrap() = Some(body.clone());
    let count = body["count"].as_u64().unwrap_or(1);
    let branches: Vec<Value> = (1..=count)
        .map(|i| sample_sandbox(&format!("{id}_b{i}"), "running", 2000, 2048))
        .collect();
    Ok(Json(json!({
        "base_checkpoint": {
            "checkpoint_id": "chk_019fork",
            "sandbox_id": id,
            "label": "fork-base",
            "mem_bytes": 67108864,
            "disk_bytes": 16777216,
            "created_at_unix": 1767000100
        },
        "branches": branches
    })))
}

async fn mock_pause_sandbox(
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "checkpoint_id": "chk_019pause",
        "sandbox_id": id,
        "label": "pause",
        "mem_bytes": 33554432,
        "disk_bytes": 8388608,
        "created_at_unix": 1767000200
    })))
}

async fn mock_resume_sandbox(
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(sample_sandbox(&id, "running", 2000, 2048)))
}

async fn mock_exec_sandbox(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_exec.lock().unwrap() = Some(body.clone());
    let cmd = body["command"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("");
    if cmd == "false" {
        return Ok(Json(json!({
            "exit_code": 7,
            "stdout": "",
            "stderr": "command failed\n",
            "duration_ms": 12,
            "truncated": false
        })));
    }
    Ok(Json(json!({
        "exit_code": 0,
        "stdout": "hello from boxfab\n",
        "stderr": "",
        "duration_ms": 15,
        "truncated": false
    })))
}

#[derive(Deserialize)]
struct LogsQuery {
    limit: Option<usize>,
}

async fn mock_logs_sandbox(
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let msg = format!("booted (limit={:?})", query.limit);
    Ok(Json(json!({
        "sandbox_id": id,
        "entries": [
            {
                "timestamp_unix": 1767000001,
                "source": "lifecycle",
                "level": "info",
                "message": msg
            }
        ]
    })))
}

async fn mock_expose_port(
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let port = body["port"].as_u64().unwrap_or(8080);
    Ok(Json(json!({
        "sandbox_id": id,
        "port": port,
        "url": format!("https://{port}-{id}.us-west1.boxfab.dev")
    })))
}

#[derive(Deserialize)]
struct PathQuery {
    path: Option<String>,
}

async fn mock_read_file(
    headers: HeaderMap,
    Path(_id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let p = query
        .path
        .unwrap_or_else(|| "/workspace/hello.txt".to_owned());
    if p.ends_with(".bin") {
        return Ok(Json(json!({
            "path": p,
            "content": BASE64_STANDARD.encode([0u8, 1, 2, 255]),
            "encoding": "base64",
            "truncated": false
        })));
    }
    Ok(Json(json!({
        "path": p,
        "content": "boxfab file payload\n",
        "encoding": "utf8",
        "truncated": false
    })))
}

async fn mock_write_file(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_write_file.lock().unwrap() = Some(body.clone());
    let p = body["path"].as_str().unwrap_or("/workspace/out").to_owned();
    let len = body["content"].as_str().map(str::len).unwrap_or(0);
    Ok(Json(json!({
        "path": p,
        "bytes_written": len
    })))
}

async fn mock_list_files(
    headers: HeaderMap,
    Path(_id): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "path": query.path.unwrap_or_else(|| "/workspace".to_owned()),
        "entries": [
            { "name": "app.py", "is_dir": false, "size_bytes": 128, "mtime_unix": 1767000010 },
            { "name": "src", "is_dir": true, "size_bytes": 0, "mtime_unix": 1767000020 }
        ]
    })))
}

async fn mock_create_snapshot(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_create_snapshot.lock().unwrap() = Some(body.clone());
    let mem_cap = body["memory"].as_bool().unwrap_or(true);
    let name = body["name"].as_str().map(ToOwned::to_owned);
    Ok(Json(json!({
        "snapshot_id": "snap_019warm",
        "tenant_id": TEST_TENANT_ID,
        "source_sandbox_id": id,
        "base_template": "base",
        "name": name,
        "memory_captured": mem_cap,
        "compute": {
            "vcpu_milli": 2000,
            "max_vcpus": 8,
            "mem_mib": 2048,
            "max_mem_mib": 16384,
            "disk_mib": 8192
        },
        "actual_plugged_mem_mib": 2048,
        "host_id": "worker-01",
        "mem_bytes": if mem_cap { 67108864 } else { 0 },
        "disk_bytes": 16777216,
        "created_at_unix": 1767000500
    })))
}

async fn mock_list_snapshots(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "snapshots": [
            {
                "snapshot_id": "snap_019warm",
                "tenant_id": TEST_TENANT_ID,
                "source_sandbox_id": "sb_019created",
                "base_template": "base",
                "name": "warm-cache",
                "memory_captured": true,
                "compute": {
                    "vcpu_milli": 2000,
                    "max_vcpus": 8,
                    "mem_mib": 2048,
                    "max_mem_mib": 16384,
                    "disk_mib": 8192
                },
                "actual_plugged_mem_mib": 2048,
                "host_id": "worker-01",
                "mem_bytes": 67108864,
                "disk_bytes": 16777216,
                "created_at_unix": 1767000500
            }
        ]
    })))
}

async fn mock_delete_snapshot(
    headers: HeaderMap,
    Path(_id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mock_list_templates(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "templates": [
            {
                "template_id": "tpl_base",
                "name": "base",
                "slug": "base",
                "digest": "sha256:abc",
                "erofs_layer_digests": ["sha256:111"],
                "total_erofs_bytes": 104857600,
                "has_warm_snapshot": true,
                "created_at_unix": 1767000000,
                "visibility": "platform",
                "default_vcpu": 2,
                "default_mem_mib": 1024,
                "max_vcpu": 8,
                "max_mem_mib": 32768
            },
            {
                "template_id": "tpl_custom",
                "name": "custom-minimal",
                "slug": "custom-minimal",
                "digest": "sha256:def",
                "erofs_layer_digests": ["sha256:222"],
                "total_erofs_bytes": 52428800,
                "has_warm_snapshot": false,
                "created_at_unix": 1767000100,
                "visibility": "private"
            }
        ]
    })))
}

async fn mock_delete_template(
    headers: HeaderMap,
    Path(_id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mock_start_build(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    *state.last_build_req.lock().unwrap() = Some(body.clone());
    let name = body["name"].as_str().unwrap_or("custom").to_owned();
    Ok(Json(json!({
        "build_id": "bld_019live",
        "template_name": name,
        "template_id": null,
        "visibility": "private",
        "status": "building",
        "started_at_unix": 1767000600,
        "finished_at_unix": null,
        "duration_ms": 0,
        "error": null,
        "logs": []
    })))
}

async fn mock_list_builds(headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    Ok(Json(json!({
        "builds": [
            {
                "build_id": "bld_019live",
                "template_name": "ml-worker",
                "template_id": "tpl_ml_01",
                "visibility": "private",
                "status": "ready",
                "started_at_unix": 1767000600,
                "finished_at_unix": 1767000603,
                "duration_ms": 3100,
                "error": null,
                "logs": []
            }
        ]
    })))
}

async fn mock_get_build(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(build_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let failed = *state.fail_next_build.lock().unwrap();
    if failed {
        return Ok(Json(json!({
            "build_id": build_id,
            "template_name": "broken-tpl",
            "template_id": null,
            "visibility": "private",
            "status": "failed",
            "started_at_unix": 1767000600,
            "finished_at_unix": 1767000602,
            "duration_ms": 1800,
            "error": "RUN exit code 1",
            "logs": []
        })));
    }
    Ok(Json(json!({
        "build_id": build_id,
        "template_name": "ml-worker",
        "template_id": "tpl_ml_01",
        "visibility": "private",
        "status": "ready",
        "started_at_unix": 1767000600,
        "finished_at_unix": 1767000603,
        "duration_ms": 3100,
        "error": null,
        "logs": [
            { "timestamp_unix": 1767000601, "stage": "build", "line": "STEP 1/2: FROM python:3.12-slim" },
            { "timestamp_unix": 1767000602, "stage": "pack", "line": "Packed 2 template layers" }
        ]
    })))
}

async fn mock_stream_build_logs(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    Path(_build_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    check_bearer(&headers)?;
    let failed = *state.fail_next_build.lock().unwrap();
    let (tx, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(16);

    tokio::spawn(async move {
        let _ = tx
            .send(Ok(SseEvent::default().event("log").data(
                json!({
                    "timestamp_unix": 1767000601,
                    "stage": "build",
                    "line": "STEP 1/2: FROM python:3.12-slim"
                })
                .to_string(),
            )))
            .await;

        let _ = tx
            .send(Ok(SseEvent::default().event("log").data(
                json!({
                    "timestamp_unix": 1767000602,
                    "stage": "pack",
                    "line": "Packed 2 template layers"
                })
                .to_string(),
            )))
            .await;

        if failed {
            let _ = tx
                .send(Ok(SseEvent::default().event("status").data(
                    json!({
                        "status": "failed",
                        "template_id": null,
                        "duration_ms": 1800,
                        "error": "RUN exit code 1"
                    })
                    .to_string(),
                )))
                .await;
        } else {
            let _ = tx
                .send(Ok(SseEvent::default().event("status").data(
                    json!({
                        "status": "ready",
                        "template_id": "tpl_ml_01",
                        "duration_ms": 3100,
                        "error": null
                    })
                    .to_string(),
                )))
                .await;
        }
    });

    Ok(Sse::new(ReceiverStream::new(rx)))
}

// ---------------------------------------------------------------------------
// Mock WebSocket PTY Handler (mirrors the BoxFab PTY WebSocket protocol)
// ---------------------------------------------------------------------------

async fn mock_terminal_ws(
    Path(sandbox_id): Path<String>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_mock_terminal(socket, sandbox_id))
}

async fn handle_mock_terminal(mut socket: WebSocket, sandbox_id: String) {
    let first = match socket.recv().await {
        Some(Ok(WsMessage::Text(txt))) => txt.to_string(),
        _ => return,
    };
    let parsed: Value = match serde_json::from_str(&first) {
        Ok(v) => v,
        Err(_) => return,
    };
    if parsed["type"] != "auth" || parsed["token"] != TEST_API_KEY {
        let _ = socket
            .send(WsMessage::Text(
                json!({ "type": "error", "message": "invalid terminal token" })
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = socket.send(WsMessage::Close(None)).await;
        return;
    }

    let mut cols = parsed["cols"].as_u64().unwrap_or(80) as u16;
    let mut rows = parsed["rows"].as_u64().unwrap_or(24) as u16;

    let _ = socket
        .send(WsMessage::Text(
            json!({
                "type": "ready",
                "sandbox_id": sandbox_id,
                "cols": cols,
                "rows": rows
            })
            .to_string()
            .into(),
        ))
        .await;

    let mut line_buf = String::new();
    while let Some(Ok(msg)) = socket.recv().await {
        let WsMessage::Text(text) = msg else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        match frame["type"].as_str() {
            Some("resize") => {
                cols = frame["cols"].as_u64().unwrap_or(80) as u16;
                rows = frame["rows"].as_u64().unwrap_or(24) as u16;
            }
            Some("input") => {
                let b64 = frame["data_b64"].as_str().unwrap_or("");
                let bytes = BASE64_STANDARD.decode(b64.as_bytes()).unwrap_or_default();
                let s = String::from_utf8_lossy(&bytes);
                for ch in s.chars() {
                    if ch == '\n' || ch == '\r' {
                        let cmd = line_buf.trim().to_owned();
                        line_buf.clear();
                        if cmd == "stty size" {
                            let resp = format!("{rows} {cols}\n");
                            let _ = socket
                                .send(WsMessage::Text(
                                    json!({
                                        "type": "output",
                                        "data_b64": BASE64_STANDARD.encode(resp.as_bytes())
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        } else if let Some(rest) = cmd.strip_prefix("echo ") {
                            let resp = format!("{rest}\n");
                            let _ = socket
                                .send(WsMessage::Text(
                                    json!({
                                        "type": "output",
                                        "data_b64": BASE64_STANDARD.encode(resp.as_bytes())
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        } else if cmd == "exit" {
                            let _ = socket
                                .send(WsMessage::Text(
                                    json!({ "type": "exit", "exit_code": 0 }).to_string().into(),
                                ))
                                .await;
                            return;
                        } else if let Some(code_str) = cmd.strip_prefix("exit ") {
                            let code = code_str.trim().parse::<i32>().unwrap_or(0);
                            let _ = socket
                                .send(WsMessage::Text(
                                    json!({ "type": "exit", "exit_code": code })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            return;
                        }
                    } else {
                        line_buf.push(ch);
                    }
                }
            }
            _ => {}
        }
    }
}

fn boxfab_cmd(config_dir: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_boxfab"));
    cmd.env_remove("BOXFAB_API_KEY")
        .env_remove("BOXFAB_RACK_URL")
        .env_remove("BOXFAB_CONTROL_URL")
        .env_remove("BOXFAB_RACK_ID")
        .env_remove("BOXFAB_TENANT_ID")
        .env("BOXFAB_CONFIG_DIR", config_dir);
    cmd
}

// ---------------------------------------------------------------------------
// End-to-End Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_login_status_logout_and_one_time_rack_discovery() {
    let (control_url, rack_url, state) = start_mock_servers().await;
    let cfg_dir = tempfile::tempdir().unwrap();

    // 1. Login via --api-key-stdin
    let mut child = boxfab_cmd(cfg_dir.path())
        .args([
            "auth",
            "login",
            "--api-key-stdin",
            "--control-url",
            &control_url,
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{TEST_API_KEY}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(!stdout.contains(TEST_API_KEY), "must never echo raw key");
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["authenticated"], true);
    assert_eq!(parsed["workspace_name"], "Acme AI");
    assert_eq!(parsed["tenant_id"], TEST_TENANT_ID);
    assert_eq!(parsed["default_rack_url"], rack_url);

    // Check credentials file permissions on Unix.
    let creds_path = cfg_dir.path().join("credentials.json");
    assert!(creds_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. Subsequent rack calls reuse cached default_rack_url from credentials.json (zero extra /v1/racks hits!)
    let hits_before = state.rack_discovery_hits.load(Ordering::SeqCst);
    let list_out = boxfab_cmd(cfg_dir.path())
        .args(["sandbox", "list", "--json"])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    assert_eq!(
        state.rack_discovery_hits.load(Ordering::SeqCst),
        hits_before
    );

    // 3. Direct client with BOXFAB_API_KEY only performs one-time /v1/racks discovery across multiple calls.
    let empty_dir = tempfile::tempdir().unwrap();
    let resolved = ResolvedConfig::load(&ConfigOverrides {
        api_key: Some(TEST_API_KEY.to_owned()),
        control_url: Some(control_url.clone()),
        config_dir: Some(empty_dir.path().to_path_buf()),
        ..Default::default()
    })
    .unwrap();
    let client = BoxFabClient::new(resolved).unwrap();
    let hits_start = state.rack_discovery_hits.load(Ordering::SeqCst);
    let _ = client.list_sandboxes(None).await.unwrap();
    let _ = client.list_templates(None).await.unwrap();
    assert_eq!(
        state.rack_discovery_hits.load(Ordering::SeqCst),
        hits_start + 1,
        "rack discovery must happen exactly once per client"
    );

    // 4. Direct BOXFAB_RACK_URL fast path makes zero control-plane discovery calls.
    let hits_direct = state.rack_discovery_hits.load(Ordering::SeqCst);
    let direct_out = boxfab_cmd(empty_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["sbx", "list", "--json"])
        .output()
        .unwrap();
    assert!(direct_out.status.success());
    assert_eq!(
        state.rack_discovery_hits.load(Ordering::SeqCst),
        hits_direct
    );

    // 5. auth status
    let status_out = boxfab_cmd(cfg_dir.path())
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["auth_source"], "credentials file");
    assert_eq!(status_json["workspace_slug"], "acme-ai");

    // 6. auth logout
    let logout_out = boxfab_cmd(cfg_dir.path())
        .args(["auth", "logout", "--json"])
        .output()
        .unwrap();
    assert!(logout_out.status.success());
    assert!(!creds_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_crud_scale_fork_files_exec_and_snapshots() {
    let (_control_url, rack_url, state) = start_mock_servers().await;
    let cfg_dir = tempfile::tempdir().unwrap();

    // Create sandbox with compute, egress, allow-domain, secret binding, and env
    let create_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sandbox",
            "create",
            "--template",
            "agent-claude",
            "--vcpu",
            "4",
            "--mem",
            "4096",
            "--max-vcpu",
            "16",
            "--max-mem",
            "32768",
            "--ttl",
            "1800",
            "--egress",
            "ai_apis",
            "--allow-domain",
            "mcp.context7.com",
            "--secret",
            "OPENAI_API_KEY=api.openai.com,*.openai.com",
            "--env",
            "MODE=eval",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        create_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let sent_create = state.last_create_sandbox.lock().unwrap().clone().unwrap();
    assert_eq!(sent_create["template"], "agent-claude");
    assert_eq!(sent_create["compute"]["vcpu_milli"], 4000);
    assert_eq!(sent_create["compute"]["max_vcpus"], 16);
    assert_eq!(sent_create["compute"]["mem_mib"], 4096);
    assert_eq!(sent_create["compute"]["max_mem_mib"], 32768);
    assert_eq!(sent_create["ttl_seconds"], 1800);
    assert_eq!(sent_create["egress"]["preset"], "ai_apis");
    assert_eq!(
        sent_create["egress"]["allow_domains"],
        json!(["mcp.context7.com"])
    );
    assert_eq!(sent_create["secrets"][0]["env_var"], "OPENAI_API_KEY");
    assert_eq!(
        sent_create["secrets"][0]["allowed_hosts"],
        json!(["api.openai.com", "*.openai.com"])
    );

    // Scale live
    let scale_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "scale",
            "sb_019created",
            "--vcpu",
            "8",
            "--mem",
            "8192",
            "--sync-guest-cpus",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(scale_out.status.success());
    let sent_scale = state.last_scale.lock().unwrap().clone().unwrap();
    assert_eq!(sent_scale["target_vcpu_milli"], 8000);
    assert_eq!(sent_scale["target_mem_mib"], 8192);
    assert_eq!(sent_scale["sync_guest_cpus"], true);

    // Fork 2 branches with --name
    let fork_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "fork",
            "sb_019created",
            "--count",
            "2",
            "--name",
            "trial",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(fork_out.status.success());
    let sent_fork = state.last_fork.lock().unwrap().clone().unwrap();
    assert_eq!(sent_fork["count"], 2);
    assert_eq!(
        sent_fork["branch_env_overrides"][0]["BOXFAB_BRANCH_NAME"],
        "trial-1"
    );
    assert_eq!(
        sent_fork["branch_env_overrides"][1]["BOXFAB_BRANCH_NAME"],
        "trial-2"
    );

    // Pause, resume, logs, expose
    for args in [
        vec!["sbx", "pause", "sb_019created", "--json"],
        vec!["sbx", "resume", "sb_019created", "--json"],
        vec!["sbx", "logs", "sb_019created", "--tail", "25", "--json"],
        vec!["sbx", "expose", "sb_019created", "8080", "--json"],
    ] {
        let out = boxfab_cmd(cfg_dir.path())
            .env("BOXFAB_API_KEY", TEST_API_KEY)
            .env("BOXFAB_RACK_URL", &rack_url)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
    }

    // Exec success and non-zero exit propagation
    let exec_ok = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "exec",
            "sb_019created",
            "--cwd",
            "/workspace",
            "--timeout",
            "30",
            "--",
            "echo",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(exec_ok.status.success());
    assert_eq!(
        String::from_utf8_lossy(&exec_ok.stdout),
        "hello from boxfab\n"
    );

    let exec_fail = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["sbx", "exec", "sb_019created", "--", "false"])
        .output()
        .unwrap();
    assert_eq!(exec_fail.status.code(), Some(7));

    // Files ls, write (binary + mode), read (base64 to --out), rm
    let bin_src = cfg_dir.path().join("blob.bin");
    fs::write(&bin_src, [0u8, 1, 2, 255]).unwrap();
    let write_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "files",
            "write",
            "sb_019created",
            "/workspace/blob.bin",
            "--from",
            bin_src.to_str().unwrap(),
            "--mode",
            "0755",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(write_out.status.success());
    let sent_write = state.last_write_file.lock().unwrap().clone().unwrap();
    assert_eq!(sent_write["encoding"], "base64");
    assert_eq!(sent_write["mode"], 0o755);

    let bin_dst = cfg_dir.path().join("downloaded.bin");
    let read_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "files",
            "read",
            "sb_019created",
            "/workspace/blob.bin",
            "--out",
            bin_dst.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(read_out.status.success());
    assert_eq!(fs::read(&bin_dst).unwrap(), vec![0u8, 1, 2, 255]);

    let rm_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sbx",
            "files",
            "rm",
            "sb_019created",
            "/workspace/blob.bin",
            "-r",
            "-f",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rm_out.status.success());
    let sent_rm_exec = state.last_exec.lock().unwrap().clone().unwrap();
    assert_eq!(
        sent_rm_exec["command"],
        json!(["rm", "-r", "-f", "--", "/workspace/blob.bin"])
    );

    // Snapshots create (--no-memory), list, delete
    let snap_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "snap",
            "create",
            "sb_019created",
            "--name",
            "disk-only-snap",
            "--no-memory",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(snap_out.status.success());
    let sent_snap = state.last_create_snapshot.lock().unwrap().clone().unwrap();
    assert_eq!(sent_snap["name"], "disk-only-snap");
    assert_eq!(sent_snap["memory"], false);

    // Multi-destroy
    let destroy_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["sbx", "rm", "sb_1", "sb_2", "--json"])
        .output()
        .unwrap();
    assert!(destroy_out.status.success());
    assert_eq!(
        *state.destroyed_sandboxes.lock().unwrap(),
        vec!["sb_1".to_owned(), "sb_2".to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn template_build_streams_live_sse_logs_and_handles_failure() {
    let (_control_url, rack_url, state) = start_mock_servers().await;
    let cfg_dir = tempfile::tempdir().unwrap();
    let dockerfile_path = cfg_dir.path().join("Dockerfile");
    fs::write(
        &dockerfile_path,
        "FROM python:3.12-slim\nRUN pip install httpx\n",
    )
    .unwrap();

    // 1. Live SSE Dockerfile build with explicit compute defaults & ceilings
    let build_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "templates",
            "build",
            "--slug",
            "ml-worker",
            "-f",
            dockerfile_path.to_str().unwrap(),
            "--default-vcpu",
            "4",
            "--default-mem-mib",
            "2048",
            "--max-vcpu",
            "16",
            "--max-mem-mib",
            "32768",
            "--egress",
            "ai_apis",
        ])
        .output()
        .unwrap();
    assert!(
        build_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&build_out.stdout);
    assert!(stdout.contains("[build] STEP 1/2: FROM python:3.12-slim"));
    assert!(stdout.contains("[pack] Packed 2 template layers"));
    assert!(stdout.contains("tpl_ml_01"));

    let sent = state.last_build_req.lock().unwrap().clone().unwrap();
    assert_eq!(sent["name"], "ml-worker");
    assert_eq!(sent["source_type"], "dockerfile");
    assert_eq!(sent["default_vcpu"], 4);
    assert_eq!(sent["default_mem_mib"], 2048);
    assert_eq!(sent["max_vcpu"], 16);
    assert_eq!(sent["max_mem_mib"], 32768);
    assert_eq!(sent["egress_preset"], "ai_apis");

    // 2. OCI image build with --no-follow omits unset compute defaults
    let oci_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "tpl",
            "build",
            "--slug",
            "rust-ci",
            "--image",
            "rust:1.86-slim-trixie",
            "--no-follow",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(oci_out.status.success());
    let sent_oci = state.last_build_req.lock().unwrap().clone().unwrap();
    assert_eq!(sent_oci["source_type"], "oci_image");
    assert_eq!(sent_oci["oci_image_ref"], "rust:1.86-slim-trixie");
    let oci_obj = sent_oci.as_object().unwrap();
    assert!(!oci_obj.contains_key("default_vcpu"));
    assert!(!oci_obj.contains_key("default_mem_mib"));
    assert!(!oci_obj.contains_key("max_vcpu"));
    assert!(!oci_obj.contains_key("max_mem_mib"));

    // 3. `templates list` renders default compute in human table and preserves fields in --json
    let list_human = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["templates", "list"])
        .output()
        .unwrap();
    assert!(list_human.status.success());
    let list_stdout = String::from_utf8_lossy(&list_human.stdout);
    assert!(list_stdout.contains("COMPUTE"));
    assert!(list_stdout.contains("2 vCPU / 1024 MiB"));
    assert!(list_stdout.contains("max 8 vCPU / 32768 MiB"));

    let list_json_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["templates", "list", "--json"])
        .output()
        .unwrap();
    assert!(list_json_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_json_out.stdout).unwrap();
    assert_eq!(list_json["templates"][0]["default_vcpu"], 2);
    assert_eq!(list_json["templates"][0]["default_mem_mib"], 1024);
    assert_eq!(list_json["templates"][0]["max_vcpu"], 8);
    assert_eq!(list_json["templates"][0]["max_mem_mib"], 32768);

    // 4. Failed SSE build returns non-zero exit code
    *state.fail_next_build.lock().unwrap() = true;
    let fail_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "tpl",
            "build",
            "--slug",
            "broken-tpl",
            "--image",
            "alpine:3.21",
        ])
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    assert!(String::from_utf8_lossy(&fail_out.stderr).contains("RUN exit code 1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_pty_handshake_io_resize_and_exit_code() {
    let (_control_url, rack_url, _state) = start_mock_servers().await;

    // 1. Direct async PTY driver test exercising live resize frame + stty size reflection + exit code
    let (mut input_writer, input_reader) = duplex(1024);
    let (output_writer, mut output_reader) = duplex(4096);
    let (resize_tx, resize_rx) = mpsc::channel(4);

    let url_clone = rack_url.clone();
    let pty_handle = tokio::spawn(async move {
        run_pty_session_over_io(
            &url_clone,
            &RedactedSecret::new(TEST_API_KEY),
            "sb_pty_test",
            80,
            24,
            ShellOptions::default(),
            input_reader,
            output_writer,
            resize_rx,
        )
        .await
    });

    // Send resize event before querying stty size
    resize_tx.send((132, 42)).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    input_writer
        .write_all(b"stty size\necho pty-ok\nexit 5\n")
        .await
        .unwrap();
    drop(input_writer);

    let exit_code = pty_handle.await.unwrap().unwrap();
    assert_eq!(exit_code, 5);

    let mut captured = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut output_reader, &mut captured)
        .await
        .unwrap();
    let out_str = String::from_utf8_lossy(&captured);
    assert!(
        out_str.contains("42 132"),
        "expected resized dims, got: {out_str:?}"
    );
    assert!(
        out_str.contains("pty-ok"),
        "expected echo output, got: {out_str:?}"
    );

    // 2. Unauthorized WebSocket token fails cleanly
    let (_iw, ir) = duplex(64);
    let (ow, _or) = duplex(64);
    let (_rtx, rrx) = mpsc::channel(1);
    let bad = run_pty_session_over_io(
        &rack_url,
        &RedactedSecret::new("fab_live_wrong_key"),
        "sb_pty_test",
        80,
        24,
        ShellOptions::default(),
        ir,
        ow,
        rrx,
    )
    .await;
    assert!(bad.is_err());
    assert!(
        bad.unwrap_err()
            .to_string()
            .contains("invalid terminal token")
    );

    // 3. Full CLI binary piped `boxfab sandbox shell` test
    let cfg_dir = tempfile::tempdir().unwrap();
    let mut child = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args([
            "sandbox",
            "shell",
            "sb_pty_cli",
            "--cols",
            "100",
            "--rows",
            "30",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"stty size\nexit 0\n")
        .unwrap();
    let cli_out = child.wait_with_output().unwrap();
    assert!(
        cli_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    assert!(String::from_utf8_lossy(&cli_out.stdout).contains("30 100"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_upsert_never_echoes_and_usage_shows_hybrid_billing() {
    let (control_url, _rack_url, _state) = start_mock_servers().await;
    let cfg_dir = tempfile::tempdir().unwrap();
    let raw_secret = "sk-super-secret-do-not-echo-98765";

    // 1. Set secret (create -> v1)
    let mut child = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_CONTROL_URL", &control_url)
        .args([
            "secrets",
            "set",
            "OPENAI_API_KEY",
            "--allowed-host",
            "api.openai.com,*.openai.com",
            "--header",
            "Authorization",
            "--value-stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{raw_secret}\n").as_bytes())
        .unwrap();
    let set_out = child.wait_with_output().unwrap();
    assert!(set_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&set_out.stdout),
        String::from_utf8_lossy(&set_out.stderr)
    );
    assert!(
        !combined.contains(raw_secret),
        "secret value must never be echoed"
    );
    assert!(combined.contains("OPENAI_API_KEY"));
    assert!(combined.contains("v1"));

    // 2. Setting same secret again automatically rotates via PUT -> v2
    let mut child2 = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_CONTROL_URL", &control_url)
        .args([
            "secrets",
            "set",
            "OPENAI_API_KEY",
            "--allowed-host",
            "api.openai.com",
            "--value-stdin",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"sk-rotated-value\n")
        .unwrap();
    let rot_out = child2.wait_with_output().unwrap();
    assert!(rot_out.status.success());
    let rot_str = String::from_utf8(rot_out.stdout).unwrap();
    assert!(!rot_str.contains("sk-rotated-value"));
    let rot_json: Value = serde_json::from_str(&rot_str).unwrap();
    assert_eq!(rot_json["rotated"], true);
    assert_eq!(rot_json["secret"]["version"], 2);

    // 3. List and delete secret
    let list_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_CONTROL_URL", &control_url)
        .args(["secrets", "list", "--json"])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["secrets"][0]["name"], "OPENAI_API_KEY");

    let del_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_CONTROL_URL", &control_url)
        .args(["secrets", "delete", "OPENAI_API_KEY", "--json"])
        .output()
        .unwrap();
    assert!(del_out.status.success());

    // 4. Usage report
    let usage_out = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_CONTROL_URL", &control_url)
        .args(["usage", "--month", "2027-01"])
        .output()
        .unwrap();
    assert!(usage_out.status.success());
    let usage_str = String::from_utf8_lossy(&usage_out.stdout);
    assert!(usage_str.contains("42.2500 vCPU-hours"));
    assert!(usage_str.contains("120.5000 vCPU-hours"));
    assert!(usage_str.contains("$4.44 USD"));
    assert!(usage_str.contains("$95.56 / $100.00"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_install_merges_json_and_toml_atomically_and_checks_status() {
    let (control_url, _rack_url, _state) = start_mock_servers().await;
    let tmp = tempfile::tempdir().unwrap();

    // 1. JSON merge preserves existing MCP server (Cursor)
    let cursor_cfg = tmp.path().join("cursor_mcp.json");
    fs::write(
        &cursor_cfg,
        r#"{"mcpServers":{"existing":{"command":"node","args":["server.js"]}}}"#,
    )
    .unwrap();
    let out = boxfab_cmd(tmp.path())
        .args([
            "mcp",
            "install",
            "cursor",
            "--mode",
            "oauth",
            "--config-path",
            cursor_cfg.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let written: Value = serde_json::from_str(&fs::read_to_string(&cursor_cfg).unwrap()).unwrap();
    assert_eq!(written["mcpServers"]["existing"]["command"], "node");
    assert_eq!(
        written["mcpServers"]["boxfab"]["url"],
        "https://mcp.boxfab.io/mcp"
    );

    // 2. TOML merge preserves existing comments and entries (Codex)
    let codex_cfg = tmp.path().join("codex.toml");
    fs::write(
        &codex_cfg,
        "# Keep my comment\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\nurl = \"https://other.example/mcp\"\n",
    )
    .unwrap();
    let codex_out = boxfab_cmd(tmp.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .args([
            "mcp",
            "install",
            "codex",
            "--mode",
            "api-key",
            "--config-path",
            codex_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(codex_out.status.success());
    let codex_text = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_text.contains("# Keep my comment"));
    assert!(codex_text.contains("[mcp_servers.other]"));
    assert!(codex_text.contains("[mcp_servers.boxfab]"));
    assert!(codex_text.contains("https://mcp.boxfab.io/mcp"));
    assert!(codex_text.contains(&format!("Bearer {TEST_API_KEY}")));

    // 3. Dry-run leaves disk untouched (Claude Code)
    let claude_cfg = tmp.path().join("claude.json");
    let dry_out = boxfab_cmd(tmp.path())
        .args([
            "mcp",
            "install",
            "claude-code",
            "--mode",
            "stdio",
            "--dry-run",
            "--config-path",
            claude_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(dry_out.status.success());
    assert!(!claude_cfg.exists());
    assert!(String::from_utf8_lossy(&dry_out.stdout).contains("@boxfab/mcp"));

    // 4. mcp status hits /.well-known/oauth-protected-resource
    let status_out = boxfab_cmd(tmp.path())
        .args(["mcp", "status", "--mcp-url", &control_url, "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["reachable"], true);
    assert_eq!(
        status_json["metadata"]["resource"],
        "https://mcp.boxfab.io/mcp"
    );

    // 5. All remaining MCP clients (antigravity, vscode, windsurf) install cleanly
    for (client_name, container_key, url_key) in [
        ("antigravity", "mcpServers", "serverUrl"),
        ("vscode", "servers", "url"),
        ("windsurf", "mcpServers", "serverUrl"),
    ] {
        let cfg = tmp.path().join(format!("{client_name}.json"));
        let res = boxfab_cmd(tmp.path())
            .args([
                "mcp",
                "install",
                client_name,
                "--mode",
                "oauth",
                "--config-path",
                cfg.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            res.status.success(),
            "{client_name} failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(
            parsed[container_key]["boxfab"][url_key],
            "https://mcp.boxfab.io/mcp"
        );
    }

    // 6. Corrupted JSON config is never silently clobbered
    let bad_cfg = tmp.path().join("broken.json");
    fs::write(&bad_cfg, "{ not valid json").unwrap();
    let bad_out = boxfab_cmd(tmp.path())
        .args([
            "mcp",
            "install",
            "cursor",
            "--config-path",
            bad_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    assert_eq!(fs::read_to_string(&bad_cfg).unwrap(), "{ not valid json");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_create_with_shell_and_remaining_list_get_delete_endpoints() {
    let (_control_url, rack_url, _state) = start_mock_servers().await;
    let cfg_dir = tempfile::tempdir().unwrap();

    // 1. `sandbox create --shell` creates sandbox and immediately attaches WS PTY
    let mut child = boxfab_cmd(cfg_dir.path())
        .env("BOXFAB_API_KEY", TEST_API_KEY)
        .env("BOXFAB_RACK_URL", &rack_url)
        .args(["sandbox", "create", "--template", "base", "--shell"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"echo attached-on-create\nexit 0\n")
        .unwrap();
    let shell_out = child.wait_with_output().unwrap();
    assert!(
        shell_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&shell_out.stderr)
    );
    assert!(String::from_utf8_lossy(&shell_out.stdout).contains("attached-on-create"));

    // 2. Remaining get/list/delete commands (human & json)
    for args in [
        vec!["sbx", "get", "sb_019created"],
        vec!["sbx", "files", "ls", "sb_019created", "/workspace"],
        vec!["snap", "list"],
        vec!["snap", "delete", "snap_019warm", "--json"],
        vec!["tpl", "list"],
        vec!["tpl", "builds"],
        vec!["tpl", "delete", "tpl_ml_01", "--json"],
    ] {
        let out = boxfab_cmd(cfg_dir.path())
            .env("BOXFAB_API_KEY", TEST_API_KEY)
            .env("BOXFAB_RACK_URL", &rack_url)
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "args {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
