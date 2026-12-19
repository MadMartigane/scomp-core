# Repository Guidelines for Coding Agents

## Language Policy (Strict)

All repository artifacts MUST be written in **English**, regardless of chat language: code, identifiers, comments, scripts, `justfile`, CLI/UI/log strings, docs, commit messages, and PRs.

## Workspace Rust Standards

- **Edition & Safety**: Rust `edition = "2024"`, `#![forbid(unsafe_code)]`.
- **Clippy Lints**: `Cargo.toml` denies `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, and `dbg_macro` outside `#[cfg(test)]`. Use `.get()`/`.zip()` and propagate `Result` cleanly.
- **Formatting & Lockfile**: Pass `cargo fmt --all --check`, use `--locked` for `cargo clippy` and `cargo test`, and avoid unnecessary crate dependencies.

## Domain Rules Index

| Domain / Paths | Document | When to read |
| :--- | :--- | :--- |
| Architecture, ACP bridge, storage & replay (`crates/acp-bridge/`, `crates/storage/`, `crates/server-core/`, `crates/mcp-workbench/`) | [docs/rules/architecture.md](docs/rules/architecture.md) | Read before adding storage, caching, fallback logic, or harness protocol emulation. |
| Admin UI, static assets & UI guardrails (`crates/admin-ui/`, `crates/admin-api/src/assets.rs`, `crates/xtask/`) | [docs/DESIGN_SYSTEM.md](docs/DESIGN_SYSTEM.md) | Read before editing Admin UI CSS, DOM/WASM, CSP, static assets, or `cargo xtask check-ui`. |

## Verification & Quality

- `just check-ui` — runs `cargo xtask check-ui` (CSS tokens, WCAG AA contrast, accessibility, DOM/CSP hygiene, doc parity)
- `just check` — runs `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo xtask check-ui`, and `cargo test --locked --workspace`
- `just ci` — adds `cargo xtask dist` (WASM build and embedded binary packaging)
