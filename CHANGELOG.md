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
- New `assistant.turn_idle_timeout_secs` configuration key (env
  `SCOMP_TURN_IDLE_TIMEOUT_SECS`, default 600 s): the ACP turn /
  session-load idle timeout, rearmed on every sign of life from the harness
  and always bounded by the global cap (`assistant.turn_timeout_secs`).

### Changed

- `assistant/` renamed to `workspace/` (tracked content migrated via `git mv`;
  one-time runtime migration available in `just init`).
- Default `assistant.workdir` changed from `"assistant"` to `"workspace"`;
  example configs updated.
- `deploy.sh` syncs `workspace/` with runtime-dir exclusions
  (`--exclude='/harnesses' --exclude='/memory' --exclude='/projects'`).
- ACP turn and session-load deadlines are now **dual**:
  `assistant.turn_timeout_secs` is reinterpreted as an absolute **global
  cap** on total duration (default raised 600 → 3600 s), while a new idle
  timeout (see Added) cuts the turn after a configurable silence. Every
  routed session update rearms the idle deadline — including updates
  **dropped on channel saturation**, counted via an activity marker
  incremented before `try_send` — and replayed items do the same for
  `session/load`. Timeout errors are now distinct per cause
  (`HarnessError::TimedOut` / `HarnessError::LoadTimedOut` with
  `TimeoutCause::{Idle, Cap}` and per-cause messages). Per-harness overrides
  now exist for **both** parameters (SQLite column `turn_idle_timeout_secs`,
  Admin API, Admin UI form; write-time validation rejects `idle > cap`, and
  resolution clamps with a warning). The terminal task retention TTL now
  derives from the **cap** (`cap + tasks.retention_margin_secs`, default
  300 s). Legacy global configs with an explicit cap below 600 s and no
  `turn_idle_timeout_secs` key are **rejected at load** (`must be at most
  assistant.turn_timeout_secs`); operators must add an idle key `<= cap` or
  raise the cap. mcp-workbench-generated sandbox TOMLs now emit
  `turn_idle_timeout_secs` equal to the cap (behavior-preserving).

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
