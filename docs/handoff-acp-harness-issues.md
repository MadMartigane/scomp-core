# Handoff: ACP Harness Issues — First Real Usage of scomp-core

> **Status**: Temporary handoff document. Contains all findings, evidence, and conclusions
> from the first real usage session of scomp-core (2026-12-27). A coding agent should be
> able to pick up any of these topics by reading this file alone.
>
> **Date**: 2026-12-27
> **Author**: Session with Mistral Vibe (coordinator) + user
> **Environment**: Production deployment at `/opt/scomp-core/`, dev checkout at `/home/mad/workspace/scomp-core/`

---

## Table of Contents

1. [Executive Summary](#1-executive-summary)
2. [Environment & Setup](#2-environment--setup)
3. [Issue A: agy ACP Silent Sign-in Race Condition (upstream bug)](#3-issue-a-agy-acp-silent-sign-in-race-condition-upstream-bug)
4. [Issue B: agy-config Absolute Symlink (fixed via PR)](#4-issue-b-agy-config-absolute-symlink-fixed-via-pr)
5. [Issue C: scomp-core Missing ACP authenticate Handling (code gap)](#5-issue-c-scomp-core-missing-acp-authenticate-handling-code-gap)
6. [Issue D: vibe-acp Works End-to-End (validated)](#6-issue-d-vibe-acp-works-end-to-end-validated)
7. [Current State](#7-current-state)
8. [Recommended Next Steps](#8-recommended-next-steps)
9. [Appendix: Key File Paths & Commands](#9-appendix-key-file-paths--commands)

---

## 1. Executive Summary

During the first real usage of scomp-core, four issues were identified:

| # | Issue | Severity | Status | Owner |
|---|-------|----------|--------|-------|
| A | agy ACP server silent sign-in race condition | Blocker for agy | **Upstream bug** — needs report to Antigravity | agy/Antigravity |
| B | agy-config repo has absolute symlink for holocron plugin | High | **Fixed** — PR created (agy-config#1) | agy-config repo |
| C | scomp-core never calls ACP `authenticate` method | High | **Open** — needs implementation in scomp-core | scomp-core |
| D | vibe-acp harness works perfectly | — | **Validated** — now the default harness | — |

**Current workaround**: Default harness switched from `agy` to `vibe` in SQLite. scomp-core → vibe-acp → MCP client chain is fully operational.

---

## 2. Environment & Setup

### Deployment layout (`/opt/scomp-core/`)

```
/opt/scomp-core/
├── scomp-core                  # binary (systemd service)
├── scomp.toml                  # config: workdir=workspace, http=:8787, admin=:8788
├── data/
│   └── scomp.db                # SQLite: harnesses, router config, tokens
└── workspace/
    ├── AGENTS.md               # assistant instructions
    ├── .agents/                # skills, sub-agent definitions
    ├── harnesses/
    │   ├── agy/                # agy-config repo checkout
    │   ├── agy-home/           # HOME override for agy (contains .gemini/)
    │   └── vibe/               # vibe-config repo checkout (= VIBE_HOME)
    ├── memory/
    │   ├── holocron/           # holocron repo checkout
    │   └── data/               # markdown memory store
    └── projects/               # user project checkouts
```

### Harness configuration (SQLite `acp_harnesses` table)

| name | command | args | env | enabled |
|------|---------|------|-----|---------|
| agy | `agy` | `["acp"]` | `{"HOME":"/opt/scomp-core/workspace/harnesses/agy-home"}` | was default |
| vibe | `vibe-acp` | `[]` | `{"VIBE_HOME":"/opt/scomp-core/workspace/harnesses/vibe"}` | **current default** |
| omp | `omp` | `["acp"]` | `{}` | disabled |

### How scomp-core spawns harnesses

- Config read from SQLite at startup (`crates/server-core/src/lib.rs` → `setup()`)
- Harness process spawned **lazily** on first tool call (`crates/acp-bridge/src/acp.rs` → `AcpHarness::start()`)
- Spawn uses `agent-client-protocol` crate: `AcpAgentConfig::new(command).args(args).envs(env)`
- Framing: **newline-delimited JSON-RPC** over stdio (both scomp-core and harnesses)
- Workdir is passed via ACP `session/new` `cwd` param, **not** as process `current_dir`
- scomp-core flow: `initialize` → `session/new` → `session/prompt` (no `authenticate` call)

---

## 3. Issue A: agy ACP Silent Sign-in Race Condition (upstream bug)

### Symptoms

- `agy login --status` (interactive): "Signed in as martigane.mad@gmail.com (Google OAuth)" ✅
- `agy acp` (ACP server): `session/new` returns `{"code":-32000,"message":"Authentication required"}` ❌
- OAuth token file exists and is valid: `/opt/scomp-core/workspace/harnesses/agy-home/.gemini/antigravity-cli/antigravity-oauth-token-unified`

### Root cause (from agy ACP server logs)

File: `/opt/scomp-core/workspace/harnesses/agy-home/.gemini/antigravity-cli/log/acp-server-*.log`

```
09:32:17.959541  goroutine 41   keyringAuth: context cancelled, skipping keyring auth
09:32:17.959572  goroutine 41   boot.go:103] Silent sign-in failed; session requests fail with auth_required until the client signs in.
09:32:17.960021  goroutine 187  keyringAuth: loaded unified token (scopeSet=consumer), expiry=2026-12-27 09:41:40 expired=false
```

**Race condition**: The main boot goroutine (41) cancels its context before the token finishes loading in parallel goroutines (187, 188). The token loads ~0.5ms too late. The failure is **sticky**: once silent sign-in fails at boot, all subsequent `session/new` requests fail even though the token is now loaded.

### Workarounds tested (all failed)

| Approach | Result |
|----------|--------|
| Unset SSH env vars (`SSH_CLIENT`, `SSH_CONNECTION`, `SSH_TTY`, `TERM`) | Same error — falls back to freedesktop keyring which is absent |
| `agy acp --login` | "unified Google session is active" — recognizes session but doesn't fix boot |
| `agy acp --use_stubby_auth` | Same "Authentication required" error |
| ACP `authenticate` with `methodId: "oauth-personal"` | "Sign-in was cancelled" — OAuth flow needs browser interaction |
| ACP `auth/status` | "Method not found" — not supported by agy 1.6.4 |

### agy version

- `agy --version` → `1.6.4` (latest, per `updater/update_status.json`: "Already on the latest version")

### Conclusion

This is a **bug in agy/Antigravity CLI**, not in scomp-core. The ACP server's silent sign-in has a race condition at boot. Should be reported upstream. In the meantime, agy cannot be used as an ACP harness.

---

## 4. Issue B: agy-config Absolute Symlink (fixed via PR)

### Problem

The `agy-config` repo (`git@github.com:MadMartigane/agy-config.git`) had a Git-tracked symlink:

```
config/plugins/holocron → /home/mad/workspace/holocron/agy-plugin  (absolute path!)
```

Introduced in commit `bcf5cb5` ("feat(holocron): switch to native agy-plugin and remove legacy config", 2026-12-23). The absolute path only works on the dev machine. On the `/opt/scomp-core/` deployment, the symlink was dangling.

### Why a relative symlink can't fix it

The dev layout and just-init layout require **different** relative paths:

| Layout | agy-config path | holocron path | Relative from `config/plugins/` |
|--------|----------------|---------------|--------------------------------|
| Dev | `/home/mad/workspace/agy-config/` | `/home/mad/workspace/holocron/` | `../../../holocron/agy-plugin` |
| Just-init | `/opt/scomp-core/workspace/harnesses/agy/` | `/opt/scomp-core/workspace/memory/holocron/` | `../../../../memory/holocron/agy-plugin` |

No single committed relative path works for both (verified with `readlink -f`).

### Fix (Option C — dynamic install.sh)

PR created: **https://github.com/MadMartigane/agy-config/pull/1**

Branch: `feat/holocron-dynamic-symlink` (from `main`)
Commits:
- `f3f20e3` — feat(holocron): create plugin symlink dynamically in install.sh
- `4b68436` — refactor(holocron): extract candidate paths as local variables (review fix)

Changes:
1. `git rm --cached config/plugins/holocron` (untrack the absolute symlink)
2. Add `config/plugins/holocron` to `.gitignore`
3. New `install_holocron_plugin()` function in `install.sh` with auto-detection:
   - Priority 1: `$HOLOCRON_PATH` env var (accepts checkout root or `agy-plugin/` dir)
   - Priority 2: `$(dirname $REPO_DIR)/holocron/agy-plugin` (dev sibling layout)
   - Priority 3: `$(dirname $(dirname $REPO_DIR))/memory/holocron/agy-plugin` (just-init layout)
   - Fallback: warn (don't fail), create dangling symlink that self-resolves after clone
4. README.md updated (French) documenting the new behavior

Key constraint: `just init` runs `install.sh` **before** cloning holocron (`crates/xtask/src/init/mod.rs:324` vs `:327`), and aborts on script failure. So the function must **warn-not-fail** and always return 0.

### Post-merge action needed

The `/opt/scomp-core/workspace/harnesses/agy/` checkout has an **uncommitted local modification** (manually fixed absolute symlink). After merging the PR, `git pull` will conflict. Resolution: discard local change, pull, re-run `install.sh`.

---

## 5. Issue C: scomp-core Missing ACP authenticate Handling (code gap)

### Problem

The ACP protocol (agent-client-protocol crate v5.9.0, schema v1.25.0) defines an `authenticate` method:

```rust
// agent-client-protocol-schema-1.25.0/src/v1/agent.rs:289
pub struct AuthenticateRequest {
    pub method_id: AuthMethodId,  // Must be one of the methods advertised in initialize response
    pub meta: Option<Meta>,
}
```

The `initialize` response includes `authMethods` — a list of available authentication methods. The client is expected to call `authenticate` with one of these method IDs before creating sessions.

**scomp-core never calls `authenticate`**. In `crates/acp-bridge/src/acp.rs`, the flow is:

```
initialize → session/new → session/prompt
         (no authenticate call anywhere)
```

Verified: `grep -n "auth\|Auth" crates/acp-bridge/src/acp.rs` returns **zero results**.

### Why this matters

- **vibe-acp**: Works without explicit `authenticate` — it auto-authenticates from OIDC tokens at startup. The `authMethods` it advertises (`browser-auth`) is only needed if tokens are absent.
- **agy**: Requires explicit `authenticate` because its silent sign-in fails (Issue A). But even if scomp-core called `authenticate`, the OAuth flow needs browser interaction, which is impossible from a headless MCP server.

### What a proper fix looks like

1. After `initialize`, check if `authMethods` is present and non-empty in the response
2. If so, call `auth/status` (if supported) to check current auth state
3. If not authenticated, call `authenticate` with the first available `methodId`
4. Handle the response: some methods may require interaction (OAuth browser flow), others may be silent (API key, existing token)
5. If `session/new` returns an auth error, retry after `authenticate`

### Relevant files

- `crates/acp-bridge/src/acp.rs` — `AcpHarness::start()` (initialize handshake), `open_session()` (session/new)
- `crates/acp-bridge/src/lib.rs` — `HarnessError` enum (may need an `AuthRequired` variant)
- ACP schema: `agent-client-protocol-schema-1.25.0/src/v1/agent.rs` (AuthenticateRequest, AuthMethodId)

---

## 6. Issue D: vibe-acp Works End-to-End (validated)

### Validation method

Direct ACP protocol test using Python `subprocess.PIPE` (bash tool cannot preserve pipes for bidirectional interactive communication — this was a testing methodology issue, not a vibe-acp bug):

```python
import subprocess, json, os
env = os.environ.copy()
env["VIBE_HOME"] = "/opt/scomp-core/workspace/harnesses/vibe"
proc = subprocess.Popen(["vibe-acp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env)
# Send newline-delimited JSON-RPC, read responses from stdout
```

### Test results

| Step | Result |
|------|--------|
| `initialize` | ✅ Returns capabilities + `authMethods: [{id: "browser-auth", name: "Sign in through Mistral AI Studio"}]` |
| `session/new` | ✅ Returns `sessionId` |
| `session/prompt` | ✅ `stopReason: "end_turn"`, 12602 tokens, model responded "Hello from vibe" |
| Holocron plugin | ✅ `[holocron:prompt-capture] Added context for the model: "# holocron..."` injected at first prompt |
| Sub-agent delegation | ✅ Child session created (`child-03cabc...`) |

### vibe-acp details

- Version: `vibe-acp 3.2.9` (Python, installed via `uv` at `/home/mad/.local/share/uv/tools/mistral-vibe/`)
- Entry point: `vibe.acp.entrypoint:main` → `run_acp_server()` → `run_agent()` from the `acp` Python package
- Framing: newline-delimited JSON-RPC (`sys.stdin.buffer.readline()` in `acp/stdio.py`)
- Auth: automatic from OIDC tokens at `VIBE_HOME/oidc_tokens.json` (no explicit `authenticate` needed)
- **Stdio requirement**: `_unusable_stdio()` check requires stdin AND stdout to be FIFO/socket/char device — exits with error if either is a regular file

### Production validation (after switching default to vibe)

Session `3d549915-d23f-5133-0cd1-88419354013f` in `/opt/scomp-core/workspace/harnesses/vibe/logs/session/unified/`:
- Started: 2026-12-27T09:09:23 (13s after scomp-core restart)
- Title: "Clarify workflow setup" (auto-generated)
- 135 journal events (action_intent, action_result, core_input, projection_delta)
- Child session delegated: `child-03cabc259d68a43249606070`
- Process: vibe-acp PID 2027805, child of scomp-core PID 2022573

---

## 7. Current State

### What works

- **scomp-core → vibe-acp → MCP client**: fully operational
- **Default harness**: `vibe` (changed from `agy` in SQLite on 2026-12-27)
- **Holocron plugin**: loads in vibe, injects memory context at first prompt
- **agy interactive CLI**: authenticated and working (only ACP mode is broken)

### What's broken / open

- **agy as ACP harness**: blocked by upstream race condition (Issue A)
- **scomp-core ACP auth handling**: no `authenticate` call (Issue C)
- **agy-config PR**: pending merge + deployment update (Issue B)

### SQLite current config

```sql
-- router_config
default_harness = 'vibe'

-- acp_harnesses
agy:  command=agy,      args=["acp"], env={"HOME":"/opt/scomp-core/workspace/harnesses/agy-home"},  enabled=1
vibe: command=vibe-acp, args=[],      env={"VIBE_HOME":"/opt/scomp-core/workspace/harnesses/vibe"}, enabled=1
omp:  command=omp,      args=["acp"], env={},                                                      enabled=0
```

---

## 8. Recommended Next Steps

### Priority 1: Implement ACP authenticate handling in scomp-core (Issue C)

Modify `crates/acp-bridge/src/acp.rs`:
1. Capture `authMethods` from the `initialize` response
2. After initialize, if `authMethods` is non-empty, attempt `authenticate` with the first method
3. Add `HarnessError::AuthRequired` variant for when session creation fails due to auth
4. Consider a retry loop: `session/new` → if auth error → `authenticate` → retry `session/new`
5. Handle the case where `authenticate` requires interaction (return a clear error)

### Priority 2: Report agy ACP bug upstream (Issue A)

File a bug report with Antigravity/agy maintainers:
- Version: 1.6.4 (latest)
- Reproduce: `agy login` (interactive, succeeds) then `agy acp` + `session/new` (fails with "Authentication required")
- Root cause: race condition in silent sign-in at boot (context cancelled before token loads)
- Logs: `~/.gemini/antigravity-cli/log/acp-server-*.log`

### Priority 3: Merge agy-config PR and update deployment (Issue B)

1. Merge https://github.com/MadMartigane/agy-config/pull/1
2. On `/opt/scomp-core/`: resolve the local uncommitted symlink change, `git pull`, re-run `install.sh`
3. Verify holocron plugin loads in agy interactive mode

### Priority 4: Re-evaluate agy as default harness

Once Issue A is fixed upstream and Issue C is implemented, switch default back to `agy` if preferred.

---

## 9. Appendix: Key File Paths & Commands

### scomp-core source files

| Path | Relevance |
|------|-----------|
| `crates/acp-bridge/src/acp.rs` | ACP client: initialize, session/new, session/prompt. **No auth handling.** |
| `crates/acp-bridge/src/lib.rs` | `HarnessError` enum, `Harness` trait |
| `crates/acp-bridge/src/workdir.rs` | Workdir resolution, `SUPPORTED_HARNESS_COMMANDS` |
| `crates/server-core/src/lib.rs` | `setup()` reads harness config from SQLite, builds `AcpHarnessConfig` |
| `crates/server-core/src/mcp/auth.rs` | Bearer token middleware for MCP endpoints |
| `crates/storage/migrations/0004_seed_default_router.sql` | Seeds agy/omp harnesses |
| `crates/storage/migrations/0008_seed_vibe_harness.sql` | Seeds vibe harness |
| `crates/xtask/src/init/harnesses.rs` | `just init` harness checkout + env seeding |
| `crates/xtask/src/init/holocron.rs` | `just init` holocron clone |
| `crates/xtask/src/init/mod.rs` | Init orchestrator (line 324: harnesses, line 327: holocron) |

### Deployment paths

| Path | Description |
|------|-------------|
| `/opt/scomp-core/scomp.db` → `data/scomp.db` | SQLite database |
| `/opt/scomp-core/scomp.toml` | Server config |
| `/opt/scomp-core/workspace/harnesses/agy-home/.gemini/antigravity-cli/log/acp-server-*.log` | agy ACP server logs |
| `/opt/scomp-core/workspace/harnesses/agy-home/.gemini/antigravity-cli/antigravity-oauth-token-unified` | agy OAuth token |
| `/opt/scomp-core/workspace/harnesses/vibe/logs/vibe.log` | vibe log |
| `/opt/scomp-core/workspace/harnesses/vibe/logs/session/unified/*/meta.json` | vibe session metadata |
| `/opt/scomp-core/workspace/harnesses/vibe/oidc_tokens.json` | vibe OIDC tokens |

### Useful commands

```bash
# Check scomp-core status
systemctl status scomp-core
journalctl -u scomp-core -f

# Check default harness
python3 -c "import sqlite3; db=sqlite3.connect('/opt/scomp-core/data/scomp.db'); print(db.execute('SELECT default_harness FROM router_config WHERE id=1').fetchone()[0])"

# Switch default harness
python3 -c "import sqlite3; db=sqlite3.connect('/opt/scomp-core/data/scomp.db'); db.execute(\"UPDATE router_config SET default_harness='vibe' WHERE id=1\"); db.commit()"
systemctl restart scomp-core

# Test agy ACP directly (Python — bash tool cannot preserve pipes)
python3 -c "
import subprocess, json, os
env = os.environ.copy()
env['HOME'] = '/opt/scomp-core/workspace/harnesses/agy-home'
p = subprocess.Popen(['agy', 'acp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env)
p.stdin.write(json.dumps({'jsonrpc':'2.0','id':1,'method':'initialize','params':{'protocolVersion':1,'clientInfo':{'name':'test','version':'1.0'},'clientCapabilities':{}}}).encode() + b'\n')
p.stdin.flush()
print(p.stdout.readline().decode())
p.kill()
"

# Test vibe-acp directly (same pattern, VIBE_HOME instead of HOME)

# Check agy auth status
HOME=/opt/scomp-core/workspace/harnesses/agy-home agy login --status

# Check agy ACP logs
grep -E "Silent sign-in|auth_required|loaded unified token" /opt/scomp-core/workspace/harnesses/agy-home/.gemini/antigravity-cli/log/acp-server-*.log
```

### Related PRs

- **agy-config#1**: https://github.com/MadMartigane/agy-config/pull/1 — Dynamic holocron symlink in install.sh

### ACP protocol references

- `agent-client-protocol` Rust crate v5.9.0 (used by scomp-core)
- `agent-client-protocol-schema` v1.25.0 (schema types)
- `acp` Python package (used by vibe-acp)
- AuthenticateRequest: `agent-client-protocol-schema-1.25.0/src/v1/agent.rs:289`
- Auth methods advertised in `initialize` response → `authMethods` field
