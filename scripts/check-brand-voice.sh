#!/usr/bin/env bash
set -euo pipefail

# Generic public hygiene & secret guard for the public BoxFab CLI repository.
# Detailed internal-term and infrastructure audits run strictly from private tooling.
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

for forbidden in AGENTS.md CLAUDE.md; do
  if [ -e "$forbidden" ]; then
    echo "ERROR: Internal contributor doc must not be published: $forbidden" >&2
    exit 1
  fi
done

TARGETS=(
  "Cargo.toml"
  "README.md"
  "LICENSE"
  "src"
  "tests"
  "npm"
  "packaging"
  ".github"
)

if grep -rnEi 'clean[- ]room|legacy fork|/v1/admin/|/admin/' "${TARGETS[@]}"; then
  echo "ERROR: Disallowed internal phrasing or operator route detected above." >&2
  exit 1
fi

if grep -rnE '(fab_(live|test)_[A-Za-z0-9]{32,}|sk_(live|test)_[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]+\.[0-9]+)' "${TARGETS[@]}"; then
  echo "ERROR: Potential credential or private network address detected above." >&2
  exit 1
fi

echo "Public hygiene check passed cleanly."
