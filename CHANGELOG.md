# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Vibe harness support (`vibe-acp`): added to the `SUPPORTED_HARNESS_COMMANDS`
  allowlist and seeded via migration `0008_seed_vibe_harness.sql` (env
  isolation through `VIBE_HOME`, with a `__VIBE_HOME_PENDING_INIT__`
  placeholder until `just init` runs).
- `just init`: interactive Rust initializer orchestrating harness
  detection, config checkouts (agy-config, omp-config, vibe-config,
  holocron), SQLite seeding, and Holocron setup.
- OMP harness support: `just init` clones `omp-config` into
  `harnesses/omp` (repo URL overridable via `SCOMP_INIT_OMP_REPO`) and
  isolates it through `HOME=<workspace>/harnesses/omp-home` with a
  `.omp -> ../omp` symlink; the service `PATH` gains `/home/mad/.bun/bin`
  so non-interactive service startups find the Bun-installed `omp`.
- `workspace/` layout: tracked seed content (`AGENTS.md`, `.agents/`) plus the
  runtime directories `projects/`, `harnesses/`, `memory/` created by
  `just init`, with documented directory roles in `workspace/AGENTS.md`.
- `docs/DECISIONS.md`: architectural decisions record (D1-D19, P1-P9).
- Read-only runtime status: new `GET /api/runtime/status` admin endpoint
  (wait-free, O(1) snapshot of the active harness and the active-task
  counter) and a dedicated admin UI "Runtime Status" section refreshed by
  6 s in-place polling, with active harness/runtime counters and
  config-only labels for non-instantiated harnesses.
- OAuth 2.1 authorization server + resource server support on the MCP
  endpoint for Gemini web/mobile clients: RFC 9728/8414 discovery,
  RFC 7591 dynamic client registration, PKCE S256 only, refresh token
  rotation with reuse detection, RFC 8707 resource indicators and RFC 9207
  issuer identification, the `[oauth]` configuration section, and the
  `just oauth-discovery` recipe.

### Changed

- `assistant/` renamed to `workspace/` (tracked content migrated via `git mv`;
  one-time runtime migration available in `just init`).
- Default `assistant.workdir` changed from `"assistant"` to `"workspace"`;
  example configs updated.
- `deploy.sh` syncs `workspace/` with runtime-dir exclusions
  (`--exclude='/harnesses' --exclude='/memory' --exclude='/projects'`).

### Removed

- `scripts/init.sh`: superseded by `just init` (the script was
  non-functional against the current CLI).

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
