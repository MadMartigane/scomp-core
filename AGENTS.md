# Repository Guidelines for Coding Agents

## Language Policy (Strict)

All repository artifacts MUST be written in **English**, regardless of the language used in user chat:

- Source code, identifiers, comments, and docstrings
- Scripts, configuration comments, and `justfile` recipes
- CLI output, UI strings, and error/log messages
- Documentation (`README.md`, `AGENTS.md`, `docs/`, etc.)
- Commit messages and pull request titles/descriptions

## Workspace Rust Standards

- **Edition & Safety**: Workspace uses Rust `edition = "2024"`; `[workspace.lints.rust]` sets `unsafe_code = "forbid"` (enforced on both native and `wasm32`) and `unused_must_use = "deny"`.
- **Workspace Clippy Lints**: `[workspace.lints.clippy]` in `Cargo.toml` denies `unwrap_used`, `expect_used`, and `panic` (allowed in tests via `clippy.toml`), plus `todo`, `unimplemented`, `dbg_macro`, `await_holding_lock`, and `mem_forget`. Use safe iteration (`.get()`, `.zip()`) and propagate `Result` errors cleanly.
- **Formatting**: All Rust code must pass `cargo fmt --all --check`.
- **Locked Dependencies**: Use `--locked` for `cargo clippy` and `cargo test`, and do not add unnecessary crate dependencies.

## Admin UI & Design System Rules

All work on `crates/admin-ui/`, `crates/admin-api/src/assets.rs`, or `crates/xtask/` MUST follow the normative specification in [docs/DESIGN_SYSTEM.md](docs/DESIGN_SYSTEM.md):

- **Zero JS/CSS Frameworks**: Pure Rust + `wasm-bindgen`/`web-sys` + vanilla CSS only. No Node.js, npm, or external build tools.
- **Strict CSP**: Preserve `"default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'"`. Never introduce inline `<style>`, `style="..."` attributes, inline `<script>`, `data:` URIs, or external `http://`/`https://` URLs.
- **Tokens-Only CSS**: Define all colors and design primitives inside `@layer tokens { :root { ... } }` in `crates/admin-ui/static/style.css`. Raw color literals (`#...`, `rgb(...)`, `rgba(...)`, `hsl(...)`, `oklch(...)`, etc.) are forbidden outside `@layer tokens`.
- **Mobile-First & Accessible**: Use `@media (min-width: ...)` breakpoints only (never `@media (max-width: ...)`). Maintain WCAG 2.1 AA contrast (`>= 4.5:1`), `:focus-visible` outlines, and `@media (prefers-reduced-motion: reduce)`.
- **Safe DOM Construction**: In `crates/admin-ui/src/lib.rs`, use `set_text_content` and typed DOM helpers only—never `set_inner_html` or `inner_html`. Set `data-label` on every table cell (`<td>`) for mobile stacked cards, and preserve `role`/`aria-live` attributes on `#error` and `.secret-panel`.
- **Static Asset Parity**: Keep `UI_STATIC_FILES` in `crates/xtask/src/main.rs` in exact sync with `crates/admin-ui/static/`.

## Verification & Quality

Before finishing any change, run the mandatory validation suite:

- `just check-ui` (runs `cargo xtask check-ui` to verify CSS tokens, WCAG AA contrast, accessibility, DOM/CSP hygiene, and doc parity)
- `just check` (runs `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo xtask check-ui`, and `cargo test --locked --workspace`)
- `just ci` (adds `cargo xtask dist` to build WASM and package the embedded binary)
- `just deny` (runs `cargo deny --locked check` for dependency advisories, licenses, bans, and sources)
- `just ast-grep` (runs `ast-grep scan` when installed; always invoke `ast-grep`, never `sg`, which is Linux `setgroups`)
- `./scripts/verify.sh fast` / `full` (harness-agnostic verification entrypoint for any agent hook or local shell)
- Optional Git hook activation: `git config core.hooksPath .githooks` (runs `scripts/verify.sh fast` on `pre-commit`)
- `rust-analyzer` MCP: `rust-toolchain.toml` pins the `rust-analyzer` component on `1.100.1`, and `.mcp.json` exposes `rust-analyzer-mcp` over stdio (install `rust-analyzer-mcp` on `PATH` if absent)

Keep `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo xtask check-ui`, and `cargo test --locked --workspace` completely clean with zero warnings.
