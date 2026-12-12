set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# Interactive initialization (required before the first `just dev`, safe to re-run anytime)
init:
    ./scripts/init.sh

# Verify that `just init` has been run
[private]
require-init:
    @if [ ! -f scomp.toml ]; then \
        echo "Error: scomp.toml is missing. Run 'just init' first." >&2; \
        exit 1; \
    fi

# Build the embedded WASM UI if missing
[private]
ensure-ui:
    @if [ ! -f target/admin-ui-dist/index.html ]; then \
        echo "WASM UI missing — building via 'cargo xtask dist'..."; \
        cargo xtask dist; \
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

# Build the standalone release binary with the embedded WASM UI
dist:
    cargo xtask dist

# Run lint, UI guardrails, and tests quickly
check: lint check-ui test

# Run all CI checks locally (lint + check-ui + test + dist)
ci: lint check-ui test dist
