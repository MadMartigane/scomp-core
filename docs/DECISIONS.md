# Architectural Decisions

This document captures the key architectural decisions behind the isolated
scomp-core workspace, Vibe harness support, and the `cargo xtask init`
orchestrator. Decisions D1-D12 come from the original brief; decisions P1-P8
are plan-level decisions made during implementation. Format: one section per
decision with Context / Decision / Consequences lines, in English.

## D1: Workspace at install location (not repo source)

- **Context**: The session workdir (`assistant.workdir`) must live at the
  install location (prod: `/opt/scomp-core/workspace/`), not inside the repo
  source tree, so that deployed runtime state is separated from development
  checkouts.
- **Decision**: The tracked `workspace/` directory in the repo holds only seed
  content (`AGENTS.md`, `.agents/`, `.gitignore`); `deploy.sh` syncs it to
  `$DEST/workspace/`, and `cargo xtask init` creates the runtime directories
  (`projects/`, `harnesses/`, `memory/`) at `--workspace-dir` (default
  `<repo>/workspace`, prod `/opt/scomp-core/workspace/`).
- **Consequences**: Deployed instances have a self-contained workspace at a
  stable absolute path; runtime state is not mixed with source.

## D2: Env isolation via HOME (AGY) and VIBE_HOME (Vibe) — empirically validated

- **Context**: AGY and Vibe must run isolated from each other and from the
  user's real home directory. Empirical validation showed that a `HOME`
  override isolates AGY's config location and `VIBE_HOME` isolates Vibe's.
- **Decision**: Per-harness environment isolation is achieved through the
  existing `AcpHarnessConfig.env` map, which is passed to the ACP child process
  via `.envs()` — with `HOME` for AGY and `VIBE_HOME` for Vibe. No acp-bridge
  logic changes are needed beyond the T1 allowlist constant.
- **Consequences**: Zero acp-bridge changes for env isolation; both harnesses
  get isolated homes; the mechanism is empirically validated.

## D3: Cold = Git, hot = SQLite

- **Context**: Harness configuration needs both versioned checkouts (cold
  state) and runtime-editable state (hot state).
- **Decision**: Config checkouts (agy-config, vibe-config, holocron) are plain
  `git clone` / `git pull --ff-only`; runtime harness config (including env)
  lives in SQLite and remains editable via the Admin UI.
- **Consequences**: Versioned config is traceable in Git; runtime tweaks are
  possible without Git; the two stores serve different purposes.

## D4: No model/effort forcing via ACP

- **Context**: The brief considered forcing model or effort settings on
  harnesses via ACP `session/set_config_option`.
- **Decision**: Do not force model or effort. `cargo xtask init` must not set
  `model` on any harness row; no `session/set_config_option` changes are made
  anywhere in this plan. The harness's own GitHub config remains the single
  source of truth.
- **Consequences**: Users keep control of model selection via the harness or
  the Admin UI; no ACP config-option plumbing is added.

## D5: Rust init with zero new external crates

- **Context**: The initializer needed to be implemented in Rust (not Python or
  bash) without adding new external dependencies.
- **Decision**: `cargo xtask init` is implemented in Rust using only `std` plus
  edges to already-vendored workspace crates (`scomp-storage`, `toml`). Prompts,
  PATH detection, and git invocation use `std` only. `cargo deny` confirms no
  new external crates.
- **Consequences**: No supply-chain surface added; the initializer ships with
  the existing workspace.

## D6: Manual harness installation

- **Context**: Harness binaries (`agy`, `vibe-acp`, `omp`) must be present for
  ACP sessions to work.
- **Decision**: `cargo xtask init` detects harnesses on `PATH` and greys out
  (skips, non-selectable) missing ones; it never installs binaries.
  Detect-don't-install.
- **Consequences**: Users install harnesses manually; init degrades gracefully
  when a harness is missing.

## D7: AGY/Vibe iso treatment

- **Context**: AGY and Vibe need isolated, equivalent treatment.
- **Decision**: Both harnesses go through the same init code path, parameterized
  per harness (command name, env key, checkout layout): `agy` gets `HOME` ->
  `harnesses/agy-home`, `vibe` gets `VIBE_HOME` -> `harnesses/vibe`.
- **Consequences**: Consistent isolation semantics; no per-harness special
  cases in the init logic.

## D8: assistant/ → workspace/ migration

- **Context**: The tracked `assistant/` directory needed to be renamed to
  `workspace/` to match the new naming.
- **Decision**: Two halves — in-repo `git mv` (preserves history), and a
  one-time interactive runtime migration in `cargo xtask init` (detect sibling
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
  `cargo xtask init` clones Holocron into `memory/holocron`, runs
  `bun install --frozen-lockfile`, and creates `memory/data` for the markdown
  memory store. Per-harness plugin registration stays versioned in the harness
  config repos (vibe-config tracks `plugins/holocron`; agy-config links
  `config/plugins/` via its `install.sh`).
- **Consequences**: Holocron memory tooling is available to all supported
  harnesses; init does not modify harness plugin config (scope boundary).

## D11: OMP set aside

- **Context**: `omp` is a supported harness but receives no specific work in
  this plan.
- **Decision**: OMP is left untouched everywhere in this plan — no init
  checkout, no env seeding, no Holocron-specific wiring.
- **Consequences**: OMP keeps its existing behavior; future work can add it to
  init if needed.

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
  `env_json = '{"VIBE_HOME":"__VIBE_HOME_PENDING_INIT__"}'`; `cargo xtask init`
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
  `rsync -a --delete --exclude='/harnesses/' --exclude='/memory/' --exclude='/projects/'`,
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
  `git rm`; the `justfile` `init` recipe becomes `cargo xtask init`; scomp.toml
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
  ├── .agents/               # tracked; migrated skills/ and agents/
  ├── .gitignore             # tracked; ignores /projects/ /harnesses/ /memory/
  ├── projects/              # runtime, created by init
  ├── harnesses/
  │   ├── agy/               # git checkout of agy-config
  │   ├── agy-home/          # HOME override for agy; .gemini/ lives here
  │   └── vibe/              # git checkout of vibe-config == VIBE_HOME
  └── memory/
      ├── holocron/          # git checkout of holocron + bun install
      └── data/              # user-chosen Holocron markdown memory dir
  ```

- **Consequences**: Clear separation of tracked seed content and runtime
  directories; roles documented in `workspace/AGENTS.md`.

## P6: Init CLI defaults from workspace_root()

- **Context**: `cargo xtask init` needs sensible default paths.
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
- **Decision**: `SCOMP_INIT_AGY_REPO`, `SCOMP_INIT_VIBE_REPO`, and
  `SCOMP_INIT_HOLOCRON_REPO` env vars override the default SSH URLs, enabling
  full local rehearsal against existing checkouts without network.
- **Consequences**: Init can be rehearsed locally; defaults remain the SSH
  URLs for real use.
