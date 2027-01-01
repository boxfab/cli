# BoxFab CLI (`boxfab`)

Official command-line interface for **BoxFab** — bare-metal microVM sandboxes built for AI agents
and untrusted code execution.

- **Sub-second warm boots & `<100 ms` memory-snapshot branching (`fork`)**
- **Live vertical compute scaling (`scale`)** without restarting running sandboxes
- **Interactive raw-mode WebSocket PTY (`shell`)** with full terminal resize handling
- **Zero-secret guest RAM** via host-side egress secret injection (`secrets`)
- **Curated AI & package egress firewalls** (`packages`, `ai_apis`, `web`, `deny`, `open`)
- **Fast layered `Dockerfile` / OCI template builds** with live streaming SSE build logs
- **Transparent hybrid consumed + provisioned vCPU billing (`usage`)**
- **One-command MCP installer (`mcp install`)** for Claude Code, Cursor, Codex, Antigravity, VS Code, and Windsurf

---

## Installation

### npm / npx (downloads & verifies the native binary via SHA-256)

```bash
npm install -g @boxfab/cli
# or run directly:
npx -y @boxfab/cli --help
```

### Homebrew (macOS & Linux)

```bash
brew install boxfab/tap/boxfab
```

### Build from source (Rust)

```bash
cargo install --path .
```

---

## Quick Start

### 1. Authenticate

```bash
# Interactive sign-in (opens https://console.boxfab.io/keys and prompts with masked input)
boxfab auth login

# Or authenticate non-interactively with an API key
echo "$BOXFAB_API_KEY" | boxfab auth login --api-key-stdin

# Inspect active workspace, tenant ID, and leased racks
boxfab auth status
```

Credentials are stored locally at `~/.config/boxfab/credentials.json` with `0600` permissions on
Unix. You can also override credentials per invocation with `BOXFAB_API_KEY`, `BOXFAB_CONTROL_URL`
(default `https://api.boxfab.io`), `BOXFAB_RACK_ID`, or `BOXFAB_RACK_URL` (direct rack fast path).

### 2. Launch, Scale, Fork, and Attach to Sandboxes

```bash
# Boot a sandbox and immediately open an interactive terminal shell
boxfab sandbox create --template base --vcpu 2 --mem 2048 --egress packages --shell

# Execute a command inside a running sandbox
boxfab sbx exec sb_019... -- python3 -c "print('hello from boxfab')"

# Attach a raw-mode interactive PTY shell to an existing sandbox
boxfab sbx shell sb_019...

# Live-scale compute without restarting the VM
boxfab sbx scale sb_019... --vcpu 8 --mem 8192 --sync-guest-cpus

# Fork 4 parallel copy-on-write branches instantaneously
boxfab sbx fork sb_019... --count 4 --name eval-branch

# Pause, resume, inspect logs, expose ports, and transfer files
boxfab sbx pause sb_019...
boxfab sbx resume sb_019...
boxfab sbx logs sb_019... --tail 50
boxfab sbx expose sb_019... 8080
boxfab sbx files write sb_019... /workspace/app.py --from ./app.py
boxfab sbx files read sb_019... /workspace/app.py
boxfab sbx files ls sb_019... /workspace
boxfab sbx files rm sb_019... /workspace/app.py
boxfab sbx destroy sb_019...
```

### 3. Reusable Snapshots & Custom Layered Templates

```bash
# Capture a reusable live memory + disk snapshot
boxfab snapshot create sb_019... --name warm-repo-cache
boxfab snapshot list
boxfab sandbox create --template warm-repo-cache

# Build a custom template from a Dockerfile or OCI image with live streaming SSE build logs
boxfab template build --slug ml-worker -f ./Dockerfile --default-vcpu 4 --default-mem-mib 4096 --max-vcpu 16 --max-mem-mib 32768 --egress ai_apis
boxfab template build --slug rust-ci --image rust:1.86-slim-trixie
boxfab template builds
```

### 4. Host-Injected Secrets & Usage Transparency

```bash
# Store a write-only secret injected at the host egress proxy (never enters guest RAM)
boxfab secrets set OPENAI_API_KEY --allowed-host api.openai.com --header Authorization
boxfab secrets list

# View monthly consumed & provisioned vCPU-hours, RAM, storage, and estimated USD
boxfab usage
boxfab usage --month 2027-01 --json
```

### 5. One-Command MCP Client Setup

Connect any AI coding client to BoxFab's hosted OAuth 2.1 MCP server (`https://mcp.boxfab.io/mcp`)
without clobbering existing MCP servers:

```bash
boxfab mcp install claude-code
boxfab mcp install cursor
boxfab mcp install codex
boxfab mcp install antigravity
boxfab mcp install vscode
boxfab mcp install windsurf

# Preview changes without writing to disk
boxfab mcp install codex --mode oauth --dry-run

# Verify hosted MCP discovery health
boxfab mcp status
```

---

## Automation & JSON Output

Every command supports `--json` for deterministic machine-readable output:

```bash
boxfab sandbox list --json
boxfab usage --json
boxfab auth status --json
```

---

## Development & Verification

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
node --test npm/boxfab-cli/test/launcher.test.mjs
```

## License

MIT — see [LICENSE](./LICENSE).
