# Implementation Plan: Scomp Core V1, standalone MCP server in Rust driving ACP harnesses

## Summary
Build Scomp Core V1 on `develop`: a Cargo workspace whose single binary `scomp-core` lets any MCP client ask the user's personal assistant an open question through one tool, `ask_assistant`, over stdio or Streamable HTTP. Scomp Core forwards the question unchanged to an agent harness it drives over ACP (`omp acp`, or `agy acp`), keeps conversations resumable by `conversation_id`, gives the harness a shared SQLite memory through an internal MCP server, and serves an embedded WASM admin UI for API tokens, memory and conversations. The user gets a tested, clippy-clean repository whose `cargo xtask dist` produces one self-contained binary.

### Task order
Wave 1: T1 Cargo workspace, toolchain pin, lints, xtask alias and GitHub Actions CI
Wave 1: T6 English README, example config, assistant workdir (`AGENTS.md`, `.agents/skills` link) and the example `scomp-memory` skill
Wave 2: T2 Storage crate: SQLite WAL, `user_version` migrations, memory, conversations, hashed API tokens, concurrency test
Wave 2: T3 ACP bridge crate: `Harness` trait and the lazy, single-process ACP client harness with resume, permission default and timeout cancel
Wave 2: T4 Admin UI crate: wasm-bindgen and web-sys single page, no framework
Wave 2: T5 xtask crate: `cargo xtask dist` (UI build, bindgen, wasm-opt, release binary)
Wave 3: T7 Admin API crate: Axum routes, Argon2 login, in-memory sessions, token lifecycle, embedded UI
Wave 4: T8 Server core crate: config and `SCOMP_*` overrides, CLI, public `ask_assistant` server, internal memory MCP server, HTTP auth and Origin checks
Wave 5: T9 End-to-end crate: deterministic fake ACP agent and the nine end-to-end tests

### Session decisions
- Base branch `main`, work branch `develop`, local repo `~/workspace/scomp-core`; LICENSE stays as is, README and .gitignore may change (source: session decisions, card approach step 1).
- Workers call `~/.cargo/bin/cargo`; toolchain rustup stable 1.100.1 with clippy, rustfmt and `wasm32-unknown-unknown`; crates.io reachable (source: user message "OK pour rustup, installe-le").
- gcc, sqlite3, wasm-opt (binaryen 108), gh, omp 19.4.11 and agy 1.5.29 are installed; no Node or npm in the build chain (source: user messages).
- Skills are internal to the harness, in Agent Skills form; Scomp Core has no skills engine; `skills/` holds one example skill (source: user; brief:23-24, brief:52).
- One macro MCP tool in V1: `ask_assistant {question, conversation_id?} -> {answer, conversation_id}`; no skill-to-tool mapping (source: user; brief:53).
- ACP everywhere: Scomp Core is an ACP client of `omp acp` (target 1) and `agy acp` (target 2), both in V1; no headless mode, the trait keeps it possible (source: user; brief:54, brief:58).
- Security belongs to the harness; `scomp.toml` only holds the default answer to `session/request_permission`, default reject (source: user; brief:55).
- ACP v1 through the official `agent-client-protocol` SDK; MCP through `rmcp` 3.x; rusqlite `bundled` in WAL; Argon2 admin password; wasm-bindgen UI embedded with rust-embed (source: brief:59-85).
- Tests use a deterministic fake ACP agent built in the repo; no test depends on a real harness or the network; no `session/prompt` is ever sent to a real harness during planning or tests (source: session decisions).
- Do not commit or push; the coordinator commits on `develop` (source: session decisions).

### Architectural decisions
- Seven crates: the six of the brief plus `crates/e2e`, because Cargo exposes `CARGO_BIN_EXE_<name>` only to tests of the same package, so the fake agent, a thin CLI wrapper and the tests must share one package.
- Package names are prefixed (`scomp-core`, `scomp-storage`, `scomp-acp-bridge`, `scomp-admin-api`, `scomp-admin-ui`, `scomp-e2e`, plus `xtask`) and directories follow the brief, so crate names never collide with generic crates.io names.
- `members = ["crates/*"]` and every version pinned once in `[workspace.dependencies]`, so crates can be created in parallel and versions stay in one place.
- rmcp with `default-features = false` and `macros, server, transport-io, transport-streamable-http-server`: `macros` is added to the brief's list because the tool router needs it, and `chrono` is dropped because of RUSTSEC-2026-0543.
- Streamable HTTP runs stateless (`legacy_session_mode(false)` with `NeverSessionManager`), because MCP 2026-07-28 removed protocol sessions and stateless mode still serves legacy clients; progress flows on the request-scoped SSE stream.
- Origin and Host checks are delegated to rmcp (`enforce_origin_validation`, loopback `allowed_hosts`), and Bearer checks run in an Axum middleware in front of it, so a request without a valid token never reaches the MCP layer.
- The internal memory MCP server listens on its own ephemeral `127.0.0.1` port with a per-process random token, separate from the public endpoint, so it also works in stdio mode and external clients never see it.
- `conversation_id` is a Scomp-owned random 32-hex id mapped in SQLite to `(harness, ACP session id)`, so conversations survive restarts and record which harness owns them.
- Resume order is `session/resume` when advertised, else `session/load`, else an explicit error; sessions already live in the current harness process are reused without a round trip.
- One harness process, started lazily on the first question and restarted when its connection has terminated, keeps the idle footprint minimal.
- Concurrent turns on the same conversation are rejected (`Busy`) instead of queued, which keeps ACP session state simple.
- A dropped or timed-out turn always sends `session/cancel`; after a timeout Scomp Core waits up to 10 s for the harness to acknowledge.
- Storage uses one `Mutex<Connection>` per `Store` with synchronous single-statement operations, WAL and a 5 s busy timeout, which covers concurrent tasks and concurrent processes without a pool.
- Timestamps come from SQLite `strftime`, randomness from `getrandom`, hashing from `sha2`: no date, rand, hex, cookie, session or CLI crate is added.
- The admin password hash lives in `scomp.toml` (`admin.password_hash`, produced by `scomp-core hash-password`), not in the database, so no extra table or write path is needed.
- The admin UI uses a strict CSP with a two-line `bootstrap.js` loader instead of an inline script; a cookie with `HttpOnly; SameSite=Strict` carries the in-memory session.
- The config loader takes an injected env lookup, because `std::env::set_var` is `unsafe` in edition 2024 and the crates forbid unsafe code.
- `cargo xtask dist` treats `wasm-opt` as optional (warning when missing or failing), because binaryen 108 may not parse modules from rustc 1.100; the binary is still produced.

### Open questions
None - ready to execute

### Unknowns
- agy's ACP capabilities (`loadSession`, `sessionCapabilities.resume`, `mcpCapabilities.http`) were not probed; if it advertises neither resume nor load, continuing an agy conversation fails with `the harness can neither resume nor load a session`.
- Whether agy reads `AGENTS.md` and `.agents/skills` from the session cwd is unverified (brief:66); the manual skill check reveals it.
- omp advertises `authMethods: [{id: "agent"}]`; Scomp Core never calls `authenticate`, assuming omp uses its local credentials as its method name says.
- Whether rmcp 3.13 stateless Streamable HTTP delivers progress notifications to the rmcp client exactly as expected was read from source, not executed.
- Whether binaryen 108 `wasm-opt` accepts a rustc 1.100 module was not tested.
- Whether clippy restriction lints (`unwrap_used`, `expect_used`, `panic`) fire inside rmcp or ACP macro expansions was not tested.

### Risks
- `agent-client-protocol` 5.x and rmcp 3.x release often; the plan pins exact minor versions, and a later bump may need API changes.
- `wasm-bindgen` and `wasm-bindgen-cli-support` must stay on the exact same version (`=0.2.130`), or bindgen fails.
- The first question after start pays the harness start-up latency (lazy start).
- The admin login has no rate limit; it binds to loopback by default and Argon2's cost is the only brake.
- The e2e suite spawns many child processes in parallel; a slow CI runner may approach the 60 s per-test timeout.
- A harness that writes to the `assistant/` workdir creates untracked files in the repository when the default workdir is used.

## Context
Scomp Core V1 is a single Rust binary that exposes one MCP tool, `ask_assistant`, to any MCP client over stdio or Streamable HTTP, and forwards each question unchanged to an agent harness (`omp acp`, then `agy acp`) that it drives as an ACP client. It keeps a SQLite memory partitioned by `sector_id`, offers that memory to the harness through an internal MCP server, and ships a WASM admin interface embedded in the same binary. The repository holds only the root commit today, so the plan creates the whole Cargo workspace.

Requirements (brief `local://ship-scomp-core-v1-serveur-mcp-autonome-brief.md`, cahier `local://ship-scomp-core-v1-serveur-mcp-autonome-cahier.md`):
1. Classic files: English `README.md`, MIT `LICENSE` (unchanged), `.gitignore`, `rust-toolchain.toml`, `rustfmt.toml`, a GitHub Actions CI (brief:14).
2. Cargo workspace with server-core (binary `scomp-core`: MCP server and configuration), acp-bridge, storage, admin-api, admin-ui, xtask; no skills engine (brief:15-23).
3. `skills/` holds the agent's internal skills in Agent Skills form; the harness discovers them (brief:24, brief:52).
4. One MCP tool `ask_assistant {question, conversation_id?} -> {answer, conversation_id}` (brief:53).
5. ACP is the only way to drive a harness; omp (`omp acp`) and agy (`agy acp`) both in V1; a Rust trait isolates the harness (brief:54, brief:58).
6. Security belongs to the harness; `scomp.toml` holds only a default answer to `session/request_permission`, default reject (brief:55).
7. ACP v1 through the official `agent-client-protocol` SDK; one harness process serves many turns; `conversation_id` maps to an ACP session resumed with `session/resume` or `session/load`; configurable turn timeout followed by `session/cancel`; MCP progress notifications during a turn (brief:59-63).
8. Configurable session workdir holding `AGENTS.md` and a `.agents/skills` link to `skills/` (brief:64-66).
9. Internal MCP server passed in `session/new` `mcpServers`, exposing `memory_get`, `memory_set`, `memory_list`, `memory_delete` on `sector_id = 'global'`; the external client sees only `ask_assistant` (brief:67-69).
10. rmcp 3.x with `server`, `transport-io`, `transport-streamable-http-server`; stdio and Streamable HTTP `POST /mcp` with Axum, Bearer token, `Origin` validation, bind `127.0.0.1` by default (brief:70-73).
11. rusqlite `bundled`, WAL, migrations on `PRAGMA user_version`, `memory` table from cahier §4.3 with `UNIQUE idx_sector_key`, plus conversation and API token tables storing only SHA-256 hashes (brief:74-77, cahier:20-27).
12. Admin API on its own port, Argon2 admin password, in-memory login session, API token create/rotate/revoke, UI shows memory and conversations (brief:78-82).
13. UI with `wasm-bindgen` and `web-sys`, no framework; `cargo xtask dist` builds it with `wasm-bindgen-cli-support`, optimizes with `wasm-opt`, embeds it with `rust-embed` (brief:83-85, cahier:15).
14. `scomp.toml` configuration overridden by `SCOMP_*` variables; English docs; README notes that cahier §3.2 and milestone 2 are replaced by harness delegation (brief:86-87).
15. Validation: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` with a deterministic in-repo fake ACP agent covering stdio and HTTP calls, conversation resume, harness memory access through the internal MCP server, concurrent SQLite writes, default permission answer, timeout cancellation; `cargo xtask dist` produces one binary embedding the UI (brief:32-44).
16. Idiomatic Rust, clippy clean, explicit errors, no uncontrolled `unwrap()`/`panic!` in production code, minimal dependencies (cahier:7, cahier:10).

Verified facts (`REG` = `/home/mbaudcho/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f`, populated by `cargo info`):
- Repo state: `README.md:1-7` is a 7-line stub to replace; `.gitignore:2` ignores `/target/`, `.gitignore:5-9` ignore `*.db*`, `/scomp.toml`, `/data/`; `LICENSE:3` reads `Copyright (c) 2026 MadMartigane`. Branch `develop`, single commit `a684653`.
- Current versions (`cargo search`, 2026-12-11): rmcp 3.13.0, agent-client-protocol 5.8.0 (pins agent-client-protocol-schema =1.24.0), tokio 1.54.1, axum 0.8.9, rusqlite 0.44.0, serde 1.0.230, serde_json 1.0.157, toml 1.2.3, argon2 0.6.0, sha2 0.11.3, getrandom 0.4.4, wasm-bindgen 0.2.130, wasm-bindgen-cli-support 0.2.130, wasm-bindgen-futures 0.4.80, js-sys 0.3.107, web-sys 0.3.107, rust-embed 8.14.0, tracing 0.1.44, tracing-subscriber 0.3.23, thiserror 2.0.21, tokio-util 0.7.20, tempfile 3.27.0, reqwest 0.13.5, tower 0.5.3.
- ACP SDK, features and client pattern:
  - No default features; `process` gives `AcpAgent`/`AcpAgentConfig`, `stdio` gives `Stdio` (`REG/agent-client-protocol-5.8.0/README.md:21-25`, `REG/agent-client-protocol-5.8.0/src/acp_agent.rs:80-131`).
  - Client pattern `Client.v1().on_receive_notification(..).on_receive_request(..).connect_with(agent, closure)` (`REG/agent-client-protocol-5.8.0/examples/yolo_one_shot_client.rs:49-90`).
  - `v1::ConnectionTo` is `Clone` (`REG/agent-client-protocol-5.8.0/src/jsonrpc/v1_connection.rs:27`) and has `termination()` (`:81`), `spawn` (`:91`), `send_request` (`:180`), `send_notification` (`:233`).
  - `block_task` must run outside handler callbacks (`REG/agent-client-protocol-5.8.0/src/jsonrpc.rs:7126-7157`); connection, `connect_with` and `block_task` futures are `Send` (`REG/agent-client-protocol-5.8.0/tests/auto_traits.rs:30-80`).
- ACP v1 schema (paths under `REG/agent-client-protocol-schema-1.24.0/src/v1/`):
  - `NewSessionRequest::new(cwd).mcp_servers(..)` (`agent.rs:1232`, `:1292`), `LoadSessionRequest::new(session_id, cwd)` (`agent.rs:1513`), `ResumeSessionRequest::new(session_id, cwd)` (`agent.rs:2001`).
  - `McpServer::Http(McpServerHttp::new(name, url).headers(..))` with `HttpHeader::new(name, value)` (`agent.rs:4183-4290`, `:4558`); `StopReason {EndTurn, MaxTokens, MaxTurnRequests, Refusal, Cancelled}` (`agent.rs:4853`).
  - `AgentCapabilities.load_session` and `.session_capabilities.resume` (`agent.rs:5483`, `:5797`), `McpCapabilities.http` (`agent.rs:6673`), `CancelNotification::new(session_id)` (`agent.rs:7319`).
  - `SessionUpdate::AgentMessageChunk(ContentChunk)` (`client.rs:101`, `:2469`); `RequestPermissionRequest`, `PermissionOptionKind {AllowOnce, AllowAlways, RejectOnce, RejectAlways}`, `RequestPermissionOutcome {Cancelled, Selected}` (`client.rs:2847-3060`); `SessionId(pub Arc<str>)` with `Hash` (`mod.rs:50-54`).
- rmcp 3.13.0:
  - Default features `base64, chrono, macros, server`; chrono carries RUSTSEC-2026-0543 and can be dropped with `default-features = false` (`REG/rmcp-3.13.0/README.md:57-66`).
  - `StreamableHttpServerConfig` has `legacy_session_mode`, `json_response`, `cancellation_token`, `allowed_hosts` (loopback by default), `allowed_origins`, `enforce_origin_validation()` (`REG/rmcp-3.13.0/src/transport/streamable_http_server/tower.rs:219-420`); `StreamableHttpService::new(factory, session_manager, config)` (`:1556`).
  - Tool macros `#[tool_router(server_handler)]`, `#[tool]`, `Parameters<T>`, `Json<T>` (`REG/rmcp-3.13.0/src/handler/server/router/tool.rs:6-36`); a tool returning `Result<T, E>` turns `Err` into a result with `isError: true` (`REG/rmcp-3.13.0/src/handler/server/tool.rs:125-135`).
  - `Json<T>` yields `CallToolResult::structured` with a text copy (`REG/rmcp-3.13.0/src/handler/server/wrapper/json.rs:37`, `REG/rmcp-3.13.0/src/model.rs:4426`).
  - `RequestContext<RoleServer>` is a tool extractor (`REG/rmcp-3.13.0/src/handler/server/common.rs:169`) with `meta.get_progress_token()` (`REG/rmcp-3.13.0/src/model/meta.rs:439`) and `peer.notify_progress(ProgressNotificationParam::new(token, progress).with_message(..))` (`REG/rmcp-3.13.0/src/service/server.rs:1005`, `REG/rmcp-3.13.0/src/model.rs:1880-1900`).
  - Client side: `StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(..).auth_header(..))` sends `bearer_auth` (`REG/rmcp-3.13.0/src/transport/common/reqwest/streamable_http_client.rs:139`, `:575`); its reqwest dependency has `default-features = false` (`REG/rmcp-3.13.0/Cargo.toml:978-985`).
- argon2 0.6: `Argon2::default().hash_password(bytes)?.to_string()` and `PasswordHash::new(&phc)` + `verify_password` (`REG/argon2-0.6.0/src/lib.rs:35-60`). getrandom 0.4: `getrandom::fill(&mut [u8])` (`REG/getrandom-0.4.4/src/lib.rs:88`). sha2 0.11: `Sha256::digest(..)` (`REG/sha2-0.11.3/README.md:26-29`). rust-embed `#[allow_missing = true]` (`REG/rust-embed-8.14.0/README.md:87-90`). wasm-bindgen-cli-support `Bindgen::web(bool) -> Result` and `generate(path)` (`REG/wasm-bindgen-cli-support-0.2.130/src/lib.rs:213`, `:367`). rusqlite 0.44 feature `bundled` exists; default features are `cache, ffi-sqlite-wasm-rs` (`cargo info rusqlite@0.44.0`).
- omp probe (session decision): `initialize` returned `loadSession: true`, `mcpCapabilities {http: true, sse: true}`, `sessionCapabilities {list, fork, resume, close}`. `agy acp --help` lists `--add-dir`, `--dangerously-skip-permissions`, `--sandbox`, `--login`, stdio JSON-RPC by default.

## Tasks

### T1: Cargo workspace, toolchain, lint and CI scaffolding
- Depends on: none
- Files:
  - /home/mbaudcho/workspace/scomp-core/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/Cargo.lock
  - /home/mbaudcho/workspace/scomp-core/rust-toolchain.toml
  - /home/mbaudcho/workspace/scomp-core/rustfmt.toml
  - /home/mbaudcho/workspace/scomp-core/clippy.toml
  - /home/mbaudcho/workspace/scomp-core/.cargo/config.toml
  - /home/mbaudcho/workspace/scomp-core/.github/workflows/ci.yml
- Reuse: Cargo workspace inheritance, `[workspace.dependencies]` and `[workspace.lints]` (native Cargo, toolchain `cargo 1.100.1`); versions verified with `cargo search` and `cargo info` (Context, verified facts). No existing manifest to reuse (verified: repo root holds only `README.md`, `LICENSE`, `.gitignore`).
- Specification:
  - Create `Cargo.toml` as a virtual manifest: `[workspace] resolver = "3"`, `members = ["crates/*"]`.
  - `[workspace.package]`: `version = "0.1.0"`, `edition = "2024"`, `rust-version = "1.100"`, `license = "MIT"`, `repository = "https://github.com/MadMartigane/scomp-core"`, `publish = false`. Every member inherits these keys with `key.workspace = true`.
  - `[workspace.dependencies]`, exactly (members add features with `{ workspace = true, features = [...] }`):
    - path crates: `scomp-storage = { path = "crates/storage" }`, `scomp-acp-bridge = { path = "crates/acp-bridge" }`, `scomp-admin-api = { path = "crates/admin-api" }`, `scomp-core = { path = "crates/server-core" }`.
    - `agent-client-protocol = "5.8.0"`, `argon2 = "0.6.0"`, `axum = { version = "0.8.9", default-features = false, features = ["http1", "json", "tokio"] }`, `getrandom = "0.4.4"`, `js-sys = "0.3.107"`, `reqwest = { version = "0.13.5", default-features = false }`, `rmcp = { version = "3.13.0", default-features = false }`.
    - `rusqlite = { version = "0.44.0", default-features = false, features = ["bundled"] }`, `rust-embed = "8.14.0"`, `serde = { version = "1.0.230", features = ["derive"] }`, `serde_json = "1.0.157"`, `sha2 = "0.11.3"`, `tempfile = "3.27.0"`, `thiserror = "2.0.21"`, `tokio = "1.54.1"`, `tokio-util = "0.7.20"`.
    - `toml = { version = "1.2.3", default-features = false, features = ["std", "serde", "parse"] }`, `tower = "0.5.3"`, `tracing = "0.1.44"`, `tracing-subscriber = { version = "0.3.23", default-features = false, features = ["fmt", "std", "ansi"] }`.
    - `wasm-bindgen = "=0.2.130"`, `wasm-bindgen-cli-support = "=0.2.130"`, `wasm-bindgen-futures = "0.4.80"`, `web-sys = "0.3.107"`.
  - `[workspace.lints.clippy]`: `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`, `todo = "deny"`, `unimplemented = "deny"`, `dbg_macro = "deny"`. Production crates (storage, acp-bridge, admin-api, admin-ui, xtask, server-core) set `[lints] workspace = true`; the e2e test crate does not.
  - Profiles: `[profile.release] lto = true`, `codegen-units = 1`, `strip = true`; `[profile.release.package.scomp-admin-ui] opt-level = "z"`; `[profile.dev.package.argon2] opt-level = 3` (keeps Argon2 tests fast in debug builds).
  - `Cargo.lock`: generated by cargo on the first build and updated by every later task's validation commands; commit it (binary project); never edit it by hand.
  - `rust-toolchain.toml`: `[toolchain] channel = "1.100.1"`, `components = ["clippy", "rustfmt"]`, `targets = ["wasm32-unknown-unknown"]`, `profile = "minimal"`.
  - `rustfmt.toml`: `edition = "2024"`, `newline_style = "Unix"`.
  - `clippy.toml`: `allow-unwrap-in-tests = true`, `allow-expect-in-tests = true`, `allow-panic-in-tests = true`.
  - `.cargo/config.toml`: `[alias] xtask = "run --package xtask --"`.
  - `.github/workflows/ci.yml`: name `CI`; triggers `push` on branches `main` and `develop`, and `pull_request`; one job `check` on `ubuntu-latest` with steps in this order: `actions/checkout@v4`; `rustup toolchain install` (reads `rust-toolchain.toml`); `Swatinem/rust-cache@v2`; `sudo apt-get update && sudo apt-get install -y binaryen`; `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test --workspace`; `cargo xtask dist`. Env `CARGO_TERM_COLOR: always`.
- Acceptance criteria: the seven files exist with the values above; no member crate is declared outside the `crates/*` glob; the workflow runs exactly the four checks of the brief's Validation section plus the toolchain and binaryen setup.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && rustup show active-toolchain` prints a line starting with `1.100.1-x86_64-unknown-linux-gnu`; `~/.cargo/bin/cargo metadata --format-version 1 --no-deps > /dev/null` exits 0 once T2 exists (Cargo needs at least one member); `grep -c 'cargo' .github/workflows/ci.yml` is at least 4.

### T2: Storage crate (SQLite, migrations, memory, conversations, API tokens)
- Depends on: T1
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/storage/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/storage/migrations/0001_init.sql
  - /home/mbaudcho/workspace/scomp-core/crates/storage/src/lib.rs
  - /home/mbaudcho/workspace/scomp-core/crates/storage/src/memory.rs
  - /home/mbaudcho/workspace/scomp-core/crates/storage/src/conversations.rs
  - /home/mbaudcho/workspace/scomp-core/crates/storage/src/tokens.rs
  - /home/mbaudcho/workspace/scomp-core/crates/storage/tests/concurrency.rs
- Reuse: rusqlite 0.44 `bundled` (Context: `cargo info rusqlite@0.44.0`), sha2 0.11 `Sha256::digest` (`REG/sha2-0.11.3/README.md:26-29`), getrandom 0.4 `getrandom::fill` (`REG/getrandom-0.4.4/src/lib.rs:88`); SQLite produces the ISO-8601 timestamps itself, so no date crate is added. No in-repo storage code exists (verified: repo holds no `crates/` directory).
- Specification:
  - `Cargo.toml` (create): package `scomp-storage`, lib name `scomp_storage`, inherits workspace package keys, `[lints] workspace = true`. Dependencies: `rusqlite`, `serde`, `thiserror`, `sha2`, `getrandom` (all `workspace = true`). Dev-dependency: `tempfile`.
  - `src/lib.rs` (create): `#![forbid(unsafe_code)]`; declares `mod memory; mod conversations; mod tokens;` and re-exports their public types. Public items:
    - `pub const GLOBAL_SECTOR: &str = "global";`
    - `#[derive(Debug, thiserror::Error)] pub enum StoreError { #[error("sqlite error: {0}")] Sqlite(#[from] rusqlite::Error), #[error("cannot create database directory {path}: {source}")] CreateDir { path: std::path::PathBuf, source: std::io::Error }, #[error("database lock poisoned")] Poisoned, #[error("system random generator failed: {0}")] Random(String), #[error("unexpected journal mode {0}, expected wal")] JournalMode(String) }`.
    - `#[derive(Clone)] pub struct Store { conn: std::sync::Arc<std::sync::Mutex<rusqlite::Connection>> }`.
    - `pub fn open(path: &std::path::Path) -> Result<Store, StoreError>`: creates the parent directory with `create_dir_all`, opens the file, runs `PRAGMA journal_mode=WAL` and fails with `JournalMode` unless it returns `wal`, sets `busy_timeout(Duration::from_secs(5))`, `PRAGMA synchronous=NORMAL`, `PRAGMA foreign_keys=ON`, then migrates.
    - `pub fn open_in_memory() -> Result<Store, StoreError>` (same without WAL) and `pub fn schema_version(&self) -> Result<u32, StoreError>`.
    - A private `fn with_conn<T>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> Result<T, StoreError>) -> Result<T, StoreError>` locks the mutex and maps poisoning to `Poisoned`.
    - Migrations: `const MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_init.sql")];`. Read `PRAGMA user_version`; for every index `i` with `i + 1 > version`, run the script and `PRAGMA user_version = i + 1` inside one transaction. Opening an up-to-date database runs nothing.
    - `pub fn random_hex(bytes: usize) -> Result<String, StoreError>`: `getrandom::fill` into a buffer, lowercase hex (two chars per byte), errors map to `Random`. `pub fn hash_secret(secret: &str) -> String`: lowercase hex SHA-256 of the UTF-8 bytes (64 chars).
  - `migrations/0001_init.sql` (create), exactly these objects:
    - `CREATE TABLE memory (id INTEGER PRIMARY KEY AUTOINCREMENT, sector_id TEXT NOT NULL DEFAULT 'global', key TEXT NOT NULL, content TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);` and `CREATE UNIQUE INDEX idx_sector_key ON memory (sector_id, key);`
    - `CREATE TABLE conversations (conversation_id TEXT PRIMARY KEY, harness TEXT NOT NULL, session_id TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);`
    - `CREATE TABLE api_tokens (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL, last_used_at TEXT, revoked_at TEXT);`
    - Every timestamp written by the crate is `strftime('%Y-%m-%dT%H:%M:%fZ','now')` computed in SQL.
  - `src/memory.rs` (create): `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)] pub struct MemoryEntry { pub sector_id: String, pub key: String, pub content: String, pub created_at: String, pub updated_at: String }`. Methods on `Store`, each taking `sector: &str` so V2 multi-tenancy changes only parameters:
    - `memory_get(&self, sector: &str, key: &str) -> Result<Option<MemoryEntry>, StoreError>`.
    - `memory_set(&self, sector: &str, key: &str, content: &str) -> Result<MemoryEntry, StoreError>`: one `INSERT ... ON CONFLICT(sector_id, key) DO UPDATE SET content = excluded.content, updated_at = excluded.updated_at RETURNING ...` statement; `created_at` of an existing row is kept.
    - `memory_list(&self, sector: &str, prefix: Option<&str>) -> Result<Vec<MemoryEntry>, StoreError>`: ordered by `key`; the prefix filter is `substr(key, 1, length(?2)) = ?2` (no `LIKE`, so `%` and `_` stay literal).
    - `memory_delete(&self, sector: &str, key: &str) -> Result<bool, StoreError>`: `true` when a row was deleted.
  - `src/conversations.rs` (create): `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)] pub struct Conversation { pub conversation_id: String, pub harness: String, pub session_id: String, pub created_at: String, pub updated_at: String }`. Methods: `conversation_get(&self, conversation_id: &str) -> Result<Option<Conversation>, StoreError>`, `conversation_insert(&self, conversation_id: &str, harness: &str, session_id: &str) -> Result<Conversation, StoreError>`, `conversation_touch(&self, conversation_id: &str) -> Result<(), StoreError>` (sets `updated_at`), `conversation_list(&self) -> Result<Vec<Conversation>, StoreError>` ordered by `updated_at DESC`.
  - `src/tokens.rs` (create): `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)] pub struct ApiToken { pub id: i64, pub name: String, pub created_at: String, pub last_used_at: Option<String>, pub revoked_at: Option<String> }`. Plaintext secrets are `"scomp_"` followed by `random_hex(32)` (70 chars); only `hash_secret(secret)` is stored. Methods:
    - `token_create(&self, name: &str) -> Result<(ApiToken, String), StoreError>` returns the row and the plaintext once.
    - `token_rotate(&self, id: i64) -> Result<Option<(ApiToken, String)>, StoreError>`: one `UPDATE ... SET token_hash = ?, last_used_at = NULL WHERE id = ? AND revoked_at IS NULL RETURNING ...`; `None` for an unknown or revoked id; the old secret stops verifying.
    - `token_revoke(&self, id: i64) -> Result<bool, StoreError>`: sets `revoked_at` only when it is NULL; `false` otherwise.
    - `token_list(&self) -> Result<Vec<ApiToken>, StoreError>` ordered by `id`.
    - `token_verify(&self, secret: &str) -> Result<bool, StoreError>`: one `UPDATE api_tokens SET last_used_at = <now> WHERE token_hash = ?1 AND revoked_at IS NULL`; `true` when exactly one row changed.
  - Unit tests (`#[cfg(test)]` modules on `open_in_memory`; the reopen test alone uses a `tempfile::tempdir()` file):
    - migration sets `schema_version() == 1` and reopening a file database keeps 1;
    - `memory_set` twice keeps `created_at` and changes `content`; `memory_list` with prefix `"a%"` matches only keys starting with the literal `a%`; sectors are isolated (`"global"` vs `"other"`);
    - `token_verify` is true for a fresh secret, false after `token_rotate` for the old secret, true for the new one, false after `token_revoke`; `token_rotate` on a revoked id returns `None`;
    - `random_hex(16)` has 32 lowercase hex chars; `hash_secret("abc")` equals `ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad`.
  - `tests/concurrency.rs` (create): one `#[test] fn concurrent_writes_from_two_handles()` on a `tempfile::tempdir()` database. It opens two `Store` handles on the same file (two connections, like two processes). It runs 8 `std::thread`s: 4 on each handle. Thread `t` writes 50 distinct keys `t{t}-k{i}` and 50 upserts on the shared key `shared`. It joins every thread and asserts no write returned an error, `memory_list(GLOBAL_SECTOR, None)` holds exactly 401 entries, and `memory_get(GLOBAL_SECTOR, "shared")` is `Some`.
- Acceptance criteria: the crate builds with no warnings; every public method above exists with the exact signature; the schema matches the SQL above, `idx_sector_key` included; no plaintext secret is written to the database; concurrent writers from two connections never fail with `SQLITE_BUSY`.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test -p scomp-storage` reports every unit test and `concurrent_writes_from_two_handles` as `ok`; `~/.cargo/bin/cargo clippy -p scomp-storage --all-targets -- -D warnings` prints no warning.

### T3: ACP bridge crate (Harness trait and ACP client harness)
- Depends on: T1
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/acp-bridge/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/acp-bridge/src/lib.rs
  - /home/mbaudcho/workspace/scomp-core/crates/acp-bridge/src/acp.rs
- Reuse: `agent-client-protocol` 5.8.0 with feature `process` (`REG/agent-client-protocol-5.8.0/README.md:21-25`): `AcpAgent::new(AcpAgentConfig::new(cmd).args(..).envs(..))` (`REG/agent-client-protocol-5.8.0/src/acp_agent.rs:80-131`, `:236`), `Client.v1()` builder with `on_receive_notification`/`on_receive_request`/`connect_with` (`REG/agent-client-protocol-5.8.0/examples/yolo_one_shot_client.rs:49-90`), v1 schema types listed in Context. No in-repo harness code exists (verified: no `crates/` directory).
- Specification:
  - `Cargo.toml` (create): package `scomp-acp-bridge`, lib `scomp_acp_bridge`, `[lints] workspace = true`. Dependencies: `agent-client-protocol = { workspace = true, features = ["process"] }`, `tokio = { workspace = true, features = ["sync", "time", "rt", "macros"] }`, `serde`, `thiserror`, `tracing`.
  - `src/lib.rs` (create): `#![forbid(unsafe_code)]`, `mod acp; pub use acp::{AcpHarness, AcpHarnessConfig, HttpMcpServer};`. Public API, fixed for T8:
    - `pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;`
    - `pub struct Turn { pub session_id: Option<String>, pub question: String }` (`None` opens a new session; the question is sent unchanged as one text block).
    - `pub struct TurnOutcome { pub session_id: String, pub answer: String }`.
    - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Progress { Message, Thought, ToolCall, Other }` with `pub fn label(self) -> &'static str` returning `"writing answer"`, `"thinking"`, `"using tools"`, `"working"`.
    - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)] #[serde(rename_all = "lowercase")] pub enum PermissionDefault { #[default] Reject, Allow }` with `impl std::str::FromStr` accepting exactly `"reject"` and `"allow"` (error type `String`: `invalid permission default "<v>", expected "reject" or "allow"`).
    - `#[derive(Debug, thiserror::Error)] pub enum HarnessError` with exactly these variants and messages: `Spawn { command: String, reason: String }` -> `failed to start harness "{command}": {reason}`; `Protocol(String)` -> `harness protocol error: {0}`; `Busy` -> `a turn is already running in this conversation`; `ResumeUnsupported` -> `the harness can neither resume nor load a session`; `TimedOut(u64)` -> `turn timed out after {0}s and was cancelled`; `Cancelled` -> `the turn was cancelled by the harness`; `Refused` -> `the harness refused to answer`.
    - `pub trait Harness: Send + Sync { fn ask<'a>(&'a self, turn: Turn, progress: tokio::sync::mpsc::UnboundedSender<Progress>) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>>; fn shutdown(&self) -> BoxFuture<'_, ()>; }` — the seam that keeps a future headless mode possible without touching routing.
  - `src/acp.rs` (create), the ACP implementation:
    - `pub struct HttpMcpServer { pub name: String, pub url: String, pub headers: Vec<(String, String)> }`.
    - `pub struct AcpHarnessConfig { pub command: String, pub args: Vec<String>, pub env: std::collections::BTreeMap<String, String>, pub workdir: std::path::PathBuf, pub turn_timeout: std::time::Duration, pub permission_default: PermissionDefault, pub mcp_servers: Vec<HttpMcpServer> }` (`workdir` is absolute; T8 canonicalizes it).
    - `pub struct AcpHarness` holding the config, `sinks: Arc<std::sync::Mutex<HashMap<SessionId, UnboundedSender<SessionUpdate>>>>` and `live: tokio::sync::Mutex<Option<Live>>`; `Live` holds the `v1::ConnectionTo<Agent>`, the `InitializeResponse` agent capabilities, a `HashSet<SessionId>` of sessions opened or resumed in this process, a `oneshot::Sender<()>` stop signal and the `JoinHandle` of the connection task. `pub fn new(config: AcpHarnessConfig) -> AcpHarness` does not spawn anything: the harness process starts lazily on the first `ask`.
    - Connection start (`ensure_live`, under the `live` lock): reuse `Live` unless it is `None` or `cx.termination().is_some()`. Otherwise `tokio::spawn` the future `Client.v1().name("scomp-core").on_receive_notification(<update router>, on_receive_notification!()).on_receive_request(<permission handler>, on_receive_request!()).connect_with(agent, closure)`.
    - The closure sends `InitializeRequest::new(ProtocolVersion::V1).client_info(Implementation::new("scomp-core", env!("CARGO_PKG_VERSION")))` with default `ClientCapabilities` (no fs, no terminal), hands `(cx.clone(), response)` back through a `oneshot`, then awaits the stop signal and returns `Ok(())`. Wait at most 30 s for the handoff; a timeout, a dropped sender or an initialize error yields `HarnessError::Spawn { command, reason }`.
    - Update router: on `SessionNotification`, look up `sinks` by `session_id` and `send` the `update` without awaiting; unknown sessions (replays during `session/load`) are dropped. It never blocks the dispatch loop.
    - Permission handler: `fn choose_permission(options: &[PermissionOption], default: PermissionDefault) -> RequestPermissionOutcome`, private and pure: `Reject` selects the first option of kind `RejectOnce`, else `RejectAlways`; `Allow` selects `AllowOnce`, else `AllowAlways`; no match yields `RequestPermissionOutcome::Cancelled`. The handler responds `RequestPermissionResponse::new(choose_permission(..))` and logs `tracing::info!` with the tool call title and the chosen outcome.
    - Session setup in `ask`: MCP servers are passed only when the agent's `mcp_capabilities.http` is true (otherwise an empty list plus `tracing::warn!("harness does not accept HTTP MCP servers; shared memory is unavailable")`), each as `McpServer::Http(McpServerHttp::new(name, url).headers(headers mapped with HttpHeader::new))`.
    - `turn.session_id == None` sends `NewSessionRequest::new(workdir).mcp_servers(..)`. `Some(id)` already in the live set is reused as is. Otherwise send `ResumeSessionRequest::new(id, workdir).mcp_servers(..)` when `session_capabilities.resume.is_some()`, else `LoadSessionRequest::new(id, workdir).mcp_servers(..)` when `load_session` is true, else return `ResumeUnsupported`. Insert the id in the live set on success. Request errors map to `Protocol(e.to_string())`.
    - Turn: register an `mpsc::unbounded_channel` sink for the session; when one already exists return `Busy`. A private guard struct removes the sink on drop and, unless the turn completed, sends `CancelNotification::new(session_id)` with `cx.send_notification` (covers a dropped MCP request). Send `PromptRequest::new(session_id, vec![ContentBlock::Text(TextContent::new(question))])` with `.block_task()`, then loop with `tokio::select!` over the prompt future, the update receiver and a `tokio::time::sleep(turn_timeout)`.
    - Each update: `AgentMessageChunk` with a `ContentBlock::Text` appends its text to the answer; every update sends one `Progress` (`AgentMessageChunk` -> `Message`, `AgentThoughtChunk` -> `Thought`, `ToolCall`/`ToolCallUpdate` -> `ToolCall`, anything else -> `Other`); progress send errors are ignored.
    - When the prompt future resolves, drain the receiver with `try_recv` before returning. `EndTurn`, `MaxTokens`, `MaxTurnRequests` and any other non-listed stop reason return `Ok(TurnOutcome { session_id, answer })`; `Refusal` returns `Refused`; `Cancelled` returns `Cancelled`.
    - Timeout: send `CancelNotification` once, keep awaiting the prompt for `const CANCEL_GRACE: Duration = Duration::from_secs(10)`, then return `TimedOut(turn_timeout.as_secs())` whatever the stop reason. When the grace delay expires, drop the prompt future (the SDK then sends `$/cancel_request`).
    - `shutdown`: take `Live`, send the stop signal (the SDK closes the agent's stdin and waits for it to exit), await the task for at most 10 s, log errors with `tracing::warn!`.
    - `impl Harness for AcpHarness` exposes `ask` and `shutdown` with the behavior above (boxed with `Box::pin`).
  - Unit tests in `src/acp.rs` for `choose_permission`: `Reject` with `[allow_once, reject_always, reject_once]` selects `reject_once`; `Reject` with `[allow_once, reject_always]` selects `reject_always`; `Reject` with `[allow_once]` yields `Cancelled`; `Allow` with `[reject_once, allow_always, allow_once]` selects `allow_once`. `PermissionDefault::from_str("allow")` is `Allow`, `from_str("yes")` is an error.
- Acceptance criteria: the public API above compiles exactly as written and is object-safe (`Arc<dyn Harness>` compiles); no handler awaits a request response inside the dispatch loop; a timed-out turn always sends one `session/cancel`; two concurrent turns on one session return `Busy`; the harness process is not started before the first `ask`.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test -p scomp-acp-bridge` passes the five unit tests; `~/.cargo/bin/cargo clippy -p scomp-acp-bridge --all-targets -- -D warnings` prints no warning. End-to-end behavior is validated by T9.

### T4: Admin UI crate (WASM, no framework)
- Depends on: T1
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/admin-ui/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/admin-ui/src/lib.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-ui/static/index.html
  - /home/mbaudcho/workspace/scomp-core/crates/admin-ui/static/bootstrap.js
  - /home/mbaudcho/workspace/scomp-core/crates/admin-ui/static/style.css
- Reuse: `wasm-bindgen` =0.2.130, `wasm-bindgen-futures` 0.4.80, `web-sys`/`js-sys` 0.3.107 (Context, verified versions; `wasm32-unknown-unknown` target installed per session decision); `serde_json` 1.0.157 for response parsing. No UI framework (cahier:15). No in-repo UI code exists (verified: no `crates/` directory).
- Specification:
  - `Cargo.toml` (create): package `scomp-admin-ui`, `[lib] name = "scomp_admin_ui"`, `crate-type = ["cdylib", "rlib"]`, `[lints] workspace = true`. Dependencies: `wasm-bindgen`, `wasm-bindgen-futures`, `js-sys`, `serde_json`, `web-sys = { workspace = true, features = ["Window", "Document", "Element", "HtmlElement", "HtmlInputElement", "Node", "Event", "EventTarget", "Request", "RequestInit", "Response", "Headers", "console"] }`. The crate also compiles on the host target so workspace clippy and tests pass.
  - `src/lib.rs` (create): no `forbid(unsafe_code)` (wasm-bindgen macros expand to unsafe code). Entry `#[wasm_bindgen(start)] pub fn start() -> Result<(), JsValue>` spawns (`wasm_bindgen_futures::spawn_local`) the app: `GET /api/session` renders the dashboard on 204 and the login view on 401.
  - It consumes the admin HTTP contract fixed in T7 (paths, bodies, status codes). Every request is same-origin (`fetch` sends the session cookie by default), JSON bodies carry `Content-Type: application/json`; any 401 from an API call re-renders the login view.
  - Login view: a form with a password input (`type=password`, id `password`) and a `Sign in` button; submit calls `prevent_default`, posts `{"password": ...}` to `POST /api/login`; 204 renders the dashboard, 401 shows `Invalid password`, 503 shows `Admin password not configured: run scomp-core hash-password`.
  - Dashboard: a header with the title `Scomp Core` and a `Sign out` button (`POST /api/logout`, then login view), then three sections with `h2` titles `API tokens`, `Memory`, `Conversations`.
    - `API tokens`: a table with columns `ID`, `Name`, `Created`, `Last used`, `Revoked`, `Actions`; active rows (no `revoked_at`) get `Rotate` (`POST /api/tokens/{id}/rotate`) and `Revoke` (`POST /api/tokens/{id}/revoke`) buttons; a create form with a name input and a `Create token` button (`POST /api/tokens` with `{"name": ...}`). After create or rotate, the secret appears in a `code` element with the text `Copy this token now: it will not be shown again.`; the table then reloads.
    - `Memory`: table `Key`, `Content`, `Updated` from `GET /api/memory`. `Conversations`: table `Conversation`, `Harness`, `ACP session`, `Updated` from `GET /api/conversations`.
  - All text goes through `set_text_content` (never `innerHTML`); no inline style or script (the CSP from T7 forbids them); event listeners use `Closure::<dyn FnMut(web_sys::Event)>::new(..)` followed by `forget()`; errors surface as text in an element with class `error`, never as a panic.
  - `static/index.html` (create): HTML5 document, `<meta charset="utf-8">`, `<title>Scomp Core admin</title>`, `<link rel="stylesheet" href="style.css">`, `<div id="app"></div>`, `<script type="module" src="bootstrap.js"></script>`; the app renders inside `#app`.
  - `static/bootstrap.js` (create), exactly: `import init from "./scomp_admin_ui.js";` and `init();` (two lines, the generated glue then runs `start`).
  - `static/style.css` (create): plain readable layout (system font, max width 960px, bordered tables, `.error` in red); classes only, no external resource.
- Acceptance criteria: the crate builds for `wasm32-unknown-unknown` in release and for the host; no JS framework, bundler or Node tooling is involved; the three static files reference `scomp_admin_ui.js` (the out name T5 uses) and contain no inline script or style.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo build -p scomp-admin-ui --target wasm32-unknown-unknown --release` ends with `Finished` and produces `target/wasm32-unknown-unknown/release/scomp_admin_ui.wasm`; `~/.cargo/bin/cargo clippy -p scomp-admin-ui --all-targets -- -D warnings` prints no warning; the rendered UI is checked manually in Verification.

### T5: xtask crate (`cargo xtask dist`)
- Depends on: T1
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/xtask/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/xtask/src/main.rs
- Reuse: `wasm-bindgen-cli-support` =0.2.130 library `Bindgen` (`REG/wasm-bindgen-cli-support-0.2.130/src/lib.rs:112-367`), same exact version as the `wasm-bindgen` runtime pinned in T1; `wasm-opt` from the installed binaryen (session decision). No global `wasm-bindgen-cli` install, no Trunk, no npm. No in-repo build tooling exists (verified: no `crates/` directory).
- Specification:
  - `Cargo.toml` (create): package `xtask`, `[[bin]] name = "xtask"`, `[lints] workspace = true`, dependency `wasm-bindgen-cli-support` (workspace).
  - `src/main.rs` (create): `#![forbid(unsafe_code)]`; `type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;`. Usage `cargo xtask dist`; any other argument prints `usage: cargo xtask dist` to stderr and exits 2; a failed step prints `xtask: error: <message>` and exits 1.
  - Paths: workspace root = `Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")` canonicalized; cargo binary = env `CARGO` (set by `cargo run`), else `cargo`; target dir = env `CARGO_TARGET_DIR` when set, else `<root>/target`. The UI output directory is always `<root>/target/admin-ui-dist` (the folder T7 embeds), whatever the target dir.
  - `dist` steps, in order, each logged as `xtask: <step>` on stderr:
    1. Run `<cargo> build --package scomp-admin-ui --target wasm32-unknown-unknown --release`; a non-zero exit is an error.
    2. Remove and recreate `<root>/target/admin-ui-dist`; run `Bindgen::new()` with `input_path(<target>/wasm32-unknown-unknown/release/scomp_admin_ui.wasm)`, `out_name("scomp_admin_ui")`, `typescript(false)`, `web(true)?`, then `generate(<root>/target/admin-ui-dist)`. Output: `scomp_admin_ui.js` and `scomp_admin_ui_bg.wasm`.
    3. Copy `crates/admin-ui/static/index.html`, `bootstrap.js` and `style.css` into the dist folder.
    4. Run `wasm-opt -Oz --enable-bulk-memory --enable-sign-ext --enable-mutable-globals --enable-nontrapping-float-to-int --enable-reference-types --enable-multivalue -o <dist>/scomp_admin_ui_bg.opt.wasm <dist>/scomp_admin_ui_bg.wasm`, then rename the output over the input. When `wasm-opt` is missing (spawn error `NotFound`) or exits non-zero, print `xtask: warning: wasm-opt <reason>; keeping the unoptimized module` plus its stderr and continue.
    5. Run `<cargo> build --package scomp-core --bin scomp-core --release` (T7's `build.rs` makes it re-embed the fresh UI).
    6. Create `<root>/target/dist/`, copy `<target>/release/scomp-core` to `<root>/target/dist/scomp-core`, and print `xtask: dist ready: <absolute path> (<size> bytes)` on stdout.
- Acceptance criteria: `cargo xtask dist` needs only cargo, the installed toolchain targets and optionally `wasm-opt`; the produced `target/dist/scomp-core` serves the UI from embedded files with no runtime file access to `target/admin-ui-dist`.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo build -p xtask` ends with `Finished`; `~/.cargo/bin/cargo clippy -p xtask --all-targets -- -D warnings` prints no warning; `~/.cargo/bin/cargo xtask foo` exits 2 with `usage: cargo xtask dist`. The full `cargo xtask dist` run is in Verification (it needs T4, T7 and T8).

### T6: README, example configuration, assistant workdir and example skill
- Depends on: none
- Files:
  - /home/mbaudcho/workspace/scomp-core/README.md
  - /home/mbaudcho/workspace/scomp-core/scomp.example.toml
  - /home/mbaudcho/workspace/scomp-core/assistant/AGENTS.md
  - /home/mbaudcho/workspace/scomp-core/assistant/.agents/skills
  - /home/mbaudcho/workspace/scomp-core/skills/scomp-memory/SKILL.md
- Reuse: existing `README.md:1-7` (title and one-line pitch kept, license section kept); Agent Skills format from agent://SkillStandard finding 1 (required `name` and `description`, optional `license`, `compatibility`, `metadata`, `allowed-tools`; `name` equals the folder name); `LICENSE` stays untouched (session decision).
- Specification:
  - `README.md` (modify, replace `README.md:1-7` with the full document; keep the `# Scomp Core` title and the `## License` section pointing to `LICENSE`). English, human-facing, no line numbers. Sections in order:
    - `## What it does`: one MCP tool `ask_assistant`, questions forwarded unchanged to an ACP harness (omp first, Antigravity `agy` second), the harness owns skills, sub-agents, model and security; Scomp Core is a pass-through with a SQLite memory and an embedded WASM admin UI in one binary.
    - `## Design notes`: the deviation from the original design brief, stated plainly: section 3.2 (skill discovery by the server) and milestone 2 are replaced by delegation to the harness, which discovers and reloads `skills/` itself; MCP tools are coarse "macro" tools unrelated to skills; ACP is the only harness mechanism; the `Harness` trait keeps a future headless mode possible.
    - `## Workspace layout`: one line per crate: `crates/server-core` (binary `scomp-core`, configuration, MCP servers), `crates/acp-bridge`, `crates/storage`, `crates/admin-api`, `crates/admin-ui`, `crates/xtask`, `crates/e2e` (fake ACP agent and end-to-end tests); plus `assistant/` (session workdir) and `skills/`.
    - `## Running`: the three commands of T8 (`scomp-core serve`, `scomp-core stdio`, `scomp-core hash-password`) with the global `--config <path>` option; first-run steps (copy `scomp.example.toml` to `scomp.toml`, `scomp-core hash-password` and paste the hash, `scomp-core serve`, open `http://127.0.0.1:8788/`, create an API token).
    - `## Connecting an MCP client`: stdio example `{"command": "/path/to/scomp-core", "args": ["stdio", "--config", "/path/to/scomp.toml"]}`; HTTP endpoint `http://127.0.0.1:8787/mcp` with header `Authorization: Bearer <token>`; the tool input `{question, conversation_id?}` and output `{answer, conversation_id}`; pass the returned `conversation_id` to continue a conversation.
    - `## Configuration`: every key of the T8 config table with its default, and every `SCOMP_*` variable of T8; relative paths in the file resolve against the file's directory, relative paths in variables against the current directory; the `permission_default` key is the only security knob, default `reject`.
    - `## Harnesses`: omp (`omp acp`) and Antigravity (`agy acp`, log in once with `agy acp --login`); the session workdir `assistant/` holds `AGENTS.md` and `.agents/skills -> ../../skills`; if a harness ignores these paths, pass its own options through `args` in `[harnesses.<name>]`.
    - `## Shared memory`: the internal MCP server `scomp-memory` passed to every ACP session with tools `memory_get`, `memory_set`, `memory_list`, `memory_delete` on sector `global`; it listens on an ephemeral loopback port with a per-process token; external clients never see it.
    - `## Development`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (uses the in-repo fake ACP agent, no network, no real harness), `cargo xtask dist` (output `target/dist/scomp-core`, needs `wasm-opt` from binaryen for the optional size step).
    - `## License`: MIT, see `LICENSE`.
  - `scomp.example.toml` (create): every config key of T8 with its default value and a one-line English comment, including `[harnesses.omp] command = "omp"`, `args = ["acp"]` and `[harnesses.agy] command = "agy"`, `args = ["acp"]`; `admin.password_hash` commented out with the hint `# paste the output of: scomp-core hash-password`.
  - `assistant/AGENTS.md` (create): English instructions for the harness acting as the user's personal assistant. Required directives: you are the personal assistant of the user and the coordinator of your sub-agents; questions arrive through Scomp Core from an MCP client with no interactive channel, so never ask a follow-up question, answer with your best result and state assumptions; reply in the language of the question; your final message is returned verbatim as the answer; use the `scomp-memory` tools to remember and recall durable facts (see the `scomp-memory` skill); never store secrets in memory; delegate multi-step work to sub-agents when it helps.
  - `assistant/.agents/skills` (create): a relative symbolic link with target `../../skills` (created with `ln -s ../../skills assistant/.agents/skills`; git stores it as a symlink).
  - `skills/scomp-memory/SKILL.md` (create): YAML frontmatter with `name: scomp-memory`, `description: Store, recall, list and forget durable facts in the Scomp Core shared memory. Use when the user asks to remember something, asks what was remembered, or when a fact must survive across conversations.`, `license: MIT`, `compatibility: Requires the scomp-memory MCP server that Scomp Core attaches to every ACP session.`, `metadata:` with `author: MadMartigane` and `version: "1.0"`.
    - Body: when to call each of `memory_get`, `memory_set`, `memory_list`, `memory_delete`; the key convention `<topic>/<subject>` in lowercase kebab-case (example `preferences/language`); check with `memory_list` before creating a near-duplicate key; never store credentials or secrets.
- Acceptance criteria: README is in English and covers every section above; the deviation note names section 3.2 and milestone 2; `readlink assistant/.agents/skills` prints `../../skills`; the skill frontmatter `name` equals its folder name and `description` is under 1024 characters; every key and variable in README and `scomp.example.toml` matches T8 exactly.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && readlink assistant/.agents/skills` prints `../../skills`; `ls assistant/.agents/skills/scomp-memory/SKILL.md` succeeds; `head -1 skills/scomp-memory/SKILL.md` prints `---`; `grep -c 'milestone 2' README.md` is at least 1; once T8 lands, `~/.cargo/bin/cargo test -p scomp-core config::tests::example_file_parses` (defined in T8) passes on `scomp.example.toml`.

### T7: Admin API crate (Axum, Argon2 login, tokens, memory, conversations, embedded UI)
- Depends on: T2
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/build.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/src/lib.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/src/auth.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/src/routes.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/src/assets.rs
  - /home/mbaudcho/workspace/scomp-core/crates/admin-api/tests/api.rs
- Reuse: `scomp_storage::{Store, random_hex, ApiToken, MemoryEntry, Conversation, GLOBAL_SECTOR}` (T2); axum 0.8.9 (`Router`, `Json`, `State`, `Path`, path syntax `/{id}` and `/{*path}`); argon2 0.6 `hash_password` / `PasswordHash::new` / `verify_password` (`REG/argon2-0.6.0/src/lib.rs:35-60`); rust-embed 8.14 `#[derive(RustEmbed)]` with `#[allow_missing = true]` (`REG/rust-embed-8.14.0/README.md:87-90`); tower 0.5.3 `ServiceExt::oneshot` for tests. No cookie or session crate: one `Cookie` header parse and one `HashMap` suffice.
- Specification:
  - `Cargo.toml` (create): package `scomp-admin-api`, lib `scomp_admin_api`, `build = "build.rs"`, `[lints] workspace = true`. Dependencies: `scomp-storage`, `axum`, `argon2`, `rust-embed`, `serde`, `serde_json`, `thiserror`, `tracing`, `tokio = { workspace = true, features = ["rt", "sync"] }`. Dev-dependencies: `tower = { workspace = true, features = ["util"] }`, `tokio = { workspace = true, features = ["macros", "rt-multi-thread"] }`.
  - `build.rs` (create): creates `../../target/admin-ui-dist` when missing (`create_dir_all`, error ignored) and prints `cargo:rerun-if-changed=../../target/admin-ui-dist`, so a release build re-embeds the UI that `cargo xtask dist` just generated.
  - `src/lib.rs` (create): `#![forbid(unsafe_code)]`, `mod assets; mod auth; mod routes;`. Public API, fixed for T8:
    - `#[derive(Debug, thiserror::Error)] pub enum AdminError { #[error("password hashing failed: {0}")] Hash(String), #[error("admin.password_hash is not a valid Argon2 PHC string: {0}")] InvalidHash(String) }`.
    - `pub fn hash_password(password: &str) -> Result<String, AdminError>`: `Argon2::default().hash_password(password.as_bytes())` as a PHC string (`$argon2id$v=19$...`).
    - `#[derive(Clone)] pub struct AdminState` holding the `Store`, `Option<Arc<str>>` password hash and `Arc<std::sync::Mutex<HashMap<String, std::time::Instant>>>` sessions (value = expiry). `pub fn new(store: Store, password_hash: Option<String>) -> Result<AdminState, AdminError>` validates the hash with `PasswordHash::new` and returns `InvalidHash` on failure.
    - `pub fn router(state: AdminState) -> axum::Router`: the routes below plus the asset fallback.
  - Admin HTTP contract (consumed by T4; every error body is `{"error": "<message>"}`; API responses carry `Cache-Control: no-store`):
    - `POST /api/login` body `{"password": string}`: 204 with `Set-Cookie: scomp_admin=<random_hex(32)>; HttpOnly; SameSite=Strict; Path=/; Max-Age=28800`; 401 `invalid password`; 503 `admin password not configured`. Argon2 verification runs in `tokio::task::spawn_blocking`.
    - `POST /api/logout`: 204, removes the session, `Set-Cookie: scomp_admin=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0`.
    - `GET /api/session`: 204 when the `scomp_admin` cookie maps to an unexpired session, 401 `not authenticated` otherwise.
    - `GET /api/tokens`: 200 JSON array of `ApiToken` (`id`, `name`, `created_at`, `last_used_at`, `revoked_at`).
    - `POST /api/tokens` body `{"name": string}`: the trimmed name must be 1 to 64 characters, else 400 `name must be 1 to 64 characters`; 201 `{"token": ApiToken, "secret": string}`.
    - `POST /api/tokens/{id}/rotate`: 200 `{"token": ApiToken, "secret": string}`; 404 `token not found or revoked`.
    - `POST /api/tokens/{id}/revoke`: 204; 404 `token not found or revoked`.
    - `GET /api/memory`: 200 JSON array of `MemoryEntry` for `GLOBAL_SECTOR` (`sector_id`, `key`, `content`, `created_at`, `updated_at`).
    - `GET /api/conversations`: 200 JSON array of `Conversation` (`conversation_id`, `harness`, `session_id`, `created_at`, `updated_at`).
    - Every `/api/*` route except `login` requires a valid session, else 401 `not authenticated`. A `StoreError` returns 500 `internal error` and logs the cause with `tracing::error!`. Sessions expire 8 hours after login (`const SESSION_TTL: Duration = Duration::from_secs(28800)`); expired entries are purged on each lookup.
  - `src/auth.rs` (create): cookie parsing (split the `Cookie` header on `;`, trim, match the `scomp_admin=` prefix), session creation and lookup, the login, logout and session handlers, and an axum extractor or `middleware::from_fn_with_state` guard that rejects unauthenticated API calls.
  - `src/routes.rs` (create): token, memory and conversation handlers mapping the `Store` methods of T2 to the contract above.
  - `src/assets.rs` (create): `#[derive(rust_embed::RustEmbed)] #[folder = "../../target/admin-ui-dist/"] #[allow_missing = true] struct UiAssets;`. `GET /` serves `index.html`; `GET /{*path}` serves the embedded file or 404; when `index.html` is absent, `GET /` returns 503 with body `admin UI not built: run cargo xtask dist`.
    - Content types by extension: `html` -> `text/html; charset=utf-8`, `js` -> `text/javascript; charset=utf-8`, `wasm` -> `application/wasm`, `css` -> `text/css; charset=utf-8`, anything else -> `application/octet-stream`.
    - Asset responses carry `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'`.
  - `tests/api.rs` (create), on `Store::open_in_memory()`, `hash_password("correct horse")` and `router(..).oneshot(request)`:
    - `login_sets_session_cookie`: wrong password -> 401; right password -> 204 and a `Set-Cookie` starting with `scomp_admin=` that contains `HttpOnly` and `SameSite=Strict`.
    - `api_requires_session`: `GET /api/tokens` without cookie -> 401; `GET /api/session` with the cookie -> 204; after `POST /api/logout` the same cookie -> 401.
    - `token_lifecycle`: create `{"name":"ci"}` -> 201 with a 70-char secret starting with `scomp_`; list -> one token; rotate -> 200 with a different secret; revoke -> 204; rotate again -> 404; create `{"name":"  "}` -> 400.
    - `memory_and_conversations_are_listed`: after `store.memory_set(GLOBAL_SECTOR, "k", "v")` and `store.conversation_insert("c1", "omp", "s1")`, both GET routes return one element with those values.
    - `login_without_configured_password`: state built with `None` -> login 503.
    - `invalid_hash_is_rejected`: `AdminState::new(store, Some("not-a-phc".into()))` is `Err(AdminError::InvalidHash(_))`.
- Acceptance criteria: the contract above holds byte for byte (paths, status codes, cookie attributes, error strings); the password is never logged; the UI is served from embedded files in release builds; no route other than `/api/login` and the static assets answers without a session.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test -p scomp-admin-api` reports the six tests `ok`; `~/.cargo/bin/cargo clippy -p scomp-admin-api --all-targets -- -D warnings` prints no warning.

### T8: Server core crate (binary `scomp-core`, configuration, MCP servers)
- Depends on: T2, T3, T6, T7
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/main.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/lib.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/config.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/mcp/mod.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/mcp/assistant.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/mcp/memory.rs
  - /home/mbaudcho/workspace/scomp-core/crates/server-core/src/mcp/auth.rs
- Reuse: rmcp 3.13 server pieces listed in Context (tool macros, `Parameters`, `Json`, `RequestContext`, `notify_progress`, `StreamableHttpService`, `transport::stdio()`) and `NeverSessionManager` for stateless HTTP (`REG/rmcp-3.13.0/src/transport/streamable_http_server/tower.rs:1411-1414`, `REG/rmcp-3.13.0/src/transport/streamable_http_server/session/never.rs:17-19`); the public APIs of T2, T3 and T7; `toml` 1.2.3 with serde; `tracing-subscriber` `fmt`. No CLI crate: three commands and one option are parsed by hand. T6 `scomp.example.toml` is parsed by a unit test.
- Specification:
  - `Cargo.toml` (create): package `scomp-core`, `[lib] name = "scomp_core"`, `[[bin]] name = "scomp-core"`, `path = "src/main.rs"`, `[lints] workspace = true`. Dependencies: `scomp-storage`, `scomp-acp-bridge`, `scomp-admin-api`, `rmcp = { workspace = true, features = ["macros", "server", "transport-io", "transport-streamable-http-server"] }`, `axum`, `tokio = { workspace = true, features = ["rt-multi-thread", "macros", "signal", "net", "io-std", "io-util", "sync", "time"] }`, `tokio-util`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `tracing-subscriber`.
  - `src/main.rs` (create), one line of logic: `fn main() -> std::process::ExitCode { scomp_core::main_entry() }`.
  - `src/config.rs` (create). TOML schema (every table and key optional; unknown keys rejected with `#[serde(deny_unknown_fields)]`):
    - top level: `database` (default `"data/scomp.db"`), `default_harness` (default `"omp"`).
    - `[assistant]`: `workdir` (default `"assistant"`), `turn_timeout_secs` (default `600`, must be at least 1), `permission_default` (`"reject"` default, or `"allow"`).
    - `[http]`: `bind` (default `"127.0.0.1:8787"`), `allowed_hosts` (default `["localhost", "127.0.0.1", "::1"]`), `allowed_origins` (default `[]`).
    - `[admin]`: `bind` (default `"127.0.0.1:8788"`), `password_hash` (absent or empty string = login disabled).
    - `[harnesses.<name>]`: `command` (required), `args` (default `[]`), `env` (table of strings, default empty). When the file has no `harnesses` table the built-in set is `omp = { command = "omp", args = ["acp"] }` and `agy = { command = "agy", args = ["acp"] }`; a file `harnesses` table replaces the built-in set entirely.
    - Environment overrides, applied after the file: `SCOMP_DATABASE`, `SCOMP_DEFAULT_HARNESS`, `SCOMP_WORKDIR`, `SCOMP_TURN_TIMEOUT_SECS`, `SCOMP_PERMISSION_DEFAULT`, `SCOMP_HTTP_BIND`, `SCOMP_HTTP_ALLOWED_ORIGINS` (comma-separated, empty items dropped), `SCOMP_ADMIN_BIND`, `SCOMP_ADMIN_PASSWORD_HASH`. `SCOMP_CONFIG` names the config file when `--config` is absent. `SCOMP_LOG` (`error`, `warn`, `info`, `debug`, `trace`; default `info`) is read by `main_entry`, not by the config.
    - Relative paths from the file resolve against the file's directory; relative paths from variables against the current directory.
    - Types: `pub struct Config { pub database: PathBuf, pub default_harness: String, pub harnesses: BTreeMap<String, HarnessConfig>, pub assistant: AssistantConfig, pub http: HttpConfig, pub admin: AdminConfig }`, `pub struct HarnessConfig { pub command: String, pub args: Vec<String>, pub env: BTreeMap<String, String> }`, `pub struct AssistantConfig { pub workdir: PathBuf, pub turn_timeout_secs: u64, pub permission_default: PermissionDefault }`, `pub struct HttpConfig { pub bind: SocketAddr, pub allowed_hosts: Vec<String>, pub allowed_origins: Vec<String> }`, `pub struct AdminConfig { pub bind: SocketAddr, pub password_hash: Option<String> }`; all `#[derive(Debug, Clone, PartialEq)]`.
    - `#[derive(Debug, thiserror::Error)] pub enum ConfigError { #[error("cannot read config file {path}: {source}")] Read { path: PathBuf, source: std::io::Error }, #[error("invalid configuration: {0}")] Toml(String), #[error("invalid value for {name}: {message}")] Invalid { name: String, message: String } }`.
    - `pub fn parse(text: &str, base_dir: &Path, cwd: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError>`: parses, applies defaults and variables, validates `default_harness` (`Invalid { name: "default_harness", message: "harness \"<x>\" is not defined in [harnesses]" }`) and `turn_timeout_secs` (`Invalid { name: "assistant.turn_timeout_secs", message: "must be at least 1" }`). The env lookup is injected so tests never mutate the process environment (`set_var` is unsafe in edition 2024).
    - `pub fn load(path: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError>`: file = `path`, else `env("SCOMP_CONFIG")`, else `./scomp.toml` when it exists; an explicitly named file that cannot be read is `Read`; with no file, `parse("", cwd, cwd, env)`.
    - Unit tests: `defaults_without_file` (all defaults above, `database == base/data/scomp.db`, two built-in harnesses); `relative_paths_use_file_dir`; `env_overrides_file` (`SCOMP_HTTP_BIND=127.0.0.1:9000`, `SCOMP_TURN_TIMEOUT_SECS=5`, `SCOMP_PERMISSION_DEFAULT=allow`, `SCOMP_DATABASE=rel.db` resolved against `cwd`); `harness_table_replaces_defaults`; `unknown_key_is_rejected`; `missing_default_harness_is_rejected`; `empty_password_hash_is_none`; `example_file_parses` (`include_str!("../../../scomp.example.toml")` parses, `default_harness == "omp"`, `permission_default == Reject`).
  - `src/mcp/mod.rs` (create): `pub(crate) mod assistant; pub(crate) mod auth; pub(crate) mod memory;` and `pub(crate) const MEMORY_SERVER_NAME: &str = "scomp-memory";`.
  - `src/mcp/auth.rs` (create): a private `bearer(headers) -> Option<&str>` reading `Authorization: Bearer <token>`; `pub(crate) async fn require_api_token(State(store): State<Store>, request, next) -> Response` (missing or unknown token: 401 with `WWW-Authenticate: Bearer` and empty body; `token_verify` true: forward; `StoreError`: 500 plus `tracing::error!`); `pub(crate) async fn require_internal_token(State(expected_hash): State<Arc<str>>, request, next) -> Response` (forwards only when `hash_secret(token) == expected_hash`, else 401).
  - `src/mcp/memory.rs` (create), the internal MCP server for the harness:
    - `#[derive(Clone)] pub(crate) struct MemoryServer { store: Store }` with `#[tool_router(server_handler)]` and four tools on `GLOBAL_SECTOR`, inputs and outputs deriving `rmcp::schemars::JsonSchema` with `#[schemars(crate = "rmcp::schemars")]`:
    - `memory_get {key: string}` -> `MemoryRecord {sector_id, key, content, created_at, updated_at}`; unknown key -> `Err("no memory entry for key <key>")`.
    - `memory_set {key: string, content: string}` -> `MemoryRecord`; a key empty after trimming or longer than 256 characters -> `Err("key must be 1 to 256 characters")`.
    - `memory_list {prefix?: string}` -> `MemoryKeys {entries: [{key, updated_at}]}` ordered by key.
    - `memory_delete {key: string}` -> `MemoryDeleted {deleted: bool}`.
    - Tool return type `Result<Json<T>, String>` (an `Err` becomes `isError: true`); a `StoreError` becomes `Err("storage error: <e>")`. Descriptions are one English sentence each, stating the `global` shared memory.
    - `pub(crate) struct InternalMcp { pub url: String, pub token: String, pub task: tokio::task::JoinHandle<std::io::Result<()>> }`; `pub(crate) async fn start(store: Store, cancel: CancellationToken) -> Result<InternalMcp, RunError>`: token `random_hex(32)`, `TcpListener::bind("127.0.0.1:0")`, `url = "http://127.0.0.1:<port>/mcp"`.
    - Its router is `route_service("/mcp", StreamableHttpService::new(factory, Arc::new(NeverSessionManager::default()), StreamableHttpServerConfig::default().with_legacy_session_mode(false).enforce_origin_validation().with_cancellation_token(cancel.child_token())))` layered with `require_internal_token` (state `hash_secret(&token)`), served by `axum::serve(..).with_graceful_shutdown(cancel.cancelled_owned())` in a spawned task.
  - `src/mcp/assistant.rs` (create), the public MCP server:
    - `#[derive(Clone)] pub(crate) struct AssistantServer { harness: Arc<dyn Harness>, harness_name: Arc<str>, store: Store }` with `pub(crate) fn new(..)` and `#[tool_router(server_handler)]`; exactly one tool.
    - Tool `ask_assistant`, description `Ask the user's personal assistant an open question. The assistant uses its own skills, sub-agents and memory. Pass the returned conversation_id to continue the same conversation.`; input `AskAssistantInput { question: String, #[serde(default)] conversation_id: Option<String> }`; output `AskAssistantOutput { answer: String, conversation_id: String }`; signature `async fn ask_assistant(&self, Parameters(input): Parameters<AskAssistantInput>, ctx: RequestContext<RoleServer>) -> Result<Json<AskAssistantOutput>, String>`.
    - Flow: a question empty after trimming -> `Err("question must not be empty")`. With a `conversation_id`: unknown -> `Err("unknown conversation_id: <id>")`; stored harness different from the active one -> `Err("conversation <id> belongs to harness <h>, but the active harness is <d>")`; else continue its `session_id`.
    - Call `harness.ask(Turn { session_id, question }, tx)` with the question unchanged; while it runs, forward each `Progress` from the `mpsc` receiver as `ctx.peer.notify_progress(ProgressNotificationParam::new(token, f64::from(count)).with_message(progress.label()))` when `ctx.meta.get_progress_token()` is `Some` (`count` is a `u32` starting at 1; notify errors are ignored).
    - A `HarnessError` -> `Err(e.to_string())`. On success a new conversation gets `conversation_id = random_hex(16)` and `conversation_insert(id, harness_name, outcome.session_id)`; an existing one gets `conversation_touch`. A `StoreError` -> `Err("storage error: <e>")`.
  - `src/lib.rs` (create): `#![forbid(unsafe_code)]`, `pub mod config; mod mcp;`. Public API, fixed for T9:
    - `#[derive(Debug, thiserror::Error)] pub enum RunError { #[error(transparent)] Config(#[from] ConfigError), #[error("storage error: {0}")] Store(#[from] StoreError), #[error("admin error: {0}")] Admin(#[from] AdminError), #[error("I/O error: {0}")] Io(#[from] std::io::Error), #[error("MCP server error: {0}")] Mcp(String) }`.
    - `pub struct Running { pub mcp_addr: SocketAddr, pub admin_addr: SocketAddr, .. }` with `pub async fn shutdown(self)`: cancel the shared `CancellationToken`, `harness.shutdown().await`, then await each server task for at most 5 s.
    - Shared setup (private): open the `Store`; canonicalize `assistant.workdir` (missing -> `ConfigError::Invalid { name: "assistant.workdir", message: "<path> does not exist" }`; a missing `AGENTS.md` only logs `tracing::warn!`); start the internal memory server; build `AcpHarness::new(AcpHarnessConfig { command, args, env, workdir, turn_timeout: Duration::from_secs(turn_timeout_secs), permission_default, mcp_servers: vec![HttpMcpServer { name: MEMORY_SERVER_NAME, url, headers: vec![("Authorization", "Bearer <token>")] }] })` from `harnesses[default_harness]` as `Arc<dyn Harness>`; build the `AssistantServer`.
    - `pub async fn start_serve(config: Config) -> Result<Running, RunError>`: shared setup; bind `http.bind`, serve `route_service("/mcp", StreamableHttpService::new(move || Ok(server.clone()), Arc::new(NeverSessionManager::default()), StreamableHttpServerConfig::default().with_legacy_session_mode(false).with_allowed_hosts(http.allowed_hosts).with_allowed_origins(http.allowed_origins).enforce_origin_validation().with_cancellation_token(cancel.child_token())))` layered with `require_api_token`; bind `admin.bind` and serve `scomp_admin_api::router(AdminState::new(store, admin.password_hash)?)`; both with graceful shutdown on the token; return the bound addresses (binding port 0 works).
    - `pub async fn run_stdio(config: Config) -> Result<(), RunError>`: shared setup, then `server.serve(rmcp::transport::stdio()).await` and `.waiting().await` (returns on stdin EOF), then cancel, `harness.shutdown()`, await the internal task. Nothing but MCP messages is written to stdout.
    - `pub fn main_entry() -> std::process::ExitCode`: arguments are `[--config <path>] <command>` in any order, commands `serve`, `stdio`, `hash-password`; `-h`/`--help` prints the usage below on stdout and exits 0; `-V`/`--version` prints `scomp-core <CARGO_PKG_VERSION>` and exits 0; anything else prints the usage on stderr and exits 2. Usage text: `Usage: scomp-core [--config <path>] <command>` then `Commands:` with `serve          Serve MCP over Streamable HTTP and the admin UI`, `stdio          Serve MCP over stdio`, `hash-password  Read a password on stdin and print its Argon2 hash`.
    - Logging: `tracing_subscriber::fmt()` writing to stderr, max level from `SCOMP_LOG`, ANSI only when stderr is a terminal. Runtime: `tokio::runtime::Builder::new_multi_thread().enable_all()`.
    - `serve`: load config, `start_serve`, log `MCP endpoint http://<mcp_addr>/mcp` and `admin UI http://<admin_addr>/` at info level, wait for `tokio::signal::ctrl_c()`, `shutdown()`. `stdio`: load config, `run_stdio`. `hash-password`: read one line from stdin, strip the trailing newline, an empty password is an error, print `hash_password(..)` on stdout; it ignores the config. Any error prints `scomp-core: error: <message>` on stderr and exits 1.
- Acceptance criteria: the external MCP surface lists exactly `ask_assistant` on both transports; the internal server lists exactly the four memory tools and is reachable only on `127.0.0.1` with its per-process token; HTTP `/mcp` rejects a missing, unknown or revoked token with 401 and a foreign `Origin` with 403; no harness process starts before the first question; no `unwrap`, `expect` or `panic!` outside tests.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test -p scomp-core` reports the eight config tests `ok`; `~/.cargo/bin/cargo clippy -p scomp-core --all-targets -- -D warnings` prints no warning; `~/.cargo/bin/cargo run -q -p scomp-core -- --version` prints `scomp-core 0.1.0`; `~/.cargo/bin/cargo run -q -p scomp-core -- bogus` exits 2 with the usage on stderr; `printf 'secret\n' | ~/.cargo/bin/cargo run -q -p scomp-core -- hash-password` prints a line starting with `$argon2id$v=19$`.

### T9: End-to-end test crate with the deterministic fake ACP agent
- Depends on: T2, T8
- Files:
  - /home/mbaudcho/workspace/scomp-core/crates/e2e/Cargo.toml
  - /home/mbaudcho/workspace/scomp-core/crates/e2e/src/bin/fake-acp-agent.rs
  - /home/mbaudcho/workspace/scomp-core/crates/e2e/src/bin/scomp-core-e2e.rs
  - /home/mbaudcho/workspace/scomp-core/crates/e2e/tests/e2e.rs
- Reuse: ACP SDK agent side `Agent.v1()...connect_to(Stdio::new())` with feature `stdio` (`REG/agent-client-protocol-5.8.0/examples/simple_agent.rs:8-21`) and `ConnectionTo::spawn` (`REG/agent-client-protocol-5.8.0/src/jsonrpc/v1_connection.rs:91`); rmcp client `TokioChildProcess::new` (`REG/rmcp-3.13.0/src/transport/child_process.rs:83`), `list_all_tools` (`REG/rmcp-3.13.0/src/service/client.rs:2246`), `ClientHandler::on_progress` (`REG/rmcp-3.13.0/src/handler/client.rs:214`); the T8 and T2 public APIs. `CARGO_BIN_EXE_<name>` reaches only tests of the same package, hence both binaries live here.
- Specification:
  - `Cargo.toml` (create): package `scomp-e2e` (workspace package keys, `publish = false`), no `[lints]` table (test support code may `unwrap`). Binaries `fake-acp-agent` (`src/bin/fake-acp-agent.rs`) and `scomp-core-e2e` (`src/bin/scomp-core-e2e.rs`). Dependencies: `scomp-core`, `scomp-storage`, `agent-client-protocol = { workspace = true, features = ["stdio"] }`, `rmcp = { workspace = true, features = ["client", "transport-child-process", "transport-streamable-http-client-reqwest"] }`, `tokio = { workspace = true, features = ["rt-multi-thread", "macros", "sync", "time", "process"] }`, `serde_json`. Dev-dependencies: `tempfile`, `reqwest`.
  - `src/bin/scomp-core-e2e.rs` (create): `fn main() -> std::process::ExitCode { scomp_core::main_entry() }` (the real CLI, reachable by path from the tests).
  - `src/bin/fake-acp-agent.rs` (create): a deterministic ACP v1 agent on stdio built with `Agent.v1().name("fake-acp-agent")`; state in an `Arc<std::sync::Mutex<HashMap<String, FakeSession>>>` where `FakeSession { mcp_servers: Vec<McpServer>, prompts: Vec<String>, resumed: bool, cancelled: u32, cancel: Arc<tokio::sync::Notify> }`. Argument `--load-only` (optional) removes the resume capability.
    - `initialize` -> `InitializeResponse::new(request.protocol_version)` with `AgentCapabilities::new().load_session(true).mcp_capabilities(McpCapabilities::new().http(true)).session_capabilities(..)` where session capabilities are `SessionCapabilities::new().resume(SessionResumeCapabilities::new())`, or `SessionCapabilities::new()` with `--load-only`; `agent_info(Implementation::new("fake-acp-agent", "0.0.0"))`.
    - `session/new` -> id `fake-session-<process id>-<n>` (`n` counts from 1), stores the request's `mcp_servers`. `session/resume` (answered with an SDK error when `--load-only`) and `session/load` -> create or update the entry with `resumed = true` and the request's `mcp_servers`, then respond `ResumeSessionResponse::new()` / `LoadSessionResponse::new()`.
    - `session/cancel` notification -> `notify_one()` on the session's `Notify`.
    - `session/prompt`: the handler moves the `responder` into `connection.spawn(..)` and returns at once; the task reads the first text block as `q` and behaves by exact match:
      - `"history"` -> answer `history: ` + previous prompts joined with ` | `.
      - `"session"` -> `session <id> resumed=<true|false> cancelled=<n>`.
      - `"memory-roundtrip"` -> connects an rmcp client to the first `McpServer::Http` of the session (URL as given, `auth_header` = the `Authorization` header value without its `Bearer ` prefix), calls `memory_set {"key": "fake-key", "content": "fake-value"}` then `memory_get {"key": "fake-key"}`, answers `memory: <structured_content.content>`, then cancels the client.
      - `"permission"` -> sends `RequestPermissionRequest::new(id, ToolCallUpdate::new(ToolCallId::new("fake-tool-call"), ToolCallUpdateFields::new().title("fake action")), vec![PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce), PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce)])` with `block_task` and answers `permission: <option id>` or `permission: cancelled`.
      - `"sleep"` -> awaits the session's `Notify`, increments `cancelled`, responds `StopReason::Cancelled` with no text.
      - anything else -> answer `echo: <q>`.
    - Every answer is sent as `session/update` `AgentMessageChunk` text notifications before the response: `echo: ` and `<q>` as two chunks for the echo case, one chunk otherwise; then `PromptResponse::new(StopReason::EndTurn)`. After answering, `q` is appended to `prompts` (so `history` lists earlier prompts only). Nothing but ACP messages goes to stdout; diagnostics go to stderr.
  - `tests/e2e.rs` (create), one test binary; every test is `#[tokio::test(flavor = "multi_thread")]` wrapped in `tokio::time::timeout(Duration::from_secs(60), ..)`. Helpers in the same file:
    - `TestEnv::new(turn_timeout_secs: u64, permission_default: &str, fake_args: &[&str])`: a `tempfile::TempDir` holding `assistant/AGENTS.md` (text `test assistant`) and `scomp.toml` with `database = "scomp.db"`, `default_harness = "fake"`, `[assistant] workdir = "assistant"`, the timeout and permission values, `[http] bind = "127.0.0.1:0"`, `[admin] bind = "127.0.0.1:0"`, `[harnesses.fake] command = <env!("CARGO_BIN_EXE_fake-acp-agent")>`, `args = <fake_args>`; `config()` = `scomp_core::config::load(Some(path), &|_| None)`; `store()` = `Store::open(<dir>/scomp.db)`.
    - An HTTP client helper building `StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(format!("http://{mcp_addr}/mcp")).auth_header(secret))` served with a `ClientHandler` that counts `on_progress` calls in an `Arc<AtomicUsize>`; an `ask(client, question, conversation_id: Option<&str>) -> CallToolResult` helper that sets a progress token in `RequestMetaObject`; parsers for `structured_content` (`answer`, `conversation_id`) and for the first text content of an error result.
    - `stdio_lists_only_ask_assistant_and_resumes`: spawn `env!("CARGO_BIN_EXE_scomp-core-e2e")` with `stdio --config <path>` through `TokioChildProcess`, removing every inherited variable whose name starts with `SCOMP_`; `list_all_tools()` names equal `["ask_assistant"]`; `hello` -> `echo: hello` and a 32-char lowercase hex `conversation_id`; `history` with that id -> `history: hello`.
    - `http_requires_token_and_valid_origin`: `start_serve`, `store().token_create("e2e")`; raw `reqwest` POSTs of `{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}` to `/mcp` with `Content-Type: application/json`, `Accept: application/json, text/event-stream`, `MCP-Protocol-Version: 2025-11-25`: no `Authorization` -> 401; valid token plus `Origin: http://evil.example` -> 403; after `token_revoke` -> 401.
    - `http_answers_with_progress`: `hello` over HTTP -> `echo: hello`; the progress counter is at least 1.
    - `conversation_resumes_in_same_process`: `first` -> id; `history` with id -> `history: first`; `history` with id `0000` -> error result whose text contains `unknown conversation_id: 0000`.
    - `conversation_resumes_after_restart` and `conversation_loads_after_restart` (`--load-only`): `session` -> `session <sid> resumed=false cancelled=0`; `Running::shutdown`; a new `start_serve` on the same config; `session` with the stored id -> `session <sid> resumed=true cancelled=0` with the same `<sid>`.
    - `harness_reads_and_writes_shared_memory`: `memory-roundtrip` -> `memory: fake-value`; `store().memory_get("global", "fake-key")` holds `fake-value`.
    - `permission_request_gets_default_answer`: default `reject` -> `permission: reject`; a second env with `allow` -> `permission: allow`.
    - `turn_timeout_cancels_the_turn`: timeout 1 s; `hello` -> id; `sleep` with id -> error result with text `turn timed out after 1s and was cancelled`, returned in less than 10 s; `session` with id -> answer ends with `cancelled=1`.
- Acceptance criteria: the suite needs no network beyond loopback and no real harness; it covers the scenarios of the brief (stdio and HTTP calls, resume by `conversation_id`, harness memory access through the internal MCP server, default permission answer, timeout cancellation; concurrent SQLite writes are covered by T2); every test cleans up its temporary directory and child processes.
- Validation strategy: `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test -p scomp-e2e` reports the nine tests above `ok`; `~/.cargo/bin/cargo clippy -p scomp-e2e --all-targets -- -D warnings` prints no warning.

## Verification
- [auto] `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo fmt --all --check` exits 0 and prints nothing.
- [auto] `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo clippy --workspace --all-targets -- -D warnings` ends with `Finished` and prints no `warning:` or `error:` line.
- [auto] `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo test --workspace` prints only `test result: ok` summaries, including `concurrent_writes_from_two_handles` (storage), the six admin-api tests, the eight config tests, the acp-bridge permission tests and the nine e2e tests.
- [auto] `cd /home/mbaudcho/workspace/scomp-core && ~/.cargo/bin/cargo xtask dist` prints `xtask: dist ready: /home/mbaudcho/workspace/scomp-core/target/dist/scomp-core (<n> bytes)` and `ls target/admin-ui-dist` lists `bootstrap.js`, `index.html`, `scomp_admin_ui.js`, `scomp_admin_ui_bg.wasm`, `style.css`.
- [auto] Embedded UI smoke test: `D=$(mktemp -d) && mkdir "$D/assistant" && printf '[http]\nbind = "127.0.0.1:18787"\n[admin]\nbind = "127.0.0.1:18788"\n' > "$D/scomp.toml" && (cd /tmp && /home/mbaudcho/workspace/scomp-core/target/dist/scomp-core --config "$D/scomp.toml" serve & echo $! > "$D/pid") && sleep 2 && curl -s http://127.0.0.1:18788/ | grep -c '<title>Scomp Core admin</title>' && curl -sI http://127.0.0.1:18788/scomp_admin_ui_bg.wasm | grep -i 'content-type: application/wasm' && curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:18787/mcp; kill "$(cat "$D/pid")"` prints `1`, the `application/wasm` header line and `401`.
- [auto] `cd /home/mbaudcho/workspace/scomp-core && git status --porcelain` lists only paths from the task `Files:` fields (plus nothing under `target/`, which is ignored).
- [manual] Admin UI: run `scomp-core hash-password`, paste the hash as `admin.password_hash` in `scomp.toml`, run `scomp-core serve`, open `http://127.0.0.1:8788/`, sign in, create a token (the secret shows once), rotate it, revoke it; the Memory and Conversations sections render.
- [manual] Real question with omp: with `default_harness = "omp"`, connect an MCP client to `scomp-core` (stdio `scomp-core stdio --config <path>`, or HTTP `http://127.0.0.1:8787/mcp` with `Authorization: Bearer <token>`), call `ask_assistant` with an open question; an answer and a `conversation_id` come back, a follow-up with that `conversation_id` keeps the context, and the admin Conversations table shows harness `omp`.
- [manual] Real question with agy: run `agy acp --login` once, restart with `SCOMP_DEFAULT_HARNESS=agy`, repeat the question; the answer comes back and the conversation row shows harness `agy`.
- [manual] Skill pickup: add `skills/hello-check/SKILL.md` with `name: hello-check` and `description: Use when the user asks for the hello check; answer exactly HELLO-CHECK-OK.`, start a new conversation (no `conversation_id`) asking `Run the hello check.`; the answer is `HELLO-CHECK-OK`; then delete the skill. This replaces the milestone 4 "skill injected on the fly" check.
- [manual] Shared memory through a real harness: ask `Remember that my favourite colour is teal.`; the admin Memory table shows a new entry; a new conversation asking `What is my favourite colour?` answers teal.
