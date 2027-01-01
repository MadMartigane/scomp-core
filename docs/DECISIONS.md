# Architectural Decisions

This document captures the key architectural decisions behind the isolated
scomp-core workspace, Vibe harness support, and the `just init`
orchestrator. Decisions D1-D12 come from the original brief; decisions P1-P9
are plan-level decisions made during implementation. Format: one section per
decision with Context / Decision / Consequences lines, in English.

## D1: Workspace at install location (not repo source)

- **Context**: The session workdir (`assistant.workdir`) must live at the
  install location (prod: `/opt/scomp-core/workspace/`), not inside the repo
  source tree, so that deployed runtime state is separated from development
  checkouts.
- **Decision**: The tracked `workspace/` directory in the repo holds only seed
  content (`AGENTS.md`, `.agents/`, `.gitignore`); `deploy.sh` syncs it to
  `$DEST/workspace/`, and `just init` creates the runtime directories
  (`projects/`, `harnesses/`, `memory/`) at `--workspace-dir` (default
  `<repo>/workspace`, prod `/opt/scomp-core/workspace/`).
- **Consequences**: Deployed instances have a self-contained workspace at a
  stable absolute path; runtime state is not mixed with source.

## D2: Env isolation via HOME (AGY, OMP) and VIBE_HOME (Vibe) — empirically validated

- **Context**: AGY, OMP, and Vibe must run isolated from each other and from
  the user's real home directory. Empirical validation showed that a `HOME`
  override isolates AGY's and OMP's config locations and `VIBE_HOME` isolates
  Vibe's.
- **Decision**: Per-harness environment isolation is achieved through the
  existing `AcpHarnessConfig.env` map, which is passed to the ACP child process
  via `.envs()` — with `HOME` for AGY (`harnesses/agy-home`) and OMP
  (`harnesses/omp-home`, with a `.omp -> ../omp` symlink into `harnesses/omp`),
  and `VIBE_HOME` for Vibe (`harnesses/vibe`). No acp-bridge logic changes are
  needed beyond the allowlist constant.
- **Consequences**: Zero acp-bridge changes for env isolation; all three
  harnesses get isolated homes; the mechanism is empirically validated.

## D3: Cold = Git, hot = SQLite

- **Context**: Harness configuration needs both versioned checkouts (cold
  state) and runtime-editable state (hot state).
- **Decision**: Config checkouts (agy-config, omp-config, vibe-config,
  holocron) are plain `git clone` / `git pull --ff-only`; runtime harness
  config (including env) lives in SQLite and remains editable via the Admin UI.
- **Consequences**: Versioned config is traceable in Git; runtime tweaks are
  possible without Git; the two stores serve different purposes.

## D4: No model/effort forcing via ACP

- **Context**: The brief considered forcing model or effort settings on
  harnesses via ACP `session/set_config_option`.
- **Decision**: Do not force model or effort. `just init` must not set
  `model` on any harness row; no `session/set_config_option` changes are made
  anywhere in this plan. The harness's own GitHub config remains the single
  source of truth.
- **Consequences**: Users keep control of model selection via the harness or
  the Admin UI; no ACP config-option plumbing is added.

## D5: Rust init with zero new external crates

- **Context**: The initializer needed to be implemented in Rust (not Python or
  bash) without adding new external dependencies.
- **Decision**: `just init` is implemented in Rust using only `std` plus
  edges to already-vendored workspace crates (`scomp-storage`, `toml`). Prompts,
  PATH detection, and git invocation use `std` only. `cargo deny` confirms no
  new external crates.
- **Consequences**: No supply-chain surface added; the initializer ships with
  the existing workspace.

## D6: Manual harness installation

- **Context**: Harness binaries (`agy`, `vibe-acp`, `omp`) must be present for
  ACP sessions to work.
- **Decision**: `just init` detects harnesses on `PATH` and greys out
  (skips, non-selectable) missing ones; it never installs binaries.
  Detect-don't-install.
- **Consequences**: Users install harnesses manually; init degrades gracefully
  when a harness is missing.

## D7: Unified parameterized HarnessSpec treatment (AGY, OMP, Vibe)

- **Context**: AGY, OMP, and Vibe need isolated, equivalent treatment.
- **Decision**: All three harnesses go through the same `HarnessSpec` init code
  path, parameterized per harness (command name, env key, checkout layout,
  optional home symlink, and optional install script): `agy` gets
  `HOME=harnesses/agy-home` + `install.sh`, `omp` gets
  `HOME=harnesses/omp-home` + `.omp -> ../omp` symlink, and `vibe` gets
  `VIBE_HOME=harnesses/vibe`.
- **Consequences**: Consistent isolation semantics; no per-harness special
  cases in the init logic.

## D8: assistant/ → workspace/ migration

- **Context**: The tracked `assistant/` directory needed to be renamed to
  `workspace/` to match the new naming.
- **Decision**: Two halves — in-repo `git mv` (preserves history), and a
  one-time interactive runtime migration in `just init` (detect sibling
  `assistant/`, confirm, `fs::rename`, update `scomp.toml` workdir).
- **Consequences**: Repo history is preserved; existing installs can migrate
  with an explicit confirmation.

## D9: This decisions doc (simple format)

- **Context**: Architectural decisions needed to be captured in a durable,
  simple format.
- **Decision**: `docs/DECISIONS.md` uses one `## D<n>: <title>` section per
  decision with Context / Decision / Consequences lines, in English.
- **Consequences**: Decisions are easy to scan and maintain; no heavy ADR
  tooling.

## D10: Holocron adapter support (agy, omp, vibe)

- **Context**: Holocron (the shared-memory tooling) needs adapters for the
  supported harnesses.
- **Decision**: Holocron supports adapters for `agy`, `omp`, and `vibe`;
  `just init` clones Holocron into `memory/holocron`, runs
  `bun install --frozen-lockfile`, and creates `memory/data` for the markdown
  memory store. Per-harness plugin registration stays versioned in the harness
  config repos (vibe-config tracks `plugins/holocron`; agy-config links
  `config/plugins/` via its `install.sh`; omp-config exposes `agent/extensions/`
  via the `omp-home/.omp` symlink — no Holocron plugin is currently tracked in
  `omp-config`).
- **Consequences**: Holocron memory tooling is available to all supported
  harnesses; init does not modify harness plugin config (scope boundary).

## D11: OMP set aside (superseded)

- **Context**: `omp` was originally set aside during the initial `just init`
  rollout to keep scope focused on `agy` and `vibe`.
- **Decision**: Superseded. `omp` is now integrated into `just init` through
  the same parameterized `HarnessSpec` path as `agy` and `vibe` (D7):
  `omp-config` is cloned/pulled into `harnesses/omp` (overridable via
  `SCOMP_INIT_OMP_REPO`), isolated with `HOME=<workspace>/harnesses/omp-home`
  and a `.omp -> ../omp` symlink, with no SQLite migration changes (`omp`
  stays `enabled = 1` from migration `0004_seed_default_router.sql`) and native
  `omp acp` only (no `--mode rpc` fallback).
- **Consequences**: `omp` has parity with `agy` and `vibe` in `just init` and
  stays isolated from the user's real `~/.omp` directory.

## D12: Deployment out of scope

- **Context**: The plan needed to define the boundary for deployment
  automation.
- **Decision**: Deployment of scomp-core is out of scope; this plan only
  changes `deploy.sh`'s sync source (`assistant/` → `workspace/`) and adds
  runtime-dir exclusions. No deployment is executed or automated beyond that.
- **Consequences**: Deploy runbooks are updated in `docs/deploy.md`, but no new
  deployment automation is introduced.

## P1: Migration 0008 appended last (index-based versioning)

- **Context**: Migrations are applied by array index (`target_version = index +
  1`), not by filename. Schema version 5 is already consumed by the programmatic
  `EnsureColumn` step (`0005_ensure_acp_harnesses_model`), so there is no
  `0005*.sql` file by design. Inserting a new SQL migration at index 4 would
  renumber versions 5-7 and existing v7 databases would never apply it (they
  would skip it as `target_version <= version`).
- **Decision**: The new migration is appended at the END of `MIGRATIONS` as
  `0008_seed_vibe_harness.sql` (schema version 8), registered in
  `MIGRATION_CHECKSUMS`. Never insert mid-array; migrations are immutable.
- **Consequences**: Existing databases upgrade correctly; the
  `applied_migrations_are_immutable` test enforces checksums on every migration.

## P2: Placeholder env contract (`__VIBE_HOME_PENDING_INIT__`)

- **Context**: Migration 0008 is static, checksummed SQL and cannot know the
  install-specific absolute path of `<workspace>/harnesses/vibe`.
- **Decision**: The migration seeds
  `env_json = '{"VIBE_HOME":"__VIBE_HOME_PENDING_INIT__"}'`; `just init`
  replaces the placeholder with the resolved absolute path via
  `Store::harness_update_with_env`. The SQL comment documents the contract; the
  Admin UI can edit env afterwards (hot config, D3).
- **Consequences**: Fresh installs have a visible placeholder until init runs
  (or the admin UI fixes env); the placeholder is intentionally visible and
  documented.

## P3: Deploy exclusions for runtime dirs

- **Context**: `deploy.sh` syncs with `rsync -a --delete`; an unmodified pattern
  would wipe init-created runtime dirs (`harnesses/`, `memory/`, `projects/`)
  on the target.
- **Decision**: `sync_workspace` uses
  `rsync -a --delete --exclude='/harnesses' --exclude='/memory' --exclude='/projects'`,
  with equivalent logic in the `sync_by_copy` fallback, so versioned seed
  content (`AGENTS.md`, `.agents/`) syncs and prunes while target-side runtime
  dirs survive.
- **Consequences**: Runtime state is preserved across deploys; seed content
  still updates and prunes.

## P4: init.sh replaced not wrapped

- **Context**: `scripts/init.sh` is non-functional against the current Rust CLI
  (it passes `--default-harness`, which does not exist, and parses
  `default_harness`/`harness`/`harness_cmd` keys that `InitSummary` never
  emits).
- **Decision**: `scripts/init.sh` is replaced, not wrapped: deleted via
  `git rm`; the `justfile` `init` recipe becomes `just init` (wrapping `cargo xtask init`); scomp.toml
  file management stays with the existing `scomp-core init` CLI, which init
  points to when `scomp.toml` is missing.
- **Consequences**: One initializer (Rust); no dead bash script; the config
  file creation flow is unchanged.

## P5: Workspace layout

- **Context**: The workspace needed a documented, self-contained layout.
- **Decision**: The layout is:

  ```text
  workspace/
  ├── AGENTS.md              # tracked; documents directory roles
  ├── .agents/               # tracked; contains only skills/scomp-memory/
  ├── .gitignore             # tracked; ignores /projects/ /harnesses/ /memory/
  ├── projects/              # runtime, created by init
  ├── harnesses/
  │   ├── agy/               # git checkout of agy-config
  │   ├── agy-home/          # HOME override for agy; .gemini/ lives here
  │   ├── omp/               # git checkout of omp-config
  │   ├── omp-home/          # HOME override for omp; .omp -> ../omp symlink
  │   └── vibe/              # git checkout of vibe-config == VIBE_HOME
  └── memory/
      ├── holocron/          # git checkout of holocron + bun install
      └── data/              # user-chosen Holocron markdown memory dir
  ```

- **Consequences**: Clear separation of tracked seed content and runtime
  directories; roles documented in `workspace/AGENTS.md`.

## P6: Init CLI defaults from workspace_root()

- **Context**: `just init` needs sensible default paths.
- **Decision**: Defaults derive from the repo root via the existing
  `workspace_root()` helper: `--workspace-dir` default `<root>/workspace`,
  `--database` default `<root>/data/scomp.db`, `--config` default
  `<root>/scomp.toml`. Prod invocation passes explicit flags from a repo clone
  on the host.
- **Consequences**: Zero-config local runs; prod can be explicit.

## P7: Workbench sandbox unchanged

- **Context**: `crates/mcp-workbench` uses `SANDBOX_WORKDIR_NAME = "assistant"`
  as a self-contained fake-environment fixture.
- **Decision**: The workbench sandbox is intentionally left unchanged. It is a
  self-contained fixture whose directory name is arbitrary; renaming adds
  churn (including tests) with no functional benefit. Explicit non-goal.
- **Consequences**: No churn in `mcp-workbench`; the fixture name is
  independent of the repo directory name.

## P8: Repo-URL env overrides for testability

- **Context**: Init needs to be testable without network access.
- **Decision**: `SCOMP_INIT_AGY_REPO`, `SCOMP_INIT_OMP_REPO`,
  `SCOMP_INIT_VIBE_REPO`, and `SCOMP_INIT_HOLOCRON_REPO` env vars override the
  default SSH URLs, enabling full local rehearsal against existing checkouts
  without network.
- **Consequences**: Init can be rehearsed locally; defaults remain the SSH
  URLs for real use.

## P9: Wait-free O(1) runtime status with funnel-pushed config rows

- **Context**: The admin UI needed a live, read-only view of the single
  instantiated ACP harness (spawned state, active turns) plus the
  active-task count, refreshed by 6 s client polling. The `Harness` trait
  exposed no status; `AcpHarness.live` is a private `AsyncMutex` held
  across process spawn + initialize, so a locking read could block behind
  a spawn; `TaskRegistry` is `pub(crate)` to server-core and cannot cross
  to admin-api; and `Store` is `Arc<Mutex<Connection>>` shared with
  turn-completion writes, so SQLite reads in the poll path would contend.
- **Decision**: `GET /api/runtime/status` is wait-free and O(1) by
  construction: one `Arc<str>` clone (harness name), one synchronous
  `Harness::status()` (atomic loads plus, when the live-connection mutex is
  free, a non-blocking probe of that connection so an agent process that
  exited while idle is not reported as spawned; the atomic mirror answers
  when the mutex is busy), and one `AtomicU64::load` of an
  active-task counter handle exposed by `TaskRegistry::active_count_handle()`
  and injected into `AdminState` via `with_active_task_counter`
  (server-core to admin-api). The poll handler performs no Store access,
  no blocking lock, and no await on shared state. Configured (non-instantiated)
  harness rows are pushed once through the existing
  `load_harnesses`/`sync_harnesses` funnel on mount and explicit admin CRUD
  as one shared owned row model: a single config GET, no second Runtime
  Status config GET, and no SQLite polling. Background poll/reload
  failures write only a section-local `.alert.alert--error` banner with
  `role="status"`/`aria-live="polite"`, cleared after a successful
  recovery, instead of recurring global `report` errors.
- **Consequences**: Polling never blocks behind a spawn or an in-flight
  turn and never touches SQLite; the endpoint carries no env values,
  command args, or `HarnessError` details by construction; all dependent
  admin views share one config snapshot.

## D13: Embedded OAuth 2.1 AS+RS in server-core (opt-in)

- **Context**: Gemini web/mobile require standard OAuth on the MCP endpoint;
  an external IdP would add infrastructure and a third party to the trust
  model of a single-operator, single-binary deployment.
- **Decision**: the authorization server and resource server behavior live in
  `crates/server-core` and are opt-in via `[oauth] enabled` (default `false`
  → zero behavior change).
- **Consequences**: no new infrastructure; static Bearer tokens keep working.

## D14: Opaque hashed tokens with RFC 8707 binding and rotation families

- **Context**: JWT/JWKS would add crypto dependencies; RFC 8707 audience
  binding does not mandate JWTs.
- **Decision**: opaque tokens, SHA-256-hashed at rest; the AS records the
  `resource` at issuance and the RS re-checks it per request; refresh tokens
  rotate in families with reuse detection (replay revokes the family).
- **Consequences**: no new crypto dependency; rotation is one SQLite
  transaction.

## D15: Resource-owner auth via shared admin session + login form + consent

- **Context**: the admin session cookie is `SameSite=Strict`, so it is not
  sent on the initial cross-site redirect from gemini.google.com.
- **Decision**: `/oauth/authorize` shares the admin session map and serves its
  own same-host HTML login form when no live session exists, then an explicit
  consent screen.
- **Consequences**: the operator enters the admin password once per browser
  session on first authorize.

## D16: DCR + preregistered clients; public clients only; PKCE S256 mandatory

- **Context**: Google docs state Gemini web accepts both DCR and manual
  preregistration; CLI/Antigravity prefer DCR.
- **Decision**: `POST /oauth/register` (RFC 7591, SQLite-persisted) plus
  `[[oauth.clients]]` config entries; public clients only
  (`token_endpoint_auth_method = "none"`); PKCE S256 mandatory, `plain`
  refused.
- **Consequences**: no client secret handling; exact redirect-URI matching.

## D17: Issuer resolution and resource default

- **Context**: the issuer must be known before the router is assembled, but
  the bind address is only known after binding.
- **Decision**: explicit `oauth.issuer` wins; otherwise, when enabled and the
  bound address is loopback, derive `http://<bound addr>`; enabled +
  non-loopback + no issuer is a startup error. `oauth.resource` defaults to
  `<issuer>/mcp`.
- **Consequences**: dev works with zero config; prod requires an explicit
  HTTPS issuer.

## D18: Conditional 401 shape

- **Context**: RFC 9728 §5.1 requires `resource_metadata` on 401 when OAuth
  is in use, while existing clients/tests assert the bare header.
- **Decision**: OAuth enabled → `WWW-Authenticate: Bearer
  resource_metadata="<issuer>/.well-known/oauth-protected-resource"` (plus
  `error="invalid_token"` when a token was presented but rejected); disabled
  → legacy bare `Bearer`, byte-identical.
- **Consequences**: all pre-existing header assertions stay green.

## D19: OAuth endpoints on the MCP listener + dependency policy

- **Context**: the OAuth endpoints must be public while `/mcp` stays
  protected, on the same listener behind nginx.
- **Decision**: protected MCP/history routes receive explicit route-scoped
  auth with `route_layer`; OAuth routes are then merged UNCONDITIONALLY with
  their own Host/Origin security augmented with the issuer host/origin (an
  empty router when OAuth is disabled). The disabled branch deliberately
  retains the legacy `.layer()` so unknown-route fallback keeps its
  byte-identical bare `Bearer` 401. nginx gains `/.well-known/` and `/oauth/`
  location blocks. Dependencies are edges only to already-locked crates
  (`base64`, `sha2`, `form_urlencoded`).
- **Consequences**: no new `[[package]]` entries in Cargo.lock; discovery and
  DCR are reachable without a Bearer token.

## D20: OAuth contract amendments (resource optional at token endpoint; iss on deny)

- **Context**: Review findings #1/#2 (lot A1): the deny authorization response
  lacked `iss` although the AS metadata advertises
  `authorization_response_iss_parameter_supported = true` (RFC 9207), and
  `resource` was required at the token endpoint but optional at authorize.
- **Decision**: amends D14/D15 — `iss` (and `state`) are appended on BOTH
  approve and deny authorization responses via one shared helper; `resource`
  is optional at the token endpoint too, defaulting to the configured
  resource, with provided values required to equal it (shared
  `OAuthState::resolve_resource`).
- **Amendment (refresh rotation resource binding)**: during refresh rotation,
  the current resolved resource is compared with the original family resource
  inside the same SQLite Immediate transaction and before any mutation. A
  mismatch is rejected with HTTP 400 `error="invalid_target"` (RFC 8707
  sections 2 and 2.2); no new pair is emitted and no rotation, mutation, or
  revocation occurs — a new authorization is required under the current
  configuration. Same-resource rotation remains functional, explicit
  invalid/mismatched resource behavior is preserved, and the audience is
  never silently rebound.
- **Consequences**: consistent RFC 9207 error responses; MCP clients that
  omit `resource` now receive tokens bound to the configured resource.

## D21: Atomic code exchange and rotation client binding (A2a #5/#6)

- **Context**: Review findings #5/#6 (lot A2a): the code grant checked the
  binding and PKCE after consuming the code, so a mismatch burned the code;
  the refresh rotation checked the client after the transaction.
- **Decision**: `Store::oauth_code_exchange` runs binding + PKCE checks
  inside one Immediate SQLite transaction before consume + pair insert (a
  mismatch leaves the code usable; replay remains single-use), and
  `oauth_refresh_token_rotate` takes the expected `client_id`, checked
  inside the transaction before any mutation (a mismatch leaves the family
  untouched; matching-client reuse detection still revokes the family).
- **Consequences**: mismatches no longer destroy codes or sessions; external
  OAuth behavior is unchanged for well-formed requests.

## D22: Consent screen shows exact transaction-bound client and redirect URI (A2b #3)

- **Context**: Review finding #3 (lot A2b): the consent screen omitted the
  redirect_uri, and DCR accepts arbitrary HTTPS redirect hosts and free
  client names.
- **Decision**: the consent screen displays the escaped client name and the
  exact redirect_uri bound into the pending transaction before Approve/Deny;
  approve/deny always use the transaction-bound client_id/redirect_uri and
  never form-supplied values. No restrictive DCR allowlist is introduced by
  default: the verdict permits the display alternative and a restrictive
  default could break native Gemini DCR.
- **Consequences**: the operator sees exactly what they are approving; the
  residual open-DCR trust assumption (a DCR client still cannot obtain
  tokens without operator consent) is accepted explicitly.

## D23: Same-transaction purge on issuance, exchange and rotation (A4b #14)

- **Context**: Review finding #14 (lot A4b): `oauth_purge_expired` had no
  production caller although its documentation claimed issuance callers, and
  manual purging was not atomic with token issuance.
- **Decision**: a shared private `purge_expired_tx` helper runs the two
  DELETE statements (consumed/expired `oauth_codes`; `oauth_tokens` with
  `expires_at <= now`) inside the SAME Immediate transaction as token
  issuance, code exchange and refresh rotation via `insert_token_pair_tx`;
  public `oauth_purge_expired` uses the same helper in its own transaction.
  Unexpired revoked tokens (`revoked_at IS NOT NULL AND expires_at > now`)
  remain for refresh reuse detection, while naturally expired unrevoked
  tokens are cleaned up to bound table growth. Errors propagate and roll
  back all work, preserving A2a atomicity.
- **Consequences**: purge and issuance/rotation commit or roll back together;
  consumed/expired codes and expired tokens are removed without deleting live
  rows or unexpired revoked rows.

## D24: Storage owns the canonical PKCE implementation (RE2 N1)

- **Context**: RFC 7636 verifier syntax, S256 challenge generation and PKCE
  verification were duplicated in storage and server-core. The canonical
  owner must be storage, and storage must never depend on server-core.
- **Decision**: storage publicly owns and re-exports `valid_code_verifier`,
  `s256_challenge` and `verify_pkce_s256`, including constant-time comparison.
  The unused `server-core::oauth::pkce` shim is removed so callers depend on
  `scomp_storage` directly (with no reversed argument order). There is no
  dependency reversal; A2a transaction behavior and plain-method refusal are
  unchanged, and server-core's direct `base64`/`sha2` edges are removed.
- **Consequences**: one canonical RFC 7636 implementation serves the workspace
  with zero duplicate shims or extra dependencies.
