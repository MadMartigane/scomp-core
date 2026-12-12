set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# Interactively initialize or update scomp.toml
init:
    @bash scripts/init.sh

# Start the MCP HTTP server and Admin UI in dev mode
dev:
    @if [[ ! -f scomp.toml ]]; then \
        echo "Error: scomp.toml is missing. Run 'just init' first." >&2; \
        exit 1; \
    fi
    @if ! python3 -c 'import sys, tomllib; d = tomllib.load(open("scomp.toml", "rb")); sys.exit(0 if d.get("admin", {}).get("password_hash") else 1)'; then \
        echo "Error: admin.password_hash is missing or empty in scomp.toml. Run 'just init'." >&2; \
        exit 1; \
    fi
    @if [[ ! -f target/admin-ui-dist/index.html ]]; then \
        echo "WASM UI missing in target/admin-ui-dist/ -> running 'cargo xtask dist'..."; \
        cargo xtask dist; \
    fi
    SCOMP_LOG="${SCOMP_LOG:-debug}" cargo run -p scomp-core -- serve --config scomp.toml

# Start the MCP server in stdio mode
stdio:
    @if [[ ! -f scomp.toml ]]; then \
        echo "Error: scomp.toml is missing. Run 'just init' first." >&2; \
        exit 1; \
    fi
    cargo run -p scomp-core -- stdio --config scomp.toml

# Run all workspace tests
test:
    cargo test --workspace

# Check formatting and Clippy (zero warnings)
lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

# Format all Rust code
fmt:
    cargo fmt --all

# Build the WASM UI and standalone binary in target/dist/scomp-core
dist:
    cargo xtask dist

# Run lint and all tests (local CI equivalent)
check: lint test
