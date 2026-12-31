# Scomp Core

A standalone MCP (Model Context Protocol) server written in Rust. It bridges MCP clients to agent harnesses driven over ACP (Agent Client Protocol).

## What it does

Scomp Core exposes 8 MCP tools over stdio or Streamable HTTP: `ask_assistant` (for technical coding and operations, excluding general web or deep research), `clarify` and `ship` (framing and end-to-end execution of approved coding tasks), read-only `guide` (returning the global workflow guide, compact user context, and hints for missing canonical memory keys), and 4 canonical shared-memory tools (`recall`, `note`, `search`, `forget`). `ask_assistant` forwards the question unchanged to an agent harness that Scomp Core drives as an ACP client — Antigravity (`agy`) by default, `omp`, or Vibe (`vibe-acp`) — while `clarify` and `ship` prepend `/clarify` and `/ship` to the prompt before forwarding. The harness owns the skills, the sub-agents, the model and the security. Scomp Core is a pass-through that adds a SQLite memory shared with the harness and an embedded WASM admin UI, all in one binary.

## Design notes

The original design brief planned for the server to discover skills itself (section 3.2) and a second milestone around that (milestone 2). Both are replaced by delegation to the harness, which discovers and reloads the files of `skills/` on its own.

- The three ACP tools relate to harness skills: `clarify` and `ship` dispatch the corresponding agy slash-command skills by prefixing the prompt with `/clarify` / `/ship`, while `ask_assistant` is a plain pass-through; the shared-memory tools remain unrelated to skills. `clarify`'s read-only exploration and `ship`'s validated-brief/approval gating are prompt-level skill conventions in the harness rather than server-enforced guarantees.
- ACP is the only way to drive a harness.
- The `Harness` trait keeps a future headless mode possible.

## Workspace layout

- `crates/server-core`: binary `scomp-core`, configuration and MCP servers.
- `crates/acp-bridge`: the `Harness` trait and the ACP client harness.
- `crates/storage`: SQLite storage (memory, conversations, API tokens).
- `crates/admin-api`: Axum admin API and embedded UI.
- `crates/admin-ui`: WASM admin UI.
- `crates/xtask`: `just dist`, `just init` (workspace initializer).
- `crates/e2e`: fake ACP agent and end-to-end tests.
- `workspace/`: session workdir of the harness — tracked seed content (`AGENTS.md`, `.agents/`) plus the runtime directories `projects/`, `harnesses/`, `memory/` created by `just init`.
- `skills/`: skills of the harness, in Agent Skills form.

## Running

```
scomp-core [--config <path>] <command>
```

| Command         | Effect                                                 |
| --------------- | ------------------------------------------------------ |
| `serve`         | Serve MCP over Streamable HTTP and the admin UI        |
| `stdio`         | Serve MCP over stdio                                   |
| `hash-password` | Read a password on stdin and print its Argon2 hash     |
| `init`          | Inspect, create or update the configuration file       |

First run:

1. Copy `scomp.example.toml` to `scomp.toml`.
2. Run `scomp-core hash-password` and paste the hash into `admin.password_hash`.
3. Run `scomp-core serve`.
4. Open `http://127.0.0.1:8788/`, log in and create an API token.

For production deployment on `scomp.baudchon.net` and `scomp.baudchon.me` (`just prod`), see [docs/deploy.md](docs/deploy.md).

## Connecting an MCP client

Over stdio:

```json
{"command": "/path/to/scomp-core", "args": ["stdio", "--config", "/path/to/scomp.toml"]}
```

Over Streamable HTTP: endpoint `http://127.0.0.1:8787/mcp` with the header `Authorization: Bearer <token>`.

The input of the three ACP tools (`ask_assistant`, `clarify`, `ship`) is `{question, conversation_id?}` and their output is `{answer, conversation_id}`. Pass the returned `conversation_id` back to continue the conversation.

### Async MCP Tasks (`io.modelcontextprotocol/tasks`)

`ask_assistant`, `clarify`, and `ship` execute asynchronously via the native **MCP Tasks extension (SEP-2663, `io.modelcontextprotocol/tasks`, protocol `2026-07-28`)** and return `{answer, conversation_id}` when polled to terminal `completed`.

- **Required client capability**: Clients that do not declare `io.modelcontextprotocol/tasks` are explicitly rejected with JSON-RPC `-32021` (`missing_required_client_capability`). There is no silent synchronous fallback.
- **Synchronous tools**: `guide`, `recall`, `note`, `search`, and `forget` remain synchronous and do not require the tasks extension.
- **Progress and polling**: Progress updates are exposed via `statusMessage` when polling `tasks/get` (not `notifications/progress` or `subscriptions/listen`).
- **Cancellation**: Calling `tasks/cancel` cooperatively cancels the running turn by forwarding ACP `session/cancel` to the harness and settling the task as `cancelled`.
- **Concurrency**: Concurrent turns targeting the same `conversation_id` fail with `HarnessError::Busy` (returned as a completed task result with `isError: true`).
- **Error semantics**: Pre-spawn validation errors (such as an empty question or unknown `conversation_id`) return an immediate `CallToolResult` error without creating a task. Runtime harness or storage errors complete the task with `isError: true`. Unknown or evicted task IDs return JSON-RPC `-32602` (`INVALID_PARAMS`).
- **Trust model and restarts**: A single `scomp-core` instance serves a single operator over Streamable HTTP; all authenticated HTTP clients share the server's in-memory task manager with no per-token task isolation, and `stdio` remains single-client with no cross-client task sharing. Task state is ephemeral in memory and is lost on server restart (both in-flight and completed tasks), while SQLite `conversation_id` routing metadata survives and can still resume sessions.

### Conversation history

`GET http://127.0.0.1:8787/conversations/{id}/history` with `Authorization: Bearer <token>` replays a conversation directly via ACP `session/load` (no message history is persisted in SQLite). Responses include `Cache-Control: no-store`.

- `200`: `{conversation_id, harness, session_id, items}`.
- `401`: missing, invalid, or revoked token.
- `404`: unknown conversation.
- `409`: harness mismatch or busy turn.
- `501`: harness does not advertise `loadSession`.
- `502`: harness error.
- `504`: timeout.

Port `8788` remains admin-session-only (`scomp_admin` cookie).

## Configuration

Every table and key is optional. Unknown keys are rejected. Relative paths in the file resolve against the file's directory; relative paths in variables resolve against the current directory. Variables override the file.

| Key                           | Default                              | Variable                      |
| ----------------------------- | ------------------------------------ | ----------------------------- |
| `database`                    | `"data/scomp.db"`                    | `SCOMP_DATABASE`              |
| `assistant.workdir`           | `"workspace"`                        | `SCOMP_WORKDIR`               |
| `assistant.turn_timeout_secs` | `600` (at least 1)                   | `SCOMP_TURN_TIMEOUT_SECS`     |
| `assistant.permission_default`| `"reject"` (or `"allow"`)            | `SCOMP_PERMISSION_DEFAULT`    |
| `http.bind`                   | `"127.0.0.1:8787"`                   | `SCOMP_HTTP_BIND`             |
| `http.allowed_hosts`          | `["localhost", "127.0.0.1", "::1"]`  |                               |
| `http.allowed_origins`        | `[]`                                 | `SCOMP_HTTP_ALLOWED_ORIGINS` (comma-separated) |
| `admin.bind`                  | `"127.0.0.1:8788"`                   | `SCOMP_ADMIN_BIND`            |
| `admin.password_hash`         | absent (login disabled)              | `SCOMP_ADMIN_PASSWORD_HASH`   |
| `tasks.retention_margin_secs` | `300`                                | `SCOMP_TASK_RETENTION_MARGIN_SECS` |
| `tasks.ask_assistant_ttl_secs`| unset (at least 1 when set)          | `SCOMP_TASK_ASK_ASSISTANT_TTL_SECS` |
| `tasks.clarify_ttl_secs`      | unset (at least 1 when set)          | `SCOMP_TASK_CLARIFY_TTL_SECS` |
| `tasks.ship_ttl_secs`         | unset (at least 1 when set)          | `SCOMP_TASK_SHIP_TTL_SECS`    |

Each task's TTL defaults to `effective_turn_timeout_secs + tasks.retention_margin_secs` (`600 + 300 = 900s` with defaults, not `rmcp`'s 300s default), unless overridden for that tool. Because `rmcp`'s `TaskManager` retains terminal tasks for an additional `ttl_ms` past `terminal_at` (sweeping opportunistically on subsequent task calls), this margin keeps completed results observable after `turn_timeout` fires.

Hot runtime configuration (ACP harnesses, default harness, router policy, and routing rules) is stored in SQLite and managed via the Admin UI.

Other variables: `SCOMP_CONFIG` names the config file when `--config` is absent; `SCOMP_LOG` (`error`, `warn`, `info`, `debug`, `trace`; default `info`) sets the log level.

`assistant.permission_default` is the only security knob: the answer given to the harness's `session/request_permission`, `reject` by default. The effective `permission_default` (per-harness or `assistant.permission_default`) applies uniformly to `ask_assistant`, `clarify`, and `ship` until per-session permission overrides (`docs/ACP_ROUTER_SPEC.md`) land. Everything else is up to the harness — including `clarify`'s read-only exploration and `ship`'s validated-brief/approval gating, which are prompt-level skill conventions rather than server-enforced guarantees.

## Harnesses

- Antigravity (default): `agy acp`; log in once with `agy acp --login`. Set `model` in the harness record in the admin UI (e.g., `"gemini-4-neon-medium"`, `"gemini-4-hydrogen-medium"`, or `"claude-sonnet-5-5-medium"`) to apply an exact model via ACP `session/set_config_option` when a session is created or resumed.
- omp: `omp acp`.
- Vibe: `vibe-acp`. Isolated via `VIBE_HOME`, which `just init` sets to `<workspace>/harnesses/vibe` (the vibe-config checkout); the harness record is seeded by migration `0008_seed_vibe_harness.sql` (disabled) with a `__VIBE_HOME_PENDING_INIT__` placeholder until init runs.

The session workdir `workspace/` is self-contained and holds the tracked seed content `AGENTS.md`, `.agents/agents/` (`coder`, `planner`, `reviewer`), and `.agents/skills/` (`scomp-memory`, `execute`, `spec-it`, `code-review`), plus the runtime directories `projects/` (user project checkouts), `harnesses/` (per-harness config checkouts and isolated homes: `agy/`, `agy-home/`, `vibe/`), and `memory/` (Holocron: `holocron/` tooling checkout, `data/` markdown memory store). These runtime directories are created by `just init`, the workspace initializer, which also checks out the harness configs and seeds SQLite; the harness binaries themselves (`agy`, `vibe-acp`, `omp`) are a manual prerequisite — they must be installed and available on `PATH`, because init detects them but never installs them. If a harness ignores these paths, pass its own options through the harness `args` field in the Admin UI (stored in SQLite).

## Shared memory

Scomp Core passes an internal MCP server named `scomp-memory` to every ACP session and exposes the same 4 shared-memory tools directly on the public MCP server: `recall`, `note`, `search` (prefix-only key filtering), and `forget` on the sector `global`. They are also persisted in SQLite as read-only `system` / `mcp_direct` procedures visible in the Admin UI (`MCP Tools & ACP Routing Rules`). The same panel also lists `system-mcp-clarify` and `system-mcp-ship` as editable user-origin (`origin = 'user'`) `acp_route` rows (seeded only when an enabled default harness is configured), unlike the 4 read-only `origin = 'system'` / `mcp_direct` memory rows. The internal server listens on an ephemeral loopback port with a per-process token; external clients never see it.

## Development

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
just dist
```

The tests use the in-repo fake ACP agent: no network and no real harness. `just dist` writes `target/dist/scomp-core`; `wasm-opt` from binaryen is needed only for the optional size step.

### Dev MCP Client Simulator

`crates/mcp-workbench` provides a strictly development-only **MCP Client Simulator** and automated verification suite (`127.0.0.1:8790` by default). It is never linked into `scomp-core` or included in `just dist`.

- `just box`: start the MCP Client Simulator with the Fake Agent (`fake-acp-agent`).
- `just dev-all`: start the Real Server (`scomp-core` from `scomp.toml`) and the MCP Client Simulator together.
- `just workbench`: start the MCP Client Simulator web UI standalone.
- `just verify-mcp all --target sandbox`: run all 10 automated MCP verification scenarios from the CLI.
- `just mcp-ask "<question>"`: send a single `ask_assistant` task request with `statusMessage` progress output.

## Releases

Versions follow [SemVer](https://semver.org/spec/v2.0.0.html) and the git history follows [Conventional Commits](https://www.conventionalcommits.org/). The version is centralized in the root `Cargo.toml` (`[workspace.package] version = "X.Y.Z"`), inherited by every crate via `version.workspace = true`, and `scomp-core --version` reports it at compile time.

Prerequisites:

- [`just`](https://github.com/casey/just) for the `bump`, `version`, and `ci` recipes.
- The pinned Rust toolchain from `rust-toolchain.toml`, installed through `rustup` (it includes the `wasm32-unknown-unknown` target).
- Maintainers: the [`gh`](https://cli.github.com/) CLI, authenticated with `gh auth login`, to manage GitHub Releases (the release workflow itself uses the `gh` CLI preinstalled on its runner with the `GITHUB_TOKEN`).

To cut a release:

1. Bump the workspace version with `just bump major`, `just bump minor`, `just bump patch`, or an explicit `just bump X.Y.Z` (an explicit version must be strictly greater than the current one). The command rewrites only the `[workspace.package]` version line of `Cargo.toml` and lets Cargo regenerate `Cargo.lock`. `just version` prints the current version.
2. Inspect `git diff`: only `Cargo.toml` and `Cargo.lock` must have changed.
3. Update `CHANGELOG.md` manually: move the entries under `## [Unreleased]` into a new `## [X.Y.Z]` section dated with the release day (Keep a Changelog format).
4. Run the full local CI suite: `just ci`.
5. Commit the result as `chore: release vX.Y.Z`.
6. Tag the commit and push both the branch and the tag: `git tag vX.Y.Z`, then `git push origin main vX.Y.Z`. A local coherence check before pushing: `test "v$(just version)" = "vX.Y.Z"`.

Pushing the tag `vX.Y.Z` triggers the `Release` workflow (`.github/workflows/release.yml`), which:

- fails fast before any build if the tag does not match the workspace version: the guard step captures the output of `cargo run --locked --package xtask -- version`, asserts that `v<version>` equals the tag name, writes `version` to `GITHUB_OUTPUT`, and exposes it as `jobs.build.outputs.version`, which the `publish` job receives as step-level `env.SCOMP_VERSION`;
- builds the binary with `cargo run --locked --package xtask -- dist` and smoke-checks that `target/dist/scomp-core --version` reports the tagged version;
- generates `scomp-core-x86_64-unknown-linux-gnu.sha256`, uploads both the binary and checksum file as artifacts, and verifies the checksum before publishing;
- publishes a GitHub Release titled `scomp-core vX.Y.Z` with the binary (`scomp-core-x86_64-unknown-linux-gnu`) and its `.sha256` checksum attached (Linux x86_64) and auto-generated release notes;
- creates a GitHub prerelease instead of a full release for SemVer pre-release tags (e.g. `v0.2.0-rc.1`): the release step passes `--prerelease` when the version carries a pre-release segment, i.e. a hyphen before any `+` build metadata (hyphens inside build metadata are ignored).

Notes:

- crates.io publication is intentionally excluded: the workspace sets `publish = false` in `Cargo.toml`.
- `CHANGELOG.md` is maintained manually; `release-plz`/`git-cliff` automation is a deferred evolution.

## License

MIT, see [LICENSE](LICENSE).
