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

run_ast_grep() {
    if command -v ast-grep >/dev/null 2>&1; then
        ast-grep scan
    else
        echo "verify: warning: ast-grep is not installed; skipping structural scan (do not invoke 'sg', which is Linux setgroups)" >&2
    fi
}

run_cargo_deny() {
    if command -v cargo-deny >/dev/null 2>&1; then
        cargo deny --locked check
    else
        echo "verify: warning: cargo-deny is not installed; skipping dependency policy check" >&2
    fi
}

case "$MODE" in
    fast)
        cargo fmt --all --check
        run_ast_grep
        ;;
    full)
        cargo fmt --all --check
        cargo clippy --locked --workspace --all-targets -- -D warnings
        cargo xtask check-ui
        cargo test --locked --workspace
        run_cargo_deny
        run_ast_grep
        ;;
esac
