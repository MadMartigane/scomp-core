# Architecture Rules — Pass-Through & Native-First

This document is the normative rule for protocol integration, storage, and replay across `scomp-core` and its tooling (`crates/acp-bridge/`, `crates/storage/`, `crates/server-core/`, `crates/mcp-workbench/`).

## 1. Inspect Native ACP Capabilities First

Before adding any storage table, cache, transcript mirror, or protocol emulation layer, inspect the harness's advertised ACP `agentCapabilities` (for example `loadSession` and `sessionCapabilities.{load,resume,list,close,fork}`).

## 2. Prefer Native Protocol Over Custom Persistence

- Delegate state and history owned by the harness to native ACP protocol operations instead of duplicating it locally.
- The `conversations` table in SQLite stores strictly the routing metadata mapping `(conversation_id, harness, session_id, created_at, updated_at)`.
- Do not persist or cache message transcripts in SQLite or client-side storage; message history lives in the harness and is replayed on demand via `session/load`.

## 3. Fail Explicitly When Unsupported

- If a harness does not advertise a required capability, return a clear typed error (for example `HarnessError::LoadUnsupported` mapped to HTTP `501 Not Implemented`).
- Never silently fall back, fabricate empty state, cache locally, or emulate an unadvertised harness capability.

## 4. Minimalism

- Keep changes minimal and scoped to the task.
- Avoid speculative files, placeholder documents, unused abstractions, or redundant endpoints.

## 5. Harness Workdir Resolution

- Resolve the deepest existing ancestor canonically, append any non-existent suffix, and reject ancestors outside the configured assistant workdir.
- Path validation and the later `Command::current_dir` spawn are separate operations. Deployments must not allow untrusted users to replace workdir path components or symlinks between validation and process spawn.

## 6. Immutable SQLite Migrations

- Never edit an applied migration (SQL file in `crates/storage/migrations/` or programmatic step in `MIGRATIONS`) in place; append a new migration instead.
- Historical migration SHA-256 digests are frozen in `MIGRATION_CHECKSUMS` in `crates/storage/src/lib.rs` and verified by `cargo test`.
- Register each new migration's digest in `MIGRATION_CHECKSUMS` when adding it.

## 7. Deployment & Trust Model

- **Single operator, single instance**: `scomp-core` runs as one server instance for a single operator and is accessed remotely over Streamable HTTP authenticated with Bearer API tokens.
- **Shared in-memory MCP Tasks**: All authenticated Streamable HTTP clients share the server's single in-memory `io.modelcontextprotocol/tasks` manager. There is no per-token or per-caller task isolation and no multi-replica shared task state unless explicitly required by a future change.
- **Ephemeral task state, durable routing metadata**: Task state is held in memory only and is lost on server restart. Durable conversation routing metadata (`conversation_id` -> `session_id`) remains in SQLite, and transcripts remain in the ACP harness.
- **Transport scope**: Cross-client task sharing applies only over Streamable HTTP. `stdio` is single-client and does not share tasks across clients.
