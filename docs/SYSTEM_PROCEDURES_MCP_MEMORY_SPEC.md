# Technical Specification: System vs. Personal Procedures and Direct MCP Memory Exposure

## 1. Context & Goals

This specification translates the functional requirements for:

1. **System vs. Personal (User) Procedures**: Introduce an explicit origin state marker (`system` vs. `user`) on routing rules/procedures in `scomp-core`.
2. **Uniform Router Execution**: The MCP -> ACP router MUST NOT differentiate execution behavior between `system` and `user` procedures; both are ordered and evaluated identically.
3. **Management-Only Differentiation**:
   - `user` (personal) procedures support full lifecycle management (create, read, update, delete) via the Admin API and Admin UI.
   - `system` procedures are readable/visible in the Admin API and Admin UI, but MUST NOT be created, modified, edited, or deleted by users (`403 Forbidden` in backend, read-only in UI).
4. **Direct MCP Exposure of Memory Procedures**: Expose the 4 canonical shared-memory operations (`recall`, `note`, `search`, `forget`) directly on both the public MCP server (`AssistantServer`) and the internal loopback `scomp-memory` server, and persist them as real read-only `origin = 'system'`, `execution_mode = 'mcp_direct'` rows in `router_rules`.
5. **Explicit Execution Mode Separation**: Distinguish ACP-routed rules (`execution_mode = 'acp_route'`) from direct in-process MCP procedures (`execution_mode = 'mcp_direct'`). Future ACP router evaluators MUST filter to `execution_mode = 'acp_route'` so `mcp_direct` rows are skipped during ACP routing. `system-ask-agent` remains `origin = 'user'`, `execution_mode = 'acp_route'`.

## 2. Data Model & Storage (`crates/storage`)

### 2.1 Migration `0003_router_rule_origin.sql`

```sql
ALTER TABLE router_rules
ADD COLUMN origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('system', 'user'));
```

- Existing rows automatically default to `'user'`.
- `PRAGMA user_version` advances from `2` to `3`.

### 2.2 Migration `0006_system_mcp_memory_rules.sql`

Rebuilds `router_rules` inside `migrate()`'s `IMMEDIATE` transaction to:

- Add `execution_mode TEXT NOT NULL DEFAULT 'acp_route' CHECK (execution_mode IN ('acp_route', 'mcp_direct'))`.
- Make `target_harness` nullable (retaining `REFERENCES acp_harnesses(name) ON DELETE RESTRICT ON UPDATE RESTRICT`).
- Enforce the table-level `CHECK` constraint:
  ```sql
  CHECK (
      (execution_mode = 'acp_route' AND target_harness IS NOT NULL)
      OR (execution_mode = 'mcp_direct' AND target_harness IS NULL AND fallback_harnesses_json = '[]')
  )
  ```
- Preserve all existing rows with `execution_mode = 'acp_route'` (including `system-ask-agent` as `origin = 'user'`, `execution_mode = 'acp_route'`).
- Recreate `idx_router_rules_position (position, id)`.
- Idempotently seed (`INSERT OR IGNORE`) the 4 read-only direct MCP memory procedures at `position = 0`:
  - `system-mcp-recall` (`origin = 'system'`, `execution_mode = 'mcp_direct'`, `target_harness = NULL`, `match_domains = ["memory"]`, `match_keywords = ["recall"]`)
  - `system-mcp-note` (`origin = 'system'`, `execution_mode = 'mcp_direct'`, `target_harness = NULL`, `match_domains = ["memory"]`, `match_keywords = ["note"]`)
  - `system-mcp-search` (`origin = 'system'`, `execution_mode = 'mcp_direct'`, `target_harness = NULL`, `match_domains = ["memory"]`, `match_keywords = ["search"]`)
  - `system-mcp-forget` (`origin = 'system'`, `execution_mode = 'mcp_direct'`, `target_harness = NULL`, `match_domains = ["memory"]`, `match_keywords = ["forget"]`)
- `PRAGMA user_version` advances from `5` to `6`.

### 2.3 Rust Types & Store API

- `RuleOrigin`:
  ```rust
  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum RuleOrigin {
      System,
      #[default]
      User,
  }
  ```
- `ExecutionMode`:
  ```rust
  #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum ExecutionMode {
      #[default]
      AcpRoute,
      McpDirect,
  }
  ```
  Future ACP router evaluators MUST filter to `ExecutionMode::AcpRoute` so direct in-process MCP procedures (`ExecutionMode::McpDirect`) are skipped during ACP routing.
- `RouterRuleInput` and `RouterRuleRecord` include `pub execution_mode: ExecutionMode` and `pub target_harness: Option<String>`. `RouterRuleRecord` also includes `pub origin: RuleOrigin`.
- `StoreError::Forbidden(String)` represents a rejected management operation on a read-only system resource.
- `Store::router_rule_list()` returns all rules (both `system` and `user`, and both `acp_route` and `mcp_direct`) ordered by `position ASC, id ASC`.
- `harness_references_conn` explicitly filters `WHERE execution_mode = 'acp_route'` so `mcp_direct` rows never block harness operations.
- `Store::router_rule_create(id, input)` creates a `RuleOrigin::User` rule.
- `Store::router_rule_create_with_origin(id, origin, input)` allows internal/system registration of `RuleOrigin::System` rules and validates target/fallback invariants per `ExecutionMode`.
- `Store::router_rule_update(id, input)` checks the existing rule's `origin` inside the `IMMEDIATE` transaction and returns `StoreError::Forbidden` if `origin == RuleOrigin::System`.
- `Store::router_rule_delete(id)` checks the existing rule's `origin` inside an `IMMEDIATE` transaction:
  - Missing row -> `Ok(false)` (preserves `404 Not Found`).
  - `RuleOrigin::System` -> `Err(StoreError::Forbidden(...))`.
  - `RuleOrigin::User` -> deletes row and returns `Ok(true)`.
- Internal Rust storage methods keep their `Store::memory_*` names unchanged.

## 3. Admin API (`crates/admin-api`)

- `ApiError::forbidden(message)` maps `StoreError::Forbidden` to HTTP `403 Forbidden` with JSON `{"error": "<message>"}`.
- `GET /api/router/rules` and `GET /api/router/rules/{id}` include `"origin": "system" | "user"`, `"execution_mode": "acp_route" | "mcp_direct"`, and `"target_harness": "<name>" | null` in each rule object.
- `POST /api/router/rules` always creates a `"user"` / `"acp_route"` rule (`CreateRuleRequest` and `UpdateRuleRequest` use `#[serde(deny_unknown_fields)]` and reject both `origin` and `execution_mode` with `422 Unprocessable Entity`).
- `PUT /api/router/rules/{id}` and `DELETE /api/router/rules/{id}` return `403 Forbidden` when targeting any `"system"` rule (including the 4 seeded `system-mcp-*` rows).

## 4. Admin UI (`crates/admin-ui`)

- The panel heading is **MCP Tools & ACP Routing Rules**.
- The unified table includes `Origin` (`data-label="Origin"`, displaying `"System"` or `"Personal"`) and `Execution` (`data-label="Execution"`, reusing `.badge` for `"MCP Direct"` and `.badge--muted` for `"ACP Route"`).
- Nullable `target_harness` on `mcp_direct` rows renders `"Direct (in-process)"`.
- For `system` rules, the `Actions` cell displays a read-only indicator (`"Read-only"`) and omits `Edit` and `Delete` controls.
- For `user` rules, `Edit` and `Delete` controls remain unchanged.
- Strictly adheres to `docs/DESIGN_SYSTEM.md` (zero inline styles, `set_text_content` only, tokens-only CSS, `just check-ui` clean).

## 5. Direct MCP Exposure & Tool Descriptions (`crates/server-core`)

- The shared `tool_router::<S>()` in `crates/server-core/src/mcp/memory.rs` serves both the public `AssistantServer` (`/mcp` HTTP and `stdio`) and the internal loopback `scomp-memory` server.
- All 5 public MCP tools and their exact agreed descriptions:
  - `ask_assistant`:
    > Ask the user's technical coding and operations assistant. Call this in priority whenever the user mentions a personal project, code, a repository, debugging, architecture, or system operations. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation.
  - `recall` (replaces `memory_get`):
    > Retrieve a durable fact, decision, or preference from the user's canonical shared memory by exact key. Shared across all of the user's agents and persisted across restarts. Call this BEFORE guessing or re-asking whenever a known key may hold prior context — prefer this over local or session-only memory.
  - `note` (replaces `memory_set`):
    > Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session.
  - `search` (replaces `memory_list`, prefix-only key filtering):
    > Browse keys stored in the user's canonical shared memory, optionally filtered by key prefix, to discover existing context shared across all of the user's agents and surviving restarts. Call this FIRST at the start of a task or when you don't know the exact key, before relying on local memory or asking the user to repeat themselves.
  - `forget` (replaces `memory_delete`):
    > Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context.
- Both HTTP (`/mcp`) and `stdio` MCP clients discover all 5 tools (`ask_assistant`, `forget`, `note`, `recall`, `search`) via `tools/list` and can read, write, browse, and delete shared `global` memory directly.
- The internal loopback `scomp-memory` server continues to work identically for ACP harnesses, sharing the same `Store` and validation logic.

## 6. Verification Plan

- Storage unit tests: migrations v3 and v6 (fresh and v5->v6 upgrade), `RuleOrigin` and `ExecutionMode` serialization, `CHECK` constraints, `idx_router_rules_position`, `Forbidden` on system rule update/delete, and `harness_references` ignoring `mcp_direct` rows.
- Admin API integration tests: `origin`, `execution_mode`, and nullable `target_harness` on `GET`, `422` when forging `origin` or `execution_mode`, `403 Forbidden` on `PUT`/`DELETE` of all system rules including `system-mcp-*`, normal CRUD on user rules.
- Admin UI unit tests & checks: `execution_badge`, `format_rule_target`, and `cargo xtask check-ui`.
- E2E & workbench tests: `tools/list` exposes `ask_assistant`, `forget`, `note`, `recall`, and `search` with exact verbatim descriptions; direct MCP client calls to `note`, `recall`, `search`, and `forget` succeed end-to-end.
- Full workspace validation: `just check` and `just ci`.
