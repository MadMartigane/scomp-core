# Scomp Core

A standalone MCP (Model Context Protocol) server written in Rust. It bridges MCP clients to agent harnesses driven over ACP (Agent Client Protocol).

## What it does

Scomp Core exposes 9 MCP tools over stdio or Streamable HTTP: 4 custom async task tools (`task_create`, `task_get`, `task_cancel`, `task_list`), read-only `guide` (returning the global workflow guide, live enabled `task_types` from SQLite, compact user context, and hints for missing canonical memory keys), and 4 canonical shared-memory tools (`recall`, `note`, `search`, `forget`). Because async tasks are exposed as ordinary MCP tools (rather than the SEP-2663 `io.modelcontextprotocol/tasks` extension), Scomp Core works with all MCP clients (`2025-11-25` and `2026-07-28` without the tasks extension). Task type definitions (`ask`, `clarify`, `ship`, and operator-defined entries) live in SQLite and are hot-editable via the Admin UI **Task Types** panel without rebuild or restart; `task_create` also enriches its `kind` schema description dynamically on every `tools/list` response. `task_create` forwards the prompt — verbatim when `acp_command` is unset, or prefixed with `acp_command` (e.g., `/clarify`, `/ship`) — to an agent harness that Scomp Core drives as an ACP client: Antigravity (`agy`) by default, `omp`, or Vibe (`vibe-acp`). The harness owns the skills, the sub-agents, the model and the security. Scomp Core is a pass-through that adds a SQLite memory shared with the harness and an embedded WASM admin UI, all in one binary.

## Design notes

The original design brief planned for the server to discover skills itself (section 3.2) and a second milestone around that (milestone 2). Both are replaced by delegation to the harness, which discovers and reloads the files of `skills/` on its own.

- Task types stored in SQLite (`ask`, `clarify`, `ship`, and operator-defined entries) map a `kind` name to an optional `acp_command` prefix: `clarify` and `ship` dispatch the corresponding harness slash-command skills by prefixing the prompt with `/clarify` / `/ship`, while `ask` forwards the prompt verbatim; the shared-memory tools remain unrelated to skills. `clarify`'s read-only exploration and `ship`'s validated-brief/approval gating are prompt-level skill conventions in the harness rather than server-enforced guarantees.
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

Long-running harness turns use 4 ordinary async task tools compatible with all MCP clients (`2025-11-25` and `2026-07-28` without the tasks extension):

- `task_create({ kind, question, conversation_id? })` → `{ task_id, kind, status, status_message, poll_interval_ms }`. `kind` is validated live against enabled rows in SQLite `task_types` and its description on `tools/list` is populated dynamically (no static JSON Schema `enum`).
- `task_get({ task_id })` → `{ task_id, kind, status, status_message, created_at, updated_at, conversation_id?, answer?, error? }`. Pass the returned `conversation_id` back to `task_create` to continue the conversation.
- `task_cancel({ task_id })` → `{ task_id, status }` (idempotent when already terminal).
- `task_list()` → `{ tasks: [{ task_id, kind, status, status_message, created_at, updated_at, conversation_id? }] }`.

Call `guide()` first for `{ workflow_guide, task_types: [{ name, description, usage }], user_context?, memory_hints? }`, reflecting the live enabled task catalog from SQLite.

**Deployment & trust model:** Scomp Core is designed for a single-operator, single-process deployment (see [docs/rules/architecture.md](docs/rules/architecture.md) §7). Over Streamable HTTP, all authenticated Bearer clients share in-memory task instances (no per-token isolation, no multi-replica state); `stdio` does not support cross-client task sharing. Task *instances* are ephemeral in memory and are lost on process restart, while SQLite `task_types` definitions and `conversation_id` routing metadata are preserved so sessions can be resumed after restart.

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

## OAuth 2.1 (Gemini web/mobile)

Scomp Core embeds a native OAuth 2.1 authorization server (AS) plus resource
server (RS) behavior on the MCP endpoint, so Gemini web/mobile apps can
connect with standard OAuth instead of a static Bearer token. OAuth is
opt-in: `[oauth] enabled = false` (default) keeps behavior byte-identical;
static Bearer API tokens keep working unchanged in both modes (the dual
middleware tries static tokens first).

- Enablement: `[oauth] enabled = true` plus `issuer`. On a loopback bind the
  issuer is derived from the bound address at startup (`http://<bound
  addr>`); a non-loopback bind without an explicit issuer is a startup
  error.
- Discovery: `/.well-known/oauth-protected-resource` (RFC 9728, including
  the `/mcp` path-insertion variant) and
  `/.well-known/oauth-authorization-server` (RFC 8414). Check with
  `just oauth-discovery https://<host>`.
- Registration: dynamic client registration `POST /oauth/register`
  (RFC 7591, SQLite-persisted) or preregistered clients via
  `[[oauth.clients]]`. DCR remains open by default for Gemini compatibility;
  the consent screen shows the escaped client name and the exact bound
  redirect URI before Approve/Deny, and arbitrary DCR clients still cannot
  obtain tokens without operator consent.
- PKCE: S256 only (`plain` is refused).
- Lifetimes: `access_token_ttl_secs` (default 3600), `refresh_token_ttl_secs`
  (default 2592000), `authorization_code_ttl_secs` (default 600).
- Refresh tokens rotate in families with reuse detection (replaying a rotated
  token revokes the whole family). RFC 8707 resource indicators bind tokens
  to `<issuer>/mcp`; RFC 9207 adds `iss` to the authorization response.
- Compatibility: static Bearer API tokens are unchanged (compat path).

### Connecting Gemini web/mobile

Prerequisites: a personal Google account with History enabled, a browser for
the OAuth redirect, and — for real use — public HTTPS with a trusted
certificate (`oauth.issuer` set to the public URL). In the Gemini WEB app:
Settings → Connected Apps → Custom apps → add the MCP server URL
`https://<host>/mcp`, then complete the OAuth consent in the browser (admin
password login + Approve). Tools become callable via `@`; the connection then
also works in the Gemini mobile app.

> **Honest status**: real Gemini web/mobile interoperability has NOT been
> validated from the development environment. The redirect URI reported
> unofficially for Gemini is
> `https://oauth-redirect.googleusercontent.com/r/...`; prefer DCR so the
> client registers its own redirect URIs, or preregister Google's exact URI
> via `[[oauth.clients]]` if manual credential entry is needed.

## Configuration

Every table and key is optional. Unknown keys are rejected. Relative paths in the file resolve against the file's directory; relative paths in variables resolve against the current directory. Variables override the file.

| Key                           | Default                              | Variable                      |
| ----------------------------- | ------------------------------------ | ----------------------------- |
| `database`                    | `"data/scomp.db"`                    | `SCOMP_DATABASE`              |
| `assistant.workdir`           | `"workspace"`                        | `SCOMP_WORKDIR`               |
| `assistant.turn_timeout_secs` | `3600` (at least 1) — global cap on total turn duration | `SCOMP_TURN_TIMEOUT_SECS` |
| `assistant.turn_idle_timeout_secs` | `600` (at least 1, at most the cap) — idle timeout, rearmed on every sign of life | `SCOMP_TURN_IDLE_TIMEOUT_SECS` |
| `assistant.permission_default`| `"reject"` (or `"allow"`)            | `SCOMP_PERMISSION_DEFAULT`    |
| `tasks.retention_margin_secs` | `300` — added to the effective turn cap for the default terminal task TTL | `SCOMP_TASK_RETENTION_MARGIN_SECS` |
| `tasks.poll_interval_ms`      | `500` (at least 1)                   | `SCOMP_TASK_POLL_INTERVAL_MS` |
| `http.bind`                   | `"127.0.0.1:8787"`                   | `SCOMP_HTTP_BIND`             |
| `http.allowed_hosts`          | `["localhost", "127.0.0.1", "::1"]`  |                               |
| `http.allowed_origins`        | `[]`                                 | `SCOMP_HTTP_ALLOWED_ORIGINS` (comma-separated) |
| `admin.bind`                  | `"127.0.0.1:8788"`                   | `SCOMP_ADMIN_BIND`            |
| `admin.password_hash`         | absent (login disabled)              | `SCOMP_ADMIN_PASSWORD_HASH`   |
| `oauth.enabled`               | `false`                              | `SCOMP_OAUTH_ENABLED`         |
| `oauth.issuer`                | unset (derived from `http.bind`)     | `SCOMP_OAUTH_ISSUER`          |
| `oauth.resource`              | unset (defaults to `"<issuer>/mcp"`) | `SCOMP_OAUTH_RESOURCE`        |
| `oauth.access_token_ttl_secs` | `3600` (60-86400)                    |                               |
| `oauth.refresh_token_ttl_secs`| `2592000` (3600-31536000)            |                               |
| `oauth.authorization_code_ttl_secs` | `600` (60-3600)                 |                               |
| `oauth.clients`               | `[]`                                 |                               |

`assistant.turn_timeout_secs` is the **global cap** on the total duration of a turn or session load: an absolute deadline, never reset by progress (default `3600` s). `assistant.turn_idle_timeout_secs` (default `600` s) is the **idle timeout**: the deadline is rearmed on every sign of life from the harness — every routed session update, **including updates dropped on channel saturation** (counted via an activity marker incremented before `try_send`), and every replayed item for `session/load` — so a turn is cut only after `turn_idle_timeout_secs` of silence and is always bounded by the cap. The idle value must be `<=` the cap: global config pairs are rejected at load when violated (`invalid value for assistant.turn_idle_timeout_secs: must be at most assistant.turn_timeout_secs (<cap>)`), while per-harness SQLite overrides are clamped to the effective cap with a warning at resolution. The default terminal retention TTL of async tasks is the effective cap + `tasks.retention_margin_secs` (default `300` s).

**Migration note:** legacy configs with an explicit `turn_timeout_secs` below `600` and no `turn_idle_timeout_secs` key are now **rejected at load** (the idle default `600` would exceed the cap): add `turn_idle_timeout_secs <= turn_timeout_secs` or raise the cap. Per-harness SQLite overrides are instead clamped to the cap with a warning.

`[oauth]` enables the OAuth 2.1 authorization server (section above): `issuer` is the public base URL (absolute `https`, or `http` for loopback hosts only) — when `enabled` is set without an issuer it is derived at startup from a loopback `http.bind` address, and a non-loopback bind requires an explicit issuer; `resource` is the RFC 8707 audience, the `*_ttl_secs` keys bound token/code lifetimes, and `[[oauth.clients]]` preregisters clients (`client_id`, `name`, `redirect_uris`). The complete commented example is in `scomp.example.toml` and `deploy/scomp.toml.example`.

Hot runtime configuration (task types, ACP harnesses, default harness, router policy, and routing rules) is stored in SQLite and managed via the Admin UI — including the **Task Types** panel, where task types can be created, edited, enabled, disabled, or deleted without rebuild or restart.

Other variables: `SCOMP_CONFIG` names the config file when `--config` is absent; `SCOMP_LOG` (`error`, `warn`, `info`, `debug`, `trace`; default `info`) sets the log level.

`assistant.permission_default` is the only security knob: the answer given to the harness's `session/request_permission`, `reject` by default. The effective `permission_default` (per-harness or `assistant.permission_default`) applies uniformly across all task types (`ask`, `clarify`, `ship`, and operator-defined entries) until per-session permission overrides (`docs/ACP_ROUTER_SPEC.md`) land. Everything else is up to the harness — including `clarify`'s read-only exploration and `ship`'s validated-brief/approval gating, which are prompt-level skill conventions rather than server-enforced guarantees.

## Harnesses

- Antigravity (default): `agy acp`; log in once with `agy acp --login`. Set `model` in the harness record in the admin UI (e.g., `"gemini-4-neon-medium"`, `"gemini-4-hydrogen-medium"`, or `"claude-sonnet-5-5-medium"`) to apply an exact model via ACP `session/set_config_option` when a session is created or resumed.
- omp: `omp acp` (binary typically installed in `~/.bun/bin`). Isolated via `HOME=<workspace>/harnesses/omp-home` with symlink `.omp -> ../omp` pointing to the `omp-config` checkout at `<workspace>/harnesses/omp`, managed by `just init` (no migration placeholder; `enabled = 1` from migration `0004_seed_default_router.sql`).
- Vibe: `vibe-acp`. Isolated via `VIBE_HOME`, which `just init` sets to `<workspace>/harnesses/vibe` (the vibe-config checkout); the harness record is seeded by migration `0008_seed_vibe_harness.sql` (disabled) with a `__VIBE_HOME_PENDING_INIT__` placeholder until init runs.

The session workdir `workspace/` is self-contained and holds the tracked seed content `AGENTS.md` and `.agents/skills/scomp-memory/SKILL.md`, plus the runtime directories `projects/` (user project checkouts), `harnesses/` (per-harness config checkouts and isolated homes: `agy/`, `agy-home/`, `omp/`, `omp-home/`, `vibe/`), and `memory/` (Holocron: `holocron/` tooling checkout, `data/` markdown memory store). These runtime directories are created by `just init`, the workspace initializer, which also checks out the harness configs and seeds SQLite; the harness binaries themselves (`agy`, `vibe-acp`, `omp`) are a manual prerequisite — they must be installed and available on `PATH`, because init detects them but never installs them. If a harness ignores these paths, pass its own options through the harness `args` field in the Admin UI (stored in SQLite).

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
- `just mcp-ask "<question>"`: send a request via `task_create` and poll `task_get` with live progress output.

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
