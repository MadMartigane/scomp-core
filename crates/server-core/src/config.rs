//! Configuration: `scomp.toml` overridden by `SCOMP_*` environment variables.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use scomp_acp_bridge::PermissionDefault;
use serde::Deserialize;

const DEFAULT_CONFIG_FILE: &str = "scomp.toml";
const DEFAULT_DATABASE: &str = "data/scomp.db";
const DEFAULT_HARNESS: &str = "omp";
const DEFAULT_WORKDIR: &str = "assistant";
const DEFAULT_TURN_TIMEOUT_SECS: u64 = 600;
const DEFAULT_HTTP_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787);
const DEFAULT_ADMIN_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8788);
const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// Resolved server configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub database: PathBuf,
    pub default_harness: String,
    pub harnesses: BTreeMap<String, HarnessConfig>,
    pub assistant: AssistantConfig,
    pub http: HttpConfig,
    pub admin: AdminConfig,
}

/// How to start one ACP harness.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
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

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {path}: {source}")]
    Read {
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
    default_harness: Option<String>,
    harnesses: Option<BTreeMap<String, HarnessConfig>>,
    #[serde(default)]
    assistant: RawAssistant,
    #[serde(default)]
    http: RawHttp,
    #[serde(default)]
    admin: RawAdmin,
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

fn builtin_harnesses() -> BTreeMap<String, HarnessConfig> {
    ["omp", "agy"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                HarnessConfig {
                    command: name.to_owned(),
                    args: vec!["acp".to_owned()],
                    env: BTreeMap::new(),
                },
            )
        })
        .collect()
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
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

    let http = HttpConfig {
        bind: parse_env(env, "SCOMP_HTTP_BIND")?
            .or(raw.http.bind)
            .unwrap_or(DEFAULT_HTTP_BIND),
        allowed_hosts: raw.http.allowed_hosts.unwrap_or_else(|| {
            DEFAULT_ALLOWED_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect()
        }),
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

    let default_harness = env("SCOMP_DEFAULT_HARNESS")
        .or(raw.default_harness)
        .unwrap_or_else(|| DEFAULT_HARNESS.to_owned());
    let harnesses = raw.harnesses.unwrap_or_else(builtin_harnesses);
    if !harnesses.contains_key(&default_harness) {
        return Err(invalid(
            "default_harness",
            format!("harness \"{default_harness}\" is not defined in [harnesses]"),
        ));
    }

    Ok(Config {
        database,
        default_harness,
        harnesses,
        assistant: AssistantConfig {
            workdir,
            turn_timeout_secs,
            permission_default,
        },
        http,
        admin,
    })
}

/// Loads the configuration from `path`, `SCOMP_CONFIG` or `./scomp.toml`.
pub fn load(path: Option<&Path>, env: EnvLookup<'_>) -> Result<Config, ConfigError> {
    let cwd = std::env::current_dir().map_err(|source| ConfigError::Read {
        path: PathBuf::from("."),
        source,
    })?;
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

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const BASE: &str = "/base";
    const CWD: &str = "/cwd";

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn parse_with(text: &str, env: EnvLookup<'_>) -> Result<Config, ConfigError> {
        parse(text, Path::new(BASE), Path::new(CWD), env)
    }

    #[test]
    fn defaults_without_file() -> TestResult {
        let config = parse_with("", &no_env)?;
        assert_eq!(config.database, Path::new("/base/data/scomp.db"));
        assert_eq!(config.default_harness, "omp");
        assert_eq!(config.assistant.workdir, Path::new("/base/assistant"));
        assert_eq!(config.assistant.turn_timeout_secs, 600);
        assert_eq!(
            config.assistant.permission_default,
            PermissionDefault::Reject
        );
        assert_eq!(config.http.bind, SocketAddr::from(([127, 0, 0, 1], 8787)));
        assert_eq!(config.http.allowed_hosts, ["localhost", "127.0.0.1", "::1"]);
        assert!(config.http.allowed_origins.is_empty());
        assert_eq!(config.admin.bind, SocketAddr::from(([127, 0, 0, 1], 8788)));
        assert_eq!(config.admin.password_hash, None);
        assert_eq!(config.harnesses.len(), 2);
        assert_eq!(config.harnesses["omp"].command, "omp");
        assert_eq!(config.harnesses["agy"].args, ["acp"]);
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
    fn harness_table_replaces_defaults() -> TestResult {
        let config = parse_with(
            "default_harness = \"mine\"\n[harnesses.mine]\ncommand = \"my-agent\"\n",
            &no_env,
        )?;
        assert_eq!(config.harnesses.len(), 1);
        assert_eq!(config.harnesses["mine"].command, "my-agent");
        assert!(config.harnesses["mine"].args.is_empty());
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
    fn missing_default_harness_is_rejected() {
        let result = parse_with("default_harness = \"nope\"\n", &no_env);
        assert!(matches!(
            result,
            Err(ConfigError::Invalid { ref name, .. }) if name == "default_harness"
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
        let config = parse_with(include_str!("../../../scomp.example.toml"), &no_env)?;
        assert_eq!(config.default_harness, "omp");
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
    fn load_rejects_missing_explicit_file() {
        let result = load(Some(Path::new("/nonexistent/scomp-missing.toml")), &no_env);
        assert!(matches!(result, Err(ConfigError::Read { .. })));
    }
}
