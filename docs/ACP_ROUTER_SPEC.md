# ACP Router Technical Specification

- **Status**: Proposed Specification Baseline (Documentation Phase)
- **Target Workspace**: `scomp-core` (`crates/acp-router`, package `scomp-acp-router`, Rust `edition = "2024"`, `rust-version = "1.100"`)
- **Protocol Baselines**:
  - Agent Client Protocol (ACP) v1 (`agent-client-protocol = "5.8.0"`, JSON-RPC 2.0)
  - Model Context Protocol (MCP) (`rmcp = "3.13.0"`, Streamable HTTP & stdio)
  - W3C Trace Context (`traceparent` / `tracestate`)
- **Security & Lint Baselines**: `#![forbid(unsafe_code)]`, `#[serde(deny_unknown_fields)]`, workspace Clippy deny lints (`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`)

---

## Table of Contents

- [1. Executive Summary & Scope](#1-executive-summary--scope)
  - [1.1 Problem Statement](#11-problem-statement)
  - [1.2 Design Principles](#12-design-principles)
  - [1.3 Scope & Boundaries](#13-scope--boundaries)
- [2. Global Technical Architecture & Workspace Integration](#2-global-technical-architecture--workspace-integration)
  - [2.1 High-Level Component Architecture](#21-high-level-component-architecture)
  - [2.2 Workspace Crate Dependency Graph](#22-workspace-crate-dependency-graph)
  - [2.3 Proposed `crates/acp-router` Module Layout](#23-proposed-cratesacp-router-module-layout)
  - [2.4 Integration Impact per Existing Crate](#24-integration-impact-per-existing-crate)
- [3. Configuration Schema, Capability Table & Safe Hot-Reload](#3-configuration-schema-capability-table--safe-hot-reload)
  - [3.1 Configuration Invariants](#31-configuration-invariants)
  - [3.2 Extended `[harnesses.<name>]` Schema](#32-extended-harnessesname-schema)
  - [3.3 `[router]` and `[[router.rules]]` Schema](#33-router-and-routerrules-schema)
  - [3.4 Complete Annotated `scomp.toml` Example](#34-complete-annotated-scomptoml-example)
  - [3.5 Safe Rust Hot-Reload Lifecycle](#35-safe-rust-hot-reload-lifecycle)
- [4. End-to-End Execution Flows & Reference Scenario](#4-end-to-end-execution-flows--reference-scenario)
  - [4.1 Stage 1: Submission (Client / Transport Ingress)](#41-stage-1-submission-client--transport-ingress)
  - [4.2 Stage 2: Interception & Qualification (ACP Router)](#42-stage-2-interception--qualification-acp-router)
  - [4.3 Stage 3: ACP Dispatch (ACP Router -> `scomp-acp-bridge`)](#43-stage-3-acp-dispatch-acp-router---scomp-acp-bridge)
  - [4.4 Stage 4: Processing (Specialized Agent)](#44-stage-4-processing-specialized-agent)
  - [4.5 Stage 5: Resolution (ACP Router -> Client)](#45-stage-5-resolution-acp-router---client)
  - [4.6 Nominal End-to-End Sequence Diagram](#46-nominal-end-to-end-sequence-diagram)
  - [4.7 Turn & Session Lifecycle State Machine](#47-turn--session-lifecycle-state-machine)
- [5. Anomaly Flows, Edge Cases & Resilience Semantics](#5-anomaly-flows-edge-cases--resilience-semantics)
  - [5.1 Agent Unavailable, Spawn Failure & Health Degraded](#51-agent-unavailable-spawn-failure--health-degraded)
  - [5.2 Network or Stdio Process Drop Mid-Turn](#52-network-or-stdio-process-drop-mid-turn)
  - [5.3 Execution Timeout](#53-execution-timeout)
  - [5.4 Client-Initiated Cancellation](#54-client-initiated-cancellation)
  - [5.5 Invalid or Non-Compliant Payload](#55-invalid-or-non-compliant-payload)
  - [5.6 Session Concurrency, Busy Conflict & Resume Unsupported](#56-session-concurrency-busy-conflict--resume-unsupported)
  - [5.7 Concurrency & Isolation Matrix](#57-concurrency--isolation-matrix)
- [6. Rust Interface Contracts, Serde Models & JSON Schemas](#6-rust-interface-contracts-serde-models--json-schemas)
  - [6.1 Core Object-Safe Traits](#61-core-object-safe-traits)
  - [6.2 Serde Domain & Wire Models](#62-serde-domain--wire-models)
  - [6.3 JSON Schema Definitions (Draft 2020-12)](#63-json-schema-definitions-draft-2020-12)
- [7. Wire Protocol Frames (ACP v1 / JSON-RPC 2.0 & MCP) and Traceability](#7-wire-protocol-frames-acp-v1--json-rpc-20--mcp-and-traceability)
  - [7.1 Reference Scenario Wire Frames](#71-reference-scenario-wire-frames)
  - [7.2 Distributed Traceability & Secret Redaction](#72-distributed-traceability--secret-redaction)
  - [7.3 Async `AuditDispatcher` Backpressure & Durability](#73-async-auditdispatcher-backpressure--durability)
- [8. Standardized Error Taxonomy](#8-standardized-error-taxonomy)
  - [8.1 `RouterError` Enum Definition](#81-routererror-enum-definition)
  - [8.2 Error Code, JSON-RPC 2.0, HTTP & Retryability Mapping](#82-error-code-json-rpc-20-http--retryability-mapping)
- [9. Technical Justification Matrix, Crate Inventory & Compliance Audit](#9-technical-justification-matrix-crate-inventory--compliance-audit)
  - [9.1 Engineering Trade-Off & Justification Matrix](#91-engineering-trade-off--justification-matrix)
  - [9.2 Workspace Crate Inventory](#92-workspace-crate-inventory)
  - [9.3 Standards & Repository Compliance Matrix](#93-standards--repository-compliance-matrix)

---

## 1. Executive Summary & Scope

### 1.1 Problem Statement

Scomp Core currently operates as a single-harness pass-through. In `crates/server-core/src/lib.rs:127-145`, `setup()` reads `config.default_harness`, constructs exactly one `AcpHarness` wrapped in `Arc<dyn Harness>`, and injects it into `AssistantServer::new()`. Incoming MCP `ask_assistant` requests (`crates/server-core/src/mcp/assistant.rs:24-37`) are forwarded to that single harness, and `resolve_session()` (`crates/server-core/src/mcp/assistant.rs:68-82`) rejects any `conversation_id` whose persisted `harness` column differs from `self.harness_name`.

While this architecture suffices for a single general-purpose assistant, it cannot:

1. **Dispatch across specialized ACP agents** (for example, routing security audits to `sec-auditor`, general coding to `omp`, or IDE-assisted tasks to `agy`) based on conversation affinity, agent capabilities, and task intent.
2. **Isolate per-agent process lifecycles and session locks**, because only one `AcpHarness` instance exists at runtime.
3. **Accept heterogeneous ingress transports** (future HTTP/SSE, WebSocket, or inbound ACP facades) through a single normalized routing pipeline while preserving full backward compatibility for existing MCP clients (`ask_assistant` over Streamable HTTP `/mcp` and `stdio`).
4. **Emit end-to-end distributed traces and structured audit trails** correlating ingress requests, routing decisions, ACP wire turns, and `scomp-memory` tool calls without contending on `scomp-storage`'s single `Arc<Mutex<Connection>>`.

The **ACP Router** (`crates/acp-router`, crate `scomp-acp-router`) solves these limitations by introducing a dedicated, LLM-agnostic routing and orchestration layer between `crates/server-core` and `crates/acp-bridge`.

### 1.2 Design Principles

1. **Open/Closed Extensibility via Safe Rust Traits**: Intent classifiers (`IntentClassifier`), routing policies (`RoutingPolicy`), downstream harnesses (`scomp_acp_bridge::Harness`), and background audit sinks (`AuditSink`) are extended by implementing object-safe Rust traits rather than modifying core dispatch logic. Transport edges in `crates/server-core` convert protocol frames directly into `RoutedRequest` and invoke `AcpRouter::route()`. Dynamic `.so`/FFI plugin loading is prohibited by `#![forbid(unsafe_code)]`.
2. **Protocol Fidelity (ACP v1 & MCP)**: All downstream agent communication adheres strictly to **Agent Client Protocol (ACP) v1 over JSON-RPC 2.0** (`agent-client-protocol = "5.8.0"`, originated by Zed / `agentclientprotocol`)—explicitly distinct from IBM's former REST-based *Agent Communication Protocol* (subsequently merged into the Linux Foundation's A2A standard)—and all public/internal tool surfaces adhere to MCP (`rmcp = "3.13.0"`).
3. **LLM-Agnostic Routing**: The router never embeds vendor-specific LLM SDKs or prompts. Routing decisions rely on conversation affinity, negotiated ACP `AgentCapabilities`, declarative TOML capability tags, deterministic rules, and an optional pluggable `IntentClassifier`.
4. **Deterministic Fallback & Strict Affinity**: New conversations fall back deterministically across ranked candidates (`RoutingDecision.fallbacks`) up to `default_harness`. Existing conversations remain pinned to their persisted harness by default (`allow_conversation_reroute = false`) to preserve session integrity.
5. **Decoupled Observability**: W3C Trace Context (`traceparent` / `tracestate`) and `correlation_id` propagate across HTTP headers, `tracing` spans, and ACP/MCP `_meta` bags. Audit events flow through a bounded `tokio::sync::mpsc::Sender<AuditEvent>` channel so storage or log I/O never blocks the request hot path.
6. **Zero Unsafe & Strict Workspace Compliance**: All specifications target Rust `edition = "2024"`, `#![forbid(unsafe_code)]`, `#[serde(deny_unknown_fields)]` on configuration/ingress payloads, and zero forbidden Clippy macros (`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`).

### 1.3 Scope & Boundaries

| Category | In Scope | Out of Scope |
| :--- | :--- | :--- |
| **Documentation & Architecture** | Complete technical specification for `crates/acp-router` (`scomp-acp-router`), integration contracts, TOML schema, flows, wire frames, error taxonomy, and compliance matrix | Modifying any Rust source file, `Cargo.toml`, `Cargo.lock`, SQL migration, or `crates/admin-ui` asset in this phase |
| **Ingress & Compatibility** | Preserving `ask_assistant` (`AskAssistantInput` / `AskAssistantOutput`) over MCP Streamable HTTP (`/mcp`) and `stdio`, plus normalized `RoutedRequest` / `RoutedResponse` contracts for future HTTP/SSE, WebSocket, and inbound ACP transport edges in `crates/server-core` | Implementing new HTTP/SSE or WebSocket servers in `crates/server-core` |
| **Multi-Agent Orchestration** | `HarnessRegistry` managing isolated `AcpHarness` instances, `CapabilityRegistry`, `IntentClassifier`, `RoutingPolicy`, `SessionCoordinator`, and hot-reloadable `RouterConfigSnapshot` | Vendor-specific LLM SDK integration or dynamic `.so`/WASM plugin loading |
| **Storage & Admin API** | Specifying future `0002_router_audit.sql` migration and read-only `/api/router/*` endpoints behind `auth::require_session` and `no_store` | Modifying `crates/storage/migrations/0001_init.sql` or adding Admin UI views (`crates/admin-ui`) |

---

## 2. Global Technical Architecture & Workspace Integration

### 2.1 High-Level Component Architecture

The ACP Router sits between the transport ingress layer (`crates/server-core`) and the ACP process bridge (`crates/acp-bridge`). Each configured `[harnesses.<name>]` entry owns an isolated `AcpHarness` instance with its own child process, `AsyncMutex<Option<Live>>` connection state, and `TurnGuard` session sink map (`Sinks`). All harnesses share read/write access to the internal loopback `scomp-memory` MCP server (`127.0.0.1:0`, authenticated via a 32-byte random Bearer token) and `scomp-storage` SQLite WAL database.

```mermaid
flowchart TD
    subgraph Ingress["Ingress Layer (server-core)"]
        MCP_HTTP["MCP Streamable HTTP (/mcp)"]
        MCP_STDIO["MCP stdio"]
        FUTURE_INGRESS["Future Ingress (HTTP/SSE, WebSocket, Inbound ACP)"]
    end

    subgraph Router["ACP Router (crates/acp-router / scomp-acp-router)"]
        NORM["RequestNormalizer & CorrelationContext"]
        CLASS["Optional IntentClassifier (None / External HTTP)"]
        POLICY["RoutingPolicy"]
        CAP_REG["CapabilityRegistry"]
        H_REG["HarnessRegistry"]
        SESS["SessionCoordinator"]
        AUDIT["AuditDispatcher (Bounded mpsc)"]
    end

    subgraph Bridge["ACP Bridge (crates/acp-bridge)"]
        H_OMP["AcpHarness (omp)"]
        H_AGY["AcpHarness (agy)"]
        H_SEC["AcpHarness (sec-auditor)"]
    end

    subgraph Agents["Specialized ACP Agents"]
        A_OMP["omp Agent Process"]
        A_AGY["agy Agent Process"]
        A_SEC["sec-auditor Agent Process"]
    end

    subgraph Shared["Shared State & Storage"]
        MEM["Internal scomp-memory MCP (127.0.0.1:0)"]
        DB["scomp-storage (SQLite WAL)"]
        SINKS["Audit Sinks (tracing_json / sqlite_batch)"]
    end

    MCP_HTTP --> NORM
    MCP_STDIO --> NORM
    FUTURE_INGRESS --> NORM

    NORM --> SESS
    SESS --> DB
    NORM --> CLASS
    CLASS --> POLICY
    CAP_REG --> POLICY
    POLICY --> H_REG

    H_REG --> H_OMP
    H_REG --> H_AGY
    H_REG --> H_SEC

    H_OMP --> A_OMP
    H_AGY --> A_AGY
    H_SEC --> A_SEC

    A_OMP --> MEM
    A_AGY --> MEM
    A_SEC --> MEM
    MEM --> DB

    NORM --> AUDIT
    POLICY --> AUDIT
    H_REG --> AUDIT
    AUDIT --> SINKS
    SINKS --> DB
```

### 2.2 Workspace Crate Dependency Graph

Production binary wiring flows strictly from `scomp-core` (`crates/server-core`) through `scomp-acp-router` (`crates/acp-router`) into `scomp-acp-bridge` and `scomp-storage`. `scomp-admin-api` has no Cargo dependency on `scomp-admin-ui`; instead, `crates/admin-api/build.rs` embeds prebuilt static assets from `target/admin-ui-dist` produced by `cargo xtask dist`. `scomp-mcp-workbench` (`crates/mcp-workbench`) remains a dev/test-only crate and is never linked into the production server binary.

```mermaid
flowchart LR
    CORE["scomp-core (crates/server-core)"]
    ROUTER["scomp-acp-router (crates/acp-router)"]
    BRIDGE["scomp-acp-bridge (crates/acp-bridge)"]
    STORAGE["scomp-storage (crates/storage)"]
    ADMIN_API["scomp-admin-api (crates/admin-api)"]
    ADMIN_UI["scomp-admin-ui (crates/admin-ui)"]
    WORKBENCH["scomp-mcp-workbench (dev-only)"]

    CORE --> ROUTER
    CORE --> ADMIN_API
    CORE --> STORAGE
    CORE --> BRIDGE
    ROUTER --> BRIDGE
    ROUTER --> STORAGE
    ADMIN_API --> STORAGE
    ADMIN_API -. "embeds xtask dist" .-> ADMIN_UI
    WORKBENCH -.-> CORE
```

### 2.3 Proposed `crates/acp-router` Module Layout

The proposed `crates/acp-router` crate (`package.name = "scomp-acp-router"`) is organized into single-purpose modules with `#![forbid(unsafe_code)]` at crate root:

| Module | Responsibility |
| :--- | :--- |
| `lib.rs` | Crate root (`#![forbid(unsafe_code)]`), public re-exports (`AcpRouter`, `RouterConfigSnapshot`, `RoutedRequest`, `RoutedResponse`, `RouterError`, `AuditDispatcher`, core traits). |
| `router.rs` | `AcpRouter` orchestrator coordinating normalization, affinity lookup, optional classification, policy selection, direct `Arc<dyn scomp_acp_bridge::Harness>` dispatch, progress forwarding, and audit emission. |
| `config.rs` | Pure in-memory router configuration structs (`RouterConfigSnapshot`, `RoutingStrategy`, `RouterRuleConfig`, `ClassifierConfig`, `AuditConfig`, `AuditDropPolicy`, `HarnessConfigEntry`, `CapabilityProfile`, `BackendHealth`, `BackendStatus`), referential validation, and `tokio::sync::watch` hot-reload snapshot swapper (`AcpRouter::reload_config(snapshot)`). |
| `registry.rs` | `HarnessRegistry` managing isolated `Arc<dyn scomp_acp_bridge::Harness>` instances per `[harnesses.<name>]`, lazy startup, `BackendHealth`/circuit-breaker state, active session counts, and graceful draining on config reload. |
| `capabilities.rs` | `CapabilityRegistry` building runtime `&BTreeMap<String, BackendStatus>` views by pairing `RouterConfigSnapshot` static capability profiles (`CapabilityProfile`) with live `BackendHealth`, active session counts, and post-spawn `Option<AgentCapabilities>` (`loadSession`, `sessionCapabilities.resume`, `mcpCapabilities.http`). |
| `classifier.rs` | `IntentClassifier` trait plus optional `ExternalHttpClassifier` (via `reqwest`); when `router.classifier.kind = "none"` (default), classification is omitted and `RoutingPolicy` evaluates `[[router.rules]]` directly. |
| `policy.rs` | `RoutingPolicy` trait and `DefaultRoutingPolicy` implementing deterministic precedence across `&RouterConfigSnapshot` and `&BTreeMap<String, BackendStatus>`: affinity -> `[[router.rules]]` -> capability matching -> optional `TaskIntent` -> `default_harness`. |
| `session.rs` | `SessionCoordinator` resolving `conversation_id` affinity against `scomp-storage::Store`, enforcing `allow_conversation_reroute`, and inserting/touching conversation rows. |
| `audit.rs` | Concrete `AuditDispatcher` (holding a bounded `tokio::sync::mpsc::Sender<AuditEvent>`, drop-policy enforcement, `audit_events_dropped` counter, background task handle, and `Vec<Arc<dyn AuditSink>>`) plus the async batch-consumer `AuditSink` trait, `TracingJsonSink`, and `SqliteBatchSink`. |
| `trace.rs` | `TraceContext` (`traceparent`, `tracestate`, `correlation_id`), W3C header parsing/generation via `getrandom`, `tracing::info_span!` helpers, and secret redaction. |
| `error.rs` | `RouterError` enum (`thiserror::Error`), stable machine-readable `code` strings, JSON-RPC 2.0 / HTTP status mappings, and `scomp_acp_bridge::HarnessError` / `scomp_storage::StoreError` conversions. |

### 2.4 Integration Impact per Existing Crate

#### `crates/server-core` (`scomp-core`)

- **`crates/server-core/src/config.rs` (`RawConfig`, `HarnessConfig`, `parse_raw`)**: Remains the sole owner of reading `scomp.toml`, deserializing TOML with `#[serde(deny_unknown_fields)]`, applying `SCOMP_*` and `SCOMP_ROUTER_*` environment variable overrides, resolving relative paths against `base_dir`/`cwd`, and canonicalizing `assistant.workdir` and per-harness `workdir` overrides. On startup and reload, `server-core` constructs a `RouterConfigSnapshot` and passes it to `AcpRouter::new(...)` / `AcpRouter::reload_config(snapshot)`.
- **`Core` struct (`crates/server-core/src/lib.rs:102-108`)**: Replaces `harness: Arc<dyn Harness>` with `router: Arc<AcpRouter>`. `setup()` (`lib.rs:110-153`) continues to open `Store`, canonicalize `assistant.workdir`, and start `memory::start(store.clone(), cancel.clone())`, then constructs `AcpRouter` with all enabled `[harnesses.<name>]` entries and the shared loopback `HttpMcpServer` (`scomp-memory`).
- **`AssistantServer` (`crates/server-core/src/mcp/assistant.rs:16-66`)**: Directly validates `AskAssistantInput` (`#[serde(deny_unknown_fields)]`, non-empty `question`), extracts W3C trace headers and `_meta.progressToken` from `RequestContext<RoleServer>`, constructs a `RoutedRequest`, calls `AcpRouter::route(req, progress_sender)`, forwards `Progress` notifications via `ctx.peer.notify_progress`, and formats `Result<RoutedResponse, RouterError>` into `AskAssistantOutput { answer, conversation_id }` or MCP tool error strings. Public tool schema (`AskAssistantInput { question, conversation_id? }` and `AskAssistantOutput { answer, conversation_id }`) remains 100% unchanged for existing MCP clients. Future HTTP/SSE, WebSocket, and inbound ACP transport edges in `crates/server-core` follow the same direct `RoutedRequest` -> `AcpRouter::route(...)` integration.
- **`resolve_session` (`assistant.rs:68-82`)**: Removed from `AssistantServer`; replaced by `SessionCoordinator` in `scomp-acp-router`, which looks up `conversation_id` in `Store` and routes to the pinned harness rather than rejecting any harness other than `default_harness`.
- **Transports & Shutdown (`lib.rs:164-227`)**: `start_serve()` and `run_stdio()` share `Arc<AcpRouter>`. On shutdown, `AcpRouter::shutdown()` gracefully shuts down all active harnesses in `HarnessRegistry` and flushes the `AuditDispatcher` channel before awaiting `core.internal_task`.

#### `crates/acp-bridge` (`scomp-acp-bridge`)

- **Object-Safe `Harness` Trait (`crates/acp-bridge/src/lib.rs:118-126`)**: Preserved as `Arc<dyn Harness>` using `BoxFuture<'a, T>`.
- **Backward-Compatible Extensions**:
  - Derive `serde::Serialize` on `PermissionDefault` (`crates/acp-bridge/src/lib.rs:59`, which currently only derives `Deserialize`) so `ExecutionConstraints` and `RoutingDecision` can serialize `Option<PermissionDefault>`.
  - Expose negotiated `AgentCapabilities` (`crates/acp-bridge/src/acp.rs:54`) via a non-breaking default method on `Harness` (`fn capabilities(&self) -> Option<AgentCapabilities> { None }`) and `AcpHarness::capabilities(&self)` backed by an `Arc<std::sync::Mutex<Option<AgentCapabilities>>>` updated on `AcpHarness::start()` after `initialize`, so `CapabilityRegistry` can inspect `load_session`, `session_capabilities.resume`, and `mcp_capabilities.http` via `Arc<dyn Harness>` without locking `live`.
  - Extend `Turn` (`crates/acp-bridge/src/lib.rs:22-27`) with optional `turn_timeout: Option<Duration>` (overriding `AcpHarnessConfig.turn_cap_timeout` / `turn_idle_timeout` per rule), optional `permission_override: Option<PermissionDefault>`, and optional `meta: Option<serde_json::Map<String, serde_json::Value>>` for W3C `traceparent` and `correlation_id` propagation into `PromptRequest._meta`.
  - **Per-Session `PermissionDefault` Tracking in `Sinks`/`TurnGuard` (`crates/acp-bridge/src/acp.rs:29,106-117,363-384`)**: Expand `Sinks` from `HashMap<SessionId, UnboundedSender<SessionUpdate>>` to `HashMap<SessionId, SessionTurnState>` storing both `updates: UnboundedSender<SessionUpdate>` and `permission_default: PermissionDefault`. `TurnGuard::register()` records `turn.permission_override.unwrap_or(self.config.permission_default)` under `session_id`, and `AcpHarness::start()`'s `on_receive_request` closure looks up `&request.session_id` in `sinks` (falling back to `self.config.permission_default`) rather than capturing one connection-wide `permission_default`.
  - **Extend `TurnOutcome` (`crates/acp-bridge/src/lib.rs:31-34`) with `stop_reason: CompletionStopReason`**: Define `CompletionStopReason` (`EndTurn`, `MaxTokens`, `MaxTurnRequests`) in `scomp-acp-bridge` (re-exported by `scomp-acp-router`), and update `AcpHarness::ask_inner()` (`crates/acp-bridge/src/acp.rs:312-319`) to populate `stop_reason` from `StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests` instead of discarding it (while `StopReason::Refusal` and `StopReason::Cancelled` return `HarnessError::Refused` and `HarnessError::Cancelled`, and any unrecognized future `#[non_exhaustive]` `StopReason` returns `HarnessError::Protocol`).
  - **Add `HarnessError::Disconnected(String)` (`crates/acp-bridge/src/lib.rs:99-114`)**: Returned by `AcpHarness::ask_inner()` when `open_session()` or `session/prompt` fails and `connection.termination().is_some()` is `true`, rather than collapsing mid-turn transport drops into `HarnessError::Protocol(String)`.
  - Support structured `Vec<ContentBlock>` prompt inputs alongside plain `String` questions while keeping `Turn { session_id, question, .. }` ergonomic.

#### `crates/storage` (`scomp-storage`)

- **Existing `conversations` Table (`crates/storage/migrations/0001_init.sql:11-17`)**: Already stores `(conversation_id, harness, session_id, created_at, updated_at)`, requiring zero schema changes for multi-harness session affinity.
- **Future `0002_router_audit.sql` Migration**: Adds an optional `router_audit_events` table for persisted audit records:
  ```sql
  CREATE TABLE router_audit_events (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      event_id TEXT NOT NULL UNIQUE,
      correlation_id TEXT NOT NULL,
      trace_id TEXT NOT NULL,
      event_kind TEXT NOT NULL,
      conversation_id TEXT,
      harness TEXT,
      error_code TEXT,
      duration_ms INTEGER,
      payload_json TEXT NOT NULL,
      created_at TEXT NOT NULL
  );
  CREATE INDEX idx_router_audit_corr ON router_audit_events (correlation_id);
  CREATE INDEX idx_router_audit_created ON router_audit_events (created_at);
  ```
- **Column-to-Field Mapping**: `SqliteBatchSink` maps `AuditEvent` fields (Section 6.2) to `router_audit_events` columns as follows: `event_id -> event_id`, `kind -> event_kind` (snake_case string), `details -> payload_json` (JSON-serialized map), and `timestamp_utc -> created_at` (RFC 3339 UTC timestamp).
- **Lock Contention Avoidance**: `Store` wraps a single `Arc<Mutex<Connection>>` (`crates/storage/src/lib.rs:46-48`). Synchronous audit writes on the request hot path would serialize concurrent turns behind `Store`'s mutex. Therefore, `SqliteBatchSink` consumes events from the bounded `mpsc` channel on a dedicated background task and writes batches inside a single SQLite transaction (`flush_interval_ms` / `batch_size`), leaving the request hot path lock-free with respect to audit logging.

#### `crates/admin-api` (`scomp-admin-api`)

- **Read-Only Inspection Endpoints**: Future versions may expose `GET /api/router/harnesses`, `GET /api/router/capabilities`, and `GET /api/router/audit` on `crates/admin-api/src/routes.rs:127-145` behind the existing `auth::require_session` and `no_store` middleware layers, backed by a read-only `RouterInspector` trait or `Store` query methods.
- **No Admin UI Changes**: `crates/admin-ui` and `crates/admin-api/src/assets.rs` are untouched in this specification phase; strict CSP (`default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'`) and token-only CSS rules in `docs/DESIGN_SYSTEM.md` remain unaffected.

---

## 3. Configuration Schema, Capability Table & Safe Hot-Reload

### 3.1 Configuration Invariants

1. **Strict Unknown-Field Rejection (`crates/server-core/src/config.rs`)**: `crates/server-core/src/config.rs` remains the sole owner of reading `scomp.toml`, deserializing TOML with `#[serde(deny_unknown_fields)]` across existing raw structs (`RawConfig`, `HarnessConfig`, `RawAssistant`, `RawHttp`, `RawAdmin`) and new router deserialization structs (`RawRouterConfig`, `RawRouterRule`, `RawClassifierConfig`, `RawAuditConfig`, `RawHarnessCapabilities`, `RawHealthCheck`), applying `SCOMP_*` / `SCOMP_ROUTER_*` overrides, resolving paths, and canonicalizing `workdir` overrides.
2. **Environment Variable Overrides**: Existing `SCOMP_*` environment variable overrides (`SCOMP_DATABASE`, `SCOMP_DEFAULT_HARNESS`, etc.) remain intact; `SCOMP_ROUTER_*` overrides follow the same precedence (`scomp.toml` overridden by `SCOMP_*`) inside `server-core` before constructing `RouterConfigSnapshot`.
3. **Referential Integrity (`crates/acp-router/src/config.rs`)**: `scomp-acp-router` accepts pure in-memory `RouterConfigSnapshot` values and validates off-lock that `default_harness`, `target_harness`, and all `fallback_harnesses` entries reference enabled keys in `[harnesses]`.

### 3.2 Extended `[harnesses.<name>]` Schema

Existing fields (`command`, `args`, `env` in `crates/server-core/src/config.rs:37-43`) are preserved. All new fields are optional with backward-compatible defaults:

| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `command` | `String` | Required | Executable path or binary name for the ACP agent. |
| `args` | `Vec<String>` | `[]` | CLI arguments passed to `command` (e.g., `["acp"]`). |
| `env` | `BTreeMap<String, String>` | `{}` | Environment variables injected into the child process. |
| `enabled` | `bool` | `true` | Allows disabling a harness without deleting its block. |
| `workdir` | `Option<PathBuf>` | `assistant.workdir` | Optional per-harness working directory override (canonicalized on load). |
| `turn_timeout_secs` | `Option<u64>` | `assistant.turn_timeout_secs` | Per-harness global cap override on total turn/session-load duration (`>= 1`). |
| `turn_idle_timeout_secs` | `Option<u64>` | `assistant.turn_idle_timeout_secs` | Per-harness idle timeout override (`>= 1`); the resolved value is clamped to the effective cap with a warning when it exceeds it. |
| `permission_default` | `Option<PermissionDefault>` | `assistant.permission_default` | Per-harness `session/request_permission` default (`"reject"` or `"allow"`). |
| `capabilities.domains` | `Vec<String>` | `[]` | Declarative task domains (e.g., `["security_audit", "code_review"]`). |
| `capabilities.tags` | `Vec<String>` | `[]` | Fine-grained capability tags (e.g., `["patch_proposal", "rust"]`). |
| `capabilities.languages` | `Vec<String>` | `[]` | Supported programming/natural languages. |
| `capabilities.priority` | `i32` | `0` | Tie-breaker weight when multiple harnesses match equally (higher wins). |
| `capabilities.max_concurrent_sessions` | `Option<u32>` | `None` | Optional soft cap on concurrent active sessions for load shedding. |
| `health_check.interval_secs` | `u64` | `30` | Background health probe / cooldown check interval. |
| `health_check.failure_threshold` | `u32` | `3` | Consecutive spawn/protocol failures before opening the circuit breaker. |
| `health_check.cooldown_secs` | `u64` | `60` | Cooldown window before an unhealthy harness transitions to half-open. |

### 3.3 `[router]` and `[[router.rules]]` Schema

| Table / Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `router.strategy` | `String` | `"capability_first"` | Routing strategy: `"capability_first"`, `"rules_only"`, or `"default_only"`. |
| `router.default_harness` | `Option<String>` | Top-level `default_harness` | Explicit router fallback harness; defaults to top-level `default_harness`. |
| `router.allow_conversation_reroute` | `bool` | `false` | When `false`, existing `conversation_id` turns fail fast if their pinned harness is disabled or unavailable. |
| `router.classifier.kind` | `String` | `"none"` | Optional classifier backend: `"none"` (default; `RoutingPolicy::select` evaluates `[[router.rules]]` directly) or `"external_http"`. |
| `router.classifier.timeout_ms` | `u64` | `500` | Timeout for `external_http` classification before falling back to deterministic `[[router.rules]]` evaluation (`intent = None`). |
| `router.classifier.endpoint` | `Option<String>` | `None` | HTTP endpoint URL when `kind` is `"external_http"`. |
| `router.audit.channel_capacity` | `usize` | `1024` | Bounded `tokio::sync::mpsc` capacity for `AuditDispatcher`. |
| `router.audit.drop_policy` | `String` | `"drop_newest"` | Backpressure policy: `"drop_newest"` (non-blocking `try_send`) or `"block_with_timeout"`. |
| `router.audit.block_timeout_ms` | `u64` | `50` | Maximum wait when `drop_policy = "block_with_timeout"`. |
| `router.audit.sinks` | `Vec<String>` | `["tracing_json"]` | Enabled sinks: `"tracing_json"`, `"sqlite_batch"`. |
| `router.audit.batch_size` | `usize` | `64` | Max events per SQLite transaction in `sqlite_batch`. |
| `router.audit.flush_interval_ms` | `u64` | `500` | Max interval before flushing a partial SQLite audit batch. |
| `[[router.rules]].id` | `String` | Required | Unique rule identifier recorded in `RoutingDecision` and `AuditEvent`. |
| `[[router.rules]].match_domains` | `Vec<String>` | `[]` | Matches classified `TaskIntent.domain` values. |
| `[[router.rules]].match_keywords` | `Vec<String>` | `[]` | Case-insensitive keyword/phrase match against normalized prompt text. |
| `[[router.rules]].match_mime_types` | `Vec<String>` | `[]` | Matches attachment/content MIME types in `RoutedRequest`. |
| `[[router.rules]].target_harness` | `String` | Required | Primary harness selected when the rule matches. |
| `[[router.rules]].fallback_harnesses` | `Vec<String>` | `[]` | Ordered fallback harnesses if `target_harness` is unavailable. |
| `[[router.rules]].timeout_secs` | `Option<u64>` | `None` | Per-rule turn timeout override. |
| `[[router.rules]].permission_override` | `Option<PermissionDefault>` | `None` | Operator-configured per-rule `session/request_permission` policy (`"reject"` or `"allow"`), propagated to `Turn.permission_override` and never weakened by client `ExecutionConstraints`. |

### 3.4 Complete Annotated `scomp.toml` Example

```toml
# SQLite database file (relative to this file).
database = "data/scomp.db"
# Default harness used when no rule or capability match overrides it.
default_harness = "omp"

[assistant]
workdir = "assistant"
# Global cap on total turn/session-load duration (absolute, never reset).
turn_timeout_secs = 3600
# Idle timeout: rearmed on every sign of life; must be <= the cap.
turn_idle_timeout_secs = 600
permission_default = "reject"

[http]
bind = "127.0.0.1:8787"
allowed_hosts = ["localhost", "127.0.0.1", "::1"]
allowed_origins = []

[admin]
bind = "127.0.0.1:8788"

[router]
strategy = "capability_first"
allow_conversation_reroute = false

[router.classifier]
# "none" evaluates [[router.rules]] directly in RoutingPolicy; set to "external_http" with endpoint to enable external classification.
kind = "none"
timeout_ms = 500

[router.audit]
channel_capacity = 1024
drop_policy = "drop_newest"
sinks = ["tracing_json", "sqlite_batch"]
batch_size = 64
flush_interval_ms = 500

[[router.rules]]
id = "security-audit-rule"
match_domains = ["security_audit"]
match_keywords = ["vulnerability", "cve", "authentication", "patch", "exploit"]
target_harness = "sec-auditor"
fallback_harnesses = ["omp"]
timeout_secs = 300
permission_override = "reject"

[[router.rules]]
id = "ide-refactor-rule"
match_domains = ["ide_refactor"]
match_keywords = ["antigravity", "workspace", "refactor"]
target_harness = "agy"
fallback_harnesses = ["omp"]

[harnesses.omp]
command = "omp"
args = ["acp"]
enabled = true

[harnesses.omp.capabilities]
domains = ["general", "coding", "documentation"]
tags = ["code_analysis", "patch_proposal", "shell"]
languages = ["rust", "python", "toml"]
priority = 10

[harnesses.agy]
command = "agy"
args = ["acp"]
enabled = true

[harnesses.agy.capabilities]
domains = ["ide_refactor", "coding"]
tags = ["workspace_edit", "multi_file"]
languages = ["rust", "typescript"]
priority = 20

[harnesses.sec-auditor]
command = "sec-auditor"
args = ["acp", "--strict"]
enabled = true
turn_timeout_secs = 300
permission_default = "reject"

[harnesses.sec-auditor.capabilities]
domains = ["security_audit"]
tags = ["code_analysis", "patch_proposal", "threat_modeling"]
languages = ["rust", "c", "python"]
priority = 50
max_concurrent_sessions = 4

[harnesses.sec-auditor.health_check]
interval_secs = 30
failure_threshold = 3
cooldown_secs = 60
```

### 3.5 Safe Rust Hot-Reload Lifecycle

Because `#![forbid(unsafe_code)]` forbids dynamic shared-library (`dlopen`/`libloading`) plugins, runtime extensibility is achieved through **atomic configuration snapshot swaps** combined with trait-based composition:

1. **Trigger**: Reload is initiated in `crates/server-core` by `SIGHUP`, an explicit internal reload call, or an optional config-file watcher.
2. **Parse & Validate Off-Lock**: `crates/server-core/src/config.rs` reads `scomp.toml`, parses TOML into `RawConfig` (`#[serde(deny_unknown_fields)]`), applies `SCOMP_*` / `SCOMP_ROUTER_*` overrides, resolves paths and canonicalizes any `workdir` overrides, builds a candidate `RouterConfigSnapshot`, and calls `AcpRouter::reload_config(snapshot)`. Inside `scomp-acp-router`, `reload_config` validates all referential invariants (`default_harness`, `target_harness`, `fallback_harnesses`) off-lock before swapping.
3. **Rollback Guarantee on Error**: If `server-core` TOML parsing/path resolution or `AcpRouter::reload_config` validation fails, the reloader logs a structured error, emits `AuditEvent::ConfigReloadFailed`, and leaves the active `RouterConfigSnapshot` untouched.
4. **Atomic Snapshot Swap**: Validated snapshots are published via `tokio::sync::watch::Sender<Arc<RouterConfigSnapshot>>` (zero external dependencies beyond `tokio`). In-flight requests hold an `Arc<RouterConfigSnapshot>` cloned at request entry, guaranteeing consistent policy evaluation for the entire turn.
5. **Graceful Harness Draining**: `HarnessRegistry` diffs the previous and new `[harnesses]` maps:
   - Unchanged harnesses remain running with all active ACP sessions preserved.
   - Newly added harnesses are registered lazily (no process spawned until first turn).
   - Removed or modified harnesses are detached from the active routing map and drained gracefully: in-flight `TurnGuard` turns finish normally, after which `Harness::shutdown()` terminates the old process (`SHUTDOWN_TIMEOUT = 10s`).

```mermaid
flowchart LR
    TRIG["Reload Trigger (SIGHUP / API / Watcher)"] --> PARSE["server-core: Parse scomp.toml + SCOMP_* Env + Canonicalize Paths"]
    PARSE --> VALID{"AcpRouter::reload_config: Validate Refs"}
    VALID -- "Invalid" --> KEEP["Keep Existing Snapshot + Emit ConfigReloadFailed"]
    VALID -- "Valid" --> SWAP["Publish Arc(RouterConfigSnapshot) via watch::Sender"]
    SWAP --> DIFF["Diff HarnessRegistry"]
    DIFF --> DRAIN["Drain Removed/Modified Harnesses After In-Flight Turns"]
```

---

## 4. End-to-End Execution Flows & Reference Scenario

To make the routing, session, permission, and observability mechanics concrete, this section traces a single reference scenario end to end:

> **Reference Scenario**: A client submits the request *"Analyze authentication module vulnerabilities and propose a patch"* without a `conversation_id` (new conversation) over MCP Streamable HTTP (`/mcp`) with an optional W3C `traceparent` header and `_meta.progressToken`.

### 4.1 Stage 1: Submission (Client / Transport Ingress)

1. **Transport Authentication**: The HTTP ingress layer (`crates/server-core/src/lib.rs`) enforces `require_api_token`, verifying the Bearer token via SHA-256 hash lookup in SQLite (`Store::token_verify`) before any request payload reaches `AssistantServer` or another `crates/server-core` transport handler.
2. **Schema Validation**: The transport edge (`AssistantServer::ask_assistant` in `crates/server-core/src/mcp/assistant.rs` for MCP, or future HTTP/SSE, WebSocket, and inbound ACP handlers in `crates/server-core`) deserializes `AskAssistantInput { question, conversation_id? }` (or `RoutedRequest` on native router transports) with `#[serde(deny_unknown_fields)]`.
3. **Pre-Flight Sanity & Trust-Boundary Checks**: Empty or whitespace-only `question` values (`input.question.trim().is_empty()`), oversized payloads, and forbidden client permission escalations (`constraints.permission_override == Some(PermissionDefault::Allow)`) are rejected immediately with `ROUTER_INVALID_PAYLOAD` before acquiring any store, classifier, or harness lock.
4. **Trace, Progress & Direct Router Invocation**: The transport edge extracts inbound W3C `traceparent` / `tracestate` headers (if present), `X-Correlation-Id`, and MCP `_meta.progressToken` (using `scomp_acp_router::trace` helpers), constructs `RoutedRequest`, creates a `tokio::sync::mpsc::unbounded_channel::<Progress>()` for progress forwarding, and calls `AcpRouter::route(req, progress_tx)` directly (tying cancellation to the transport future drop).

### 4.2 Stage 2: Interception & Qualification (ACP Router)

1. **Snapshot & Context Binding**: `AcpRouter::route()` validates `RoutedRequest` invariants (including rejecting `constraints.permission_override == Some(PermissionDefault::Allow)`), clones the current immutable `Arc<RouterConfigSnapshot>` from `tokio::sync::watch::Receiver::borrow()`, and binds a 128-bit hex `correlation_id` and W3C `trace_id` (reusing the inbound `trace_id` if valid, or generating a fresh one via `getrandom`).
2. **Initial Audit Emission**: `AuditDispatcher` emits `AuditEvent::RequestReceived` via `try_emit` / `emit` (non-blocking `try_send` under `"drop_newest"`) to the bounded `tokio::sync::mpsc::Sender<AuditEvent>`.
3. **Conversation Affinity Lookup**: `SessionCoordinator` checks `conversation_id`:
   - For the reference scenario (`conversation_id = None`), affinity is skipped and the request proceeds to qualification.
   - If `conversation_id` is `Some(id)`, `Store::conversation_get(id)` is queried. If found, the router pins `target_harness = conversation.harness` and `session_id = Some(conversation.session_id)`.
4. **Optional Intent Classification**: If `snapshot.classifier.kind == "external_http"`, `ExternalHttpClassifier::classify()` calls the configured HTTP endpoint (within `timeout_ms`) to produce `Some(TaskIntent)`; if it times out or fails, the router logs a warning and falls back to `intent = None`. Under the default `kind = "none"`, classification is skipped (`intent = None`) with zero external round-trips and `[[router.rules]]` evaluation runs directly in `RoutingPolicy::select()`.
5. **Policy Evaluation, Permission Precedence & Candidate Ranking**: `RoutingPolicy::select(req, intent.as_ref(), &snapshot, &statuses)` evaluates `&RouterConfigSnapshot` (`[[router.rules]]`, `router.strategy`, static `CapabilityProfile` entries) together with runtime `&BTreeMap<String, BackendStatus>` (`BackendHealth`, active session counts, and post-spawn `Option<AgentCapabilities>`):
   - Rule `"security-audit-rule"` matches normalized prompt keywords `["vulnerability", "authentication", "patch"]` (and `domain = "security_audit"` if an external classifier supplied it).
   - **Exact Permission Precedence & Monotonic Trust Boundary**:
     1. Compute the operator-configured policy for the selected harness: `operator_policy = matched_rule.and_then(|r| r.permission_override).or(harness.permission_default).unwrap_or(snapshot.assistant_permission_default)`.
     2. Enforce monotonic composition with client `req.constraints.permission_override`: `Some(PermissionDefault::Allow)` is rejected (`RouterError::InvalidPayload`), `Some(PermissionDefault::Reject)` tightens any `Allow` operator policy to `PermissionDefault::Reject`, and `None` preserves `operator_policy`. Thus `PermissionDefault::Reject` at any server, harness, or matched-rule tier always dominates client constraints and can never be weakened to `Allow`.
   - `RoutingDecision` selects `primary = "sec-auditor"`, `fallbacks = ["omp"]`, `timeout_secs = Some(300)`, and `permission_override = Some(PermissionDefault::Reject)`.

### 4.3 Stage 3: ACP Dispatch (ACP Router -> `scomp-acp-bridge`)

1. **Harness Lookup & Health Check**: `HarnessRegistry` resolves `"sec-auditor"` to its isolated `Arc<dyn scomp_acp_bridge::Harness>` (`AcpHarness`) and verifies its `BackendStatus.health` circuit breaker is `Healthy` (`Closed`) or `HalfOpen` after `cooldown_secs`.
2. **Lazy Process Spawn & Initialization (`connection_for`)**: `AcpHarness::connection_for()` (`crates/acp-bridge/src/acp.rs:166-185`) locks `live: AsyncMutex<Option<Live>>`. If no process is running or `live.connection.termination().is_some()`, `AcpHarness::start()` spawns `sec-auditor acp --strict` and sends ACP v1 `initialize` (`InitializeRequest::new(ProtocolVersion::V1)`) within `INITIALIZE_TIMEOUT = 30s` (`acp.rs:25`), caching the returned `AgentCapabilities` (including `load_session`, `session_capabilities.resume`, and `mcp_capabilities.http`) so `Harness::capabilities()` returns `Some(...)` (`BackendStatus.capabilities`) on subsequent evaluations.
3. **Session Open (`open_session`)**: `AcpHarness::open_session()` (`acp.rs:218-261`) inspects `capabilities.mcp_capabilities.http`. When `true`, it injects the loopback `scomp-memory` `HttpMcpServer` (`http://127.0.0.1:<port>/mcp` + 32-byte Bearer header). Because this is a new conversation (`requested = None`), it sends ACP v1 `session/new` (`NewSessionRequest::new(workdir).mcp_servers(mcp_servers)`) and records the returned `SessionId` in `live.sessions`.
4. **Turn Registration & Prompt Dispatch**:
   - `AcpRouter` constructs `scomp_acp_bridge::Turn` directly (`session_id`, `question`, `turn_timeout: decision.timeout_secs.map(Duration::from_secs)`, `permission_override: decision.permission_override`, `meta`) and calls `Harness::ask(turn, progress_tx)`.
   - `TurnGuard::register()` (`acp.rs:363-384`) acquires the `Sinks` mutex briefly to insert `(updates_tx, effective_permission)` under `session_id` and ensure no concurrent turn is active on that `SessionId`.
   - `AcpHarness::ask_inner()` sends `session/prompt` (`PromptRequest`) carrying `ContentBlock::Text` and `_meta` (`correlation_id`, `traceparent`, `router_decision_id`), then enters `tokio::select!` (`acp.rs:294-309`) racing `prompt`, `updates.recv()`, and `deadline` (`300s` per rule override).

### 4.4 Stage 4: Processing (Specialized Agent)

1. **Streaming Updates**: While analyzing the authentication module, `sec-auditor` emits ACP `session/update` notifications (`AgentThoughtChunk`, `ToolCall`, `ToolCallUpdate`, `AgentMessageChunk`). `route_update()` (`acp.rs:415-421`) forwards each `SessionUpdate` non-blockingly to `updates_tx`.
2. **Progress Forwarding**: `ask_inner()` maps updates via `record_update()` (`acp.rs:424-441`) into `Progress::{Thought, ToolCall, Message, Other}` and sends them to `AssistantServer`'s `forward` task (`crates/server-core/src/mcp/assistant.rs:108-120`), which invokes `ctx.peer.notify_progress(ProgressNotificationParam)` when the client supplied a `progressToken`.
3. **Shared Memory MCP Access**: `sec-auditor` calls `recall` / `search` / `note` (`crates/server-core/src/mcp/memory.rs:101-158`) against the loopback `scomp-memory` server (`127.0.0.1:0`) authenticated with the internal 32-byte Bearer token, persisting threat-model notes in `scomp-storage` under `GLOBAL_SECTOR`.
4. **Permission Governance**: If `sec-auditor` requests a privileged action (e.g., applying a file edit or running a command) via `session/request_permission` (`RequestPermissionRequest`), the `AcpHarness::start()` `on_receive_request` callback looks up `&request.session_id` in `Sinks` (falling back to `self.config.permission_default`) and evaluates `choose_permission()` (`acp.rs:453-475`) against that session's effective `PermissionDefault::Reject` (from `security-audit-rule`), selecting `RejectOnce` (or `RejectAlways`, or `Cancelled` if no reject option exists) and responding with `RequestPermissionResponse`.
5. **Turn Completion**: `sec-auditor` finishes its analysis and patch proposal and responds to `session/prompt` with `StopReason::EndTurn`, which `ask_inner()` maps into `TurnOutcome.stop_reason = CompletionStopReason::EndTurn`.

### 4.5 Stage 5: Resolution (ACP Router -> Client)

1. **Drain & Integrity Check**: `TurnGuard::completed()` clears `needs_cancel`, `drain_updates()` (`acp.rs:443-451`) drains any buffered `SessionUpdate` chunks into `answer` and `progress`, and `TurnGuard::drop()` removes `session_id` from `Sinks`. `ask_inner()` maps `StopReason::Refusal` / `Cancelled` to `HarnessError`, and `AcpRouter` verifies a schema-valid `TurnOutcome` (`session_id`, `answer`, `stop_reason`).
2. **Conversation Persistence**: Because `conversation_id` was `None`, `SessionCoordinator` generates a 16-byte random hex `conversation_id` (`CONVERSATION_ID_BYTES = 16`, `assistant.rs:13`) and persists `(conversation_id, "sec-auditor", session_id)` via `Store::conversation_insert()`. (For existing conversations, `Store::conversation_touch()` updates `updated_at`.)
3. **Response Normalization & Audit**: `AcpRouter` constructs `RoutedResponse { correlation_id, trace_id, harness: "sec-auditor", conversation_id, answer, stop_reason: outcome.stop_reason, duration_ms }`, emits `AuditEvent::RequestCompleted` to `AuditDispatcher`, and returns `Ok(RoutedResponse)` to `AssistantServer::ask_assistant`, which maps it directly into `AskAssistantOutput { answer, conversation_id }` (or formats `RouterError` into an MCP tool error) for the client.

### 4.6 Nominal End-to-End Sequence Diagram

```mermaid
sequenceDiagram
    autonumber
    participant Client
    participant Ingress as "AssistantServer (MCP /mcp)"
    participant Router as "AcpRouter"
    participant CapReg as "CapabilityRegistry"
    participant Store as "Store (SQLite WAL)"
    participant Harness as "AcpHarness (sec-auditor)"
    participant Agent as "SpecializedAgent (sec-auditor)"
    participant Memory as "MemoryMcp (scomp-memory)"
    participant Audit as "AuditDispatcher (Bounded mpsc)"

    Note over Client,Ingress: Stage 1: Submission
    Client->>Ingress: tools/call ask_assistant (traceparent, progressToken)
    Ingress->>Ingress: require_api_token + deny_unknown_fields validation
    Ingress->>Router: route(RoutedRequest, progress_tx)

    Note over Router,Store: Stage 2: Interception & Qualification
    Router->>Router: Assign correlation_id + clone RouterConfigSnapshot
    Router-)Audit: try_send(AuditEvent::RequestReceived)
    Router->>CapReg: Snapshot &BTreeMap<String, BackendStatus>
    CapReg-->>Router: Health + active_sessions + Option<AgentCapabilities>
    Router->>Router: RoutingPolicy::select(&config, &statuses) -> RoutingDecision

    Note over Router,Agent: Stage 3: ACP Dispatch
    Router->>Harness: ask(Turn, progress_tx)
    Harness->>Harness: connection_for(None) -> spawn if needed (INITIALIZE_TIMEOUT=30s)
    Harness->>Agent: ACP initialize (ProtocolVersion::V1)
    Agent-->>Harness: InitializeResponse(AgentCapabilities)
    Harness->>Agent: ACP session/new (workdir, mcpServers=[scomp-memory])
    Agent-->>Harness: NewSessionResponse(session_id)
    Harness->>Harness: TurnGuard::register(session_id, permission_default)
    Harness->>Agent: ACP session/prompt (question, _meta)

    Note over Agent,Memory: Stage 4: Processing
    Agent-->>Harness: ACP session/update (AgentThoughtChunk, ToolCall)
    Harness-->>Ingress: Progress::Thought / Progress::ToolCall
    Ingress--)Client: MCP notifications/progress
    Agent->>Memory: MCP recall / note (Bearer internal token)
    Memory->>Store: Read/Write GLOBAL_SECTOR
    Store-->>Memory: MemoryEntry
    Memory-->>Agent: Tool result
    Agent->>Harness: ACP session/request_permission
    Harness-->>Agent: RequestPermissionResponse (RejectOnce via Sinks lookup)
    Agent-->>Harness: ACP session/update (AgentMessageChunk)
    Agent-->>Harness: PromptResponse(StopReason::EndTurn)

    Note over Router,Audit: Stage 5: Resolution
    Harness->>Harness: TurnGuard::completed() + drain_updates()
    Harness-->>Router: TurnOutcome(session_id, answer, stop_reason)
    Router->>Store: conversation_insert(conversation_id, "sec-auditor", session_id)
    Router-)Audit: try_send(AuditEvent::RequestCompleted)
    Router-->>Ingress: RoutedResponse
    Ingress-->>Client: AskAssistantOutput(answer, conversation_id)
```

### 4.7 Turn & Session Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Initializing : "First turn or dead Live connection"
    Idle --> SessionOpening : "Live connection healthy"
    Initializing --> SessionOpening : "initialize OK (within 30s)"
    Initializing --> Failed : "Spawn error or INITIALIZE_TIMEOUT"
    SessionOpening --> PromptRunning : "session/new | resume | load OK + TurnGuard::register"
    SessionOpening --> SessionBusy : "TurnGuard::register detects active sink"
    SessionOpening --> Failed : "ResumeUnsupported or protocol error"
    PromptRunning --> Draining : "PromptResponse received"
    PromptRunning --> Cancelling : "Client cancel or TurnGuard::drop"
    PromptRunning --> TimedOut : "idle or cap deadline expired -> session/cancel"
    PromptRunning --> Failed : "Transport EOF or StopReason::Refusal"
    Cancelling --> Failed : "StopReason::Cancelled or CANCEL_GRACE (10s)"
    TimedOut --> Failed : "CANCEL_GRACE (10s) elapsed"
    Draining --> Completed : "drain_updates() + Store persistence"
    SessionBusy --> [*]
    Failed --> [*]
    Completed --> [*]
```

---

## 5. Anomaly Flows, Edge Cases & Resilience Semantics

### 5.1 Agent Unavailable, Spawn Failure & Health Degraded

- **Trigger**: `AcpHarness::start()` fails (`HarnessError::Spawn`, missing binary, non-zero exit before `initialize`, or `INITIALIZE_TIMEOUT = 30s` exceeded), or the harness circuit breaker is `Open` after `health_check.failure_threshold` consecutive failures.
- **New Conversations (`conversation_id = None`)**:
  1. `HarnessRegistry` marks the primary harness (`sec-auditor`) unhealthy and increments its failure counter.
  2. `AcpRouter` emits `AuditEvent::FallbackTriggered` and iterates deterministically through `RoutingDecision.fallbacks` (e.g., `["omp"]`, then `default_harness` if eligible).
  3. If an eligible fallback succeeds, the `conversations` row records the **actual** fallback harness name (`"omp"`) so future turns in that conversation remain pinned to `"omp"`.
  4. If all candidates are unavailable or circuit-broken, the router returns `ROUTER_AGENT_UNAVAILABLE` (HTTP `503` / JSON-RPC `-32005`).
- **Existing Conversations (`conversation_id = Some(id)`)**:
  - When `router.allow_conversation_reroute = false` (the default), the router **must not** silently reroute to another harness because session context lives inside the pinned agent. It fails fast with:
    - `ROUTER_CONVERSATION_HARNESS_MISMATCH` (`409` / `-32003`) if the pinned harness is disabled or removed from config, or
    - `ROUTER_AGENT_UNAVAILABLE` (`503` / `-32005`) if the pinned harness is enabled in config but temporarily unavailable or circuit-broken.
  - Only when `allow_conversation_reroute = true` and a fallback is configured may the router start a new session on a fallback harness, updating the `conversations` row only upon success.

### 5.2 Network or Stdio Process Drop Mid-Turn

- **Trigger**: The child agent process crashes (`SIGSEGV`/`SIGKILL`) or closes stdout/stdin mid-turn while `session/prompt` is in flight.
- **Router & Bridge Behavior**:
  1. `connection.send_request(PromptRequest).block_task()` (or `open_session()`) fails while `connection.termination().is_some()` is `true`; `ask_inner()` detects the terminated connection and returns `HarnessError::Protocol(reason)` — transport failures are collapsed into `Protocol`; a dedicated `HarnessError::Disconnected` variant is **roadmap** (see §2.4).
  2. `TurnGuard::drop()` runs automatically on unwind/return, removes `session_id` from `Sinks`, and attempts `session/cancel` (ignoring send errors on a dead pipe).
  3. `HarnessRegistry` records a health failure on the harness and drops the dead `Live` handle (`dead.task.abort()` on next `connection_for()`).
  4. **No Silent Retry**: Because the agent may have executed non-idempotent tool calls or `note` writes prior to crashing, `AcpRouter` **never** silently retries a mid-turn process drop. It maps the disconnected-harness error — roadmap `HarnessError::Disconnected`, today surfaced as `HarnessError::Protocol` — to `RouterError::UpstreamDisconnected`, emits `AuditEvent::RequestFailed` (`ROUTER_UPSTREAM_DISCONNECTED`), and returns HTTP `502` / JSON-RPC `-32008` (`Retryability::SafeWithBackoff` for the caller).

### 5.3 Execution Timeout

Turns (`ask_inner`) and session loads (`load_session_inner`) in `crates/acp-bridge/src/acp.rs` run under **dual deadlines** held by the crate-private `TurnDeadlines` helper:

- **Idle deadline** — `assistant.turn_idle_timeout_secs` (default `600` s; per-harness override `turn_idle_timeout_secs`): a resettable `tokio::time::Sleep` rearmed via `Sleep::reset` on every **sign of life**. A sign of life is any session update routed to the turn by `route_update`, which records its elapsed timestamp in the per-turn `ActivityMark` (`start` + `AtomicU64` storing `elapsed_nanos + 1`) **before** `try_send` — so updates **dropped on channel saturation** (`TrySendError::Full`) count as life too — or, for `session/load`, any replayed item (`ReplaySink::record` calls `self.activity.mark()`). A flooding harness is therefore never cut for inactivity; it is bounded only by the cap.
- **Cap deadline** — `assistant.turn_timeout_secs` (default `3600` s; per-harness override `turn_timeout_secs`): an absolute total-duration `Sleep` created once and never reset, regardless of activity.

Per-harness resolution clamps the effective idle to the effective cap (`idle = min(idle, cap)` with a `tracing::warn!`), so the cap deadline is always ≥ the idle deadline; global config pairs are hard-validated at load (`idle ≤ cap`, otherwise `ConfigError::Invalid`).

- **Trigger**: both loops delegate deadline handling to `TurnDeadlines::wait(&activity)`, which polls `ActivityMark` on entry, waits on `idle_sleep` and `cap_sleep`, and rearms `idle_sleep` to `event_at + idle` (never extending past the latest event timestamp). When `idle_sleep` expires, `wait` performs one boundary-race re-check via `poll_activity` and otherwise returns `idle_timeout_cause()`. **Cap dominance (implemented)**: when both deadlines expire at the same instant (only possible when idle == cap — `TurnDeadlines::new` builds both sleeps from a single `start` via `sleep_until`, so the two deadlines are exactly equal), `cap_elapsed()` (clock compared against `cap_sleep.deadline()`) is then true, so `TimeoutCause::Cap` is reported deterministically regardless of which arm the un-biased `tokio::select!` picked; the cap arm itself is unconditional. Pinned by the paused-time tests `simultaneous_idle_and_cap_expiry_always_reports_cap` (100× loop over `TurnDeadlines::wait`) and `idle_only_expiry_still_reports_idle`.
- **Behavior on expiry** — the same cancel sequence for both causes (`TurnGuard::timeout_error`): detach the update sink, send ACP `session/cancel` (`CancelNotification`) exactly once (`TurnGuard::cancel`, via `std::mem::take(&mut self.needs_cancel)`), await the prompt response up to `CANCEL_GRACE = 10 s`, then return the error; `TurnGuard::drop()` removes `session_id` from `Sinks`. `load_session_inner` instead recycles the connection via `recycle_connection(generation)` and sends **no** `session/cancel`.
- **Distinct errors per cause** — `HarnessError::TimedOut { secs, cause }` / `HarnessError::LoadTimedOut { secs, cause }` with `TimeoutCause::{Idle, Cap}` (`crates/acp-bridge/src/lib.rs`), with these exact messages:
  - idle turn: `turn timed out after {secs}s of inactivity and was cancelled`
  - cap turn: `turn exceeded its total cap of {secs}s and was cancelled`
  - idle load: `session load timed out after {secs}s of inactivity and the harness connection was reset`
  - cap load: `session load exceeded its total cap of {secs}s and the harness connection was reset`
- **Router layer (roadmap)**: the proposed `crates/acp-router` crate is not implemented yet; audit events (e.g. `AuditEvent::TurnTimedOut`) and the HTTP/JSON-RPC mapping (`ROUTER_TURN_TIMEOUT`, HTTP `504` / JSON-RPC `-32006`; see §8.2) are proposed design. Bridge errors propagate generically via their `Display` strings.

### 5.4 Client-Initiated Cancellation

- **Trigger**: The client closes the HTTP/SSE/MCP stream or sends MCP `notifications/cancelled`, cancelling the server-side request future.
- **Router & Bridge Behavior**:
  1. Dropping the `ask_inner()` future triggers `TurnGuard::drop()` (`acp.rs:401-408`).
  2. `TurnGuard::drop()` invokes `self.cancel()`, sending `CancelNotification` (`session/cancel`) once over `ConnectionTo<Agent>`, and removes `session_id` from `Sinks` so no session lock is leaked.
  3. If the agent itself returns `StopReason::Cancelled` before future drop, `ask_inner()` maps it to `HarnessError::Cancelled` (`acp.rs:314`).
  4. `AcpRouter` emits `AuditEvent::TurnCancelled` and maps the outcome to `ROUTER_TURN_CANCELLED` (HTTP `499` / JSON-RPC `-32007`).

```mermaid
sequenceDiagram
    autonumber
    participant Client
    participant Router as "AcpRouter"
    participant Harness as "AcpHarness"
    participant Agent as "SpecializedAgent"
    participant Audit as "AuditDispatcher"

    Note over Client,Audit: Scenario 5.3: Execution Timeout (dual deadlines)
    Router->>Harness: ask_inner(turn; idle=600s, cap=3600s)
    Harness->>Agent: ACP session/prompt
    Agent-->>Harness: ACP session/update (sign of life: rearms idle deadline)
    Note over Harness: idle deadline rearmed on every sign of life<br/>(incl. updates dropped on channel saturation);<br/>cap deadline is absolute, never reset
    Note over Harness: idle sleep (silence) or cap sleep (total duration) expires
    Harness->>Harness: TurnGuard::timeout_error: detach sink, cancel() once
    Harness--)Agent: ACP session/cancel (CancelNotification)
    Harness->>Harness: await prompt up to CANCEL_GRACE (10s)
    Harness->>Harness: TurnGuard::drop() removes session_id from Sinks
    Harness-->>Router: Err(HarnessError::TimedOut { secs, cause: Idle | Cap })
    Router-)Audit: try_send(AuditEvent::TurnTimedOut) [roadmap]
    Router-->>Client: ROUTER_TURN_TIMEOUT (HTTP 504 / -32006) [roadmap]

    Note over Client,Audit: Scenario 5.4: Client-Initiated Cancellation
    Client-xRouter: Transport stream dropped / notifications/cancelled
    Router-xHarness: Drop ask_inner() future
    Harness->>Harness: TurnGuard::drop() -> cancel()
    Harness--)Agent: ACP session/cancel (sent once)
    Harness->>Harness: Remove session_id from Sinks
    Router-)Audit: try_send(AuditEvent::TurnCancelled)
```

### 5.5 Invalid or Non-Compliant Payload

- **Trigger**: Malformed JSON, unknown fields rejected by `#[serde(deny_unknown_fields)]`, empty/whitespace-only `question`, oversized prompt exceeding configured ingress limits, an explicit capability constraint that cannot be parsed, or a client payload requesting `constraints.permission_override = "allow"` (forbidden privilege escalation).
- **Router & Transport Ingress Behavior**:
  1. Rejected synchronously at the `crates/server-core` transport edge or `AcpRouter` pre-flight check **before** any `Store` lookup, `IntentClassifier` invocation, `AsyncMutex<Option<Live>>` acquisition, or child process spawn.
  2. No `AuditEvent::RequestCompleted` is emitted for an unauthenticated request; authenticated invalid requests emit `AuditEvent::RequestRejected` with `ROUTER_INVALID_PAYLOAD`.
  3. Returns `ROUTER_INVALID_PAYLOAD` (HTTP `400` / JSON-RPC `-32602` Invalid Params).

### 5.6 Session Concurrency, Busy Conflict & Resume Unsupported

- **Concurrent Turns on Same Session (`HarnessError::Busy`)**:
  - When two concurrent requests reference the same `conversation_id` (and thus the same `SessionId`), `TurnGuard::register()` (`acp.rs:363-384`) checks `sinks.lock()`.
  - Finding `registered.contains_key(&session_id)` returns `Err(HarnessError::Busy)` immediately without touching the active turn's `UnboundedSender<SessionUpdate>` or sending a competing `session/prompt`.
  - `AcpRouter` maps `HarnessError::Busy` to `ROUTER_SESSION_BUSY` (HTTP `409` / JSON-RPC `-32004`, `Retryability::SafeWithBackoff`).
- **Process Restart with Unsupported Resume (`HarnessError::ResumeUnsupported`)**:
  - If the harness process restarted (so `already_live == false`) and a client continues an existing `conversation_id`, `open_session()` (`acp.rs:237-257`) attempts `session/resume` if `capabilities.session_capabilities.resume.is_some()`, or `session/load` if `capabilities.load_session == true`.
  - If the agent advertises neither capability, `open_session()` returns `HarnessError::ResumeUnsupported`. `AcpRouter` does **not** silently create a blank session under the old `conversation_id`; it returns `ROUTER_RESUME_UNSUPPORTED` (HTTP `422` / JSON-RPC `-32009`).

```mermaid
sequenceDiagram
    autonumber
    participant ClientA as "Client A"
    participant ClientB as "Client B"
    participant Router as "AcpRouter"
    participant Store as "Store"
    participant Primary as "AcpHarness (sec-auditor)"
    participant Fallback as "AcpHarness (omp)"
    participant Audit as "AuditDispatcher"

    Note over ClientA,Audit: Scenario 5.1: Primary Agent Unavailable -> Deterministic Fallback
    ClientA->>Router: ask_assistant (new conversation)
    Router->>Primary: ask(Turn)
    Primary-->>Router: Err(HarnessError::Spawn) / Circuit Open
    Router-)Audit: try_send(AuditEvent::FallbackTriggered)
    Router->>Fallback: ask(Turn)
    Fallback-->>Router: TurnOutcome(session_id="s-omp-1", answer, stop_reason)
    Router->>Store: conversation_insert(conv_id, "omp", "s-omp-1")
    Router-->>ClientA: AskAssistantOutput(conv_id)

    Note over ClientA,Audit: Scenario 5.6: Concurrent Busy Conflict on Same Session
    ClientA->>Router: Turn 1 (conv_id="c-123")
    Router->>Fallback: TurnGuard::register("s-omp-1") -> OK
    ClientB->>Router: Turn 2 (conv_id="c-123")
    Router->>Fallback: TurnGuard::register("s-omp-1") -> Sinks contains key
    Fallback-->>Router: Err(HarnessError::Busy)
    Router-)Audit: try_send(AuditEvent::RequestFailed, ROUTER_SESSION_BUSY)
    Router-->>ClientB: ROUTER_SESSION_BUSY (HTTP 409 / -32004)
```

### 5.7 Concurrency & Isolation Matrix

| Shared Resource / Primitive | Synchronization Mechanism | Scope & Granularity | Blocking / Contention Guarantee |
| :--- | :--- | :--- | :--- |
| **Config Snapshot** (`RouterConfigSnapshot`) | `tokio::sync::watch::Receiver<Arc<RouterConfigSnapshot>>` | Global, immutable per version | Lock-free `borrow().clone()` at request entry; zero contention with hot-reload. |
| **Harness Process & Connection** (`Live`) | `tokio::sync::Mutex<Option<Live>>` | Per-harness (`[harnesses.<name>]`) | Isolated per agent; `sec-auditor` spawn/restart never blocks `omp` or `agy`. |
| **Active Session Turn State** (`Sinks`) | `std::sync::Mutex<HashMap<SessionId, SessionTurnState>>` | Per-harness, keyed by `SessionId` | Stores `(UnboundedSender<SessionUpdate>, PermissionDefault)` per active session; held only for `HashMap` insert/lookup/remove (nanoseconds, never across `.await`), giving concurrent sessions isolated permission defaults. |
| **Circuit Breaker & Health State** | Per-harness `std::sync::Mutex<HealthState>` or atomics | Per-harness | Updated outside `Live` mutex; never blocks healthy harnesses. |
| **SQLite Database** (`Store`) | `Arc<Mutex<rusqlite::Connection>>` (`WAL` mode) | Global workspace DB | Used only for brief `conversation_get`/`insert`/`touch` and `scomp-memory` tools; never held across `.await`. |
| **Audit Event Pipeline** (`AuditDispatcher`) | Bounded `tokio::sync::mpsc::Sender<AuditEvent>` | Global background consumer | Hot path uses non-blocking `try_send` (or bounded `send_timeout`); `SqliteBatchSink` batches off-thread. |

---

## 6. Rust Interface Contracts, Serde Models & JSON Schemas

All public contracts in `crates/acp-router` (`scomp-acp-router`) target Rust `edition = "2024"`, enforce `#![forbid(unsafe_code)]`, and avoid all workspace-denied Clippy macros (`unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro`). Asynchronous trait methods return `BoxFuture<'a, T>` (matching `crates/acp-bridge/src/lib.rs:18`) so every core abstraction remains object-safe (`Arc<dyn ...>`) without external proc-macro dependencies.

### 6.1 Core Object-Safe Traits

```rust
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

/// A boxed, sendable future keeping router traits object-safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Optional external intent classification seam.
/// Implementation: `ExternalHttpClassifier` (used only when `router.classifier.kind = "external_http"`).
pub trait IntentClassifier: Send + Sync {
    fn kind(&self) -> &'static str;

    fn classify<'a>(
        &'a self,
        req: &'a RoutedRequest,
    ) -> BoxFuture<'a, Result<TaskIntent, RouterError>>;
}

/// Deterministic policy engine selecting a primary harness and ordered fallbacks
/// directly from the request's immutable `RouterConfigSnapshot` and runtime `BackendStatus` map.
pub trait RoutingPolicy: Send + Sync {
    fn select(
        &self,
        req: &RoutedRequest,
        intent: Option<&TaskIntent>,
        config: &RouterConfigSnapshot,
        statuses: &BTreeMap<String, BackendStatus>,
    ) -> Result<RoutingDecision, RouterError>;
}

/// Async background batch-consumer trait implemented by `TracingJsonSink` and `SqliteBatchSink`.
pub trait AuditSink: Send + Sync {
    fn write_batch<'a>(
        &'a self,
        events: &'a [AuditEvent],
    ) -> BoxFuture<'a, Result<(), RouterError>>;

    fn flush(&self) -> BoxFuture<'_, Result<(), RouterError>>;
}
```

### 6.2 Serde Domain & Wire Models

Inbound and configuration models use `#[serde(deny_unknown_fields)]` to reject malformed or unexpected fields at the boundary. Enum variants use `#[serde(rename_all = "snake_case")]` for consistent JSON and SQLite serialization.

```rust
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use agent_client_protocol::v1::schema::AgentCapabilities;
use serde::{Deserialize, Serialize};
use scomp_acp_bridge::{CompletionStopReason, PermissionDefault};
use tokio::sync::mpsc::Sender;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutedRequest {
    pub correlation_id: String,
    pub trace: TraceContext,
    pub ingress: IngressKind,
    pub prompt: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub constraints: ExecutionConstraints,
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressKind {
    McpStreamableHttp,
    McpStdio,
    HttpSse,
    WebSocket,
    InboundAcp,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionConstraints {
    #[serde(default)]
    pub required_domains: Vec<String>,
    #[serde(default)]
    pub required_tags: Vec<String>,
    #[serde(default)]
    pub mime_types: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Client-supplied constraint restricted to tightening only (`None` or `Some(PermissionDefault::Reject)`).
    /// `Some(PermissionDefault::Allow)` is rejected at validation with `RouterError::InvalidPayload`.
    #[serde(default)]
    pub permission_override: Option<PermissionDefault>,
    #[serde(default)]
    pub idempotent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceContext {
    pub traceparent: String,
    #[serde(default)]
    pub tracestate: Option<String>,
    pub trace_id: String,
    pub span_id: String,
    #[serde(default)]
    pub progress_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskIntent {
    pub domain: String,
    pub capabilities: Vec<String>,
    pub confidence: f32,
    pub classifier_kind: String,
}

/// Static TOML capability profile for a configured `[harnesses.<name>]` entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityProfile {
    pub harness: String,
    pub enabled: bool,
    pub domains: Vec<String>,
    pub tags: Vec<String>,
    pub languages: Vec<String>,
    pub priority: i32,
    pub max_concurrent_sessions: Option<u32>,
}

/// Runtime per-harness status tracked by `HarnessRegistry` / `CapabilityRegistry`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackendStatus {
    pub health: BackendHealth,
    pub active_sessions: u32,
    /// Negotiated ACP capabilities populated lazily after `initialize`; `None` before first spawn.
    pub capabilities: Option<AgentCapabilities>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    CapabilityFirst,
    RulesOnly,
    DefaultOnly,
}

/// SQLite-backed `router_rules` rows also carry `execution_mode` (`"acp_route"` | `"mcp_direct"`)
/// and a nullable `target_harness` (`None` when `execution_mode == "mcp_direct"`).
/// ACP router evaluation MUST skip `mcp_direct` rows and only evaluate `acp_route` rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterRuleConfig {
    pub id: String,
    pub match_domains: Vec<String>,
    pub match_keywords: Vec<String>,
    pub match_mime_types: Vec<String>,
    pub target_harness: String,
    pub fallback_harnesses: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub permission_override: Option<PermissionDefault>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifierConfig {
    pub kind: String,
    pub timeout_ms: u64,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditDropPolicy {
    DropNewest,
    BlockWithTimeout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditConfig {
    pub channel_capacity: usize,
    pub drop_policy: AuditDropPolicy,
    pub block_timeout_ms: u64,
    pub sinks: Vec<String>,
    pub batch_size: usize,
    pub flush_interval_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessConfigEntry {
    pub enabled: bool,
    pub turn_timeout_secs: u64,
    pub permission_default: PermissionDefault,
    pub profile: CapabilityProfile,
}

/// Immutable configuration snapshot constructed by `crates/server-core/src/config.rs`
/// and published atomically via `tokio::sync::watch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterConfigSnapshot {
    pub strategy: RoutingStrategy,
    pub default_harness: String,
    pub allow_conversation_reroute: bool,
    pub assistant_permission_default: PermissionDefault,
    pub rules: Vec<RouterRuleConfig>,
    pub classifier: ClassifierConfig,
    pub audit: AuditConfig,
    pub harnesses: BTreeMap<String, HarnessConfigEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub decision_id: String,
    pub primary: String,
    pub fallbacks: Vec<String>,
    pub matched_rule_id: Option<String>,
    pub reason: String,
    pub timeout_secs: Option<u64>,
    pub permission_override: Option<PermissionDefault>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendHealth {
    Healthy,
    HalfOpen,
    CircuitOpen,
    Draining,
}

// `CompletionStopReason` is defined in `scomp_acp_bridge` (carried on `TurnOutcome.stop_reason`)
// and re-exported by `scomp_acp_router`:
// pub enum CompletionStopReason { EndTurn, MaxTokens, MaxTurnRequests }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutedResponse {
    pub correlation_id: String,
    pub trace_id: String,
    pub harness: String,
    pub conversation_id: String,
    pub answer: String,
    pub stop_reason: CompletionStopReason,
    pub duration_ms: u64,
    #[serde(default)]
    pub usage_meta: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub event_id: String,
    pub correlation_id: String,
    pub trace_id: String,
    pub kind: AuditEventKind,
    pub timestamp_utc: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub details: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventKind {
    RequestReceived,
    RequestRejected,
    RouteSelected,
    FallbackTriggered,
    TurnTimedOut,
    TurnCancelled,
    RequestCompleted,
    RequestFailed,
    ConfigReloaded,
    ConfigReloadFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuditDropError {
    #[error("audit channel full; event dropped under backpressure")]
    ChannelFull,
    #[error("audit channel closed")]
    ChannelClosed,
}

/// Concrete hot-path audit producer and background task owner.
/// The spawned worker task owns `Vec<Arc<dyn AuditSink>>` (`TracingJsonSink`, `SqliteBatchSink`).
pub struct AuditDispatcher {
    sender: Sender<AuditEvent>,
    drop_policy: AuditDropPolicy,
    block_timeout: Duration,
    audit_events_dropped: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}
```

`AuditDispatcher` exposes `pub fn try_emit(&self, event: AuditEvent) -> Result<(), AuditDropError>` (for non-blocking `"drop_newest"`), `pub async fn emit(&self, event: AuditEvent) -> Result<(), AuditDropError>` (supporting both `"drop_newest"` via `try_send` and `"block_with_timeout"` via `tokio::time::timeout`), and `pub async fn shutdown(self)` to drop the sender and await final `AuditSink::write_batch` / `AuditSink::flush` completion. On the dispatch path, `AcpRouter` constructs `scomp_acp_bridge::Turn` directly using the Section 2.4 extensions, invokes `Harness::ask`, and translates `HarnessError` into `RouterError` at the call site.

### 6.3 JSON Schema Definitions (Draft 2020-12)

#### `RoutedRequest` Schema

`AssistantServer::ask_assistant` (`crates/server-core/src/mcp/assistant.rs:146-155`) maps `AskAssistantInput { question, conversation_id? }` (`crates/server-core/src/mcp/assistant.rs:24-30`) directly into `RoutedRequest` by setting `prompt = input.question`, `conversation_id = input.conversation_id`, and `ingress = "mcp_streamable_http"` (or `"mcp_stdio"`). Client-supplied `constraints.permission_override` is restricted by schema to `["reject", null]` so inbound clients can only tighten permissions.

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://scomp-core.local/schemas/routed-request.v1.json",
  "title": "RoutedRequest",
  "type": "object",
  "additionalProperties": false,
  "required": ["correlation_id", "trace", "ingress", "prompt"],
  "properties": {
    "correlation_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    },
    "trace": {
      "type": "object",
      "additionalProperties": false,
      "required": ["traceparent", "trace_id", "span_id"],
      "properties": {
        "traceparent": {
          "type": "string",
          "pattern": "^00-[0-9a-f]{32}-[0-9a-f]{16}-[0-9a-f]{2}$"
        },
        "tracestate": { "type": ["string", "null"] },
        "trace_id": { "type": "string", "pattern": "^[0-9a-f]{32}$" },
        "span_id": { "type": "string", "pattern": "^[0-9a-f]{16}$" },
        "progress_token": { "type": ["string", "null"] }
      }
    },
    "ingress": {
      "type": "string",
      "enum": ["mcp_streamable_http", "mcp_stdio", "http_sse", "web_socket", "inbound_acp"]
    },
    "prompt": {
      "type": "string",
      "minLength": 1
    },
    "conversation_id": {
      "type": ["string", "null"],
      "minLength": 1
    },
    "constraints": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "required_domains": { "type": "array", "items": { "type": "string" } },
        "required_tags": { "type": "array", "items": { "type": "string" } },
        "mime_types": { "type": "array", "items": { "type": "string" } },
        "timeout_secs": { "type": ["integer", "null"], "minimum": 1 },
        "permission_override": { "type": ["string", "null"], "enum": ["reject", null] },
        "idempotent": { "type": "boolean", "default": false }
      }
    },
    "metadata": {
      "type": "object",
      "additionalProperties": true
    }
  }
}
```

#### `RoutedResponse` Schema

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://scomp-core.local/schemas/routed-response.v1.json",
  "title": "RoutedResponse",
  "type": "object",
  "additionalProperties": false,
  "required": [
    "correlation_id",
    "trace_id",
    "harness",
    "conversation_id",
    "answer",
    "stop_reason",
    "duration_ms"
  ],
  "properties": {
    "correlation_id": { "type": "string", "pattern": "^[0-9a-f]{32}$" },
    "trace_id": { "type": "string", "pattern": "^[0-9a-f]{32}$" },
    "harness": { "type": "string", "minLength": 1 },
    "conversation_id": { "type": "string", "minLength": 1 },
    "answer": { "type": "string" },
    "stop_reason": { "type": "string", "enum": ["end_turn", "max_tokens", "max_turn_requests"] },
    "duration_ms": { "type": "integer", "minimum": 0 },
    "usage_meta": {
      "type": "object",
      "additionalProperties": true
    }
  }
}
```

#### `AuditEvent` Schema

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://scomp-core.local/schemas/audit-event.v1.json",
  "title": "AuditEvent",
  "type": "object",
  "additionalProperties": false,
  "required": ["event_id", "correlation_id", "trace_id", "kind", "timestamp_utc"],
  "properties": {
    "event_id": { "type": "string", "minLength": 1 },
    "correlation_id": { "type": "string", "pattern": "^[0-9a-f]{32}$" },
    "trace_id": { "type": "string", "pattern": "^[0-9a-f]{32}$" },
    "kind": {
      "type": "string",
      "enum": [
        "request_received",
        "request_rejected",
        "route_selected",
        "fallback_triggered",
        "turn_timed_out",
        "turn_cancelled",
        "request_completed",
        "request_failed",
        "config_reloaded",
        "config_reload_failed"
      ]
    },
    "timestamp_utc": { "type": "string", "format": "date-time" },
    "conversation_id": { "type": ["string", "null"] },
    "harness": { "type": ["string", "null"] },
    "error_code": { "type": ["string", "null"] },
    "duration_ms": { "type": ["integer", "null"], "minimum": 0 },
    "details": {
      "type": "object",
      "additionalProperties": true
    }
  }
}
```

---

## 7. Wire Protocol Frames (ACP v1 / JSON-RPC 2.0 & MCP) and Traceability

### 7.1 Reference Scenario Wire Frames

All wire frames below trace the Section 4 reference scenario (*"Analyze authentication module vulnerabilities and propose a patch"*). HTTP headers carry `Authorization: Bearer <api-token>` and `traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01`.

1. **Inbound MCP `tools/call` (`ask_assistant`)**:

```json
{
  "jsonrpc": "2.0",
  "id": 101,
  "method": "tools/call",
  "params": {
    "name": "ask_assistant",
    "arguments": {
      "question": "Analyze authentication module vulnerabilities and propose a patch"
    },
    "_meta": {
      "progressToken": "prog-9c7a"
    }
  }
}
```

2. **Outbound ACP v1 `initialize` (Router / Bridge -> `sec-auditor`)**:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "initialize",
  "params": {
    "protocolVersion": 1,
    "clientCapabilities": {},
    "clientInfo": {
      "name": "scomp-core",
      "version": "0.1.0"
    }
  }
}
```

3. **Inbound ACP v1 `initialize` Result (`sec-auditor` -> Router / Bridge)**:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocolVersion": 1,
    "agentCapabilities": {
      "loadSession": true,
      "sessionCapabilities": {
        "resume": {}
      },
      "mcpCapabilities": {
        "http": true
      }
    },
    "agentInfo": {
      "name": "sec-auditor",
      "version": "1.0.0"
    }
  }
}
```

4. **Outbound ACP v1 `session/new` injecting `scomp-memory`**:

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "session/new",
  "params": {
    "cwd": "/var/lib/scomp/assistant",
    "mcpServers": [
      {
        "type": "http",
        "name": "scomp-memory",
        "url": "http://127.0.0.1:41937/mcp",
        "headers": [
          {
            "name": "Authorization",
            "value": "Bearer <redacted-32-byte-internal-hex-token>"
          }
        ]
      }
    ]
  }
}
```

5. **Outbound ACP v1 `session/prompt` with `_meta` Traceability Context**:

```json
{
  "jsonrpc": "2.0",
  "id": 3,
  "method": "session/prompt",
  "params": {
    "sessionId": "sess_sec_01J9XYZ",
    "prompt": [
      {
        "type": "text",
        "text": "Analyze authentication module vulnerabilities and propose a patch"
      }
    ],
    "_meta": {
      "correlation_id": "9a1f2c3d4e5f60718293a4b5c6d7e8f9",
      "traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-7a8b9c0d1e2f3a4b-01",
      "router_decision_id": "dec_01J9XYW"
    }
  }
}
```

6. **Inbound ACP v1 `session/update` Notifications (`sec-auditor` -> Bridge) and Mapped MCP `notifications/progress`**:

```json
{
  "jsonrpc": "2.0",
  "method": "session/update",
  "params": {
    "sessionId": "sess_sec_01J9XYZ",
    "update": {
      "sessionUpdate": "agent_thought_chunk",
      "content": {
        "type": "text",
        "text": "Inspecting constant-time token verification in auth.rs"
      }
    }
  }
}
```

```json
{
  "jsonrpc": "2.0",
  "method": "session/update",
  "params": {
    "sessionId": "sess_sec_01J9XYZ",
    "update": {
      "sessionUpdate": "tool_call",
      "toolCallId": "call_mem_1",
      "title": "scomp-memory/recall",
      "status": "in_progress"
    }
  }
}
```

```json
{
  "jsonrpc": "2.0",
  "method": "notifications/progress",
  "params": {
    "progressToken": "prog-9c7a",
    "progress": 2,
    "message": "using tools"
  }
}
```

7. **Inbound ACP v1 `session/request_permission` and Router `RequestPermissionResponse`**:

```json
{
  "jsonrpc": "2.0",
  "id": 42,
  "method": "session/request_permission",
  "params": {
    "sessionId": "sess_sec_01J9XYZ",
    "toolCall": {
      "toolCallId": "call_patch_2",
      "title": "Write proposed patch to auth.rs"
    },
    "options": [
      { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
      { "optionId": "reject_once", "name": "Reject once", "kind": "reject_once" }
    ]
  }
}
```

```json
{
  "jsonrpc": "2.0",
  "id": 42,
  "result": {
    "outcome": {
      "outcome": "selected",
      "optionId": "reject_once"
    }
  }
}
```

8. **Outbound ACP v1 `session/cancel` Notification (Timeout or Client Cancellation)**:

```json
{
  "jsonrpc": "2.0",
  "method": "session/cancel",
  "params": {
    "sessionId": "sess_sec_01J9XYZ"
  }
}
```

### 7.2 Distributed Traceability & Secret Redaction

- **W3C Trace Context**:
  - Each transport edge in `crates/server-core` passes inbound `traceparent` (`00-<32-hex-trace-id>-<16-hex-parent-id>-<2-hex-flags>`) and optional `tracestate` headers to `scomp_acp_router::trace` helpers. If absent or malformed, `trace.rs` generates a fresh 16-byte `trace_id` and 8-byte `span_id` using `getrandom`.
  - Every `RoutedRequest` receives a 16-byte hex `correlation_id` (and propagates `X-Correlation-Id` on HTTP responses).
  - Downstream ACP `session/prompt` frames carry `_meta.correlation_id`, `_meta.traceparent`, and `_meta.router_decision_id`.
- **Structured `tracing::info_span!` Hierarchy**:
  - `router.request` (`correlation_id`, `trace_id`, `ingress`, `conversation_id`)
    - `router.classify` (`classifier_kind`, `domain`, `confidence`)
    - `router.select` (`decision_id`, `primary`, `matched_rule_id`)
    - `router.dispatch` (`harness`, `session_id`)
      - `acp.turn` (`stop_reason`, `duration_ms`)
  - `audit.flush` (background task span for `SqliteBatchSink` transactions)
- **Strict Secret Redaction**: `tracing` spans and `AuditEvent.details` MUST NEVER record `Authorization` headers, API tokens (`require_api_token`), the 32-byte internal `scomp-memory` Bearer token (`require_internal_token`), or `[harnesses.<name>.env]` secret values.
- **Harness `env_json` At-Rest Storage & Write-Only Admin API**: `acp_harnesses.env_json` is stored unencrypted in SQLite so runtime child-process spawning can supply configured environment variables (relying on database file permissions and host disk encryption for at-rest protection). All `/api/router/harnesses*` HTTP responses redact `env` values as `{"set": true}` indicators, and `PUT /api/router/harnesses/{name}` supports preserving existing secrets (when `"env"` is omitted or entries pass `{"set": true}`), updating plaintext entries, and removing omitted keys.

### 7.3 Async `AuditDispatcher` Backpressure & Durability

- **Bounded Channel & Background Sinks**: `AuditDispatcher` is the concrete hot-path producer owning `tokio::sync::mpsc::Sender<AuditEvent>` (capacity `router.audit.channel_capacity`, default `1024`), `drop_policy`, `block_timeout`, an atomic `audit_events_dropped` counter, and a background worker `JoinHandle` owning `Vec<Arc<dyn AuditSink>>` (`TracingJsonSink`, `SqliteBatchSink`).
- **Backpressure Policies & Method Alignment**:
  - `"drop_newest"` (default): `AuditDispatcher::try_emit` (and `emit`) calls `sender.try_send(event)`. On `TrySendError::Full`, increments `audit_events_dropped`, logs a rate-limited `tracing::warn!`, and returns `Err(AuditDropError::ChannelFull)` without blocking the turn.
  - `"block_with_timeout"`: `async fn emit(&self, event: AuditEvent)` calls `tokio::time::timeout(block_timeout, sender.send(event)).await` asynchronously (never blocking a Tokio runtime thread). If the timeout expires, it increments `audit_events_dropped` and returns `Err(AuditDropError::ChannelFull)`.
- **Graceful Shutdown Flush**: When `Core` cancels its `CancellationToken`, `AcpRouter::shutdown()` drops all clones of `Sender<AuditEvent>` after draining active turns and awaits `AuditDispatcher::shutdown()`, so the background task drains remaining events via `AuditSink::write_batch` and invokes `AuditSink::flush` before process exit.

---

## 8. Standardized Error Taxonomy

### 8.1 `RouterError` Enum Definition

```rust
use scomp_storage::StoreError;

#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    #[error("invalid request payload: {0}")]
    InvalidPayload(String),

    #[error("unauthorized request")]
    Unauthorized,

    #[error("unknown conversation_id: {0}")]
    ConversationNotFound(String),

    #[error("conversation {conversation_id} belongs to disabled or mismatched harness {harness}")]
    ConversationHarnessMismatch {
        conversation_id: String,
        harness: String,
    },

    #[error("no eligible agent harness for intent domain \"{0}\"")]
    NoEligibleAgent(String),

    #[error("agent harness \"{harness}\" is unavailable: {reason}")]
    AgentUnavailable { harness: String, reason: String },

    #[error("a turn is already running in this conversation")]
    SessionBusy,

    #[error("harness \"{0}\" can neither resume nor load an existing session")]
    ResumeUnsupported(String),

    #[error("turn timed out after {0}s and was cancelled")]
    TurnTimedOut(u64),

    #[error("turn was cancelled")]
    TurnCancelled,

    #[error("agent harness refused to answer")]
    AgentRefused,

    #[error("upstream ACP protocol error: {0}")]
    UpstreamProtocol(String),

    #[error("upstream agent process disconnected mid-turn: {0}")]
    UpstreamDisconnected(String),

    #[error("storage error: {0}")]
    Storage(#[from] StoreError),

    #[error("internal router error: {0}")]
    Internal(String),
}
```

### 8.2 Error Code, JSON-RPC 2.0, HTTP & Retryability Mapping

| `RouterError` Variant | Machine `code` | JSON-RPC 2.0 Code | HTTP Status | Retryability | Source Mapping |
| :--- | :--- | :---: | :---: | :--- | :--- |
| `InvalidPayload` | `ROUTER_INVALID_PAYLOAD` | `-32602` | `400` | `Never` | Ingress / `serde` `deny_unknown_fields` |
| `Unauthorized` | `ROUTER_UNAUTHORIZED` | `-32001` | `401` | `Never` | `auth::require_api_token` |
| `ConversationNotFound` | `ROUTER_CONVERSATION_NOT_FOUND` | `-32002` | `404` | `Never` | `Store::conversation_get` returns `None` |
| `ConversationHarnessMismatch` | `ROUTER_CONVERSATION_HARNESS_MISMATCH` | `-32003` | `409` | `Never` | `allow_conversation_reroute = false` and pinned harness disabled/removed |
| `SessionBusy` | `ROUTER_SESSION_BUSY` | `-32004` | `409` | `SafeWithBackoff` | `HarnessError::Busy` |
| `AgentUnavailable` | `ROUTER_AGENT_UNAVAILABLE` | `-32005` | `503` | `SafeWithBackoff` | `HarnessError::Spawn` / circuit breaker open (including pinned enabled harness) |
| `TurnTimedOut` | `ROUTER_TURN_TIMEOUT` | `-32006` | `504` | `SafeWithBackoff` | `HarnessError::TimedOut { secs, cause }` (cause = `Idle` or `Cap`) |
| `TurnCancelled` | `ROUTER_TURN_CANCELLED` | `-32007` | `499` | `Never` | `HarnessError::Cancelled` / client drop |
| `UpstreamDisconnected` | `ROUTER_UPSTREAM_DISCONNECTED` | `-32008` | `502` | `SafeWithBackoff` | roadmap: no `HarnessError::Disconnected` variant exists yet; mid-turn transport drops currently surface as `HarnessError::Protocol` (see `UpstreamProtocol`) |
| `ResumeUnsupported` | `ROUTER_RESUME_UNSUPPORTED` | `-32009` | `422` | `AfterRebind` | `HarnessError::ResumeUnsupported` |
| `NoEligibleAgent` | `ROUTER_NO_ELIGIBLE_AGENT` | `-32010` | `422` | `Never` | `RoutingPolicy::select` finds no candidate |
| `AgentRefused` | `ROUTER_AGENT_REFUSED` | `-32011` | `422` | `Never` | `HarnessError::Refused` (`StopReason::Refusal`) |
| `UpstreamProtocol` | `ROUTER_UPSTREAM_PROTOCOL` | `-32012` | `502` | `SafeWithBackoff` | `HarnessError::Protocol` |
| `Storage` | `ROUTER_STORAGE_ERROR` | `-32013` | `500` | `SafeWithBackoff` | `StoreError` |
| `Internal` | `ROUTER_INTERNAL` | `-32603` | `500` | `Never` | Unexpected internal invariant failure |

---

## 9. Technical Justification Matrix, Crate Inventory & Compliance Audit

### 9.1 Engineering Trade-Off & Justification Matrix

| Decision Area | Alternatives Considered | Chosen Design | Technical Justification |
| :--- | :--- | :--- | :--- |
| **Crate Topology** | Embed router inside `crates/server-core` vs. dedicated `crates/acp-router` | Dedicated `crates/acp-router` (`scomp-acp-router`) | Isolates routing, policy, and audit logic from HTTP/MCP transport wiring; preserves clean dependency DAG (`scomp-core -> scomp-acp-router -> scomp-acp-bridge + scomp-storage`). |
| **Runtime Extensibility** | Dynamic `.so` plugins (`libloading`) / embedded WASM runtime vs. safe Rust traits + config reload | Safe Rust traits + atomic `RouterConfigSnapshot` reload | `#![forbid(unsafe_code)]` prohibits `dlopen`/`libloading`; traits + `server-core` TOML parsing into `AcpRouter::reload_config` provide zero-`unsafe` extensibility with compile-time type safety. |
| **Intent Classification** | Hardcoded LLM router call vs. deterministic/pluggable pipeline | Direct `[[router.rules]]` evaluation + optional `ExternalHttpClassifier` | Eliminates mandatory extra LLM round-trip latency and vendor lock-in while allowing optional external classification when configured. |
| **Audit Persistence** | Synchronous `Store` writes on request hot path vs. bounded async `mpsc` | Bounded `tokio::sync::mpsc::Sender<AuditEvent>` + `SqliteBatchSink` | `Store` uses a single `Arc<Mutex<Connection>>`; off-thread batching prevents audit logging from serializing concurrent agent turns. |
| **Agent Process Isolation** | Shared global `AcpHarness` pool vs. one `AcpHarness` per `[harnesses.<name>]` | Isolated `AcpHarness` per configured agent | Prevents a crash, `INITIALIZE_TIMEOUT`, or `Live` mutex contention in one agent (`sec-auditor`) from affecting others (`omp`, `agy`). |
| **Config Snapshot Swap** | `arc-swap` crate vs. `tokio::sync::watch` | `tokio::sync::watch<Arc<RouterConfigSnapshot>>` | Already available in `tokio = "1.54.1"` with zero new dependencies, lock-free `borrow().clone()` reads, and atomic snapshot replacement. |

### 9.2 Workspace Crate Inventory

All core dependencies required by `crates/acp-router` are already present in the root `Cargo.toml` (`--locked` reproducible with zero `Cargo.toml` edits in this phase); `rmcp`, `axum`, and `toml` remain exclusively in `scomp-core` (`crates/server-core`) to preserve the strict crate layer boundary:

| Crate | Root `Cargo.toml` Version | Role in `scomp-acp-router` |
| :--- | :---: | :--- |
| `agent-client-protocol` | `5.8.0` | ACP v1 capability types (`AgentCapabilities`) exposed via `scomp-acp-bridge` |
| `tokio` | `1.54.1` | `sync::watch`, bounded `sync::mpsc`, `Mutex`, `time::sleep` / `timeout` |
| `tokio-stream` | `0.1.19` | Async stream adapters for future SSE/streaming router helpers |
| `tokio-util` | `0.7.20` | `CancellationToken` for client-abort propagation and shutdown |
| `serde` | `1.0.230` | `Serialize` / `Deserialize` with `#[serde(deny_unknown_fields)]` |
| `serde_json` | `1.0.157` | JSON-RPC `_meta` bags, audit `payload_json`, and JSON Schema payloads |
| `thiserror` | `2.0.21` | Ergonomic `RouterError` and `AuditDropError` derivation |
| `tracing` | `0.1.44` | Structured `info_span!` hierarchy and redacted diagnostics |
| `tracing-subscriber` | `0.3.23` | `TracingJsonSink` formatting (note: future JSON output may enable `tracing-subscriber`'s `"json"` feature if desired) |
| `rusqlite` | `0.44.0` | Batched transactions in `SqliteBatchSink` via `scomp-storage` |
| `reqwest` | `0.13.5` | Optional `ExternalHttpClassifier` client |
| `sha2` | `0.11.3` | Constant-time token hashing compatibility (`auth.rs`) |
| `getrandom` | `0.4.4` | CSPRNG generation for `correlation_id`, `trace_id`, and `span_id` |

Optional future additions (not required for baseline implementation): `arc-swap` is unnecessary if `tokio::sync::watch` is used, and `tracing-subscriber` `"json"` feature can be enabled only if structured JSON stdout logs are preferred over `fmt`.

### 9.3 Standards & Repository Compliance Matrix

| Standard / Policy Rule | Verification Target | Compliance Status |
| :--- | :--- | :--- |
| **English-Only Policy (`AGENTS.md`)** | All headings, prose, Rust identifiers/comments, JSON Schemas, and Mermaid diagrams | Compliant (100% English) |
| **Rust `edition = "2024"` & `rust-version = "1.100"`** | All trait/struct signatures and module layout | Compliant |
| **`#![forbid(unsafe_code)]`** | Zero `unsafe` blocks; dynamic `.so` loading explicitly excluded | Compliant |
| **Workspace Clippy Deny Lints** | Zero `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `dbg_macro` | Compliant |
| **`--locked` Reproducibility** | Core design relies exclusively on existing `Cargo.toml` dependencies | Compliant |
| **Admin UI & Strict CSP (`docs/DESIGN_SYSTEM.md`)** | Zero edits to `crates/admin-ui/`, `crates/admin-api/src/assets.rs`, or `crates/xtask/` | Compliant |
| **ACP v1 & MCP Protocol Fidelity** | Exact **Agent Client Protocol v1 over JSON-RPC 2.0** (`agent-client-protocol = "5.8.0"`, Zed / `agentclientprotocol`, distinct from IBM's former REST-based *Agent Communication Protocol* merged into Linux Foundation A2A) and `rmcp = "3.13.0"` method/field names | Compliant |
| **W3C Trace Context** | `traceparent` (`00-<32hex>-<16hex>-<2hex>`) and `tracestate` propagation + secret redaction | Compliant |
