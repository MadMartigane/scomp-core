set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# Interactively initialize or update scomp.toml
init:
    @bash scripts/init.sh

_require-config:
    @if [[ ! -f scomp.toml ]]; then \
        echo "Error: scomp.toml is missing. Run 'just init' first." >&2; \
        exit 1; \
    fi

# Start the MCP HTTP server and Admin UI in dev mode
dev: _require-config
    @if [[ ! -f target/admin-ui-dist/index.html ]]; then \
        echo "WASM UI missing in target/admin-ui-dist/ -> running 'cargo xtask dist'..."; \
        cargo xtask dist; \
    fi
    SCOMP_LOG="${SCOMP_LOG:-debug}" cargo run -p scomp-core -- serve --config scomp.toml

# Start the MCP server in stdio mode
stdio: _require-config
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
