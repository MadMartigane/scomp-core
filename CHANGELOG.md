# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0]

### Added

- Initial workspace baseline: the `scomp-core` MCP server binary, exposing the
  `ask_assistant` tool over stdio and Streamable HTTP.
- ACP bridge (`scomp-acp-bridge`): the `Harness` trait and the ACP client used
  to drive agent harnesses (Antigravity `agy` by default, or `omp`).
- SQLite storage (`scomp-storage`) for memory, conversations, and API tokens.
- Admin UI: embedded WASM interface (`scomp-admin-ui`) with an Axum admin API
  (`scomp-admin-api`), Argon2 password authentication, and API tokens, all
  served from the single `scomp-core` binary.
- Developer tooling: `cargo xtask dist` release builds with the embedded WASM
  UI, and end-to-end tests with a fake ACP agent (`scomp-e2e`).

[Unreleased]: https://github.com/MadMartigane/scomp-core/compare/a684653a82b4487e31cb3e1b20b43ffba99968dc...HEAD
[0.1.0]: https://github.com/MadMartigane/scomp-core/tree/a684653a82b4487e31cb3e1b20b43ffba99968dc
