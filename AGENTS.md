# Repository Guidelines for Coding Agents

## Language Policy (Strict)

All repository artifacts MUST be written in **English**, regardless of the language used in user chat:

- Source code, identifiers, comments, and docstrings
- Scripts, configuration comments, and `justfile` recipes
- CLI output, UI strings, and error/log messages
- Documentation (`README.md`, `AGENTS.md`, etc.)
- Commit messages and pull request titles/descriptions

## Verification & Quality

Before finishing any change:

- Run `just check` (`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, and `cargo test --locked --workspace`).
- Run `just ci` (adds `cargo xtask dist`) when changing UI, WASM, or build/packaging configuration.
- Keep `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` completely clean with zero warnings.
