#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

usage() {
    echo "Usage: $0 [fast|--fast|full|--full]" >&2
}

if [ "$#" -gt 1 ]; then
    usage
    exit 2
fi

MODE="${1:-fast}"
case "$MODE" in
    fast|--fast)
        MODE="fast"
        ;;
    full|--full)
        MODE="full"
        ;;
    *)
        usage
        exit 2
        ;;
esac

run_cargo_deny() {
    if command -v cargo-deny >/dev/null 2>&1; then
        cargo deny --locked check
    else
        echo "verify: error: cargo-deny is not installed (required in full mode for dependency policy checks)" >&2
        exit 1
    fi
}

case "$MODE" in
    fast)
        cargo fmt --all --check
        ;;
    full)
        # Runs format, clippy, check-ui, test, and deny; omits `cargo xtask dist`
        # release packaging, which `just ci` and GitHub CI run.
        cargo fmt --all --check
        cargo clippy --locked --workspace --all-targets -- -D warnings
        cargo xtask check-ui
        cargo test --locked --workspace
        run_cargo_deny
        ;;
esac
