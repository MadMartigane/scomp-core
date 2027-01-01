set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# Interactive workspace initialization: harness detection, config checkouts, SQLite seed, Holocron setup; safe to re-run
[positional-arguments]
init *ARGS:
    cargo xtask init "$@"

# Verify that the configuration file exists (created by `just config-init`)
[private]
require-init:
    @if [ ! -f scomp.toml ]; then \
        echo "Error: scomp.toml is missing. Run 'just config-init' to create the config file (or 'just init' for workspace setup)." >&2; \
        exit 1; \
    fi

# Build the embedded WASM UI if missing or stale
[private]
ensure-ui:
    @if [ ! -f target/admin-ui-dist/index.html ] || \
        [ -n "$(find crates/admin-ui/src crates/admin-ui/static crates/admin-ui/Cargo.toml -type f -newer target/admin-ui-dist/index.html 2>/dev/null)" ]; then \
        echo "WASM UI missing or stale — building via 'cargo xtask ui'..."; \
        cargo xtask ui; \
    fi

# Start the server in development mode (MCP HTTP + Admin UI)
dev: require-init ensure-ui
    SCOMP_LOG="${SCOMP_LOG:-debug}" cargo run --locked -p scomp-core -- --config scomp.toml serve

# Start the MCP server in stdio mode
stdio: require-init
    cargo run --locked -p scomp-core -- --config scomp.toml stdio

# Run all workspace tests (unit, integration, concurrency, E2E)
test:
    cargo test --locked --workspace

# Check formatting and Clippy lints (same strict level as CI)
lint:
    cargo fmt --all --check
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Verify Admin UI guardrails (CSS tokens, WCAG AA contrast, accessibility, CSP)
check-ui:
    cargo xtask check-ui

# Format the entire workspace with rustfmt
fmt:
    cargo fmt --all

# Build only the embedded WASM Admin UI bundle
ui:
    cargo xtask ui

# Build the standalone release binary with the embedded WASM UI
dist:
    cargo xtask dist

# Deploy to production on main (runs checks, bumps version, builds dist, syncs /opt/scomp-core, restarts systemd)
prod *ARGS:
    ./scripts/deploy.sh {{ARGS}}

# Print the current workspace version
version:
    cargo xtask version

# Bump the workspace version (major|minor|patch|X.Y.Z) and regenerate Cargo.lock
[positional-arguments]
bump TARGET:
    cargo xtask bump "$1"

# Run lint, UI guardrails, and tests quickly
check: lint check-ui test

# Run all CI checks locally (lint + check-ui + deny + test + dist)
ci: lint check-ui deny test dist

# Check dependency advisories, licenses, bans, and sources
deny:
    cargo deny --locked check

# Run harness-agnostic verification (fast|full) — wraps scripts/verify.sh
[positional-arguments]
verify MODE="fast":
    ./scripts/verify.sh "$1"

# Hash a password for admin.password_hash — wraps scomp-core hash-password
hash-password:
    cargo run --locked -q -p scomp-core -- hash-password

# Create or update the scomp.toml config file — wraps scomp-core init
[positional-arguments]
config-init *ARGS:
    cargo run --locked -q -p scomp-core -- init "$@"

# Update dependencies in Cargo.lock to the latest SemVer-compatible versions (respects pins in Cargo.toml)
update:
    cargo update

# Build the scomp-core and fake-acp-agent binaries required by the MCP Client Simulator
[private]
ensure-dev-bins:
    cargo build --locked -p scomp-core --bin scomp-core -p scomp-e2e --bin fake-acp-agent

# Start the dev MCP Client Simulator web UI
workbench *ARGS: ensure-dev-bins
    cargo run --locked -p scomp-mcp-workbench -- serve {{ARGS}}

# Start Real Server (scomp-core) and the MCP Client Simulator web UI together
dev-all *ARGS: require-init ensure-ui ensure-dev-bins
    #!/usr/bin/env bash
    set -euo pipefail
    target_dir="${CARGO_TARGET_DIR:-target}"
    cargo build --locked -p scomp-mcp-workbench --bin scomp-mcp-workbench
    SCOMP_LOG="${SCOMP_LOG:-debug}" "${target_dir}/debug/scomp-core" --config scomp.toml serve &
    server_pid=$!
    cleanup() {
        if kill -0 "$server_pid" 2>/dev/null; then
            kill "$server_pid" 2>/dev/null || true
            wait "$server_pid" 2>/dev/null || true
        fi
    }
    trap cleanup EXIT INT TERM
    "${target_dir}/debug/scomp-mcp-workbench" serve --config scomp.toml {{ARGS}}

# Start the MCP Client Simulator web UI with Fake Agent (fake-acp-agent)
box *ARGS: ensure-dev-bins
    cargo run --locked -p scomp-mcp-workbench -- serve --sandbox-fake {{ARGS}}

# Run automated MCP verification scenarios from the CLI
verify-mcp *ARGS: ensure-dev-bins
    cargo run --locked -p scomp-mcp-workbench -- verify {{ARGS}}

# Run a single async task (kind="ask") via the MCP Client Simulator CLI
mcp-ask *ARGS: ensure-dev-bins
    cargo run --locked -p scomp-mcp-workbench -- ask {{ARGS}}

# Check OAuth discovery documents on a running server (MCP listener)
oauth-discovery BASE="http://127.0.0.1:8787":
    curl -fsS "{{BASE}}/.well-known/oauth-protected-resource"
    curl -fsS "{{BASE}}/.well-known/oauth-authorization-server"
