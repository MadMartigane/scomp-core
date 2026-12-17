# Technical Specification: System vs. Personal Procedures and Direct MCP Memory Exposure

## 1. Context & Goals

This specification translates the functional requirements for:

1. **System vs. Personal (User) Procedures**: Introduce an explicit origin state marker (`system` vs. `user`) on routing rules/procedures in `scomp-core`.
2. **Uniform Router Execution**: The MCP -> ACP router MUST NOT differentiate execution behavior between `system` and `user` procedures; both are ordered and evaluated identically.
3. **Management-Only Differentiation**:
   - `user` (personal) procedures support full lifecycle management (create, read, update, delete) via the Admin API and Admin UI.
   - `system` procedures are readable/visible in the Admin API and Admin UI, but MUST NOT be created, modified, edited, or deleted by users (`403 Forbidden` in backend, read-only in UI).
4. **Direct MCP Exposure of Memory Procedures**: Expose the existing `scomp-memory` skill operations (`memory_get`, `memory_set`, `memory_list`, `memory_delete`) directly on the public MCP server (`AssistantServer`) so MCP clients can discover and invoke memory operations directly instead of routing them indirectly through `ask_assistant`.

## 2. Data Model & Storage (`crates/storage`)

### 2.1 Migration `0003_router_rule_origin.sql`

```sql
ALTER TABLE router_rules
ADD COLUMN origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('system', 'user'));
```

- Existing rows automatically default to `'user'`.
- `PRAGMA user_version` advances from `2` to `3`.

### 2.2 Rust Types & Store API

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
- `RouterRuleRecord` includes `pub origin: RuleOrigin`.
- `StoreError::Forbidden(String)` represents a rejected management operation on a read-only system resource.
- `Store::router_rule_list()` returns all rules (both `system` and `user`) ordered by `position ASC, id ASC`, with no execution-time filtering or branching on `origin`.
- `Store::router_rule_create(id, input)` creates a `RuleOrigin::User` rule.
- `Store::router_rule_create_with_origin(id, origin, input)` allows internal/system registration of `RuleOrigin::System` rules.
- `Store::router_rule_update(id, input)` checks the existing rule's `origin` inside the `IMMEDIATE` transaction and returns `StoreError::Forbidden` if `origin == RuleOrigin::System`.
- `Store::router_rule_delete(id)` checks the existing rule's `origin` inside an `IMMEDIATE` transaction:
  - Missing row -> `Ok(false)` (preserves `404 Not Found`).
  - `RuleOrigin::System` -> `Err(StoreError::Forbidden(...))`.
  - `RuleOrigin::User` -> deletes row and returns `Ok(true)`.

## 3. Admin API (`crates/admin-api`)

- `ApiError::forbidden(message)` maps `StoreError::Forbidden` to HTTP `403 Forbidden` with JSON `{"error": "<message>"}`.
- `GET /api/router/rules` and `GET /api/router/rules/{id}` include `"origin": "system" | "user"` in each rule object.
- `POST /api/router/rules` always creates a `"user"` rule (`CreateRuleRequest` uses `#[serde(deny_unknown_fields)]` and does not accept `origin`).
- `PUT /api/router/rules/{id}` and `DELETE /api/router/rules/{id}` return `403 Forbidden` when targeting a `"system"` rule.

## 4. Admin UI (`crates/admin-ui`)

- The **MCP -> ACP Routing Rules** table adds an `Origin` column (`data-label="Origin"`) displaying `"System"` for `origin == "system"` and `"Personal"` for `origin == "user"`.
- For `system` rules, the `Actions` cell displays a read-only indicator (`"Read-only"`) and omits `Edit` and `Delete` controls.
- For `user` rules, `Edit` and `Delete` controls remain unchanged.
- Strictly adheres to `docs/DESIGN_SYSTEM.md` (zero inline styles, `set_text_content` only, tokens-only CSS, `just check-ui` clean).

## 5. Direct MCP Memory Exposure (`crates/server-core`)

- Extract the 4 shared memory tool handlers (`exec_memory_get`, `exec_memory_set`, `exec_memory_list`, `exec_memory_delete`) and their schema DTOs in `crates/server-core/src/mcp/memory.rs`.
- Expose `memory_get`, `memory_set`, `memory_list`, and `memory_delete` directly on `AssistantServer` (`crates/server-core/src/mcp/assistant.rs`) alongside `ask_assistant`.
- Both HTTP (`/mcp`) and `stdio` MCP clients now discover all 5 tools via `tools/list` and can read, write, list, and delete shared `global` memory directly.
- The internal loopback `scomp-memory` server continues to work identically for ACP harnesses, sharing the same `Store` and validation logic.

## 6. Verification Plan

- Storage unit tests: migration v3, `RuleOrigin` serialization, uniform `router_rule_list` ordering, `Forbidden` on system rule update/delete.
- Admin API integration tests: `origin` field on `GET`, `403 Forbidden` on `PUT`/`DELETE` of system rules, normal CRUD on user rules.
- E2E & workbench tests: `tools/list` exposes `ask_assistant` and the 4 `memory_*` tools; direct MCP client calls to `memory_set`, `memory_get`, `memory_list`, and `memory_delete` succeed end-to-end.
- Full workspace validation: `just check` and `just ci`.
