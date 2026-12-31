//! Configuration: `scomp.toml` overridden by `SCOMP_*` environment variables.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use scomp_acp_bridge::PermissionDefault;
use serde::Deserialize;

const DEFAULT_CONFIG_FILE: &str = "scomp.toml";
const DEFAULT_DATABASE: &str = "data/scomp.db";
const DEFAULT_WORKDIR: &str = "workspace";
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 600;
const DEFAULT_TASK_RETENTION_MARGIN_SECS: u64 = 300;
const DEFAULT_HTTP_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787);
const DEFAULT_ADMIN_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8788);
const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const EXAMPLE_CONFIG: &str = include_str!("../../../scomp.example.toml");

/// Resolved cold-bootstrap server configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub database: PathBuf,
    pub assistant: AssistantConfig,
    pub tasks: TasksConfig,
    pub http: HttpConfig,
    pub admin: AdminConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksConfig {
    pub retention_margin_secs: u64,
    pub ask_assistant_ttl_secs: Option<u64>,
    pub clarify_ttl_secs: Option<u64>,
    pub ship_ttl_secs: Option<u64>,
}

impl Default for TasksConfig {
    fn default() -> Self {
        Self {
            retention_margin_secs: DEFAULT_TASK_RETENTION_MARGIN_SECS,
            ask_assistant_ttl_secs: None,
            clarify_ttl_secs: None,
            ship_ttl_secs: None,
        }
    }
}

impl TasksConfig {
    /// Returns the effective MCP task TTL for `tool_name`.
    pub fn ttl_for_tool(
        &self,
        tool_name: &str,
        effective_turn_timeout_secs: u64,
    ) -> std::time::Duration {
        let override_secs = match tool_name {
            "ask_assistant" => self.ask_assistant_ttl_secs,
            "clarify" => self.clarify_ttl_secs,
            "ship" => self.ship_ttl_secs,
            _ => None,
        };
        let secs = override_secs
            .unwrap_or_else(|| {
                effective_turn_timeout_secs.saturating_add(self.retention_margin_secs)
            })
            .max(1);
        std::time::Duration::from_secs(secs)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssistantConfig {
    pub workdir: PathBuf,
    pub turn_timeout_secs: u64,
    pub permission_default: PermissionDefault,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpConfig {
    pub bind: SocketAddr,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdminConfig {
    pub bind: SocketAddr,
    pub password_hash: Option<String>,
}

/// Snapshot of values used when initializing or updating a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitSummary {
    pub exists: bool,
    pub database: String,
    pub permission_default: PermissionDefault,
    pub http_bind: SocketAddr,
    pub admin_bind: SocketAddr,
    pub has_password: bool,
}

/// Fields updated in-place by [`apply_init`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InitUpdate {
    pub database: Option<String>,
    pub permission_default: Option<PermissionDefault>,
    pub http_bind: Option<SocketAddr>,
    pub admin_bind: Option<SocketAddr>,
    pub password_hash: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot write config file {path}: {source}")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid configuration: {0}")]
    Toml(String),
    #[error("invalid value for {name}: {message}")]
    Invalid { name: String, message: String },
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    database: Option<PathBuf>,
    #[serde(default)]
    assistant: RawAssistant,
    #[serde(default)]
    tasks: RawTasks,
    #[serde(default)]
    http: RawHttp,
    #[serde(default)]
    admin: RawAdmin,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTasks {
    retention_margin_secs: Option<u64>,
    ask_assistant_ttl_secs: Option<u64>,
    clarify_ttl_secs: Option<u64>,
    ship_ttl_secs: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAssistant {
    workdir: Option<PathBuf>,
    turn_timeout_secs: Option<u64>,
    permission_default: Option<PermissionDefault>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawHttp {
    bind: Option<SocketAddr>,
    allowed_hosts: Option<Vec<String>>,
    allowed_origins: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAdmin {
    bind: Option<SocketAddr>,
    password_hash: Option<String>,
}

type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn no_env(_: &str) -> Option<String> {
    None
}

fn invalid(name: &str, message: impl ToString) -> ConfigError {
    ConfigError::Invalid {
        name: name.to_owned(),
        message: message.to_string(),
    }
}

fn parse_env<T>(env: EnvLookup<'_>, name: &str) -> Result<Option<T>, ConfigError>
where
    T: FromStr,
    T::Err: ToString,
{
    env(name)
        .map(|value| value.parse().map_err(|error: T::Err| invalid(name, error)))
        .transpose()
}

fn resolve(base: &Path, path: &Path) -> PathBuf {
    base.join(path)
}

fn current_dir() -> Result<PathBuf, ConfigError> {
    std::env::current_dir().map_err(|source| ConfigError::Read {
        path: PathBuf::from("."),
        source,
    })
}

fn target_path(path: Option<&Path>, cwd: &Path, env: EnvLookup<'_>) -> PathBuf {
    let file = path
        .map(Path::to_path_buf)
        .or_else(|| env("SCOMP_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
    resolve(cwd, &file)
}

fn read_optional(path: &Path) -> Result<Option<String>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_raw(
    raw: RawConfig,
    base_dir: &Path,
    cwd: &Path,
    env: EnvLookup<'_>,
) -> Result<Config, ConfigError> {
    let database = match env("SCOMP_DATABASE") {
        Some(value) => resolve(cwd, Path::new(&value)),
        None => resolve(
            base_dir,
            raw.database
                .as_deref()
                .unwrap_or(Path::new(DEFAULT_DATABASE)),
        ),
    };
    let workdir = match env("SCOMP_WORKDIR") {
        Some(value) => resolve(cwd, Path::new(&value)),
        None => resolve(
            base_dir,
            raw.assistant
                .workdir
                .as_deref()
                .unwrap_or(Path::new(DEFAULT_WORKDIR)),
        ),
    };

    let turn_timeout_secs = parse_env(env, "SCOMP_TURN_TIMEOUT_SECS")?
        .or(raw.assistant.turn_timeout_secs)
        .unwrap_or(DEFAULT_TURN_TIMEOUT_SECS);
    if turn_timeout_secs < 1 {
        return Err(invalid("assistant.turn_timeout_secs", "must be at least 1"));
    }
    let permission_default = parse_env(env, "SCOMP_PERMISSION_DEFAULT")?
        .or(raw.assistant.permission_default)
        .unwrap_or_default();

    let retention_margin_secs = parse_env(env, "SCOMP_TASK_RETENTION_MARGIN_SECS")?
        .or(raw.tasks.retention_margin_secs)
        .unwrap_or(DEFAULT_TASK_RETENTION_MARGIN_SECS);
    let ask_assistant_ttl_secs =
        parse_env(env, "SCOMP_TASK_ASK_ASSISTANT_TTL_SECS")?.or(raw.tasks.ask_assistant_ttl_secs);
    let clarify_ttl_secs =
        parse_env(env, "SCOMP_TASK_CLARIFY_TTL_SECS")?.or(raw.tasks.clarify_ttl_secs);
    let ship_ttl_secs = parse_env(env, "SCOMP_TASK_SHIP_TTL_SECS")?.or(raw.tasks.ship_ttl_secs);
    for (field, value) in [
        ("tasks.ask_assistant_ttl_secs", ask_assistant_ttl_secs),
        ("tasks.clarify_ttl_secs", clarify_ttl_secs),
        ("tasks.ship_ttl_secs", ship_ttl_secs),
    ] {
        if value == Some(0) {
            return Err(invalid(field, "must be at least 1"));
        }
    }
    let tasks = TasksConfig {
        retention_margin_secs,
        ask_assistant_ttl_secs,
        clarify_ttl_secs,
        ship_ttl_secs,
    };

    let allowed_hosts = match raw.http.allowed_hosts {
        Some(hosts) if hosts.is_empty() => {
            return Err(invalid("http.allowed_hosts", "must not be empty"));
        }
        Some(hosts) => hosts,
        None => DEFAULT_ALLOWED_HOSTS
            .iter()
            .map(|host| (*host).to_owned())
            .collect(),
    };
    let http = HttpConfig {
        bind: parse_env(env, "SCOMP_HTTP_BIND")?
            .or(raw.http.bind)
            .unwrap_or(DEFAULT_HTTP_BIND),
        allowed_hosts,
        allowed_origins: env("SCOMP_HTTP_ALLOWED_ORIGINS")
            .map(|value| split_list(&value))
            .or(raw.http.allowed_origins)
            .unwrap_or_default(),
    };
    let admin = AdminConfig {
        bind: parse_env(env, "SCOMP_ADMIN_BIND")?
            .or(raw.admin.bind)
            .unwrap_or(DEFAULT_ADMIN_BIND),
        password_hash: env("SCOMP_ADMIN_PASSWORD_HASH")
            .or(raw.admin.password_hash)
            .filter(|hash| !hash.is_empty()),
    };

    Ok(Config {
        database,
        assistant: AssistantConfig {
            workdir,
            turn_timeout_secs,
            permission_default,
        },
        tasks,
        http,
        admin,
    })
}

/// Parses a configuration text, then applies the environment overrides.
///
/// Paths from the file resolve against `base_dir`, paths from variables
/// against `cwd`.
pub fn parse(
    text: &str,
    base_dir: &Path,
    cwd: &Path,
    env: EnvLookup<'_>,
) -> Result<Config, ConfigError> {
    let raw: RawConfig =
        toml::from_str(text).map_err(|error| ConfigError::Toml(error.to_string()))?;
    parse_raw(raw, base_dir, cwd, env)
}

/// Loads the configuration from `path`, `SCOMP_CONFIG` or `./scomp.toml`.
pub fn load(path: Option<&Path>, env: EnvLookup<'_>) -> Result<Config, ConfigError> {
    let cwd = current_dir()?;
    let explicit = path
        .map(Path::to_path_buf)
        .or_else(|| env("SCOMP_CONFIG").map(PathBuf::from));
    let file = explicit.map(|path| resolve(&cwd, &path)).or_else(|| {
        let default = cwd.join(DEFAULT_CONFIG_FILE);
        default.exists().then_some(default)
    });
    let Some(file) = file else {
        return parse("", &cwd, &cwd, env);
    };
    let text = std::fs::read_to_string(&file).map_err(|source| ConfigError::Read {
        path: file.clone(),
        source,
    })?;
    let base_dir = file.parent().unwrap_or(&cwd);
    parse(&text, base_dir, &cwd, env)
}

fn summarize_text(exists: bool, text: &str, base_dir: &Path) -> Result<InitSummary, ConfigError> {
    let table: toml::Table =
        toml::from_str(text).map_err(|error| ConfigError::Toml(error.to_string()))?;
    let database = table
        .get("database")
        .and_then(toml::Value::as_str)
        .unwrap_or(DEFAULT_DATABASE)
        .to_owned();
    let raw: RawConfig = toml::Value::Table(table)
        .try_into()
        .map_err(|error: toml::de::Error| ConfigError::Toml(error.to_string()))?;
    let config = parse_raw(raw, base_dir, base_dir, &no_env)?;
    Ok(InitSummary {
        exists,
        database,
        permission_default: config.assistant.permission_default,
        http_bind: config.http.bind,
        admin_bind: config.admin.bind,
        has_password: config.admin.password_hash.is_some(),
    })
}

fn ensure_subtable<'a>(
    root: &'a mut toml::Table,
    section: &str,
) -> Result<&'a mut toml::Table, ConfigError> {
    let entry = root
        .entry(section)
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    entry
        .as_table_mut()
        .ok_or_else(|| invalid(section, "must be a table"))
}

fn set_string(table: &mut toml::Table, key: &str, value: &str) -> bool {
    let next = toml::Value::String(value.to_owned());
    if table.get(key) == Some(&next) {
        return false;
    }
    table.insert(key.to_owned(), next);
    true
}

fn apply_init_to_text(
    existing: Option<&str>,
    base_dir: &Path,
    update: &InitUpdate,
) -> Result<Option<String>, ConfigError> {
    let seed = existing.unwrap_or(EXAMPLE_CONFIG);
    let mut table: toml::Table =
        toml::from_str(seed).map_err(|error| ConfigError::Toml(error.to_string()))?;
    let mut changed = existing.is_none();

    if let Some(database) = &update.database {
        if database.trim().is_empty() {
            return Err(invalid("database", "must not be empty"));
        }
        changed |= set_string(&mut table, "database", database);
    }
    if let Some(permission_default) = update.permission_default {
        let assistant = ensure_subtable(&mut table, "assistant")?;
        changed |= set_string(assistant, "permission_default", permission_default.as_str());
    }
    if let Some(http_bind) = update.http_bind {
        let http = ensure_subtable(&mut table, "http")?;
        changed |= set_string(http, "bind", &http_bind.to_string());
    }
    if let Some(admin_bind) = update.admin_bind {
        let admin = ensure_subtable(&mut table, "admin")?;
        changed |= set_string(admin, "bind", &admin_bind.to_string());
    }
    if let Some(hash) = &update.password_hash {
        if hash.trim().is_empty() {
            return Err(invalid("admin.password_hash", "must not be empty"));
        }
        let admin = ensure_subtable(&mut table, "admin")?;
        changed |= set_string(admin, "password_hash", hash);
    }

    if !changed {
        if let Some(text) = existing {
            parse(text, base_dir, base_dir, &no_env)?;
        }
        return Ok(None);
    }

    let rendered =
        toml::to_string_pretty(&table).map_err(|error| ConfigError::Toml(error.to_string()))?;
    parse(&rendered, base_dir, base_dir, &no_env)?;
    Ok(Some(rendered))
}

/// Inspects the target configuration file (or defaults if missing) for `init --show`.
pub fn inspect_init(path: Option<&Path>, env: EnvLookup<'_>) -> Result<InitSummary, ConfigError> {
    let cwd = current_dir()?;
    let target = target_path(path, &cwd, env);
    let base_dir = target.parent().unwrap_or(&cwd);
    match read_optional(&target)? {
        Some(text) => summarize_text(true, &text, base_dir),
        None => summarize_text(false, "", base_dir),
    }
}

/// Creates or updates the target configuration file in-place and validates it.
pub fn apply_init(
    path: Option<&Path>,
    update: &InitUpdate,
    env: EnvLookup<'_>,
) -> Result<(), ConfigError> {
    let cwd = current_dir()?;
    let target = target_path(path, &cwd, env);
    let base_dir = target.parent().unwrap_or(&cwd);
    let existing = read_optional(&target)?;
    let Some(rendered) = apply_init_to_text(existing.as_deref(), base_dir, update)? else {
        return Ok(());
    };
    if let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
            path: target.clone(),
            source,
        })?;
    }
    std::fs::write(&target, rendered).map_err(|source| ConfigError::Write {
        path: target,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const BASE: &str = "/base";
    const CWD: &str = "/cwd";

    fn parse_with(text: &str, env: EnvLookup<'_>) -> Result<Config, ConfigError> {
        parse(text, Path::new(BASE), Path::new(CWD), env)
    }

    #[test]
    fn defaults_without_file() -> TestResult {
        let config = parse_with("", &no_env)?;
        assert_eq!(config.database, Path::new("/base/data/scomp.db"));
        assert_eq!(config.assistant.workdir, Path::new("/base/workspace"));
        assert_eq!(config.assistant.turn_timeout_secs, 600);
        assert_eq!(config.tasks.retention_margin_secs, 300);
        assert_eq!(
            config.tasks.ttl_for_tool("ask_assistant", 600),
            std::time::Duration::from_secs(900)
        );
        assert_eq!(
            config.assistant.permission_default,
            PermissionDefault::Reject
        );
        assert_eq!(config.http.bind, SocketAddr::from(([127, 0, 0, 1], 8787)));
        assert_eq!(config.http.allowed_hosts, ["localhost", "127.0.0.1", "::1"]);
        assert!(config.http.allowed_origins.is_empty());
        assert_eq!(config.admin.bind, SocketAddr::from(([127, 0, 0, 1], 8788)));
        assert_eq!(config.admin.password_hash, None);
        Ok(())
    }

    #[test]
    fn relative_paths_use_file_dir() -> TestResult {
        let config = parse_with(
            "database = \"db/x.db\"\n[assistant]\nworkdir = \"work\"\n",
            &no_env,
        )?;
        assert_eq!(config.database, Path::new("/base/db/x.db"));
        assert_eq!(config.assistant.workdir, Path::new("/base/work"));
        Ok(())
    }

    #[test]
    fn env_overrides_file() -> TestResult {
        let env = |name: &str| match name {
            "SCOMP_HTTP_BIND" => Some("127.0.0.1:9000".to_owned()),
            "SCOMP_TURN_TIMEOUT_SECS" => Some("5".to_owned()),
            "SCOMP_PERMISSION_DEFAULT" => Some("allow".to_owned()),
            "SCOMP_DATABASE" => Some("rel.db".to_owned()),
            "SCOMP_HTTP_ALLOWED_ORIGINS" => Some("http://a.test, ,http://b.test".to_owned()),
            _ => None,
        };
        let config = parse_with(
            "database = \"file.db\"\n[http]\nbind = \"127.0.0.1:1\"\n[assistant]\nturn_timeout_secs = 9\n",
            &env,
        )?;
        assert_eq!(config.http.bind, SocketAddr::from(([127, 0, 0, 1], 9000)));
        assert_eq!(config.assistant.turn_timeout_secs, 5);
        assert_eq!(
            config.assistant.permission_default,
            PermissionDefault::Allow
        );
        assert_eq!(config.database, Path::new("/cwd/rel.db"));
        assert_eq!(
            config.http.allowed_origins,
            ["http://a.test", "http://b.test"]
        );
        Ok(())
    }

    #[test]
    fn unknown_key_is_rejected() {
        assert!(matches!(
            parse_with("bogus = 1\n", &no_env),
            Err(ConfigError::Toml(_))
        ));
    }

    #[test]
    fn empty_password_hash_is_none() -> TestResult {
        let config = parse_with("[admin]\npassword_hash = \"\"\n", &no_env)?;
        assert_eq!(config.admin.password_hash, None);
        Ok(())
    }

    #[test]
    fn example_file_parses() -> TestResult {
        let config = parse_with(EXAMPLE_CONFIG, &no_env)?;
        assert_eq!(
            config.assistant.permission_default,
            PermissionDefault::Reject
        );
        Ok(())
    }

    #[test]
    fn zero_turn_timeout_is_rejected() {
        let result = parse_with("[assistant]\nturn_timeout_secs = 0\n", &no_env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "assistant.turn_timeout_secs"
        ));
    }

    #[test]
    fn empty_allowed_hosts_is_rejected() {
        let result = parse_with("[http]\nallowed_hosts = []\n", &no_env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "http.allowed_hosts"
        ));
    }

    #[test]
    fn load_rejects_missing_explicit_file() {
        let result = load(Some(Path::new("/nonexistent/scomp-missing.toml")), &no_env);
        assert!(matches!(result, Err(ConfigError::Read { .. })));
    }

    #[test]
    fn summarize_missing_uses_defaults() -> TestResult {
        let summary = summarize_text(false, "", Path::new(BASE))?;
        assert!(!summary.exists);
        assert_eq!(summary.database, "data/scomp.db");
        assert_eq!(summary.permission_default, PermissionDefault::Reject);
        assert_eq!(summary.http_bind, SocketAddr::from(([127, 0, 0, 1], 8787)));
        assert_eq!(summary.admin_bind, SocketAddr::from(([127, 0, 0, 1], 8788)));
        assert!(!summary.has_password);
        Ok(())
    }

    #[test]
    fn apply_init_creates_from_example_and_preserves_custom_tables() -> TestResult {
        let created = apply_init_to_text(
            None,
            Path::new(BASE),
            &InitUpdate {
                http_bind: Some(SocketAddr::from(([127, 0, 0, 1], 9001))),
                admin_bind: Some(SocketAddr::from(([127, 0, 0, 1], 9002))),
                password_hash: Some("$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_owned()),
                ..InitUpdate::default()
            },
        )?
        .ok_or("expected new file contents")?;

        let parsed = parse_with(&created, &no_env)?;
        assert_eq!(parsed.http.bind, SocketAddr::from(([127, 0, 0, 1], 9001)));
        assert_eq!(parsed.admin.bind, SocketAddr::from(([127, 0, 0, 1], 9002)));
        assert_eq!(
            parsed.admin.password_hash.as_deref(),
            Some("$argon2id$v=19$m=19456,t=2,p=1$salt$hash")
        );

        let custom = "\
database = \"custom/scomp.db\"

[assistant]
workdir = \"custom-assistant\"
turn_timeout_secs = 120
permission_default = \"allow\"

[http]
bind = \"127.0.0.1:8787\"
allowed_hosts = [\"example.com\"]
allowed_origins = [\"https://app.example\"]

[admin]
bind = \"127.0.0.1:8788\"
password_hash = \"$argon2id$v=19$m=19456,t=2,p=1$existing$hash\"
";
        let summary = summarize_text(true, custom, Path::new(BASE))?;
        assert!(summary.exists);
        assert_eq!(summary.database, "custom/scomp.db");
        assert_eq!(summary.permission_default, PermissionDefault::Allow);
        assert!(summary.has_password);

        let updated = apply_init_to_text(
            Some(custom),
            Path::new(BASE),
            &InitUpdate {
                database: Some("custom/updated.db".to_owned()),
                permission_default: Some(PermissionDefault::Reject),
                http_bind: Some(SocketAddr::from(([127, 0, 0, 1], 9999))),
                admin_bind: Some(SocketAddr::from(([127, 0, 0, 1], 8788))),
                password_hash: None,
            },
        )?
        .ok_or("expected updated file contents")?;

        let reparsed = parse_with(&updated, &no_env)?;
        assert_eq!(reparsed.database, Path::new("/base/custom/updated.db"));
        assert_eq!(
            reparsed.assistant.workdir,
            Path::new("/base/custom-assistant")
        );
        assert_eq!(reparsed.assistant.turn_timeout_secs, 120);
        assert_eq!(
            reparsed.assistant.permission_default,
            PermissionDefault::Reject
        );
        assert_eq!(reparsed.http.bind, SocketAddr::from(([127, 0, 0, 1], 9999)));
        assert_eq!(reparsed.http.allowed_hosts, ["example.com"]);
        assert_eq!(reparsed.http.allowed_origins, ["https://app.example"]);
        assert_eq!(
            reparsed.admin.password_hash.as_deref(),
            Some("$argon2id$v=19$m=19456,t=2,p=1$existing$hash")
        );
        Ok(())
    }

    #[test]
    fn apply_init_unchanged_skips_rewrite_and_rejects_invalid_updates() -> TestResult {
        let custom = "[http]\nbind = \"127.0.0.1:8787\"\n[admin]\nbind = \"127.0.0.1:8788\"\n";
        let unchanged = apply_init_to_text(
            Some(custom),
            Path::new(BASE),
            &InitUpdate {
                database: None,
                permission_default: None,
                http_bind: Some(SocketAddr::from(([127, 0, 0, 1], 8787))),
                admin_bind: Some(SocketAddr::from(([127, 0, 0, 1], 8788))),
                password_hash: None,
            },
        )?;
        assert_eq!(unchanged, None);

        let bad_database = apply_init_to_text(
            Some(custom),
            Path::new(BASE),
            &InitUpdate {
                database: Some("   ".to_owned()),
                ..InitUpdate::default()
            },
        );
        assert!(matches!(
            bad_database,
            Err(ConfigError::Invalid { ref name, .. }) if name == "database"
        ));

        for bad_hash in ["", "   "] {
            let bad_password_hash = apply_init_to_text(
                Some(custom),
                Path::new(BASE),
                &InitUpdate {
                    password_hash: Some(bad_hash.to_owned()),
                    ..InitUpdate::default()
                },
            );
            assert!(matches!(
                bad_password_hash,
                Err(ConfigError::Invalid { ref name, .. }) if name == "admin.password_hash"
            ));
        }

        let bad_corrupt = summarize_text(true, "bogus = 1\n", Path::new(BASE));
        assert!(matches!(bad_corrupt, Err(ConfigError::Toml(_))));
        Ok(())
    }

    #[test]
    fn summarize_accepts_multiline_database() -> TestResult {
        let text = "database = \"dir\\nscomp.db\"\n";
        let summary = summarize_text(true, text, Path::new(BASE))?;
        assert_eq!(summary.database, "dir\nscomp.db");
        Ok(())
    }

    #[test]
    fn tasks_env_overrides_and_zero_retention_margin() -> TestResult {
        let env = |name: &str| match name {
            "SCOMP_TASK_RETENTION_MARGIN_SECS" => Some("0".to_owned()),
            "SCOMP_TASK_ASK_ASSISTANT_TTL_SECS" => Some("45".to_owned()),
            _ => None,
        };
        let config = parse_with(
            "[tasks]\nretention_margin_secs = 120\nask_assistant_ttl_secs = 90\nclarify_ttl_secs = 180\n",
            &env,
        )?;
        assert_eq!(config.tasks.retention_margin_secs, 0);
        assert_eq!(config.tasks.ask_assistant_ttl_secs, Some(45));
        assert_eq!(config.tasks.clarify_ttl_secs, Some(180));
        assert_eq!(config.tasks.ship_ttl_secs, None);
        assert_eq!(
            config.tasks.ttl_for_tool("ask_assistant", 600),
            std::time::Duration::from_secs(45)
        );
        assert_eq!(
            config.tasks.ttl_for_tool("clarify", 600),
            std::time::Duration::from_secs(180)
        );
        assert_eq!(
            config.tasks.ttl_for_tool("ship", 600),
            std::time::Duration::from_secs(600)
        );
        Ok(())
    }

    #[test]
    fn tasks_zero_per_tool_ttl_and_unknown_key_are_rejected() {
        for (toml, expected) in [
            (
                "[tasks]\nask_assistant_ttl_secs = 0\n",
                "tasks.ask_assistant_ttl_secs",
            ),
            ("[tasks]\nclarify_ttl_secs = 0\n", "tasks.clarify_ttl_secs"),
            ("[tasks]\nship_ttl_secs = 0\n", "tasks.ship_ttl_secs"),
        ] {
            let result = parse_with(toml, &no_env);
            assert!(matches!(
                result,
                Err(ConfigError::Invalid { ref name, .. }) if name == expected
            ));
        }
        assert!(matches!(
            parse_with("[tasks]\nbogus = 1\n", &no_env),
            Err(ConfigError::Toml(_))
        ));
    }
}
