# Repository Guidelines for Coding Agents

## Language Policy (Strict)

All repository artifacts MUST be written in **English**, regardless of chat language: code, identifiers, comments, scripts, `justfile`, CLI/UI/log strings, docs, commit messages, and PRs.

## Workspace Rust Standards

- **Edition & Safety**: Rust `edition = "2024"`; `[workspace.lints.rust]` sets `unsafe_code = "forbid"` (native and `wasm32`) and `unused_must_use = "deny"`.
- **Clippy Lints**: `[workspace.lints.clippy]` in `Cargo.toml` denies `unwrap_used`, `expect_used`, and `panic` (allowed in tests via `clippy.toml`), plus `todo`, `unimplemented`, `dbg_macro`, `await_holding_lock`, and `mem_forget`. Use `.get()`/`.zip()` and propagate `Result` cleanly.
- **Formatting & Lockfile**: Pass `cargo fmt --all --check`, use `--locked` for `cargo clippy` and `cargo test`, and avoid unnecessary crate dependencies.

## Domain Rules Index

| Domain / Paths | Document | When to read |
| :--- | :--- | :--- |
| Architecture, ACP bridge, storage, replay & trust model (`crates/acp-bridge/`, `crates/storage/`, `crates/server-core/`, `crates/mcp-workbench/`) | [docs/rules/architecture.md](docs/rules/architecture.md) | Read before adding storage, caching, fallback logic, harness protocol emulation, or multi-client task isolation. |
| Admin UI, static assets & UI guardrails (`crates/admin-ui/`, `crates/admin-api/src/assets.rs`, `crates/xtask/`) | [docs/DESIGN_SYSTEM.md](docs/DESIGN_SYSTEM.md) | Read before editing Admin UI CSS, DOM/WASM, CSP, static assets, or `cargo xtask check-ui`. |

## Command Entry Point Policy (Strict)

**`just` is the single entry point for all repo operations.** Every command an operator or agent might run MUST have a corresponding `just` recipe in the `justfile`. Do not document or use bare `cargo xtask <subcommand>`, `cargo run -p <crate>`, `./scripts/<script>.sh`, or direct binary invocations as the primary interface — wrap them in a `just` recipe instead. When adding a new tool, script, or subcommand, add its `just` recipe in the same change. Internal/implementation-detail commands may be marked `[private]` in the justfile but must still be reachable through `just`.

## Verification & Quality

- `just check-ui` — runs `cargo xtask check-ui` (CSS tokens, WCAG AA contrast, accessibility, DOM/CSP hygiene, doc parity)
- `just check` — runs `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo xtask check-ui`, and `cargo test --locked --workspace`
- `just ci` — adds `cargo deny --locked check` and `cargo xtask dist` (WASM build and embedded binary packaging)
- `just deny` — runs `cargo deny --locked check` (dependency advisories, licenses, bans, sources)
- `just verify fast` / `just verify full` — harness-agnostic verification entrypoint for any agent hook or local shell (wraps `scripts/verify.sh`)
- `just hash-password` — hashes a password for `admin.password_hash` (wraps `scomp-core hash-password`)
- `just config-init` — creates or updates `scomp.toml` (wraps `scomp-core init`)
- Optional Git hook: `git config core.hooksPath .githooks` (runs `scripts/verify.sh fast` on `pre-commit`)
- `rust-analyzer` — `rust-toolchain.toml` pins `rust-analyzer` on `1.100.1` (MCP server wiring is deferred until a canonical upstream package/version is standardized)
