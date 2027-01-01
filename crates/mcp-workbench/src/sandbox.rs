//! Managed `fake-acp-agent` sandbox controller and SQLite/Admin state inspector.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use scomp_core::config::{self, ConfigError};
use scomp_core::{RunError, Running, start_serve};
use scomp_storage::{ApiToken, Conversation, GLOBAL_SECTOR, MemoryEntry, Store, StoreError};
use serde::Deserialize;
use tempfile::TempDir;
use tokio::sync::Mutex;

use crate::mcp_client::{HTTP_CLIENT_TIMEOUT, build_http_client, map_http_err};
use crate::model::{
    ConversationHistoryResponse, InspectResponse, SandboxOptions, SandboxStatus,
    TokenActionResponse, WorkbenchConfig, WorkbenchError,
};

/// Default configuration filename searched in the working directory.
pub const DEFAULT_CONFIG_FILE: &str = "scomp.toml";

const DEFAULT_TOKEN_NAME: &str = "workbench-dev";
const HISTORY_LOAD_TIMEOUT: Duration = Duration::from_secs(120);
const SANDBOX_DB_NAME: &str = "scomp.db";
const SANDBOX_CONFIG_NAME: &str = DEFAULT_CONFIG_FILE;
const SANDBOX_WORKDIR_NAME: &str = "assistant";
const SANDBOX_AGENTS_FILE: &str = "AGENTS.md";

/// Trims optional string input and returns `None` when empty or whitespace-only.
#[must_use]
pub fn trim_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn non_empty_path(path: Option<&Path>) -> Option<&Path> {
    path.filter(|p| match p.to_str() {
        Some(text) => !text.trim().is_empty(),
        None => !p.as_os_str().is_empty(),
    })
}

fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// Resolves a binary path using explicit override, environment variable, sibling
/// directories of the current executable, `target/debug`, and `PATH`.
#[must_use]
pub fn resolve_binary(explicit: Option<&Path>, env_var: &str, bin_name: &str) -> Option<PathBuf> {
    if let Some(path) = explicit
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }

    if let Some(raw) = std::env::var_os(env_var)
        && !raw.is_empty()
    {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Some(path);
        }
    }

    let file_name = format!("{bin_name}{}", std::env::consts::EXE_SUFFIX);

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join(&file_name);
        if sibling.is_file() {
            return Some(sibling);
        }
        // Integration test binaries live under `target/<profile>/deps/`.
        if let Some(parent_dir) = exe_dir.parent() {
            let parent_sibling = parent_dir.join(&file_name);
            if parent_sibling.is_file() {
                return Some(parent_sibling);
            }
        }
    }

    let target_debug = Path::new("target").join("debug").join(&file_name);
    if target_debug.is_file() {
        return Some(target_debug);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

fn resolve_binary_with_config(
    explicit: Option<&Path>,
    configured: Option<&Path>,
    env_var: &str,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Some(path) = non_empty_path(explicit)
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }
    resolve_binary(non_empty_path(configured), env_var, bin_name)
}

/// Resolves the `fake-acp-agent` binary path.
#[must_use]
pub fn resolve_fake_agent(config: &WorkbenchConfig) -> Option<PathBuf> {
    require_fake_agent(None, Some(config)).ok()
}

/// Resolves the `fake-acp-agent` binary path or returns a [`WorkbenchError::Sandbox`] error.
///
/// Precedence: `explicit` -> `config.fake_agent_bin` -> `SCOMP_WORKBENCH_FAKE_AGENT` -> sibling
/// directories / `target/debug` / `PATH`.
///
/// # Errors
///
/// Returns [`WorkbenchError::Sandbox`] if no `fake-acp-agent` executable is found.
pub fn require_fake_agent(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
) -> Result<PathBuf, WorkbenchError> {
    resolve_binary_with_config(
        explicit,
        config.and_then(|cfg| cfg.fake_agent_bin.as_deref()),
        "SCOMP_WORKBENCH_FAKE_AGENT",
        "fake-acp-agent",
    )
    .ok_or_else(|| {
        WorkbenchError::Sandbox(
            "fake-acp-agent binary not found; build scomp-e2e or set SCOMP_WORKBENCH_FAKE_AGENT"
                .to_owned(),
        )
    })
}

/// Resolves the `scomp-core` binary path.
#[must_use]
pub fn resolve_scomp_core(config: &WorkbenchConfig) -> Option<PathBuf> {
    require_scomp_core(None, Some(config)).ok()
}

/// Resolves the `scomp-core` binary path or returns a [`WorkbenchError::Config`] error.
///
/// Precedence: `explicit` -> `config.scomp_core_bin` -> `SCOMP_WORKBENCH_SCOMP_CORE` -> sibling
/// directories / `target/debug` / `PATH`.
///
/// # Errors
///
/// Returns [`WorkbenchError::Config`] if no `scomp-core` executable is found.
pub fn require_scomp_core(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
) -> Result<PathBuf, WorkbenchError> {
    resolve_binary_with_config(
        explicit,
        config.and_then(|cfg| cfg.scomp_core_bin.as_deref()),
        "SCOMP_WORKBENCH_SCOMP_CORE",
        "scomp-core",
    )
    .ok_or_else(|| {
        WorkbenchError::Config(
            "scomp-core binary not found; build scomp-core or set SCOMP_WORKBENCH_SCOMP_CORE"
                .to_owned(),
        )
    })
}

/// Resolves an optional `scomp.toml` override path for external server operations.
///
/// Precedence: `explicit` -> `config.config_path` -> `SCOMP_CONFIG`. Returns `None` when none
/// of those sources are set so [`scomp_core::config::load`] can fall back to `./scomp.toml` or
/// built-in defaults.
#[must_use]
pub fn resolve_external_config_path_opt(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
) -> Option<PathBuf> {
    resolve_external_config_path_opt_with_env(explicit, config, &process_env)
}

pub(crate) fn resolve_external_config_path_opt_with_env(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if let Some(path) = non_empty_path(explicit) {
        return Some(path.to_path_buf());
    }
    if let Some(path) = non_empty_path(config.and_then(|cfg| cfg.config_path.as_deref())) {
        return Some(path.to_path_buf());
    }
    let env_raw = env("SCOMP_CONFIG");
    trim_non_empty(env_raw.as_deref()).map(PathBuf::from)
}

/// Resolves and validates an existing `scomp.toml` path for `scomp-core stdio`.
///
/// Precedence: `explicit` -> `config.config_path` -> `SCOMP_CONFIG` -> `./scomp.toml`.
///
/// # Errors
///
/// Returns [`WorkbenchError::Config`] if the resolved configuration file does not exist.
pub fn resolve_stdio_config_path(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
) -> Result<PathBuf, WorkbenchError> {
    resolve_stdio_config_path_with_env(explicit, config, &process_env)
}

pub(crate) fn resolve_stdio_config_path_with_env(
    explicit: Option<&Path>,
    config: Option<&WorkbenchConfig>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, WorkbenchError> {
    if let Some(path) = resolve_external_config_path_opt_with_env(explicit, config, env) {
        if path.is_file() {
            return Ok(path);
        }
        return Err(WorkbenchError::Config(format!(
            "config file not found: {}",
            path.display()
        )));
    }
    let default_path = PathBuf::from(DEFAULT_CONFIG_FILE);
    if default_path.is_file() {
        return Ok(default_path);
    }
    Err(WorkbenchError::Config(
        "no config path or SCOMP_CONFIG provided and ./scomp.toml does not exist".to_owned(),
    ))
}

fn load_external_config_with_env(
    explicit_config: Option<&Path>,
    config: Option<&WorkbenchConfig>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<config::Config, WorkbenchError> {
    let cfg_path = resolve_external_config_path_opt_with_env(explicit_config, config, env);
    match cfg_path.as_deref() {
        Some(path) => config::load(Some(path), env),
        None => config::load(None, &|key| {
            if key == "SCOMP_CONFIG" {
                None
            } else {
                env(key)
            }
        }),
    }
    .map_err(map_config_err)
}

fn resolve_external_url_with_env(
    explicit_url: Option<&str>,
    configured_url: Option<&str>,
    explicit_config: Option<&Path>,
    config: Option<&WorkbenchConfig>,
    env: &dyn Fn(&str) -> Option<String>,
    from_config: impl FnOnce(&config::Config) -> String,
) -> Result<String, WorkbenchError> {
    if let Some(url) = trim_non_empty(explicit_url) {
        return Ok(url.to_owned());
    }
    if let Some(url) = trim_non_empty(configured_url) {
        return Ok(url.to_owned());
    }
    let cfg = load_external_config_with_env(explicit_config, config, env)?;
    Ok(from_config(&cfg))
}

/// Resolves the Streamable HTTP MCP URL for an external `scomp-core` instance.
///
/// Precedence: `explicit_url` -> `config.mcp_url` -> `config::load` using
/// [`resolve_external_config_path_opt`].
///
/// # Errors
///
/// Returns [`WorkbenchError::Config`] if loading the fallback configuration fails.
pub fn resolve_external_mcp_url(
    explicit_url: Option<&str>,
    config: Option<&WorkbenchConfig>,
    explicit_config: Option<&Path>,
) -> Result<String, WorkbenchError> {
    resolve_external_mcp_url_with_env(explicit_url, config, explicit_config, &process_env)
}

pub(crate) fn resolve_external_mcp_url_with_env(
    explicit_url: Option<&str>,
    config: Option<&WorkbenchConfig>,
    explicit_config: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, WorkbenchError> {
    resolve_external_url_with_env(
        explicit_url,
        config.and_then(|cfg| cfg.mcp_url.as_deref()),
        explicit_config,
        config,
        env,
        |cfg| format!("http://{}/mcp", cfg.http.bind),
    )
}

/// Resolves the Admin API base URL for an external `scomp-core` instance.
///
/// Precedence: `explicit_url` -> `config.admin_url` -> `config::load` using
/// [`resolve_external_config_path_opt`].
///
/// # Errors
///
/// Returns [`WorkbenchError::Config`] if loading the fallback configuration fails.
pub fn resolve_external_admin_url(
    explicit_url: Option<&str>,
    config: Option<&WorkbenchConfig>,
    explicit_config: Option<&Path>,
) -> Result<String, WorkbenchError> {
    resolve_external_admin_url_with_env(explicit_url, config, explicit_config, &process_env)
}

pub(crate) fn resolve_external_admin_url_with_env(
    explicit_url: Option<&str>,
    config: Option<&WorkbenchConfig>,
    explicit_config: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, WorkbenchError> {
    resolve_external_url_with_env(
        explicit_url,
        config.and_then(|cfg| cfg.admin_url.as_deref()),
        explicit_config,
        config,
        env,
        |cfg| format!("http://{}", cfg.admin.bind),
    )
}

struct ActiveSandbox {
    _dir: TempDir,
    config_path: PathBuf,
    db_path: PathBuf,
    fake_agent_bin: PathBuf,
    options: SandboxOptions,
    running: Option<Running>,
    default_token: String,
    default_token_id: i64,
    restart_count: u32,
}

impl ActiveSandbox {
    fn to_status(&self) -> SandboxStatus {
        match &self.running {
            Some(running) => SandboxStatus {
                running: true,
                mcp_url: Some(format!("http://{}/mcp", running.mcp_addr)),
                admin_url: Some(format!("http://{}", running.admin_addr)),
                database_path: Some(self.db_path.display().to_string()),
                default_token: Some(self.default_token.clone()),
                default_token_id: Some(self.default_token_id),
                options: Some(self.options.clone()),
                restart_count: self.restart_count,
            },
            None => SandboxStatus {
                running: false,
                mcp_url: None,
                admin_url: None,
                database_path: Some(self.db_path.display().to_string()),
                default_token: Some(self.default_token.clone()),
                default_token_id: Some(self.default_token_id),
                options: Some(self.options.clone()),
                restart_count: self.restart_count,
            },
        }
    }
}

/// Thread-safe lifecycle controller for an isolated in-process `scomp-core`
/// server backed by `fake-acp-agent`.
#[derive(Default)]
pub struct SandboxManager {
    lifecycle: Mutex<()>,
    state: Mutex<Option<ActiveSandbox>>,
}

impl SandboxManager {
    /// Creates an idle [`SandboxManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a fresh isolated sandbox, shutting down any previously running one.
    pub async fn start(
        &self,
        fake_agent_bin: &Path,
        options: SandboxOptions,
    ) -> Result<SandboxStatus, WorkbenchError> {
        self.start_with(fake_agent_bin, options, start_serve, init_default_token)
            .await
    }

    async fn start_with<S, Fut, T>(
        &self,
        fake_agent_bin: &Path,
        options: SandboxOptions,
        serve: S,
        init_token: T,
    ) -> Result<SandboxStatus, WorkbenchError>
    where
        S: FnOnce(config::Config) -> Fut,
        Fut: std::future::Future<Output = Result<Running, RunError>>,
        T: FnOnce(&Path) -> Result<(ApiToken, String), WorkbenchError>,
    {
        let _lifecycle = self.lifecycle.lock().await;
        let toml_text = render_sandbox_toml(&options)?;

        self.take_and_shutdown().await;

        let dir = tempfile::tempdir()?;
        let workdir = dir.path().join(SANDBOX_WORKDIR_NAME);
        std::fs::create_dir_all(&workdir)?;
        std::fs::write(
            workdir.join(SANDBOX_AGENTS_FILE),
            "# Dev Sandbox Assistant\n",
        )?;

        let config_path = dir.path().join(SANDBOX_CONFIG_NAME);
        let db_path = dir.path().join(SANDBOX_DB_NAME);
        std::fs::write(&config_path, &toml_text)?;
        seed_sandbox_harness(&db_path, fake_agent_bin, &options)?;

        let config = config::load(Some(&config_path), &|_| None).map_err(map_config_err)?;
        let running = serve(config).await.map_err(map_run_err)?;

        let (token, secret) = match init_token(&db_path) {
            Ok(pair) => pair,
            Err(err) => {
                running.shutdown().await;
                return Err(err);
            }
        };

        let active = ActiveSandbox {
            _dir: dir,
            config_path,
            db_path,
            fake_agent_bin: fake_agent_bin.to_path_buf(),
            options,
            running: Some(running),
            default_token: secret,
            default_token_id: token.id,
            restart_count: 0,
        };
        let status = active.to_status();

        let mut guard = self.state.lock().await;
        *guard = Some(active);
        Ok(status)
    }

    async fn take_and_shutdown(&self) {
        let previous = {
            let mut guard = self.state.lock().await;
            guard.take()
        };
        if let Some(mut old) = previous
            && let Some(running) = old.running.take()
        {
            running.shutdown().await;
        }
    }

    /// Restarts the active sandbox while preserving its `TempDir` and SQLite DB.
    pub async fn restart(
        &self,
        new_options: Option<SandboxOptions>,
    ) -> Result<SandboxStatus, WorkbenchError> {
        let _lifecycle = self.lifecycle.lock().await;
        let (mut active, rendered_toml) = {
            let mut guard = self.state.lock().await;
            if guard.as_ref().is_none() {
                return Err(WorkbenchError::Sandbox("sandbox is not running".to_owned()));
            }
            let rendered_toml = new_options.as_ref().map(render_sandbox_toml).transpose()?;
            let active = guard
                .take()
                .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
            (active, rendered_toml)
        };

        if let Some(running) = active.running.take() {
            running.shutdown().await;
        }

        if let (Some(options), Some(toml_text)) = (new_options, rendered_toml) {
            std::fs::write(&active.config_path, &toml_text)?;
            seed_sandbox_harness(&active.db_path, &active.fake_agent_bin, &options)?;
            active.options = options;
        }

        let config = config::load(Some(&active.config_path), &|_| None).map_err(map_config_err)?;
        let running = start_serve(config).await.map_err(map_run_err)?;
        active.running = Some(running);
        active.restart_count = active.restart_count.saturating_add(1);
        let status = active.to_status();

        let mut guard = self.state.lock().await;
        *guard = Some(active);
        Ok(status)
    }

    /// Gracefully shuts down the active sandbox and clears its state.
    pub async fn stop(&self) -> SandboxStatus {
        let _lifecycle = self.lifecycle.lock().await;
        self.take_and_shutdown().await;
        SandboxStatus::default()
    }

    /// Returns the current [`SandboxStatus`].
    pub async fn status(&self) -> SandboxStatus {
        let guard = self.state.lock().await;
        guard
            .as_ref()
            .map_or_else(SandboxStatus::default, ActiveSandbox::to_status)
    }

    /// Returns the path to the active sandbox's `scomp.toml`, if any.
    pub async fn config_path(&self) -> Option<PathBuf> {
        let guard = self.state.lock().await;
        guard.as_ref().map(|active| active.config_path.clone())
    }

    /// Returns the path to the active sandbox's SQLite database, if any.
    pub async fn db_path(&self) -> Option<PathBuf> {
        let guard = self.state.lock().await;
        guard.as_ref().map(|active| active.db_path.clone())
    }

    /// Creates a new API token in the active sandbox's SQLite store.
    pub async fn create_token(&self, name: &str) -> Result<TokenActionResponse, WorkbenchError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(WorkbenchError::InvalidInput(
                "token name must not be empty".to_owned(),
            ));
        }
        let db_path = self
            .db_path()
            .await
            .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
        let store = Store::open(&db_path).map_err(map_store_err)?;
        let (token, secret) = store.token_create(trimmed).map_err(map_store_err)?;
        Ok(TokenActionResponse { token, secret })
    }

    /// Revokes an API token by id in the active sandbox's SQLite store.
    pub async fn revoke_token(&self, id: i64) -> Result<bool, WorkbenchError> {
        let db_path = self
            .db_path()
            .await
            .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
        let store = Store::open(&db_path).map_err(map_store_err)?;
        store.token_revoke(id).map_err(map_store_err)
    }
}

/// Renders a minimal cold-bootstrap `scomp.toml` configuration file for the managed sandbox.
pub fn render_sandbox_toml(options: &SandboxOptions) -> Result<String, WorkbenchError> {
    if options.turn_timeout_secs < 1 {
        return Err(WorkbenchError::InvalidInput(
            "turn_timeout_secs must be at least 1".to_owned(),
        ));
    }

    Ok(format!(
        "database = \"{SANDBOX_DB_NAME}\"\n\n\
         [assistant]\n\
         workdir = \"{SANDBOX_WORKDIR_NAME}\"\n\
         turn_timeout_secs = {timeout}\n\
         turn_idle_timeout_secs = {timeout}\n\
         permission_default = \"{permission}\"\n\n\
         [http]\n\
         bind = \"127.0.0.1:0\"\n\n\
         [admin]\n\
         bind = \"127.0.0.1:0\"\n",
        timeout = options.turn_timeout_secs,
        permission = options.permission_default.as_str(),
    ))
}

pub fn seed_sandbox_harness(
    db_path: &Path,
    fake_agent_bin: &Path,
    options: &SandboxOptions,
) -> Result<(), WorkbenchError> {
    let store = Store::open(db_path).map_err(map_store_err)?;
    let args = if options.load_only {
        vec!["--load-only".to_owned()]
    } else {
        Vec::new()
    };
    let input = scomp_storage::HarnessInput {
        command: fake_agent_bin.to_string_lossy().into_owned(),
        args,
        env: std::collections::BTreeMap::new(),
        model: None,
        enabled: true,
        workdir: None,
        turn_timeout_secs: None,
        turn_idle_timeout_secs: None,
        permission_default: None,
        capabilities: scomp_storage::HarnessCapabilities::default(),
        health_check: scomp_storage::HarnessHealthCheck::default(),
    };
    if store.harness_get("fake").map_err(map_store_err)?.is_some() {
        store
            .harness_update("fake", &input)
            .map_err(map_store_err)?;
    } else {
        store
            .harness_create("fake", &input)
            .map_err(map_store_err)?;
    }
    let mut cfg = store.router_config_get().map_err(map_store_err)?;
    cfg.default_harness = Some("fake".to_owned());
    store
        .router_config_update(&scomp_storage::RouterConfigInput {
            strategy: cfg.strategy,
            default_harness: cfg.default_harness,
            allow_conversation_reroute: cfg.allow_conversation_reroute,
            classifier: cfg.classifier,
            audit: cfg.audit,
        })
        .map_err(map_store_err)?;
    Ok(())
}

/// Inspects a SQLite database file directly using [`scomp_storage::Store`].
pub fn inspect_store(db_path: &Path, source: &str) -> Result<InspectResponse, WorkbenchError> {
    let store = Store::open(db_path).map_err(map_store_err)?;
    let memory = store
        .memory_list(GLOBAL_SECTOR, None)
        .map_err(map_store_err)?;
    let conversations = store.conversation_list().map_err(map_store_err)?;
    let tokens = store.token_list().map_err(map_store_err)?;
    Ok(InspectResponse {
        source: source.to_owned(),
        memory,
        conversations,
        tokens,
    })
}

/// Loads an external `scomp.toml` configuration and inspects its SQLite database.
pub fn inspect_external_config(
    config_path: Option<&Path>,
) -> Result<InspectResponse, WorkbenchError> {
    let cfg = load_external_config_with_env(config_path, None, &process_env)?;
    let source = format!("sqlite:{}", cfg.database.display());
    inspect_store(&cfg.database, &source)
}

#[derive(Deserialize)]
struct AdminMemoryEntry {
    sector_id: String,
    key: String,
    content: String,
    created_at: String,
    updated_at: String,
}

impl From<AdminMemoryEntry> for MemoryEntry {
    fn from(value: AdminMemoryEntry) -> Self {
        Self {
            sector_id: value.sector_id,
            key: value.key,
            content: value.content,
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct AdminConversation {
    conversation_id: String,
    harness: String,
    session_id: String,
    created_at: String,
    updated_at: String,
}

impl From<AdminConversation> for Conversation {
    fn from(value: AdminConversation) -> Self {
        Self {
            conversation_id: value.conversation_id,
            harness: value.harness,
            session_id: value.session_id,
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct AdminApiToken {
    id: i64,
    name: String,
    created_at: String,
    last_used_at: Option<String>,
    revoked_at: Option<String>,
}

impl From<AdminApiToken> for ApiToken {
    fn from(value: AdminApiToken) -> Self {
        Self {
            id: value.id,
            name: value.name,
            created_at: value.created_at,
            last_used_at: value.last_used_at,
            revoked_at: value.revoked_at,
        }
    }
}

/// Logs in to an external Admin API and fetches memory, conversations, and tokens.
pub async fn inspect_admin_api(
    admin_url: &str,
    password: &str,
) -> Result<InspectResponse, WorkbenchError> {
    inspect_admin_api_with_timeout(admin_url, password, HTTP_CLIENT_TIMEOUT).await
}

async fn admin_login_cookie(
    client: &reqwest::Client,
    base: &str,
    password: &str,
) -> Result<String, WorkbenchError> {
    let login_body = serde_json::to_vec(&serde_json::json!({ "password": password }))
        .map_err(|err| WorkbenchError::Http(format!("failed to encode login payload: {err}")))?;
    let login_resp = client
        .post(format!("{base}/api/login"))
        .header(CONTENT_TYPE, "application/json")
        .body(login_body)
        .send()
        .await
        .map_err(|err| map_http_err("admin login request", err))?;

    if !login_resp.status().is_success() {
        return Err(WorkbenchError::Http(format!(
            "admin login failed with status {}",
            login_resp.status()
        )));
    }

    extract_session_cookie(login_resp.headers()).ok_or_else(|| {
        WorkbenchError::Http("admin login response did not include a session cookie".to_owned())
    })
}

async fn inspect_admin_api_with_timeout(
    admin_url: &str,
    password: &str,
    timeout: Duration,
) -> Result<InspectResponse, WorkbenchError> {
    let base = admin_url.trim_end_matches('/');
    let client = build_http_client(timeout)?;
    let cookie = admin_login_cookie(&client, base, password).await?;

    let memory_raw: Vec<AdminMemoryEntry> =
        fetch_admin_json(&client, &format!("{base}/api/memory"), &cookie).await?;
    let conversations_raw: Vec<AdminConversation> =
        fetch_admin_json(&client, &format!("{base}/api/conversations"), &cookie).await?;
    let tokens_raw: Vec<AdminApiToken> =
        fetch_admin_json(&client, &format!("{base}/api/tokens"), &cookie).await?;

    Ok(InspectResponse {
        source: format!("admin:{base}"),
        memory: memory_raw.into_iter().map(Into::into).collect(),
        conversations: conversations_raw.into_iter().map(Into::into).collect(),
        tokens: tokens_raw.into_iter().map(Into::into).collect(),
    })
}

/// Validates that a `conversation_id` contains only `[A-Za-z0-9_-]` and is 1..=128 bytes.
///
/// # Errors
///
/// Returns [`WorkbenchError::InvalidInput`] if empty, longer than 128 bytes, or containing any
/// disallowed byte.
pub fn validate_conversation_id(raw: &str) -> Result<&str, WorkbenchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(WorkbenchError::InvalidInput(
            "conversation_id must be between 1 and 128 characters".to_owned(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorkbenchError::InvalidInput(
            "conversation_id may only contain ASCII letters, digits, underscores, and hyphens"
                .to_owned(),
        ));
    }
    Ok(trimmed)
}

fn mcp_base_url(mcp_url: &str) -> &str {
    let trimmed = mcp_url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/mcp")
        .map_or(trimmed, |base| base.trim_end_matches('/'))
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
}

/// Fetches replayed conversation history from the MCP HTTP server via
/// `GET /conversations/{id}/history` using a Bearer API token.
pub async fn load_conversation_history(
    mcp_url: &str,
    bearer_token: &str,
    conversation_id: &str,
) -> Result<ConversationHistoryResponse, WorkbenchError> {
    let conv_id = validate_conversation_id(conversation_id)?;
    let token = bearer_token.trim();
    if token.is_empty() {
        return Err(WorkbenchError::InvalidInput(
            "bearer_token must not be empty".to_owned(),
        ));
    }
    let base = mcp_base_url(mcp_url);
    let url = format!("{base}/conversations/{conv_id}/history");
    let client = build_http_client(HISTORY_LOAD_TIMEOUT)?;

    let response = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|err| map_http_err(&format!("MCP GET {url}"), err))?;

    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|err| map_http_err(&format!("reading {url} body"), err))?;

    if !status.is_success() {
        let message = serde_json::from_slice::<ErrorBody>(&bytes)
            .map(|body| body.error)
            .unwrap_or_else(|_| format!("MCP GET {url} returned status {status}"));
        return Err(WorkbenchError::Upstream {
            status: status.as_u16(),
            message,
        });
    }

    serde_json::from_slice(&bytes)
        .map_err(|err| WorkbenchError::Http(format!("failed decoding {url} JSON: {err}")))
}

fn extract_session_cookie(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|raw| raw.split(';').next())
        .map(str::trim)
        .find(|pair| pair.starts_with("scomp_admin="))
        .map(str::to_owned)
}

async fn fetch_admin_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
) -> Result<T, WorkbenchError> {
    let response = client
        .get(url)
        .header(COOKIE, cookie)
        .send()
        .await
        .map_err(|err| map_http_err(&format!("admin GET {url}"), err))?;

    if !response.status().is_success() {
        return Err(WorkbenchError::Http(format!(
            "admin GET {url} returned status {}",
            response.status()
        )));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|err| map_http_err(&format!("reading {url} body"), err))?;
    serde_json::from_slice(&bytes)
        .map_err(|err| WorkbenchError::Http(format!("failed decoding {url} JSON: {err}")))
}

fn map_config_err(err: ConfigError) -> WorkbenchError {
    WorkbenchError::Config(err.to_string())
}

fn map_run_err(err: RunError) -> WorkbenchError {
    WorkbenchError::Sandbox(err.to_string())
}

fn map_store_err(err: StoreError) -> WorkbenchError {
    WorkbenchError::Store(err.to_string())
}

fn init_default_token(db_path: &Path) -> Result<(ApiToken, String), WorkbenchError> {
    let store = Store::open(db_path).map_err(map_store_err)?;
    store
        .token_create(DEFAULT_TOKEN_NAME)
        .map_err(map_store_err)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::http::header::{LOCATION, SET_COOKIE};
    use axum::routing::{any, get, post};
    use reqwest::header::HeaderMap;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::model::PermissionPolicy;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn render_sandbox_toml_writes_expected_fields() -> TestResult {
        let opts = SandboxOptions {
            permission_default: PermissionPolicy::Allow,
            turn_timeout_secs: 15,
            load_only: true,
        };
        let toml = render_sandbox_toml(&opts)?;
        assert!(toml.contains("database = \"scomp.db\""));
        assert!(toml.contains("turn_timeout_secs = 15"));
        assert!(toml.contains("turn_idle_timeout_secs = 15"));
        assert!(toml.contains("permission_default = \"allow\""));
        assert!(!toml.contains("default_harness"));
        assert!(!toml.contains("[harnesses"));

        let default_toml = render_sandbox_toml(&SandboxOptions::default())?;
        assert!(default_toml.contains("permission_default = \"reject\""));
        assert!(default_toml.contains("turn_idle_timeout_secs = 30"));
        Ok(())
    }

    #[test]
    fn render_sandbox_toml_rejects_invalid_options() {
        let zero_timeout = SandboxOptions {
            turn_timeout_secs: 0,
            ..SandboxOptions::default()
        };
        assert!(render_sandbox_toml(&zero_timeout).is_err());
    }

    #[test]
    fn inspect_store_reads_memory_conversations_and_tokens() -> TestResult {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("scomp.db");
        let store = Store::open(&db_path)?;
        store.memory_set(GLOBAL_SECTOR, "k1", "v1")?;
        store.conversation_insert("conv-1", "fake", "sess-1")?;
        let (tok, _secret) = store.token_create("test-tok")?;

        let inspected = inspect_store(&db_path, "test-source")?;
        assert_eq!(inspected.source, "test-source");
        assert_eq!(inspected.memory.len(), 1);
        assert_eq!(inspected.memory[0].key, "k1");
        assert_eq!(inspected.memory[0].content, "v1");
        assert_eq!(inspected.conversations.len(), 1);
        assert_eq!(inspected.conversations[0].conversation_id, "conv-1");
        assert_eq!(inspected.tokens.len(), 1);
        assert_eq!(inspected.tokens[0].id, tok.id);
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_manager_token_create_and_revoke_on_active_db() -> TestResult {
        let dir = tempfile::tempdir()?;
        let config_path = dir.path().join(SANDBOX_CONFIG_NAME);
        let db_path = dir.path().join(SANDBOX_DB_NAME);
        let store = Store::open(&db_path)?;
        let (default_tok, default_secret) = store.token_create(DEFAULT_TOKEN_NAME)?;

        let manager = SandboxManager::new();
        assert!(!manager.status().await.running);
        assert!(manager.create_token("x").await.is_err());

        {
            let mut guard = manager.state.lock().await;
            *guard = Some(ActiveSandbox {
                _dir: dir,
                config_path,
                db_path: db_path.clone(),
                fake_agent_bin: PathBuf::from("fake-acp-agent"),
                options: SandboxOptions::default(),
                running: None,
                default_token: default_secret,
                default_token_id: default_tok.id,
                restart_count: 0,
            });
        }

        let created = manager.create_token("secondary").await?;
        assert_eq!(created.token.name, "secondary");
        assert!(created.secret.starts_with("scomp_"));

        assert!(manager.revoke_token(created.token.id).await?);
        assert!(!manager.revoke_token(created.token.id).await?);

        let inspected = inspect_store(&db_path, "test")?;
        assert_eq!(inspected.tokens.len(), 2);
        assert!(inspected.tokens[1].revoked_at.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_manager_rejects_invalid_options_without_dropping_state() -> TestResult {
        let dir = tempfile::tempdir()?;
        let config_path = dir.path().join(SANDBOX_CONFIG_NAME);
        let db_path = dir.path().join(SANDBOX_DB_NAME);
        let store = Store::open(&db_path)?;
        let (default_tok, default_secret) = store.token_create(DEFAULT_TOKEN_NAME)?;

        let manager = SandboxManager::new();
        {
            let mut guard = manager.state.lock().await;
            *guard = Some(ActiveSandbox {
                _dir: dir,
                config_path,
                db_path,
                fake_agent_bin: PathBuf::from("fake-acp-agent"),
                options: SandboxOptions::default(),
                running: None,
                default_token: default_secret,
                default_token_id: default_tok.id,
                restart_count: 0,
            });
        }

        let zero_timeout = SandboxOptions {
            turn_timeout_secs: 0,
            ..SandboxOptions::default()
        };
        assert!(manager.restart(Some(zero_timeout.clone())).await.is_err());
        assert!(
            manager
                .start(Path::new("fake-acp-agent"), zero_timeout)
                .await
                .is_err()
        );

        // Active sandbox state and SQLite DB remain intact.
        assert!(manager.state.lock().await.is_some());
        let created = manager.create_token("still-alive").await?;
        assert_eq!(created.token.name, "still-alive");
        Ok(())
    }

    #[test]
    fn resolve_binary_prefers_explicit_file() -> TestResult {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("my-bin");
        std::fs::write(&bin, "")?;
        let resolved = resolve_binary(Some(&bin), "UNUSED_ENV_VAR_XYZ", "nonexistent-bin");
        assert_eq!(resolved, Some(bin));
        Ok(())
    }

    #[tokio::test]
    async fn inspect_admin_api_does_not_follow_redirects() -> TestResult {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_handler = Arc::clone(&target_hits);
        let target_router = Router::new().fallback(any(move || {
            let hits = Arc::clone(&target_hits_handler);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "[]")
            }
        }));
        let target_listener = TcpListener::bind("127.0.0.1:0").await?;
        let target_addr = target_listener.local_addr()?;
        let target_handle =
            tokio::spawn(async move { axum::serve(target_listener, target_router).await });

        // Case 1: 302 redirect on /api/login must fail with 302 and not contact target.
        let login_redirect_loc = format!("http://{target_addr}/api/login");
        let login_redirect_router = Router::new().route(
            "/api/login",
            post(move || {
                let location = login_redirect_loc.clone();
                async move {
                    (
                        StatusCode::FOUND,
                        [
                            (LOCATION, location),
                            (SET_COOKIE, "scomp_admin=leaked; Path=/".to_owned()),
                        ],
                    )
                }
            }),
        );
        let login_listener = TcpListener::bind("127.0.0.1:0").await?;
        let login_addr = login_listener.local_addr()?;
        let login_handle =
            tokio::spawn(async move { axum::serve(login_listener, login_redirect_router).await });

        let login_err = inspect_admin_api(&format!("http://{login_addr}"), "secret").await;
        login_handle.abort();
        match login_err {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("302"),
                "expected 302 status in error, got: {msg}"
            ),
            other => return Err(format!("expected WorkbenchError::Http, got {other:?}").into()),
        }
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);

        // Case 2: 307 redirect on /api/memory after login must fail with 307 and not leak cookie.
        let memory_redirect_loc = format!("http://{target_addr}/api/memory");
        let api_redirect_router = Router::new()
            .route(
                "/api/login",
                post(|| async {
                    (
                        StatusCode::OK,
                        [(SET_COOKIE, "scomp_admin=valid-cookie; Path=/")],
                    )
                }),
            )
            .route(
                "/api/memory",
                get(move || {
                    let location = memory_redirect_loc.clone();
                    async move { (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, location)]) }
                }),
            );
        let api_listener = TcpListener::bind("127.0.0.1:0").await?;
        let api_addr = api_listener.local_addr()?;
        let api_handle =
            tokio::spawn(async move { axum::serve(api_listener, api_redirect_router).await });

        let memory_err = inspect_admin_api(&format!("http://{api_addr}"), "secret").await;
        api_handle.abort();
        target_handle.abort();
        match memory_err {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("307"),
                "expected 307 status in error, got: {msg}"
            ),
            other => return Err(format!("expected WorkbenchError::Http, got {other:?}").into()),
        }
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn inspect_admin_api_times_out_on_stalled_endpoint() -> TestResult {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let shutdown = CancellationToken::new();
        let shutdown_clone = shutdown.clone();

        let server_task = tokio::spawn(async move {
            let mut streams = Vec::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        if let Ok((stream, _)) = accepted {
                            streams.push(stream);
                        }
                    }
                    () = shutdown_clone.cancelled() => break,
                }
            }
        });

        let result = tokio::time::timeout(
            Duration::from_secs(2),
            inspect_admin_api_with_timeout(
                &format!("http://{addr}"),
                "secret",
                Duration::from_millis(50),
            ),
        )
        .await?;

        shutdown.cancel();
        let _ = server_task.await;

        match result {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("timed out"),
                "expected timeout message in WorkbenchError::Http, got: {msg}"
            ),
            other => {
                return Err(format!("expected WorkbenchError::Http timeout, got {other:?}").into());
            }
        }
        Ok(())
    }

    struct TestServer {
        addr: SocketAddr,
        handle: JoinHandle<()>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn spawn_test_server(router: Router) -> Result<TestServer, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(TestServer { addr, handle })
    }

    fn seed_test_store(store: &Store) -> Result<(ApiToken, ApiToken), Box<dyn std::error::Error>> {
        store.memory_set(GLOBAL_SECTOR, "arch-key", "arch-val")?;
        store.conversation_insert("conv-1", "fake", "sess-1")?;
        let (active_tok, _) = store.token_create("tok-active")?;
        let (revoked_tok, _) = store.token_create("tok-revoked")?;
        store.token_revoke(revoked_tok.id)?;
        let refreshed_revoked = store
            .token_list()?
            .into_iter()
            .find(|tok| tok.id == revoked_tok.id)
            .ok_or("missing revoked token after revoke")?;
        Ok((active_tok, refreshed_revoked))
    }

    fn parse_url_socket_addr(url: &str) -> Result<SocketAddr, Box<dyn std::error::Error>> {
        let stripped = url
            .strip_prefix("http://")
            .ok_or_else(|| format!("expected http:// URL, got {url}"))?
            .trim_end_matches("/mcp")
            .trim_end_matches('/');
        Ok(stripped.parse()?)
    }

    async fn assert_port_closed(addr: SocketAddr) {
        assert!(
            TcpStream::connect(addr).await.is_err(),
            "expected port {addr} to be closed"
        );
    }

    async fn assert_port_open(addr: SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
        let _stream = TcpStream::connect(addr).await?;
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_manager_start_shuts_down_running_when_store_or_token_fails() -> TestResult {
        let manager = SandboxManager::new();

        // Case 1: Store::open fails (e.g., database path points to a directory).
        let bad_db_dir = tempfile::tempdir()?;
        let bad_db_path = bad_db_dir.path().to_path_buf();
        let captured_store_fail = Arc::new(StdMutex::new(None));
        let captured_ref = Arc::clone(&captured_store_fail);
        let store_err = manager
            .start_with(
                Path::new("fake-acp-agent"),
                SandboxOptions::default(),
                |cfg| async move {
                    let running = start_serve(cfg).await?;
                    if let Ok(mut slot) = captured_ref.lock() {
                        *slot = Some((running.mcp_addr, running.admin_addr));
                    }
                    Ok(running)
                },
                move |_| init_default_token(&bad_db_path),
            )
            .await;
        assert!(matches!(store_err, Err(WorkbenchError::Store(_))));
        assert!(!manager.status().await.running);
        assert!(manager.db_path().await.is_none());
        let (mcp_addr, admin_addr) = captured_store_fail
            .lock()
            .map_err(|_| "lock poisoned")?
            .ok_or("start_serve did not capture addresses")?;
        assert_port_closed(mcp_addr).await;
        assert_port_closed(admin_addr).await;

        // Case 2: token_create fails after start_serve succeeds.
        let captured_token_fail = Arc::new(StdMutex::new(None));
        let captured_ref = Arc::clone(&captured_token_fail);
        let token_err = manager
            .start_with(
                Path::new("fake-acp-agent"),
                SandboxOptions::default(),
                |cfg| async move {
                    let running = start_serve(cfg).await?;
                    if let Ok(mut slot) = captured_ref.lock() {
                        *slot = Some((running.mcp_addr, running.admin_addr));
                    }
                    Ok(running)
                },
                |_| {
                    Err(WorkbenchError::Store(
                        "simulated token_create failure".to_owned(),
                    ))
                },
            )
            .await;
        assert!(matches!(token_err, Err(WorkbenchError::Store(_))));
        assert!(!manager.status().await.running);
        let (mcp_addr, admin_addr) = captured_token_fail
            .lock()
            .map_err(|_| "lock poisoned")?
            .ok_or("start_serve did not capture addresses")?;
        assert_port_closed(mcp_addr).await;
        assert_port_closed(admin_addr).await;

        Ok(())
    }

    #[tokio::test]
    async fn sandbox_manager_serializes_start_and_stop_without_blocking_queries() -> TestResult {
        let manager = Arc::new(SandboxManager::new());
        let entered_serve = Arc::new(Notify::new());
        let release_serve = Arc::new(Notify::new());
        let started_addrs = Arc::new(StdMutex::new(None));

        let mgr_start = Arc::clone(&manager);
        let entered_ref = Arc::clone(&entered_serve);
        let release_ref = Arc::clone(&release_serve);
        let addrs_ref = Arc::clone(&started_addrs);
        let start_handle = tokio::spawn(async move {
            mgr_start
                .start_with(
                    Path::new("fake-acp-agent"),
                    SandboxOptions::default(),
                    |cfg| async move {
                        let running = start_serve(cfg).await?;
                        if let Ok(mut slot) = addrs_ref.lock() {
                            *slot = Some((running.mcp_addr, running.admin_addr));
                        }
                        entered_ref.notify_one();
                        release_ref.notified().await;
                        Ok(running)
                    },
                    init_default_token,
                )
                .await
        });

        entered_serve.notified().await;

        // Short `state` reads remain non-blocking while `lifecycle` is held.
        let status = tokio::time::timeout(Duration::from_millis(100), manager.status()).await?;
        assert!(!status.running);
        let cfg_path =
            tokio::time::timeout(Duration::from_millis(100), manager.config_path()).await?;
        assert!(cfg_path.is_none());
        let db_path = tokio::time::timeout(Duration::from_millis(100), manager.db_path()).await?;
        assert!(db_path.is_none());

        // `stop()` must wait for the in-flight `start()` rather than returning early.
        let mgr_stop = Arc::clone(&manager);
        let mut stop_handle = tokio::spawn(async move { mgr_stop.stop().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut stop_handle)
                .await
                .is_err(),
            "stop() should wait for in-flight start() to release lifecycle lock"
        );

        release_serve.notify_one();
        let start_status = start_handle.await??;
        assert!(start_status.running);
        let stop_status = stop_handle.await?;
        assert!(!stop_status.running);
        assert!(!manager.status().await.running);

        let (mcp_addr, admin_addr) = started_addrs
            .lock()
            .map_err(|_| "lock poisoned")?
            .ok_or("start_serve did not capture addresses")?;
        assert_port_closed(mcp_addr).await;
        assert_port_closed(admin_addr).await;
        Ok(())
    }

    #[tokio::test]
    async fn sandbox_manager_serializes_concurrent_starts_and_restarts() -> TestResult {
        let manager = Arc::new(SandboxManager::new());
        let created_addrs = Arc::new(StdMutex::new(Vec::<(SocketAddr, SocketAddr)>::new()));

        let start_once =
            |mgr: Arc<SandboxManager>, addrs: Arc<StdMutex<Vec<(SocketAddr, SocketAddr)>>>| async move {
                mgr.start_with(
                    Path::new("fake-acp-agent"),
                    SandboxOptions::default(),
                    |cfg| async move {
                        let running = start_serve(cfg).await?;
                        tokio::task::yield_now().await;
                        if let Ok(mut list) = addrs.lock() {
                            list.push((running.mcp_addr, running.admin_addr));
                        }
                        Ok(running)
                    },
                    init_default_token,
                )
                .await
            };

        let (s1, s2, s3) = tokio::join!(
            start_once(Arc::clone(&manager), Arc::clone(&created_addrs)),
            start_once(Arc::clone(&manager), Arc::clone(&created_addrs)),
            start_once(Arc::clone(&manager), Arc::clone(&created_addrs)),
        );
        let _ = (s1?, s2?, s3?);

        let current = manager.status().await;
        assert!(current.running);
        let active_mcp =
            parse_url_socket_addr(current.mcp_url.as_deref().ok_or("missing active mcp_url")?)?;
        let active_admin = parse_url_socket_addr(
            current
                .admin_url
                .as_deref()
                .ok_or("missing active admin_url")?,
        )?;

        let all_started = created_addrs.lock().map_err(|_| "lock poisoned")?.clone();
        assert_eq!(all_started.len(), 3);
        for (mcp_addr, admin_addr) in all_started {
            if (mcp_addr, admin_addr) == (active_mcp, active_admin) {
                assert_port_open(mcp_addr).await?;
                assert_port_open(admin_addr).await?;
            } else {
                assert_port_closed(mcp_addr).await;
                assert_port_closed(admin_addr).await;
            }
        }

        // Concurrent restarts must serialize and advance restart_count cleanly.
        let (r1, r2) = tokio::join!(manager.restart(None), manager.restart(None));
        let r1 = r1?;
        let r2 = r2?;
        let mut counts = [r1.restart_count, r2.restart_count];
        counts.sort_unstable();
        assert_eq!(counts, [1, 2]);

        let final_status = manager.status().await;
        assert!(final_status.running);
        assert_eq!(final_status.restart_count, 2);

        let final_mcp = parse_url_socket_addr(
            final_status
                .mcp_url
                .as_deref()
                .ok_or("missing final mcp_url")?,
        )?;
        let final_admin = parse_url_socket_addr(
            final_status
                .admin_url
                .as_deref()
                .ok_or("missing final admin_url")?,
        )?;
        let intermediate = if r1.restart_count == 1 { r1 } else { r2 };
        let inter_mcp = parse_url_socket_addr(
            intermediate
                .mcp_url
                .as_deref()
                .ok_or("missing intermediate mcp_url")?,
        )?;
        let inter_admin = parse_url_socket_addr(
            intermediate
                .admin_url
                .as_deref()
                .ok_or("missing intermediate admin_url")?,
        )?;

        assert_port_closed(active_mcp).await;
        assert_port_closed(active_admin).await;
        assert_port_closed(inter_mcp).await;
        assert_port_closed(inter_admin).await;
        assert_port_open(final_mcp).await?;
        assert_port_open(final_admin).await?;

        let stopped = manager.stop().await;
        assert!(!stopped.running);
        assert_port_closed(final_mcp).await;
        assert_port_closed(final_admin).await;
        Ok(())
    }

    #[tokio::test]
    async fn inspect_admin_api_decodes_seeded_data_and_handles_auth_errors() -> TestResult {
        let store = Store::open_in_memory()?;
        let (active_tok, revoked_tok) = seed_test_store(&store)?;
        let hash = scomp_admin_api::hash_password("good-secret")?;
        let admin_state =
            scomp_admin_api::AdminState::new(store, Some(hash), std::env::temp_dir())?;
        let server = spawn_test_server(scomp_admin_api::router(admin_state)).await?;

        // Valid login + full JSON decoding (trailing slash also trimmed).
        let inspected =
            inspect_admin_api(&format!("http://{}/", server.addr), "good-secret").await?;
        assert_eq!(inspected.source, format!("admin:http://{}", server.addr));
        assert_eq!(inspected.memory.len(), 1);
        assert_eq!(inspected.memory[0].sector_id, GLOBAL_SECTOR);
        assert_eq!(inspected.memory[0].key, "arch-key");
        assert_eq!(inspected.memory[0].content, "arch-val");
        assert!(!inspected.memory[0].created_at.is_empty());
        assert!(!inspected.memory[0].updated_at.is_empty());

        assert_eq!(inspected.conversations.len(), 1);
        assert_eq!(inspected.conversations[0].conversation_id, "conv-1");
        assert_eq!(inspected.conversations[0].harness, "fake");
        assert_eq!(inspected.conversations[0].session_id, "sess-1");

        assert_eq!(inspected.tokens.len(), 2);
        assert_eq!(inspected.tokens[0].id, active_tok.id);
        assert_eq!(inspected.tokens[0].name, "tok-active");
        assert!(inspected.tokens[0].revoked_at.is_none());
        assert_eq!(inspected.tokens[1].id, revoked_tok.id);
        assert!(inspected.tokens[1].revoked_at.is_some());

        // Wrong password -> 401 Unauthorized.
        let wrong_pw = inspect_admin_api(&format!("http://{}", server.addr), "wrong-secret").await;
        match wrong_pw {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("401"),
                "expected 401 status in error, got: {msg}"
            ),
            other => {
                return Err(format!("expected WorkbenchError::Http(401), got {other:?}").into());
            }
        }

        // Unconfigured password -> 503 Service Unavailable.
        let unconfigured_state =
            scomp_admin_api::AdminState::new(Store::open_in_memory()?, None, std::env::temp_dir())?;
        let unconfigured_server =
            spawn_test_server(scomp_admin_api::router(unconfigured_state)).await?;
        let unconfigured_res =
            inspect_admin_api(&format!("http://{}", unconfigured_server.addr), "any").await;
        match unconfigured_res {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("503"),
                "expected 503 status in error, got: {msg}"
            ),
            other => {
                return Err(format!("expected WorkbenchError::Http(503), got {other:?}").into());
            }
        }

        Ok(())
    }

    #[tokio::test]
    async fn inspect_admin_api_rejects_login_without_session_cookie() -> TestResult {
        let no_header_server =
            spawn_test_server(Router::new().route("/api/login", post(|| async { StatusCode::OK })))
                .await?;
        let no_header_err =
            inspect_admin_api(&format!("http://{}", no_header_server.addr), "secret").await;
        match no_header_err {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("session cookie"),
                "expected missing session cookie error, got: {msg}"
            ),
            other => return Err(format!("expected WorkbenchError::Http, got {other:?}").into()),
        }

        let wrong_cookie_server = spawn_test_server(Router::new().route(
            "/api/login",
            post(|| async { (StatusCode::NO_CONTENT, [(SET_COOKIE, "other=abc; Path=/")]) }),
        ))
        .await?;
        let wrong_cookie_err =
            inspect_admin_api(&format!("http://{}", wrong_cookie_server.addr), "secret").await;
        match wrong_cookie_err {
            Err(WorkbenchError::Http(msg)) => assert!(
                msg.contains("session cookie"),
                "expected missing session cookie error, got: {msg}"
            ),
            other => return Err(format!("expected WorkbenchError::Http, got {other:?}").into()),
        }

        Ok(())
    }

    #[test]
    fn extract_session_cookie_selects_scomp_admin_cookie() -> TestResult {
        let empty = HeaderMap::new();
        assert_eq!(extract_session_cookie(&empty), None);

        let mut only_other = HeaderMap::new();
        only_other.append(SET_COOKIE, "other=value; Path=/".parse()?);
        assert_eq!(extract_session_cookie(&only_other), None);

        let mut with_session = HeaderMap::new();
        with_session.append(SET_COOKIE, "other=value; Path=/".parse()?);
        with_session.append(
            SET_COOKIE,
            "scomp_admin=deadbeef; HttpOnly; SameSite=Strict; Path=/".parse()?,
        );
        assert_eq!(
            extract_session_cookie(&with_session),
            Some("scomp_admin=deadbeef".to_owned())
        );
        Ok(())
    }

    #[test]
    fn inspect_external_config_reads_valid_file_and_errors_when_missing() -> TestResult {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("external.db");
        let store = Store::open(&db_path)?;
        let (active_tok, revoked_tok) = seed_test_store(&store)?;

        let config_path = dir.path().join("scomp.toml");
        std::fs::write(&config_path, "database = \"external.db\"\n")?;

        let inspected = inspect_external_config(Some(&config_path))?;
        assert_eq!(inspected.source, format!("sqlite:{}", db_path.display()));
        assert_eq!(inspected.memory.len(), 1);
        assert_eq!(inspected.memory[0].key, "arch-key");
        assert_eq!(inspected.conversations.len(), 1);
        assert_eq!(inspected.conversations[0].conversation_id, "conv-1");
        assert_eq!(inspected.tokens.len(), 2);
        assert_eq!(inspected.tokens[0].id, active_tok.id);
        assert_eq!(inspected.tokens[1].id, revoked_tok.id);

        let missing = dir.path().join("missing-scomp.toml");
        let missing_err = inspect_external_config(Some(&missing));
        assert!(matches!(missing_err, Err(WorkbenchError::Config(_))));
        Ok(())
    }

    #[test]
    fn trim_non_empty_filters_whitespace_and_preserves_trimmed() {
        assert_eq!(trim_non_empty(None), None);
        assert_eq!(trim_non_empty(Some("")), None);
        assert_eq!(trim_non_empty(Some("   \t\n  ")), None);
        assert_eq!(
            trim_non_empty(Some("  http://127.0.0.1:8787/mcp  ")),
            Some("http://127.0.0.1:8787/mcp")
        );
    }

    #[test]
    fn require_binaries_honor_explicit_then_config_precedence() -> TestResult {
        let dir = tempfile::tempdir()?;
        let explicit_fake = dir.path().join("explicit-fake");
        let cfg_fake = dir.path().join("cfg-fake");
        let explicit_core = dir.path().join("explicit-core");
        let cfg_core = dir.path().join("cfg-core");
        for file in [&explicit_fake, &cfg_fake, &explicit_core, &cfg_core] {
            std::fs::write(file, "")?;
        }

        let wb_cfg = WorkbenchConfig {
            fake_agent_bin: Some(cfg_fake.clone()),
            scomp_core_bin: Some(cfg_core.clone()),
            ..WorkbenchConfig::default()
        };

        assert_eq!(
            require_fake_agent(Some(&explicit_fake), Some(&wb_cfg))?,
            explicit_fake
        );
        assert_eq!(require_fake_agent(None, Some(&wb_cfg))?, cfg_fake);
        assert_eq!(
            require_scomp_core(Some(&explicit_core), Some(&wb_cfg))?,
            explicit_core
        );
        assert_eq!(require_scomp_core(None, Some(&wb_cfg))?, cfg_core);
        Ok(())
    }

    #[test]
    fn external_config_and_urls_honor_scomp_config_precedence() -> TestResult {
        let dir = tempfile::tempdir()?;
        let explicit_toml = dir.path().join("explicit.toml");
        let workbench_toml = dir.path().join("workbench.toml");
        let env_toml = dir.path().join("env.toml");
        std::fs::write(
            &explicit_toml,
            "[http]\nbind = \"127.0.0.1:19101\"\n[admin]\nbind = \"127.0.0.1:19102\"\n",
        )?;
        std::fs::write(
            &workbench_toml,
            "[http]\nbind = \"127.0.0.1:19201\"\n[admin]\nbind = \"127.0.0.1:19202\"\n",
        )?;
        std::fs::write(
            &env_toml,
            "[http]\nbind = \"127.0.0.1:19301\"\n[admin]\nbind = \"127.0.0.1:19302\"\n",
        )?;

        let env_str = env_toml.display().to_string();
        let env_with_scomp_config = |key: &str| match key {
            "SCOMP_CONFIG" => Some(env_str.clone()),
            _ => None,
        };
        let env_blank_scomp_config = |key: &str| match key {
            "SCOMP_CONFIG" => Some("   ".to_owned()),
            _ => None,
        };

        let wb_cfg = WorkbenchConfig {
            config_path: Some(workbench_toml.clone()),
            ..WorkbenchConfig::default()
        };

        // 1. Config path precedence: explicit > WorkbenchConfig > SCOMP_CONFIG > None
        assert_eq!(
            resolve_external_config_path_opt_with_env(
                Some(&explicit_toml),
                Some(&wb_cfg),
                &env_with_scomp_config
            ),
            Some(explicit_toml.clone())
        );
        assert_eq!(
            resolve_external_config_path_opt_with_env(None, Some(&wb_cfg), &env_with_scomp_config),
            Some(workbench_toml.clone())
        );
        assert_eq!(
            resolve_external_config_path_opt_with_env(None, None, &env_with_scomp_config),
            Some(env_toml.clone())
        );
        assert_eq!(
            resolve_external_config_path_opt_with_env(None, None, &env_blank_scomp_config),
            None
        );

        // 2. Stdio config resolution honors SCOMP_CONFIG and rejects missing files.
        assert_eq!(
            resolve_stdio_config_path_with_env(
                Some(&explicit_toml),
                Some(&wb_cfg),
                &env_with_scomp_config
            )?,
            explicit_toml
        );
        assert_eq!(
            resolve_stdio_config_path_with_env(None, Some(&wb_cfg), &env_with_scomp_config)?,
            workbench_toml
        );
        assert_eq!(
            resolve_stdio_config_path_with_env(None, None, &env_with_scomp_config)?,
            env_toml
        );
        let missing = dir.path().join("missing.toml").display().to_string();
        let env_missing = |key: &str| match key {
            "SCOMP_CONFIG" => Some(missing.clone()),
            _ => None,
        };
        assert!(matches!(
            resolve_stdio_config_path_with_env(None, None, &env_missing),
            Err(WorkbenchError::Config(_))
        ));

        // 3. MCP URL resolution honors explicit URL -> WorkbenchConfig URL -> config precedence.
        assert_eq!(
            resolve_external_mcp_url_with_env(None, None, None, &env_with_scomp_config)?,
            "http://127.0.0.1:19301/mcp"
        );
        assert_eq!(
            resolve_external_mcp_url_with_env(None, Some(&wb_cfg), None, &env_with_scomp_config)?,
            "http://127.0.0.1:19201/mcp"
        );
        assert_eq!(
            resolve_external_mcp_url_with_env(
                None,
                Some(&wb_cfg),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19101/mcp"
        );
        let wb_with_urls = WorkbenchConfig {
            mcp_url: Some("http://127.0.0.1:19999/mcp".to_owned()),
            admin_url: Some("http://127.0.0.1:19998".to_owned()),
            ..wb_cfg.clone()
        };
        assert_eq!(
            resolve_external_mcp_url_with_env(
                None,
                Some(&wb_with_urls),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19999/mcp"
        );
        assert_eq!(
            resolve_external_mcp_url_with_env(
                Some("  http://127.0.0.1:19888/mcp "),
                Some(&wb_with_urls),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19888/mcp"
        );

        // 4. Admin URL resolution honors explicit URL -> WorkbenchConfig URL -> config precedence.
        assert_eq!(
            resolve_external_admin_url_with_env(None, None, None, &env_with_scomp_config)?,
            "http://127.0.0.1:19302"
        );
        assert_eq!(
            resolve_external_admin_url_with_env(None, Some(&wb_cfg), None, &env_with_scomp_config)?,
            "http://127.0.0.1:19202"
        );
        assert_eq!(
            resolve_external_admin_url_with_env(
                None,
                Some(&wb_cfg),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19102"
        );
        assert_eq!(
            resolve_external_admin_url_with_env(
                None,
                Some(&wb_with_urls),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19998"
        );
        assert_eq!(
            resolve_external_admin_url_with_env(
                Some("  http://127.0.0.1:19887 "),
                Some(&wb_with_urls),
                Some(&explicit_toml),
                &env_with_scomp_config
            )?,
            "http://127.0.0.1:19887"
        );
        assert!(matches!(
            resolve_external_mcp_url_with_env(None, None, None, &env_missing),
            Err(WorkbenchError::Config(_))
        ));
        assert!(matches!(
            resolve_external_admin_url_with_env(None, None, None, &env_missing),
            Err(WorkbenchError::Config(_))
        ));
        Ok(())
    }

    #[test]
    fn mcp_base_url_strips_trailing_slash_and_mcp_segment() {
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/mcp"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/mcp/"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/mcp///"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787"),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("  http://127.0.0.1:8787/mcp/  "),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/sub/mcp"),
            "http://127.0.0.1:8787/sub"
        );
        assert_eq!(
            mcp_base_url("http://127.0.0.1:8787/not-mcp"),
            "http://127.0.0.1:8787/not-mcp"
        );
    }

    #[tokio::test]
    async fn load_conversation_history_sends_bearer_strips_mcp_and_refuses_redirects() -> TestResult
    {
        use axum::extract::Path as AxumPath;
        use axum::http::HeaderMap as AxumHeaderMap;
        use axum::http::header::AUTHORIZATION;

        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_handler = Arc::clone(&target_hits);
        let target_server = spawn_test_server(Router::new().fallback(any(move || {
            let hits = Arc::clone(&target_hits_handler);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "{}")
            }
        })))
        .await?;
        let redirect_loc = format!("http://{}/stolen", target_server.addr);

        let mcp_server = spawn_test_server(Router::new().route(
            "/conversations/{id}/history",
            get(
                move |AxumPath(id): AxumPath<String>, headers: AxumHeaderMap| {
                    let redirect_loc = redirect_loc.clone();
                    async move {
                        let auth = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
                        if auth != Some("Bearer valid-token") {
                            return (
                                StatusCode::UNAUTHORIZED,
                                AxumHeaderMap::new(),
                                r#"{"error":"unauthorized"}"#.to_owned(),
                            );
                        }
                        match id.as_str() {
                            "conv-ok" => (
                                StatusCode::OK,
                                AxumHeaderMap::new(),
                                serde_json::json!({
                                    "conversation_id": "conv-ok",
                                    "harness": "fake",
                                    "session_id": "sess-1",
                                    "items": [
                                        {"kind": "message", "role": "user", "text": "hello"},
                                        {"kind": "message", "role": "assistant", "text": "echo: hello"}
                                    ]
                                })
                                .to_string(),
                            ),
                            "conv-err" => (
                                StatusCode::NOT_IMPLEMENTED,
                                AxumHeaderMap::new(),
                                r#"{"error":"harness does not support session/load"}"#.to_owned(),
                            ),
                            "conv-redir" => {
                                let mut out = AxumHeaderMap::new();
                                if let Ok(value) = axum::http::HeaderValue::from_str(&redirect_loc)
                                {
                                    out.insert(LOCATION, value);
                                }
                                (StatusCode::FOUND, out, String::new())
                            }
                            _ => (
                                StatusCode::NOT_FOUND,
                                AxumHeaderMap::new(),
                                r#"{"error":"conversation not found"}"#.to_owned(),
                            ),
                        }
                    }
                },
            ),
        ))
        .await?;

        // Both .../mcp and .../mcp/ strip cleanly and send Bearer token.
        for suffix in ["/mcp", "/mcp/"] {
            let url = format!("http://{}{suffix}", mcp_server.addr);
            let history = load_conversation_history(&url, "valid-token", "conv-ok").await?;
            assert_eq!(history.conversation_id, "conv-ok");
            assert_eq!(history.harness, "fake");
            assert_eq!(history.session_id, "sess-1");
            assert_eq!(history.items.len(), 2);
        }

        // Empty/whitespace bearer token is rejected with InvalidInput.
        let empty_err =
            load_conversation_history(&format!("http://{}/mcp", mcp_server.addr), "   ", "conv-ok")
                .await;
        assert!(matches!(empty_err, Err(WorkbenchError::InvalidInput(_))));

        // Non-2xx JSON {"error": ...} maps to WorkbenchError::Upstream.
        let upstream_err = load_conversation_history(
            &format!("http://{}/mcp", mcp_server.addr),
            "valid-token",
            "conv-err",
        )
        .await;
        match upstream_err {
            Err(WorkbenchError::Upstream { status, message }) => {
                assert_eq!(status, 501);
                assert!(message.contains("session/load"), "unexpected: {message}");
            }
            other => {
                return Err(
                    format!("expected WorkbenchError::Upstream(501), got {other:?}").into(),
                );
            }
        }

        // 302 redirect is refused and redirect target is never contacted.
        let redir_err = load_conversation_history(
            &format!("http://{}/mcp", mcp_server.addr),
            "valid-token",
            "conv-redir",
        )
        .await;
        match redir_err {
            Err(WorkbenchError::Upstream { status, .. }) => assert_eq!(status, 302),
            other => {
                return Err(
                    format!("expected WorkbenchError::Upstream(302), got {other:?}").into(),
                );
            }
        }
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);

        Ok(())
    }
}
