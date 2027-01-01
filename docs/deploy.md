# Production Deployment

`scomp-core` deploys to a single production target. There is no pre-production environment. `cargo xtask dist` (`just dist`) builds a standalone release binary with the Admin UI WASM embedded, and `nginx` terminates TLS in front of its two loopback listeners.

## Architecture overview

| Property | Value |
| :--- | :--- |
| Target | Production (`just prod`) |
| Branch | `main` |
| Public URLs | `https://scomp.baudchon.net`, `https://scomp.baudchon.me` |
| Deploy directory | `/opt/scomp-core/` |
| Binary | `/opt/scomp-core/scomp-core` (atomically replaced on deploy) |
| Persistent state | `/opt/scomp-core/scomp.toml`, `/opt/scomp-core/data/scomp.db` (never overwritten by deploy) |
| Synced harness workdir | `/opt/scomp-core/workspace/` (synced with `--delete`; runtime dirs `harnesses/`, `memory/`, `projects/` excluded) |
| MCP HTTP listener | `127.0.0.1:8787` (`= /mcp`, `/mcp/`, `/conversations/`) |
| Admin UI & API listener | `127.0.0.1:8788` (`/`) |
| Systemd unit | `scomp-core.service` (`User=mad`, `Group=mad`, `KillSignal=SIGINT`) |

## Prerequisites

- **Rust toolchain**: The version pinned in `rust-toolchain.toml` (`1.100.1`), including the `clippy` and `rustfmt` components and the `wasm32-unknown-unknown` target. Check with `rustup component list --installed` and `rustup target list --installed`.
- **Build & deploy tools**: `just` and `git`. `rsync` is optional (`scripts/deploy.sh` falls back to a staged copy when `rsync` is absent). On hosts where `cargo` or `just` live outside `~/.cargo/bin` (for example under a repo-local toolchain directory), ensure `PATH` includes them before running `just prod`.
- **Web server & TLS**: `nginx` and `certbot` (`python3-certbot-nginx`).
- **ACP harness**: At least one supported harness authenticated as user `mad` (for example `agy acp --login` or `omp`, which typically lives at `/home/mad/.bun/bin/omp` when installed via Bun). `scomp-core.service` sets `PATH=/home/mad/.local/bin:/home/mad/.bun/bin:/usr/local/bin:/usr/bin:/bin` so non-interactive service startups find them.
- **DNS**: `A`/`AAAA` records for both `scomp.baudchon.net` and `scomp.baudchon.me` pointing to this server before running Certbot.

## First-time host setup

Run these steps once on the production host, in order.

1. **Create the deployment directories** owned by `mad`:

   ```sh
   sudo mkdir -p /opt/scomp-core/data /opt/scomp-core/workspace
   sudo chown -R mad:mad /opt/scomp-core
   ```

   > **Workspace initialization**: next to the versioned seed content (`AGENTS.md`, `.agents/`,
   > `.gitignore`) synced by `deploy.sh`, the target `workspace/` holds runtime directories
   > `projects/`, `harnesses/`, and `memory/`. They are created on the target by
   > `just init`, are not tracked in Git, and are excluded from deploy syncs, so
   > deploys never delete or overwrite them. From a repo clone on the host, run:
   >
   > ```sh
   > just init --workspace-dir /opt/scomp-core/workspace --database /opt/scomp-core/data/scomp.db --config /opt/scomp-core/scomp.toml
   > ```

2. **Install the production config file**:

   ```sh
   cp deploy/scomp.toml.example /opt/scomp-core/scomp.toml
   chmod 0640 /opt/scomp-core/scomp.toml
   ```

   > The old bootstrap shell script has been removed (it was out of sync with the current
   > CLI). Workspace initialization is now done with `just init` — see the note in
   > step 1. The config file itself is managed with `just config-init` (or standalone `scomp-core init`) or the copy above.

   Once the binary is installed (either after your first deploy with `--no-restart` or from a local build), generate an Argon2 password hash and paste it into `admin.password_hash` in `/opt/scomp-core/scomp.toml`:

   ```sh
   /opt/scomp-core/scomp-core hash-password
   ```

   Fresh SQLite databases created by `scomp-core serve` automatically seed `agy` and `omp` with `agy` as the default harness, so you only need `admin.password_hash` set in `scomp.toml` and the harness authenticated as `mad`.

3. **Install and enable the systemd unit**:

   ```sh
   sudo install -m 0644 deploy/scomp-core.service /etc/systemd/system/scomp-core.service
   sudo systemctl daemon-reload
   sudo systemctl enable scomp-core
   ```

4. **Install the nginx virtual host**:

   The template in `deploy/scomp.baudchon.net.conf` intentionally starts as HTTP-only (port `80`) with no hardcoded certificate paths so `nginx -t` passes before Certbot runs. `/etc/nginx/mime.types` on this host already defines `application/wasm wasm;`.

   ```sh
   sudo install -m 0644 deploy/scomp.baudchon.net.conf /etc/nginx/sites-available/scomp.baudchon.net.conf
   sudo ln -s /etc/nginx/sites-available/scomp.baudchon.net.conf /etc/nginx/sites-enabled/scomp.baudchon.net.conf
   sudo nginx -t && sudo systemctl reload nginx
   ```

5. **Verify DNS and issue TLS certificates**:

   ```sh
   getent hosts scomp.baudchon.net scomp.baudchon.me
   ```

   Once both hostnames resolve to this server, run Certbot to configure `443 ssl`, certificates, and HTTP-to-HTTPS redirects:

   ```sh
   sudo certbot --nginx -d scomp.baudchon.net -d scomp.baudchon.me
   sudo certbot renew --dry-run
   ```

6. **Deploy the binary and start the service**:

   On `main`, run `just prod` (see [Deploying](#deploying)). If `admin.password_hash` was not set yet, generate it now, add it to `/opt/scomp-core/scomp.toml`, then start or restart the service:

   ```sh
   sudo systemctl start scomp-core
   ```

## Deploying

Run deploys from the repository root on the `main` branch:

```sh
just prod
```

`just prod` invokes `./scripts/deploy.sh`, which performs the following steps:

1. Verifies the current branch is `main`, the working tree is clean, `git`/`cargo`/`just` are in `PATH`, and local `main` is not behind `origin/main` (after `git fetch --tags origin`).
2. Runs `just check` (formatting, Clippy with `-D warnings`, `cargo xtask check-ui`, and workspace tests).
3. Bumps the workspace version with `cargo xtask bump <patch|minor|major>` (default `patch`), commits `Cargo.toml` and `Cargo.lock` as `chore: release vX.Y.Z`, creates the annotated tag `vX.Y.Z`, and pushes `main` and `refs/tags/vX.Y.Z` atomically to `origin`.
4. Builds `target/dist/scomp-core` with `just dist` and smoke-checks `target/dist/scomp-core --version`.
5. Ensures `/opt/scomp-core`, `/opt/scomp-core/data`, and `/opt/scomp-core/workspace` exist and are writable.
6. Atomically installs the binary via a sibling temp file, `chmod 0755`, and `mv -f` (avoiding `ETXTBSY` while the service runs), and syncs `workspace/` with `rsync -a --delete --exclude='/harnesses' --exclude='/memory' --exclude='/projects'` (or a staged copy fallback with identical exclusions). The runtime directories `harnesses/`, `memory/`, and `projects/` are created on the target by `just init` and are preserved by the sync. `scomp.toml` and `data/` are never modified or deleted.
7. Runs `sudo systemctl restart scomp-core` (unless `--no-restart` is passed).
8. Prints the deployed version, commit SHA, destination directory, public URLs, a reminder if `scomp.toml` is missing, a `CHANGELOG.md` reminder, and the `main -> develop` pull request URL.

### Options

```sh
scripts/deploy.sh [--dry-run] [--bump patch|minor|major | --no-bump] [--no-restart]
```

- `--dry-run`: runs pre-flight checks and prints the commands without bumping files, committing, pushing, building, syncing, or restarting.
- `--bump patch|minor|major`: chooses the SemVer segment to increment (default `patch`). Cannot be combined with `--no-bump`.
- `--no-bump`: redeploys the current workspace version without creating a new release commit or tag. Note that `--no-bump` still pushes local `main` (and local tag `vX.Y.Z` if present) to `origin`.
- `--no-restart`: skips `sudo systemctl restart scomp-core`.
- `SCOMP_DEPLOY_DEST=/path`: overrides the default destination `/opt/scomp-core`. Useful for testing into a scratch directory (combine with `--dry-run`, or remember `--no-bump` still pushes pending local `main`/tags to `origin`).

After a production deploy:

- Update `CHANGELOG.md` if desired.
- Open and merge the `main -> develop` pull request printed by the script so `develop` stays in sync with the release commit and `Cargo.toml`/`Cargo.lock`.

## Failure recovery

- **Commit failure**: `scripts/deploy.sh` registers an `EXIT` trap that restores `Cargo.toml` and `Cargo.lock` with `git checkout HEAD -- Cargo.toml Cargo.lock` until the release commit succeeds. Fix the cause and rerun `just prod`.
- **Push failure**: the release commit and tag remain local and nothing is built or synced. Fix remote access, then rerun `scripts/deploy.sh --no-bump`.
- **Build, sync, or restart failure after push**: the new version and tag are already on `origin`. Fix the cause and rerun `scripts/deploy.sh --no-bump`; do not bump a second time.
- **Local `main` behind `origin/main`**: the script aborts before making any changes. Run `git pull --ff-only`, then rerun the deploy.

## Verification & operations

### Service and TLS checks

```sh
systemctl status scomp-core
journalctl -u scomp-core -f
sudo nginx -t
sudo certbot certificates
```

### Endpoint checks

```sh
curl -i https://scomp.baudchon.net/
curl -i https://scomp.baudchon.me/
curl -i -X POST https://scomp.baudchon.net/mcp
curl -i -X POST https://scomp.baudchon.me/mcp
curl -i https://scomp.baudchon.net/conversations/test/history
```

Expected responses:

- `GET /` on both domains: `200 OK` (Admin UI HTML).
- `POST /mcp` and `GET /conversations/test/history` without a Bearer token: `401 Unauthorized` (not `403` Host rejected or `502 Bad Gateway`).

After verifying endpoints, log in to the Admin UI, create an API token, and test an authenticated MCP request and conversation history call.

### SQLite WAL backup

`data/scomp.db` runs in WAL mode, so copying only the main `.db` file while `scomp-core` is running can miss uncommitted pages in `scomp.db-wal`. Use SQLite's online backup command for a consistent snapshot:

```sh
sqlite3 /opt/scomp-core/data/scomp.db ".backup '/tmp/scomp-backup.db'"
```

## Security notes

- **`http.allowed_hosts` and `http.allowed_origins`**: `http.allowed_hosts` has no `SCOMP_*` environment override, so `deploy/scomp.toml.example` explicitly lists `["scomp.baudchon.net", "scomp.baudchon.me", "localhost", "127.0.0.1", "::1"]`. Host matching is case-insensitive and ignores ports when the entry omits one. Leave `http.allowed_origins = []` unless browser-based cross-origin MCP clients need access.
- **`assistant.permission_default = "reject"`**: Deny harness `session/request_permission` requests by default. Change to `"allow"` only with full awareness of the harness permissions you grant.
- **`scomp_admin` cookie**: `crates/admin-api/src/auth.rs` sets `HttpOnly; SameSite=Strict; Path=/` without the `Secure` attribute because the Admin server also serves loopback HTTP directly. In production, Certbot enforces HTTPS redirects so credentials are not sent over plaintext HTTP; nginx terminates TLS and proxies over `127.0.0.1`.
- **Graceful shutdown (`KillSignal=SIGINT`)**: `scomp-core` listens for `tokio::signal::ctrl_c()` (`SIGINT`) rather than `SIGTERM`. `deploy/scomp-core.service` sets `KillSignal=SIGINT` and `TimeoutStopSec=15` so restarts shut down cleanly and flush SQLite WAL state.

## Production OAuth setup

Scomp Core embeds an OAuth 2.1 authorization server on the MCP listener
(`127.0.0.1:8787`) for Gemini web/mobile clients. Enable it in
`/opt/scomp-core/scomp.toml`:

```toml
[oauth]
enabled = true
issuer = "https://scomp.baudchon.net"
```

- **nginx**: `deploy/scomp.baudchon.net.conf` proxies `/.well-known/` and
  `/oauth/` to `http://127.0.0.1:8787` with standard forwarding headers,
  default proxy buffering, and short `30s` read/send timeouts (no SSE
  `Upgrade`/`Connection` headers). After changing the nginx template, reload
  nginx and re-run certbot as usual (the existing TLS docs apply unchanged).
- **Issuer**: `oauth.issuer` must be the public HTTPS URL (TLS terminated at
  nginx). On a loopback dev bind the issuer is derived automatically; a
  non-loopback bind without an explicit issuer is a startup error.
- **Resource changes**: changing `oauth.resource` makes existing token
  families non-refreshable under the new configuration and requires a new
  authorization; refresh is rejected without mutation (HTTP 400
  `error="invalid_target"`). Because the rejection performs no mutation,
  restoring the previous `oauth.resource` value makes the existing refresh
  tokens usable again; a new authorization is needed only while the
  mismatched configuration persists.
- **Redirect URIs**: matching is exact. The RFC 8252 loopback port wildcard
  is deferred. The Gemini redirect URI is reported unofficially as
  `https://oauth-redirect.googleusercontent.com/r/...`; prefer dynamic client
  registration (`POST /oauth/register`) so the client registers its own
  redirect URIs, or preregister Google's exact URI via `[[oauth.clients]]`.
  The consent screen shows the escaped client name and the exact bound
  redirect URI before Approve/Deny; DCR remains open by default for Gemini
  compatibility, and arbitrary DCR clients still cannot obtain tokens
  without operator consent.
- **Discovery checks** (on the host, or from any client):
  `just oauth-discovery https://scomp.baudchon.net`, or without `just`:
  `curl -fsS https://scomp.baudchon.net/.well-known/oauth-protected-resource`
  and `curl -fsS https://scomp.baudchon.net/.well-known/oauth-authorization-server`.
  Also verify `curl -i -X POST https://scomp.baudchon.net/mcp` returns 401
  with `WWW-Authenticate: Bearer resource_metadata="https://scomp.baudchon.net/.well-known/oauth-protected-resource"`.
- **Security notes**: the `scomp_admin` session cookie is `HttpOnly;
  SameSite=Strict; Path=/` (see the Security notes above). Because of
  `SameSite=Strict`, the cookie is NOT sent on the initial cross-site
  redirect from gemini.google.com — the authorize endpoint serves its own
  same-host login form instead. Dynamic client registration is open; this is
  acceptable under the single-operator trust model (a DCR client still cannot
  obtain tokens without the operator's consent).
- **Manual interop test (honest status)**: real Gemini web/mobile
  interoperability is NOT validated from the development environment. To test
  manually: deploy behind public HTTPS with a trusted certificate (certbot,
  per the TLS docs above), set `oauth.issuer` to the public URL, then in the
  Gemini WEB app (personal Google account, History enabled): Settings →
  Connected Apps → Custom apps → add `https://<host>/mcp`, complete the OAuth
  consent in a browser (admin password + Approve), and call tools via `@`.
  A browser is required for the OAuth redirect.
