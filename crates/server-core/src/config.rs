//! Configuration: `scomp.toml` overridden by `SCOMP_*` environment variables.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use scomp_acp_bridge::PermissionDefault;
use serde::Deserialize;

const DEFAULT_CONFIG_FILE: &str = "scomp.toml";
const DEFAULT_DATABASE: &str = "data/scomp.db";
const DEFAULT_WORKDIR: &str = "workspace";
/// Global absolute cap for a turn or a session load, in seconds. Also the
/// basis of the default async-task retention TTL (cap + retention margin).
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 3600;
/// Global idle timeout: maximum silence between signs of life from the
/// harness (routed session updates or replayed items) before a turn or a
/// session load is cancelled. Must not exceed the turn cap.
const DEFAULT_TURN_IDLE_TIMEOUT_SECS: u64 = 600;
const DEFAULT_TASK_RETENTION_MARGIN_SECS: u64 = 300;
const DEFAULT_TASK_POLL_INTERVAL_MS: u64 = 500;
const DEFAULT_HTTP_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787);
const DEFAULT_ADMIN_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8788);
const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const DEFAULT_OAUTH_ACCESS_TOKEN_TTL_SECS: u64 = 3600;
const DEFAULT_OAUTH_REFRESH_TOKEN_TTL_SECS: u64 = 2_592_000;
const DEFAULT_OAUTH_AUTHORIZATION_CODE_TTL_SECS: u64 = 600;
const EXAMPLE_CONFIG: &str = include_str!("../../../scomp.example.toml");
#[cfg(test)]
const DEPLOY_EXAMPLE_CONFIG: &str = include_str!("../../../deploy/scomp.toml.example");

/// Resolved cold-bootstrap server configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub database: PathBuf,
    pub assistant: AssistantConfig,
    pub tasks: TasksConfig,
    pub http: HttpConfig,
    pub admin: AdminConfig,
    pub oauth: OAuthConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksConfig {
    pub retention_margin_secs: u64,
    pub poll_interval_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssistantConfig {
    pub workdir: PathBuf,
    /// Absolute turn/session-load cap in seconds (global default 3600).
    pub turn_timeout_secs: u64,
    /// Idle timeout in seconds (global default 600); rearmed on every sign of
    /// life and always clamped to `turn_timeout_secs`.
    pub turn_idle_timeout_secs: u64,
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

/// Native OAuth 2.1 authorization server settings (opt-in, D13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthConfig {
    pub enabled: bool,
    pub issuer: Option<String>,
    pub resource: Option<String>,
    pub access_token_ttl_secs: u64,
    pub refresh_token_ttl_secs: u64,
    pub authorization_code_ttl_secs: u64,
    pub clients: Vec<PreregisteredClient>,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: None,
            resource: None,
            access_token_ttl_secs: DEFAULT_OAUTH_ACCESS_TOKEN_TTL_SECS,
            refresh_token_ttl_secs: DEFAULT_OAUTH_REFRESH_TOKEN_TTL_SECS,
            authorization_code_ttl_secs: DEFAULT_OAUTH_AUTHORIZATION_CODE_TTL_SECS,
            clients: Vec::new(),
        }
    }
}

/// A preregistered OAuth client from a `[[oauth.clients]]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreregisteredClient {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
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
    #[serde(default)]
    oauth: RawOAuth,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTasks {
    retention_margin_secs: Option<u64>,
    poll_interval_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAssistant {
    workdir: Option<PathBuf>,
    turn_timeout_secs: Option<u64>,
    turn_idle_timeout_secs: Option<u64>,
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

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawOAuth {
    enabled: Option<bool>,
    issuer: Option<String>,
    resource: Option<String>,
    access_token_ttl_secs: Option<u64>,
    refresh_token_ttl_secs: Option<u64>,
    authorization_code_ttl_secs: Option<u64>,
    #[serde(default)]
    clients: Vec<RawPreregisteredClient>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPreregisteredClient {
    client_id: String,
    name: String,
    redirect_uris: Vec<String>,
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

/// Loopback check shared by URL hosts and bind addresses: 127.0.0.0/8 and ::1.
pub(crate) fn ip_is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

/// Loopback host check for URL validation: `localhost`, 127.0.0.0/8 and ::1.
fn host_is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(ip_is_loopback)
}

/// Role of an OAuth URL for role-specific validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OAuthUrlKind {
    Issuer,
    Resource,
    RedirectUri,
}

fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// Splits an absolute URL into `(scheme, authority, host)`. Rejects ASCII
/// control/whitespace chars, backslashes, `@` userinfo, malformed IPv6
/// literals, trailing junk after `]`, and invalid ports.
fn split_absolute_url(value: &str) -> Option<(&str, &str, &str)> {
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\')
    {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let (addr, after) = bracketed.split_once(']')?;
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        if !after.is_empty() {
            let port = after.strip_prefix(':')?;
            if !valid_port(port) {
                return None;
            }
        }
        addr
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.is_empty() || !valid_port(port) {
            return None;
        }
        host
    } else {
        authority
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, authority, host))
}

/// Splits an absolute HTTP(S) URL into its origin (`scheme://authority`)
/// and authority (preserving explicit ports and IPv6 brackets). Returns
/// `None` for missing or malformed authority/host.
pub(crate) fn url_origin_and_host(value: &str) -> Option<(String, String)> {
    let (scheme, authority, _host) = split_absolute_url(value)?;
    Some((format!("{scheme}://{authority}"), authority.to_owned()))
}

/// Checks an OAuth URL (issuer, resource, or redirect URI) without wrapping
/// the error message in a [`ConfigError`].
pub(crate) fn check_oauth_url(value: &str, kind: OAuthUrlKind) -> Result<(), &'static str> {
    let Some((scheme, _authority, host)) = split_absolute_url(value) else {
        return Err("must be an absolute URL");
    };
    if value.contains('#') {
        return Err("must not contain a fragment");
    }
    if kind == OAuthUrlKind::Issuer {
        if value.contains('?') {
            return Err("must not contain a query string");
        }
        if value.ends_with('/') {
            return Err("must not have a trailing slash");
        }
    }
    if scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    if scheme.eq_ignore_ascii_case("http") {
        if host_is_loopback(host) {
            return Ok(());
        }
        return Err("http is only allowed for loopback hosts");
    }
    Err("scheme must be https or http")
}

/// Validates an OAuth URL (issuer, resource, or redirect URI): an absolute URL
/// with scheme `https`, or `http` restricted to loopback hosts, enforcing
/// role-specific fragment/query/trailing-slash constraints.
pub(crate) fn validate_oauth_url(
    value: &str,
    name: &str,
    kind: OAuthUrlKind,
) -> Result<(), ConfigError> {
    check_oauth_url(value, kind).map_err(|message| invalid(name, message))
}

fn bounded_u64(name: &str, value: u64, min: u64, max: u64) -> Result<u64, ConfigError> {
    if value < min {
        return Err(invalid(name, format!("must be at least {min}")));
    }
    if value > max {
        return Err(invalid(name, format!("must be at most {max}")));
    }
    Ok(value)
}

fn parse_oauth_config(
    raw: RawOAuth,
    http_bind: SocketAddr,
    env: EnvLookup<'_>,
) -> Result<OAuthConfig, ConfigError> {
    let enabled = parse_env(env, "SCOMP_OAUTH_ENABLED")?
        .or(raw.enabled)
        .unwrap_or(false);
    let issuer = env("SCOMP_OAUTH_ISSUER")
        .or(raw.issuer)
        .filter(|issuer| !issuer.is_empty());
    let resource = env("SCOMP_OAUTH_RESOURCE")
        .or(raw.resource)
        .filter(|resource| !resource.is_empty());
    if let Some(issuer) = &issuer {
        validate_oauth_url(issuer, "oauth.issuer", OAuthUrlKind::Issuer)?;
    }
    if let Some(resource) = &resource {
        validate_oauth_url(resource, "oauth.resource", OAuthUrlKind::Resource)?;
    }
    let access_token_ttl_secs = bounded_u64(
        "oauth.access_token_ttl_secs",
        raw.access_token_ttl_secs
            .unwrap_or(DEFAULT_OAUTH_ACCESS_TOKEN_TTL_SECS),
        60,
        86_400,
    )?;
    let refresh_token_ttl_secs = bounded_u64(
        "oauth.refresh_token_ttl_secs",
        raw.refresh_token_ttl_secs
            .unwrap_or(DEFAULT_OAUTH_REFRESH_TOKEN_TTL_SECS),
        3_600,
        31_536_000,
    )?;
    let authorization_code_ttl_secs = bounded_u64(
        "oauth.authorization_code_ttl_secs",
        raw.authorization_code_ttl_secs
            .unwrap_or(DEFAULT_OAUTH_AUTHORIZATION_CODE_TTL_SECS),
        60,
        3_600,
    )?;
    let mut clients = Vec::with_capacity(raw.clients.len());
    let mut seen_client_ids = HashSet::new();
    for client in raw.clients {
        if client.client_id.is_empty() {
            return Err(invalid("oauth.clients.client_id", "must not be empty"));
        }
        if !seen_client_ids.insert(client.client_id.clone()) {
            return Err(invalid(
                "oauth.clients.client_id",
                format!("duplicate client_id {:?}", client.client_id),
            ));
        }
        if client.redirect_uris.is_empty() {
            return Err(invalid("oauth.clients.redirect_uris", "must not be empty"));
        }
        for uri in &client.redirect_uris {
            validate_oauth_url(
                uri,
                "oauth.clients.redirect_uris",
                OAuthUrlKind::RedirectUri,
            )?;
        }
        clients.push(PreregisteredClient {
            client_id: client.client_id,
            name: client.name,
            redirect_uris: client.redirect_uris,
        });
    }
    if enabled && issuer.is_none() && !ip_is_loopback(http_bind.ip()) {
        return Err(invalid(
            "oauth.issuer",
            "required when oauth.enabled = true and http.bind is not a loopback address",
        ));
    }
    Ok(OAuthConfig {
        enabled,
        issuer,
        resource,
        access_token_ttl_secs,
        refresh_token_ttl_secs,
        authorization_code_ttl_secs,
        clients,
    })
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
    let turn_timeout_secs = bounded_u64(
        "assistant.turn_timeout_secs",
        turn_timeout_secs,
        1,
        scomp_storage::MAX_TTL_SECS,
    )?;
    let turn_idle_timeout_secs = parse_env(env, "SCOMP_TURN_IDLE_TIMEOUT_SECS")?
        .or(raw.assistant.turn_idle_timeout_secs)
        .unwrap_or(DEFAULT_TURN_IDLE_TIMEOUT_SECS);
    let turn_idle_timeout_secs = bounded_u64(
        "assistant.turn_idle_timeout_secs",
        turn_idle_timeout_secs,
        1,
        scomp_storage::MAX_TTL_SECS,
    )?;
    if turn_idle_timeout_secs > turn_timeout_secs {
        return Err(invalid(
            "assistant.turn_idle_timeout_secs",
            format!("must be at most assistant.turn_timeout_secs ({turn_timeout_secs})"),
        ));
    }
    let permission_default = parse_env(env, "SCOMP_PERMISSION_DEFAULT")?
        .or(raw.assistant.permission_default)
        .unwrap_or_default();

    let retention_margin_secs = parse_env(env, "SCOMP_TASK_RETENTION_MARGIN_SECS")?
        .or(raw.tasks.retention_margin_secs)
        .unwrap_or(DEFAULT_TASK_RETENTION_MARGIN_SECS);
    let retention_margin_secs = bounded_u64(
        "tasks.retention_margin_secs",
        retention_margin_secs,
        0,
        scomp_storage::MAX_TTL_SECS,
    )?;
    let poll_interval_ms = parse_env(env, "SCOMP_TASK_POLL_INTERVAL_MS")?
        .or(raw.tasks.poll_interval_ms)
        .unwrap_or(DEFAULT_TASK_POLL_INTERVAL_MS);
    if poll_interval_ms < 1 {
        return Err(invalid("tasks.poll_interval_ms", "must be at least 1"));
    }
    let tasks = TasksConfig {
        retention_margin_secs,
        poll_interval_ms,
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

    let oauth = parse_oauth_config(raw.oauth, http.bind, env)?;

    Ok(Config {
        database,
        assistant: AssistantConfig {
            workdir,
            turn_timeout_secs,
            turn_idle_timeout_secs,
            permission_default,
        },
        tasks,
        http,
        admin,
        oauth,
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
        assert_eq!(config.assistant.turn_timeout_secs, 3600);
        assert_eq!(config.assistant.turn_idle_timeout_secs, 600);
        assert_eq!(
            config.assistant.permission_default,
            PermissionDefault::Reject
        );
        assert_eq!(config.tasks.retention_margin_secs, 300);
        assert_eq!(config.tasks.poll_interval_ms, 500);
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
            "SCOMP_TURN_IDLE_TIMEOUT_SECS" => Some("4".to_owned()),
            "SCOMP_PERMISSION_DEFAULT" => Some("allow".to_owned()),
            "SCOMP_DATABASE" => Some("rel.db".to_owned()),
            "SCOMP_HTTP_ALLOWED_ORIGINS" => Some("http://a.test, ,http://b.test".to_owned()),
            _ => None,
        };
        let config = parse_with(
            "database = \"file.db\"\n[http]\nbind = \"127.0.0.1:1\"\n[assistant]\nturn_timeout_secs = 9\nturn_idle_timeout_secs = 8\n",
            &env,
        )?;
        assert_eq!(config.http.bind, SocketAddr::from(([127, 0, 0, 1], 9000)));
        assert_eq!(config.assistant.turn_timeout_secs, 5);
        assert_eq!(config.assistant.turn_idle_timeout_secs, 4);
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
        assert_eq!(config.assistant.turn_timeout_secs, 3600);
        assert_eq!(config.assistant.turn_idle_timeout_secs, 600);
        assert_eq!(config.tasks.retention_margin_secs, 300);
        assert_eq!(config.tasks.poll_interval_ms, 500);
        assert!(!config.oauth.enabled);
        assert_eq!(config.oauth.access_token_ttl_secs, 3600);

        let deploy = parse_with(DEPLOY_EXAMPLE_CONFIG, &no_env)?;
        assert!(!deploy.oauth.enabled);
        assert_eq!(deploy.oauth.refresh_token_ttl_secs, 2_592_000);
        assert_eq!(deploy.assistant.turn_timeout_secs, 3600);
        assert_eq!(deploy.assistant.turn_idle_timeout_secs, 600);
        Ok(())
    }

    #[test]
    fn tasks_config_toml_and_env_overrides() -> TestResult {
        let from_toml = parse_with(
            "[tasks]\nretention_margin_secs = 120\npoll_interval_ms = 250\n",
            &no_env,
        )?;
        assert_eq!(from_toml.tasks.retention_margin_secs, 120);
        assert_eq!(from_toml.tasks.poll_interval_ms, 250);

        let env = |name: &str| match name {
            "SCOMP_TASK_RETENTION_MARGIN_SECS" => Some("45".to_owned()),
            "SCOMP_TASK_POLL_INTERVAL_MS" => Some("100".to_owned()),
            _ => None,
        };
        let overridden = parse_with(
            "[tasks]\nretention_margin_secs = 120\npoll_interval_ms = 250\n",
            &env,
        )?;
        assert_eq!(overridden.tasks.retention_margin_secs, 45);
        assert_eq!(overridden.tasks.poll_interval_ms, 100);
        Ok(())
    }

    #[test]
    fn zero_task_poll_interval_is_rejected() {
        let result = parse_with("[tasks]\npoll_interval_ms = 0\n", &no_env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "tasks.poll_interval_ms"
        ));
    }

    #[test]
    fn unknown_tasks_key_is_rejected() {
        assert!(matches!(
            parse_with("[tasks]\nunknown_key = 1\n", &no_env),
            Err(ConfigError::Toml(_))
        ));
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
    fn turn_idle_timeout_toml_and_env_overrides() -> TestResult {
        let from_toml = parse_with("[assistant]\nturn_idle_timeout_secs = 120\n", &no_env)?;
        assert_eq!(from_toml.assistant.turn_idle_timeout_secs, 120);

        let env = |name: &str| match name {
            "SCOMP_TURN_IDLE_TIMEOUT_SECS" => Some("45".to_owned()),
            _ => None,
        };
        let overridden = parse_with("[assistant]\nturn_idle_timeout_secs = 120\n", &env)?;
        assert_eq!(overridden.assistant.turn_idle_timeout_secs, 45);
        Ok(())
    }

    #[test]
    fn turn_idle_timeout_validation() -> TestResult {
        // Zero and values above the storage TTL ceiling are rejected by the
        // range bounds with the exact pinned messages; the upper bound fires
        // before cross-validation, so the message proves which rule fired.
        for (value, expected) in [
            (0, "must be at least 1".to_owned()),
            (
                scomp_storage::MAX_TTL_SECS + 1,
                format!("must be at most {}", scomp_storage::MAX_TTL_SECS),
            ),
        ] {
            let result = parse_with(
                &format!("[assistant]\nturn_idle_timeout_secs = {value}\n"),
                &no_env,
            );
            assert!(
                matches!(result, Err(ConfigError::Invalid { ref name, ref message })
                    if name == "assistant.turn_idle_timeout_secs" && message == &expected),
                "turn_idle_timeout_secs = {value} must be rejected with message {expected:?}"
            );
        }
        // The idle timeout must not exceed the turn cap, whatever its source.
        let result = parse_with(
            "[assistant]\nturn_timeout_secs = 10\nturn_idle_timeout_secs = 20\n",
            &no_env,
        );
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "assistant.turn_idle_timeout_secs"
        ));
        let env = |name: &str| match name {
            "SCOMP_TURN_TIMEOUT_SECS" => Some("5".to_owned()),
            _ => None,
        };
        let result = parse_with("[assistant]\nturn_idle_timeout_secs = 9\n", &env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "assistant.turn_idle_timeout_secs"
        ));
        // Boundary: an idle timeout equal to the cap is accepted.
        let config = parse_with(
            "[assistant]\nturn_timeout_secs = 10\nturn_idle_timeout_secs = 10\n",
            &no_env,
        )?;
        assert_eq!(config.assistant.turn_idle_timeout_secs, 10);
        Ok(())
    }

    #[test]
    fn legacy_cap_only_config_is_rejected_with_pinned_message() {
        // A legacy config that sets only the cap (no idle key, no env override)
        // resolves the idle default 600 > cap 300 and is rejected at the global
        // level with the exact cross-validation message.
        let result = parse_with("[assistant]\nturn_timeout_secs = 300\n", &no_env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, ref message })
                if name == "assistant.turn_idle_timeout_secs"
                    && message == "must be at most assistant.turn_timeout_secs (300)"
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
turn_idle_timeout_secs = 60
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
        assert_eq!(reparsed.assistant.turn_idle_timeout_secs, 60);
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
    fn oauth_defaults_when_section_absent() -> TestResult {
        let config = parse_with("", &no_env)?;
        assert!(!config.oauth.enabled);
        assert_eq!(config.oauth.issuer, None);
        assert_eq!(config.oauth.resource, None);
        assert_eq!(config.oauth.access_token_ttl_secs, 3600);
        assert_eq!(config.oauth.refresh_token_ttl_secs, 2_592_000);
        assert_eq!(config.oauth.authorization_code_ttl_secs, 600);
        assert!(config.oauth.clients.is_empty());
        Ok(())
    }

    #[test]
    fn oauth_unknown_key_is_rejected() {
        assert!(matches!(
            parse_with("[oauth]\nbogus = 1\n", &no_env),
            Err(ConfigError::Toml(_))
        ));
        assert!(matches!(
            parse_with(
                "[[oauth.clients]]\nclient_id = \"a\"\nname = \"a\"\nredirect_uris = [\"https://a.test/cb\"]\nbogus = 1\n",
                &no_env,
            ),
            Err(ConfigError::Toml(_))
        ));
    }

    #[test]
    fn oauth_issuer_validation() -> TestResult {
        let config = parse_with(
            "[oauth]\nissuer = \"https://scomp.baudchon.net\"\n",
            &no_env,
        )?;
        assert_eq!(
            config.oauth.issuer.as_deref(),
            Some("https://scomp.baudchon.net")
        );

        for issuer in [
            "http://127.0.0.1:8787",
            "http://localhost:8787",
            "http://[::1]:8787",
        ] {
            let config = parse_with(&format!("[oauth]\nissuer = \"{issuer}\"\n"), &no_env)?;
            assert_eq!(config.oauth.issuer.as_deref(), Some(issuer));
        }

        for issuer in [
            "http://example.com",
            "ftp://example.com",
            "scomp.baudchon.net",
            "https://",
        ] {
            let result = parse_with(&format!("[oauth]\nissuer = \"{issuer}\"\n"), &no_env);
            assert!(
                matches!(result, Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.issuer"),
                "issuer {issuer} must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn oauth_enabled_without_issuer_requires_loopback_bind() -> TestResult {
        let config = parse_with("[oauth]\nenabled = true\n", &no_env)?;
        assert!(config.oauth.enabled);
        assert_eq!(config.oauth.issuer, None);

        let result = parse_with(
            "[oauth]\nenabled = true\n[http]\nbind = \"0.0.0.0:8787\"\n",
            &no_env,
        );
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.issuer"
        ));

        let config = parse_with(
            "[oauth]\nenabled = true\nissuer = \"https://scomp.baudchon.net\"\n[http]\nbind = \"0.0.0.0:8787\"\n",
            &no_env,
        )?;
        assert!(config.oauth.enabled);
        Ok(())
    }

    #[test]
    fn oauth_ttl_bounds_enforced() -> TestResult {
        for (key, value, expected) in [
            ("access_token_ttl_secs", "30", "oauth.access_token_ttl_secs"),
            (
                "access_token_ttl_secs",
                "90000",
                "oauth.access_token_ttl_secs",
            ),
            (
                "authorization_code_ttl_secs",
                "30",
                "oauth.authorization_code_ttl_secs",
            ),
            (
                "authorization_code_ttl_secs",
                "7200",
                "oauth.authorization_code_ttl_secs",
            ),
            (
                "refresh_token_ttl_secs",
                "100",
                "oauth.refresh_token_ttl_secs",
            ),
            (
                "refresh_token_ttl_secs",
                "40000000",
                "oauth.refresh_token_ttl_secs",
            ),
        ] {
            let result = parse_with(&format!("[oauth]\n{key} = {value}\n"), &no_env);
            assert!(
                matches!(result, Err(ConfigError::Invalid { name: ref n, .. }) if n == expected),
                "{key} = {value} must be rejected"
            );
        }

        let config = parse_with(
            "[oauth]\naccess_token_ttl_secs = 60\nauthorization_code_ttl_secs = 3600\nrefresh_token_ttl_secs = 3600\n",
            &no_env,
        )?;
        assert_eq!(config.oauth.access_token_ttl_secs, 60);
        assert_eq!(config.oauth.authorization_code_ttl_secs, 3600);
        assert_eq!(config.oauth.refresh_token_ttl_secs, 3600);

        let config = parse_with(
            "[oauth]\naccess_token_ttl_secs = 86400\nauthorization_code_ttl_secs = 60\nrefresh_token_ttl_secs = 31536000\n",
            &no_env,
        )?;
        assert_eq!(config.oauth.access_token_ttl_secs, 86400);
        assert_eq!(config.oauth.authorization_code_ttl_secs, 60);
        assert_eq!(config.oauth.refresh_token_ttl_secs, 31_536_000);
        Ok(())
    }

    #[test]
    fn oauth_preregistered_clients() -> TestResult {
        let config = parse_with(
            "[[oauth.clients]]\nclient_id = \"gemini-web\"\nname = \"Gemini web\"\nredirect_uris = [\"https://oauth-redirect.googleusercontent.com/r/abc\"]\n[[oauth.clients]]\nclient_id = \"gemini-cli\"\nname = \"Gemini CLI\"\nredirect_uris = [\"http://127.0.0.1:1234/callback\", \"https://cli.example.com/cb\"]\n",
            &no_env,
        )?;
        assert_eq!(config.oauth.clients.len(), 2);
        assert_eq!(config.oauth.clients[0].client_id, "gemini-web");
        assert_eq!(config.oauth.clients[0].name, "Gemini web");
        assert_eq!(
            config.oauth.clients[0].redirect_uris,
            ["https://oauth-redirect.googleusercontent.com/r/abc"]
        );
        assert_eq!(config.oauth.clients[1].client_id, "gemini-cli");
        assert_eq!(config.oauth.clients[1].redirect_uris.len(), 2);

        let duplicate = parse_with(
            "[[oauth.clients]]\nclient_id = \"a\"\nname = \"a\"\nredirect_uris = [\"https://a.test/cb\"]\n[[oauth.clients]]\nclient_id = \"a\"\nname = \"b\"\nredirect_uris = [\"https://b.test/cb\"]\n",
            &no_env,
        );
        assert!(matches!(
            duplicate,
            Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.clients.client_id"
        ));

        let empty_id = parse_with(
            "[[oauth.clients]]\nclient_id = \"\"\nname = \"a\"\nredirect_uris = [\"https://a.test/cb\"]\n",
            &no_env,
        );
        assert!(matches!(
            empty_id,
            Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.clients.client_id"
        ));

        let empty_uris = parse_with(
            "[[oauth.clients]]\nclient_id = \"a\"\nname = \"a\"\nredirect_uris = []\n",
            &no_env,
        );
        assert!(matches!(
            empty_uris,
            Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.clients.redirect_uris"
        ));

        for uri in ["ftp://a.test/cb", "http://a.test/cb"] {
            let result = parse_with(
                &format!(
                    "[[oauth.clients]]\nclient_id = \"a\"\nname = \"a\"\nredirect_uris = [\"{uri}\"]\n"
                ),
                &no_env,
            );
            assert!(
                matches!(result, Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.clients.redirect_uris"),
                "redirect URI {uri} must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn oauth_env_overrides() -> TestResult {
        let env = |name: &str| match name {
            "SCOMP_OAUTH_ENABLED" => Some("true".to_owned()),
            "SCOMP_OAUTH_ISSUER" => Some("https://env.example.com".to_owned()),
            "SCOMP_OAUTH_RESOURCE" => Some("https://env.example.com/mcp".to_owned()),
            _ => None,
        };
        let config = parse_with(
            "[oauth]\nenabled = false\nissuer = \"https://file.example.com\"\n",
            &env,
        )?;
        assert!(config.oauth.enabled);
        assert_eq!(
            config.oauth.issuer.as_deref(),
            Some("https://env.example.com")
        );
        assert_eq!(
            config.oauth.resource.as_deref(),
            Some("https://env.example.com/mcp")
        );

        let env = |name: &str| match name {
            "SCOMP_OAUTH_ENABLED" => Some("yes".to_owned()),
            _ => None,
        };
        let result = parse_with("", &env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "SCOMP_OAUTH_ENABLED"
        ));
        Ok(())
    }

    #[test]
    fn oauth_resource_validation() -> TestResult {
        for resource in ["mcp", "http://example.com/mcp", "ftp://example.com"] {
            let result = parse_with(&format!("[oauth]\nresource = \"{resource}\"\n"), &no_env);
            assert!(
                matches!(result, Err(ConfigError::Invalid { ref name, .. }) if name == "oauth.resource"),
                "resource {resource} must be rejected"
            );
        }
        for resource in [
            "https://scomp.baudchon.net/mcp",
            "http://127.0.0.1:8787/mcp",
        ] {
            let config = parse_with(&format!("[oauth]\nresource = \"{resource}\"\n"), &no_env)?;
            assert_eq!(config.oauth.resource.as_deref(), Some(resource));
        }
        let config = parse_with("", &no_env)?;
        assert_eq!(config.oauth.resource, None);
        Ok(())
    }

    #[test]
    fn url_origin_and_host_parses_and_rejects() {
        assert_eq!(
            url_origin_and_host("https://scomp.baudchon.net"),
            Some((
                "https://scomp.baudchon.net".to_owned(),
                "scomp.baudchon.net".to_owned()
            ))
        );
        assert_eq!(
            url_origin_and_host("http://127.0.0.1:8787/mcp"),
            Some((
                "http://127.0.0.1:8787".to_owned(),
                "127.0.0.1:8787".to_owned()
            ))
        );
        assert_eq!(
            url_origin_and_host("http://[::1]:8787"),
            Some(("http://[::1]:8787".to_owned(), "[::1]:8787".to_owned()))
        );
        assert_eq!(url_origin_and_host("not-a-url"), None);
        assert_eq!(url_origin_and_host("https://"), None);
        assert_eq!(url_origin_and_host("http://evil.com\\@127.0.0.1/"), None);
        assert_eq!(url_origin_and_host("http://user:pass@127.0.0.1/"), None);
        assert_eq!(url_origin_and_host("http://127.0.0.1:99999/"), None);
        assert_eq!(url_origin_and_host("http://127.0.0.1:0/"), None);
        assert_eq!(url_origin_and_host("http://[::1]junk/"), None);
        assert_eq!(url_origin_and_host("http://[not-ipv6]:8787/"), None);
        assert_eq!(url_origin_and_host("http://127.0.0.1\n/"), None);
    }

    #[test]
    fn validate_oauth_url_enforces_role_rules() {
        assert!(
            validate_oauth_url("https://scomp.example", "issuer", OAuthUrlKind::Issuer).is_ok()
        );
        assert!(
            validate_oauth_url(
                "http://LOCALHOST:8080/cb",
                "redirect_uri",
                OAuthUrlKind::RedirectUri
            )
            .is_ok()
        );
        assert!(
            validate_oauth_url("https://scomp.example/", "issuer", OAuthUrlKind::Issuer).is_err()
        );
        assert!(
            validate_oauth_url("https://scomp.example?a=1", "issuer", OAuthUrlKind::Issuer)
                .is_err()
        );
        assert!(
            validate_oauth_url("https://scomp.example#f", "issuer", OAuthUrlKind::Issuer).is_err()
        );
        assert!(
            validate_oauth_url(
                "https://scomp.example/mcp#f",
                "resource",
                OAuthUrlKind::Resource
            )
            .is_err()
        );
        assert!(
            validate_oauth_url(
                "https://client.example/cb?next=1",
                "redirect_uri",
                OAuthUrlKind::RedirectUri
            )
            .is_ok()
        );
        assert!(
            validate_oauth_url(
                "https://client.example/cb#f",
                "redirect_uri",
                OAuthUrlKind::RedirectUri
            )
            .is_err()
        );
    }
}
