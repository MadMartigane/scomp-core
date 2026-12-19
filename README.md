# Scomp Core

A standalone MCP (Model Context Protocol) server written in Rust. It bridges MCP clients to agent harnesses driven over ACP (Agent Client Protocol).

## What it does

Scomp Core exposes one MCP tool, `ask_assistant`, over stdio or Streamable HTTP. Every question is forwarded unchanged to an agent harness that Scomp Core drives as an ACP client: Antigravity (`agy`) by default, or `omp`. The harness owns the skills, the sub-agents, the model and the security. Scomp Core is a pass-through that adds a SQLite memory shared with the harness and an embedded WASM admin UI, all in one binary.

## Design notes

The original design brief planned for the server to discover skills itself (section 3.2) and a second milestone around that (milestone 2). Both are replaced by delegation to the harness, which discovers and reloads the files of `skills/` on its own.

- MCP tools are coarse "macro" tools and have no relation to skills.
- ACP is the only way to drive a harness.
- The `Harness` trait keeps a future headless mode possible.

## Workspace layout

- `crates/server-core`: binary `scomp-core`, configuration and MCP servers.
- `crates/acp-bridge`: the `Harness` trait and the ACP client harness.
- `crates/storage`: SQLite storage (memory, conversations, API tokens).
- `crates/admin-api`: Axum admin API and embedded UI.
- `crates/admin-ui`: WASM admin UI.
- `crates/xtask`: `cargo xtask dist`.
- `crates/e2e`: fake ACP agent and end-to-end tests.
- `assistant/`: session workdir of the harness.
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

## Connecting an MCP client

Over stdio:

```json
{"command": "/path/to/scomp-core", "args": ["stdio", "--config", "/path/to/scomp.toml"]}
```

Over Streamable HTTP: endpoint `http://127.0.0.1:8787/mcp` with the header `Authorization: Bearer <token>`.

The tool input is `{question, conversation_id?}` and its output is `{answer, conversation_id}`. Pass the returned `conversation_id` back to continue the conversation.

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
| `default_harness`             | `"agy"`                              | `SCOMP_DEFAULT_HARNESS`       |
| `assistant.workdir`           | `"assistant"`                        | `SCOMP_WORKDIR`               |
| `assistant.turn_timeout_secs` | `600` (at least 1)                   | `SCOMP_TURN_TIMEOUT_SECS`     |
| `assistant.permission_default`| `"reject"` (or `"allow"`)            | `SCOMP_PERMISSION_DEFAULT`    |
| `http.bind`                   | `"127.0.0.1:8787"`                   | `SCOMP_HTTP_BIND`             |
| `http.allowed_hosts`          | `["localhost", "127.0.0.1", "::1"]`  |                               |
| `http.allowed_origins`        | `[]`                                 | `SCOMP_HTTP_ALLOWED_ORIGINS` (comma-separated) |
| `admin.bind`                  | `"127.0.0.1:8788"`                   | `SCOMP_ADMIN_BIND`            |
| `admin.password_hash`         | absent (login disabled)              | `SCOMP_ADMIN_PASSWORD_HASH`   |
| `harnesses.<name>.command`    | required                             |                               |
| `harnesses.<name>.args`       | `[]`                                 |                               |
| `harnesses.<name>.env`        | `{}`                                 |                               |
| `harnesses.<name>.model`      | absent (harness default)             |                               |

Without a `harnesses` table the built-in set is `omp` (`omp acp`) and `agy` (`agy acp`); a `harnesses` table in the file replaces it entirely.

Other variables: `SCOMP_CONFIG` names the config file when `--config` is absent; `SCOMP_LOG` (`error`, `warn`, `info`, `debug`, `trace`; default `info`) sets the log level.

`assistant.permission_default` is the only security knob: the answer given to the harness's `session/request_permission`, `reject` by default. Everything else is up to the harness.

## Harnesses

- Antigravity (default): `agy acp`; log in once with `agy acp --login`. Set `model` in the harness record in the admin UI (e.g., `"gemini-4-neon-medium"`, `"gemini-4-hydrogen-medium"`, or `"claude-sonnet-5-5-medium"`) to apply an exact model via ACP `session/set_config_option` when a session is created or resumed.
- omp: `omp acp`.

The session workdir `assistant/` is self-contained and holds `AGENTS.md`, `.agents/agents/` (`coder`, `planner`, `reviewer`), and `.agents/skills/` (`scomp-memory`, `execute`, `spec-it`, `code-review`). If a harness ignores these paths, pass its own options through `args` in `[harnesses.<name>]`.

## Shared memory

Scomp Core passes an internal MCP server named `scomp-memory` to every ACP session. It offers `memory_get`, `memory_set`, `memory_list` and `memory_delete` on the sector `global`. It listens on an ephemeral loopback port with a per-process token; external clients never see it.

## Development

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask dist
```

The tests use the in-repo fake ACP agent: no network and no real harness. `cargo xtask dist` writes `target/dist/scomp-core`; `wasm-opt` from binaryen is needed only for the optional size step.

### Dev MCP Client Simulator

`crates/mcp-workbench` provides a strictly development-only **MCP Client Simulator** and automated verification suite (`127.0.0.1:8790` by default). It is never linked into `scomp-core` or included in `cargo xtask dist`.

- `just box`: start the MCP Client Simulator with the Fake Agent (`fake-acp-agent`).
- `just dev-all`: start the Real Server (`scomp-core` from `scomp.toml`) and the MCP Client Simulator together.
- `just workbench`: start the MCP Client Simulator web UI standalone.
- `just verify-mcp all --target sandbox`: run all 10 automated MCP verification scenarios from the CLI.
- `just mcp-ask "<question>"`: send a single `ask_assistant` request with live progress output.

## License

MIT, see [LICENSE](LICENSE).
