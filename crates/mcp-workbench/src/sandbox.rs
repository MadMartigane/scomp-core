//! Managed `fake-acp-agent` sandbox controller and SQLite/Admin state inspector.

use std::path::{Path, PathBuf};

use reqwest::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use scomp_core::config::{self, ConfigError};
use scomp_core::{RunError, Running, start_serve};
use scomp_storage::{ApiToken, Conversation, GLOBAL_SECTOR, MemoryEntry, Store, StoreError};
use serde::Deserialize;
use tempfile::TempDir;
use tokio::sync::Mutex;

use crate::model::{
    InspectResponse, SandboxOptions, SandboxStatus, TokenActionResponse, WorkbenchConfig,
    WorkbenchError,
};

const DEFAULT_TOKEN_NAME: &str = "workbench-dev";
const SANDBOX_DB_NAME: &str = "scomp.db";
const SANDBOX_CONFIG_NAME: &str = "scomp.toml";
const SANDBOX_WORKDIR_NAME: &str = "assistant";
const SANDBOX_AGENTS_FILE: &str = "AGENTS.md";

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

/// Resolves the `fake-acp-agent` binary path.
#[must_use]
pub fn resolve_fake_agent(config: &WorkbenchConfig) -> Option<PathBuf> {
    resolve_binary(
        config.fake_agent_bin.as_deref(),
        "SCOMP_WORKBENCH_FAKE_AGENT",
        "fake-acp-agent",
    )
}

/// Resolves the `scomp-core` binary path.
#[must_use]
pub fn resolve_scomp_core(config: &WorkbenchConfig) -> Option<PathBuf> {
    resolve_binary(
        config.scomp_core_bin.as_deref(),
        "SCOMP_WORKBENCH_SCOMP_CORE",
        "scomp-core",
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
        let toml_text = render_sandbox_toml(fake_agent_bin, &options)?;

        let previous = {
            let mut guard = self.state.lock().await;
            guard.take()
        };
        if let Some(mut old) = previous
            && let Some(running) = old.running.take()
        {
            running.shutdown().await;
        }

        let dir = tempfile::tempdir()?;
        let workdir = dir.path().join(SANDBOX_WORKDIR_NAME);
        std::fs::create_dir_all(&workdir)?;
        std::fs::write(
            workdir.join(SANDBOX_AGENTS_FILE),
            "# Dev Sandbox Assistant\n",
        )?;

        let config_path = dir.path().join(SANDBOX_CONFIG_NAME);
        let db_path = dir.path().join(SANDBOX_DB_NAME);
        std::fs::write(&config_path, toml_text)?;

        let config = config::load(Some(&config_path), &|_| None).map_err(map_config_err)?;
        let running = start_serve(config).await.map_err(map_run_err)?;

        let store = Store::open(&db_path).map_err(map_store_err)?;
        let (token, secret) = store
            .token_create(DEFAULT_TOKEN_NAME)
            .map_err(map_store_err)?;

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

    /// Restarts the active sandbox while preserving its `TempDir` and SQLite DB.
    pub async fn restart(
        &self,
        new_options: Option<SandboxOptions>,
    ) -> Result<SandboxStatus, WorkbenchError> {
        let (mut active, rendered_toml) = {
            let mut guard = self.state.lock().await;
            let active_ref = guard
                .as_ref()
                .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
            let rendered_toml = new_options
                .as_ref()
                .map(|options| render_sandbox_toml(&active_ref.fake_agent_bin, options))
                .transpose()?;
            let active = guard
                .take()
                .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
            (active, rendered_toml)
        };

        if let Some(running) = active.running.take() {
            running.shutdown().await;
        }

        if let (Some(options), Some(toml_text)) = (new_options, rendered_toml) {
            std::fs::write(&active.config_path, toml_text)?;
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
        let previous = {
            let mut guard = self.state.lock().await;
            guard.take()
        };
        if let Some(mut old) = previous
            && let Some(running) = old.running.take()
        {
            running.shutdown().await;
        }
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

/// Renders a `scomp.toml` configuration file for the managed `fake-acp-agent` sandbox.
pub fn render_sandbox_toml(
    fake_agent_bin: &Path,
    options: &SandboxOptions,
) -> Result<String, WorkbenchError> {
    if options.permission_default != "reject" && options.permission_default != "allow" {
        return Err(WorkbenchError::InvalidInput(format!(
            "permission_default must be \"reject\" or \"allow\", got \"{}\"",
            options.permission_default
        )));
    }
    if options.turn_timeout_secs < 1 {
        return Err(WorkbenchError::InvalidInput(
            "turn_timeout_secs must be at least 1".to_owned(),
        ));
    }

    let command_literal = toml_string_literal(&fake_agent_bin.to_string_lossy())?;
    let permission_literal = toml_string_literal(&options.permission_default)?;
    let args_line = if options.load_only {
        "args = [\"--load-only\"]"
    } else {
        "args = []"
    };

    Ok(format!(
        "database = \"{SANDBOX_DB_NAME}\"\n\
         default_harness = \"fake\"\n\n\
         [assistant]\n\
         workdir = \"{SANDBOX_WORKDIR_NAME}\"\n\
         turn_timeout_secs = {timeout}\n\
         permission_default = {permission_literal}\n\n\
         [http]\n\
         bind = \"127.0.0.1:0\"\n\n\
         [admin]\n\
         bind = \"127.0.0.1:0\"\n\n\
         [harnesses.fake]\n\
         command = {command_literal}\n\
         {args_line}\n",
        timeout = options.turn_timeout_secs,
    ))
}

fn toml_string_literal(value: &str) -> Result<String, WorkbenchError> {
    serde_json::to_string(value)
        .map_err(|err| WorkbenchError::Config(format!("failed to encode string literal: {err}")))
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
    let cfg = config::load(config_path, &|key| std::env::var(key).ok()).map_err(map_config_err)?;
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
    let base = admin_url.trim_end_matches('/');
    let client = reqwest::Client::new();

    let login_body = serde_json::to_vec(&serde_json::json!({ "password": password }))
        .map_err(|err| WorkbenchError::Http(format!("failed to encode login payload: {err}")))?;
    let login_resp = client
        .post(format!("{base}/api/login"))
        .header(CONTENT_TYPE, "application/json")
        .body(login_body)
        .send()
        .await
        .map_err(|err| WorkbenchError::Http(format!("admin login request failed: {err}")))?;

    if !login_resp.status().is_success() {
        return Err(WorkbenchError::Http(format!(
            "admin login failed with status {}",
            login_resp.status()
        )));
    }

    let cookie = extract_session_cookie(login_resp.headers()).ok_or_else(|| {
        WorkbenchError::Http("admin login response did not include a session cookie".to_owned())
    })?;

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
        .map_err(|err| WorkbenchError::Http(format!("admin GET {url} failed: {err}")))?;

    if !response.status().is_success() {
        return Err(WorkbenchError::Http(format!(
            "admin GET {url} returned status {}",
            response.status()
        )));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|err| WorkbenchError::Http(format!("failed reading {url} body: {err}")))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn render_sandbox_toml_writes_expected_fields() -> TestResult {
        let opts = SandboxOptions {
            permission_default: "allow".to_owned(),
            turn_timeout_secs: 15,
            load_only: true,
        };
        let toml = render_sandbox_toml(Path::new("/tmp/bin/fake-acp-agent"), &opts)?;
        assert!(toml.contains("database = \"scomp.db\""));
        assert!(toml.contains("default_harness = \"fake\""));
        assert!(toml.contains("turn_timeout_secs = 15"));
        assert!(toml.contains("permission_default = \"allow\""));
        assert!(toml.contains("command = \"/tmp/bin/fake-acp-agent\""));
        assert!(toml.contains("args = [\"--load-only\"]"));
        Ok(())
    }

    #[test]
    fn render_sandbox_toml_rejects_invalid_options() {
        let bad_perm = SandboxOptions {
            permission_default: "prompt".to_owned(),
            ..SandboxOptions::default()
        };
        assert!(render_sandbox_toml(Path::new("fake"), &bad_perm).is_err());

        let zero_timeout = SandboxOptions {
            turn_timeout_secs: 0,
            ..SandboxOptions::default()
        };
        assert!(render_sandbox_toml(Path::new("fake"), &zero_timeout).is_err());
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

        let bad_perm = SandboxOptions {
            permission_default: "prompt".to_owned(),
            ..SandboxOptions::default()
        };
        assert!(manager.restart(Some(bad_perm)).await.is_err());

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
}
