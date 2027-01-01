//! Scomp Core: a standalone MCP server forwarding questions to an ACP harness.
#![forbid(unsafe_code)]

pub mod config;
mod http_security;
mod mcp;
pub mod oauth;
pub(crate) mod util;

use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::middleware;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use scomp_acp_bridge::{AcpHarness, AcpHarnessConfig, Harness, HttpMcpServer};
use scomp_admin_api::{
    AdminError, AdminState,
    history::{self, HistoryState},
};
use scomp_storage::{Store, StoreError};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use config::{Config, ConfigError, OAuthConfig};
use http_security::{HttpSecurity, validate_host_and_origin};
use mcp::assistant::AssistantServer;
use mcp::auth::{McpAuthState, require_mcp_auth};
use mcp::memory::{self, InternalMcp};
use mcp::tasks::TaskRegistry;

const TASK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const AGENTS_FILE: &str = "AGENTS.md";
const LOG_ENV: &str = "SCOMP_LOG";
const CONFIG_FLAG: &str = "--config";
const EXIT_FAILURE: u8 = 1;
const EXIT_USAGE: u8 = 2;
const USAGE: &str = "\
Usage: scomp-core [--config <path>] <command>

Commands:
  serve          Serve MCP over Streamable HTTP and the admin UI
  stdio          Serve MCP over stdio
  hash-password  Read a password on stdin and print its Argon2 hash
  init           Inspect, create or update the configuration file

Init options:
  --show                         Print current configuration summary and exit
  --database <path>              Set database
  --permission-default <policy>  Set assistant.permission_default (reject|allow)
  --http-bind <addr>             Set http.bind
  --admin-bind <addr>            Set admin.bind
  --password-hash-stdin          Read admin.password_hash from stdin
";

/// Errors that stop the server.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("storage error: {0}")]
    Store(#[from] StoreError),
    #[error("admin error: {0}")]
    Admin(#[from] AdminError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("MCP server error: {0}")]
    Mcp(String),
}

type ServerTask = JoinHandle<std::io::Result<()>>;

/// A running `serve` instance.
pub struct Running {
    pub mcp_addr: SocketAddr,
    pub admin_addr: SocketAddr,
    cancel: CancellationToken,
    task_registry: TaskRegistry,
    harness: Arc<dyn Harness>,
    tasks: Vec<ServerTask>,
}

impl Running {
    /// Stops running tasks, the harness, and every server, waiting up to 5 s for each task.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        self.task_registry.shutdown().await;
        self.harness.shutdown().await;
        for task in self.tasks {
            await_task(task).await;
        }
    }
}

async fn await_task(task: ServerTask) {
    match tokio::time::timeout(TASK_SHUTDOWN_TIMEOUT, task).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(error))) => tracing::error!("server task failed: {error}"),
        Ok(Err(error)) => tracing::error!("server task panicked: {error}"),
        Err(_) => tracing::warn!("server task did not stop within the shutdown timeout"),
    }
}

/// Everything both transports share: store, harness, internal MCP server.
struct Core {
    store: Store,
    base_workdir: PathBuf,
    harness_name: Arc<str>,
    harness: Arc<dyn Harness>,
    task_registry: TaskRegistry,
    server: AssistantServer,
    internal_task: ServerTask,
    cancel: CancellationToken,
}

fn resolve_harness_workdir(base_workdir: &Path, raw: Option<&str>) -> Result<PathBuf, RunError> {
    let (_, resolved) =
        scomp_acp_bridge::resolve_jailed_workdir(base_workdir, raw).map_err(|err| {
            ConfigError::Invalid {
                name: "harness.workdir".to_owned(),
                message: err.to_string(),
            }
        })?;
    Ok(resolved)
}

async fn setup(config: &Config) -> Result<Core, RunError> {
    let store = Store::open(&config.database)?;
    let workdir = config
        .assistant
        .workdir
        .canonicalize()
        .map_err(|_| ConfigError::Invalid {
            name: "assistant.workdir".to_owned(),
            message: format!("{} does not exist", config.assistant.workdir.display()),
        })?;
    if !workdir.join(AGENTS_FILE).exists() {
        tracing::warn!("{} has no {AGENTS_FILE}", workdir.display());
    }

    let router_config = store.router_config_get()?;
    let default_harness_name =
        router_config
            .default_harness
            .ok_or_else(|| ConfigError::Invalid {
                name: "router_config.default_harness".to_owned(),
                message: "no default harness configured in SQLite".to_owned(),
            })?;
    let harness_record =
        store
            .harness_get(&default_harness_name)?
            .ok_or_else(|| ConfigError::Invalid {
                name: "router_config.default_harness".to_owned(),
                message: format!("harness \"{default_harness_name}\" not found in SQLite"),
            })?;
    if !harness_record.enabled {
        return Err(ConfigError::Invalid {
            name: "router_config.default_harness".to_owned(),
            message: format!("harness \"{default_harness_name}\" is disabled in SQLite"),
        }
        .into());
    }
    let harness_workdir = resolve_harness_workdir(&workdir, harness_record.workdir.as_deref())?;
    let harness_timeout = Duration::from_secs(
        harness_record
            .turn_timeout_secs
            .unwrap_or(config.assistant.turn_timeout_secs),
    );
    let harness_permission = match harness_record.permission_default {
        Some(scomp_storage::PermissionMode::Allow) => scomp_acp_bridge::PermissionDefault::Allow,
        Some(scomp_storage::PermissionMode::Reject) => scomp_acp_bridge::PermissionDefault::Reject,
        None => config.assistant.permission_default,
    };

    let cancel = CancellationToken::new();
    let InternalMcp { url, token, task } = memory::start(store.clone(), cancel.clone()).await?;
    let harness: Arc<dyn Harness> = Arc::new(AcpHarness::new(AcpHarnessConfig {
        command: harness_record.command,
        args: harness_record.args,
        env: harness_record.env,
        model: harness_record.model,
        workdir: harness_workdir,
        turn_timeout: harness_timeout,
        permission_default: harness_permission,
        mcp_servers: vec![HttpMcpServer {
            name: mcp::MEMORY_SERVER_NAME.to_owned(),
            url,
            headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
        }],
    }));
    let harness_name: Arc<str> = Arc::from(default_harness_name.as_str());
    let task_registry = TaskRegistry::new(harness_timeout.as_secs(), &config.tasks);
    let server = AssistantServer::new(
        Arc::clone(&harness),
        Arc::clone(&harness_name),
        store.clone(),
        task_registry.clone(),
    );
    Ok(Core {
        store,
        base_workdir: workdir,
        harness_name,
        harness,
        task_registry,
        server,
        internal_task: task,
        cancel,
    })
}

fn history_router(state: HistoryState, security: HttpSecurity) -> Router {
    history::router(state)
        .layer(middleware::from_fn(history::no_store))
        .layer(middleware::from_fn_with_state(
            security,
            validate_host_and_origin,
        ))
}

/// Protected MCP assembly: history routes behind the dual auth middleware.
/// Shared by `start_serve` and the history tests (A4a #17).
fn protected_router(
    mcp_router: Router,
    history_state: HistoryState,
    history_security: HttpSecurity,
    auth_state: McpAuthState,
) -> Router {
    mcp_router
        .merge(history_router(history_state, history_security))
        .layer(middleware::from_fn_with_state(auth_state, require_mcp_auth))
}

fn spawn_server(listener: TcpListener, router: Router, cancel: CancellationToken) -> ServerTask {
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
    })
}

/// D17 issuer/resource resolution plus OAuth router assembly, shared by
/// `start_serve` and the integration tests so both exercise the same
/// wiring. Returns the middleware auth info and the public OAuth router
/// (with its own Host/Origin security layer), or `None` when disabled.
fn oauth_parts(
    oauth_config: &OAuthConfig,
    bound_addr: SocketAddr,
    store: &Store,
    admin_state: AdminState,
    allowed_hosts: &[String],
    allowed_origins: &[String],
) -> Result<Option<oauth::OAuthSurfaces>, ConfigError> {
    if !oauth_config.enabled {
        return Ok(None);
    }
    let bind_loopback = config::ip_is_loopback(bound_addr.ip());
    let issuer = match &oauth_config.issuer {
        Some(issuer) => issuer.clone(),
        None if bind_loopback => format!("http://{bound_addr}"),
        None => {
            return Err(ConfigError::Invalid {
                name: "oauth.issuer".to_owned(),
                message: "oauth.issuer is required when oauth.enabled = true and http.bind is not a loopback address".to_owned(),
            });
        }
    };
    let resource = oauth_config
        .resource
        .clone()
        .unwrap_or_else(|| format!("{issuer}/mcp"));
    let state = oauth::OAuthState::new(
        store.clone(),
        issuer.clone(),
        resource.clone(),
        oauth_config,
        admin_state,
    );
    let Some((issuer_origin, issuer_host)) = config::url_origin_and_host(&issuer) else {
        return Err(ConfigError::Invalid {
            name: "oauth.issuer".to_owned(),
            message: "oauth.issuer must be an absolute URL with a valid authority".to_owned(),
        });
    };
    let mut hosts = allowed_hosts.to_vec();
    hosts.push(issuer_host);
    let mut origins = allowed_origins.to_vec();
    origins.push(issuer_origin);
    let router = oauth::router(state).layer(middleware::from_fn_with_state(
        HttpSecurity::new(hosts, origins),
        validate_host_and_origin,
    ));
    Ok(Some(oauth::OAuthSurfaces {
        auth_info: oauth::OAuthAuthInfo { issuer, resource },
        public_router: router,
    }))
}

/// Starts the Streamable HTTP MCP endpoint and the admin server.
pub async fn start_serve(config: Config) -> Result<Running, RunError> {
    let core = setup(&config).await?;
    let Config { http, admin, .. } = config;
    let oauth_config = config.oauth;
    let allowed_hosts = http.allowed_hosts.clone();
    let allowed_origins = http.allowed_origins.clone();
    let history_security = HttpSecurity::new(allowed_hosts.clone(), allowed_origins.clone());

    let server = core.server;
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_allowed_hosts(allowed_hosts.clone())
            .with_allowed_origins(allowed_origins.clone())
            .enforce_origin_validation()
            .with_cancellation_token(core.cancel.child_token()),
    );
    let mcp_store = core.store.clone();
    let history_state = HistoryState::new(
        core.store.clone(),
        Arc::clone(&core.harness_name),
        Arc::clone(&core.harness),
    );
    let mcp_listener = TcpListener::bind(http.bind).await?;
    let mcp_addr = mcp_listener.local_addr()?;

    // One shared AdminState: cloned into the admin router and the OAuth
    // state, so both surfaces share the same session map (Arc<Mutex>).
    let admin_state = AdminState::new(
        core.store.clone(),
        admin.password_hash.clone(),
        core.base_workdir,
    )?
    .with_harness(core.harness_name, Arc::clone(&core.harness))
    .with_active_task_counter(core.task_registry.active_count_handle());
    let admin_router = scomp_admin_api::router(admin_state.clone());

    // D17 issuer resolution + OAuth router assembly (shared with tests).
    let oauth_parts = oauth_parts(
        &oauth_config,
        mcp_addr,
        &core.store,
        admin_state,
        &allowed_hosts,
        &allowed_origins,
    )?;
    // The auth layer applies only to the routes added before it; the OAuth
    // router is merged afterwards so its endpoints stay public (D19).
    let auth_state = McpAuthState {
        store: mcp_store,
        oauth: oauth_parts
            .as_ref()
            .map(|surfaces| surfaces.auth_info.clone()),
    };
    let mcp_router = protected_router(
        Router::new().route_service("/mcp", service),
        history_state,
        history_security,
        auth_state,
    );
    let mcp_router = match oauth_parts {
        Some(surfaces) => surfaces.mount_public(mcp_router),
        None => mcp_router,
    };
    let admin_listener = TcpListener::bind(admin.bind).await?;
    let admin_addr = admin_listener.local_addr()?;

    let tasks = vec![
        core.internal_task,
        spawn_server(mcp_listener, mcp_router, core.cancel.clone()),
        spawn_server(admin_listener, admin_router, core.cancel.clone()),
    ];
    Ok(Running {
        mcp_addr,
        admin_addr,
        cancel: core.cancel,
        task_registry: core.task_registry,
        harness: core.harness,
        tasks,
    })
}

/// Serves MCP over stdin/stdout until stdin closes.
pub async fn run_stdio(config: Config) -> Result<(), RunError> {
    let core = setup(&config).await?;
    let outcome = async {
        let running = core
            .server
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|error| RunError::Mcp(error.to_string()))?;
        running
            .waiting()
            .await
            .map_err(|error| RunError::Mcp(error.to_string()))?;
        Ok(())
    }
    .await;
    core.cancel.cancel();
    core.task_registry.shutdown().await;
    core.harness.shutdown().await;
    await_task(core.internal_task).await;
    outcome
}

#[derive(Debug, Default, PartialEq, Eq)]
struct InitUpdateArgs {
    database: Option<String>,
    permission_default: Option<String>,
    http_bind: Option<String>,
    admin_bind: Option<String>,
    password_hash_stdin: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum InitMode {
    Show,
    Update(InitUpdateArgs),
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve,
    Stdio,
    HashPassword,
    Init(Option<InitMode>),
}

#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Help,
    Version,
    Run {
        config: Option<PathBuf>,
        command: Command,
    },
}

fn set_unique(slot: &mut Option<String>, value: Option<String>) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value?);
    Some(())
}

fn init_update(command: &mut Option<Command>) -> Option<&mut InitUpdateArgs> {
    let Some(Command::Init(mode)) = command else {
        return None;
    };
    let mode = mode.get_or_insert_with(|| InitMode::Update(InitUpdateArgs::default()));
    match mode {
        InitMode::Update(update) => Some(update),
        InitMode::Show => None,
    }
}

fn init_flag_slot<'a>(
    update: &'a mut InitUpdateArgs,
    flag: &str,
) -> Option<&'a mut Option<String>> {
    match flag {
        "--database" => Some(&mut update.database),
        "--permission-default" => Some(&mut update.permission_default),
        "--http-bind" => Some(&mut update.http_bind),
        "--admin-bind" => Some(&mut update.admin_bind),
        _ => None,
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Option<Invocation> {
    let mut args = args.into_iter();
    let mut config = None;
    let mut command = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Invocation::Help),
            "-V" | "--version" => return Some(Invocation::Version),
            CONFIG_FLAG => config = Some(PathBuf::from(args.next()?)),
            "serve" if command.is_none() => command = Some(Command::Serve),
            "stdio" if command.is_none() => command = Some(Command::Stdio),
            "hash-password" if command.is_none() => command = Some(Command::HashPassword),
            "init" if command.is_none() => command = Some(Command::Init(None)),
            "--show" => match &mut command {
                Some(Command::Init(mode @ None)) => *mode = Some(InitMode::Show),
                _ => return None,
            },
            "--password-hash-stdin" => {
                let update = init_update(&mut command)?;
                if update.password_hash_stdin {
                    return None;
                }
                update.password_hash_stdin = true;
            }
            flag => {
                let slot = init_flag_slot(init_update(&mut command)?, flag)?;
                set_unique(slot, args.next())?;
            }
        }
    }
    command.map(|command| Invocation::Run { config, command })
}

fn init_logging() {
    let level = std::env::var(LOG_ENV)
        .ok()
        .and_then(|value| value.parse::<tracing::Level>().ok())
        .unwrap_or(tracing::Level::INFO);
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
}

fn read_trimmed_line(mut reader: impl BufRead) -> Result<Option<String>, std::io::Error> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let trimmed = line.trim_end_matches(['\n', '\r']);
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

fn read_password_from(reader: impl BufRead) -> Result<String, RunError> {
    read_trimmed_line(reader)?.ok_or_else(|| {
        RunError::Admin(AdminError::Hash(
            "the password must not be empty".to_owned(),
        ))
    })
}

fn read_password() -> Result<String, RunError> {
    read_password_from(std::io::stdin().lock())
}

fn reject_newlines(name: &str, value: &str) -> Result<(), RunError> {
    if value.contains(['\n', '\r']) {
        return Err(ConfigError::Invalid {
            name: name.to_owned(),
            message: "must not contain newline characters".to_owned(),
        }
        .into());
    }
    Ok(())
}

fn write_init_summary(
    mut writer: impl Write,
    summary: &config::InitSummary,
) -> Result<(), RunError> {
    reject_newlines("database", &summary.database)?;
    writeln!(writer, "exists={}", summary.exists)?;
    writeln!(writer, "database={}", summary.database)?;
    writeln!(writer, "permission_default={}", summary.permission_default)?;
    writeln!(writer, "http_bind={}", summary.http_bind)?;
    writeln!(writer, "admin_bind={}", summary.admin_bind)?;
    writeln!(writer, "has_password={}", summary.has_password)?;
    Ok(())
}

fn parse_init_field<T>(value: Option<String>, name: &str) -> Result<Option<T>, RunError>
where
    T: std::str::FromStr,
    T::Err: ToString,
{
    value
        .map(|raw| {
            raw.parse().map_err(|error: T::Err| {
                RunError::Config(ConfigError::Invalid {
                    name: name.to_owned(),
                    message: error.to_string(),
                })
            })
        })
        .transpose()
}

fn build_init_update(
    args: InitUpdateArgs,
    stdin: impl BufRead,
) -> Result<config::InitUpdate, RunError> {
    let password_hash = if args.password_hash_stdin {
        let Some(hash) = read_trimmed_line(stdin)?.filter(|hash| !hash.trim().is_empty()) else {
            return Err(ConfigError::Invalid {
                name: "admin.password_hash".to_owned(),
                message: "must not be empty".to_owned(),
            }
            .into());
        };
        Some(hash)
    } else {
        None
    };
    Ok(config::InitUpdate {
        database: args.database,
        permission_default: parse_init_field(
            args.permission_default,
            "assistant.permission_default",
        )?,
        http_bind: parse_init_field(args.http_bind, "http.bind")?,
        admin_bind: parse_init_field(args.admin_bind, "admin.bind")?,
        password_hash,
    })
}

fn execute_init(
    config_path: Option<&PathBuf>,
    mode: Option<InitMode>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), RunError> {
    let args = match mode {
        Some(InitMode::Show) => {
            let summary = config::inspect_init(config_path.map(PathBuf::as_path), env)?;
            return write_init_summary(std::io::stdout(), &summary);
        }
        Some(InitMode::Update(args)) => args,
        None => InitUpdateArgs::default(),
    };
    let update = build_init_update(args, std::io::stdin().lock())?;
    config::apply_init(config_path.map(PathBuf::as_path), &update, env)?;
    Ok(())
}

fn execute(config_path: Option<PathBuf>, command: Command) -> Result<(), RunError> {
    let env = |name: &str| std::env::var(name).ok();
    match command {
        Command::HashPassword => {
            let hash = scomp_admin_api::hash_password(&read_password()?)?;
            writeln!(std::io::stdout(), "{hash}")?;
            return Ok(());
        }
        Command::Init(init) => return execute_init(config_path.as_ref(), init, &env),
        Command::Serve | Command::Stdio => {}
    }
    let config = config::load(config_path.as_deref(), &env)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        match command {
            Command::Serve => {
                let running = start_serve(config).await?;
                tracing::info!("MCP endpoint http://{}/mcp", running.mcp_addr);
                tracing::info!("admin UI http://{}/", running.admin_addr);
                tokio::signal::ctrl_c().await?;
                running.shutdown().await;
                Ok(())
            }
            Command::Stdio => run_stdio(config).await,
            Command::HashPassword | Command::Init(_) => Ok(()),
        }
    })
}

/// Entry point of the `scomp-core` binary.
pub fn main_entry() -> ExitCode {
    let Some(invocation) = parse_args(std::env::args().skip(1)) else {
        let _ = write!(std::io::stderr(), "{USAGE}");
        return ExitCode::from(EXIT_USAGE);
    };
    match invocation {
        Invocation::Help => {
            let _ = write!(std::io::stdout(), "{USAGE}");
            ExitCode::SUCCESS
        }
        Invocation::Version => {
            let _ = writeln!(
                std::io::stdout(),
                "scomp-core {}",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        Invocation::Run { config, command } => {
            init_logging();
            match execute(config, command) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    let _ = writeln!(std::io::stderr(), "scomp-core: error: {error}");
                    ExitCode::from(EXIT_FAILURE)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now_secs;
    use axum::http::StatusCode;
    use axum::http::header::CACHE_CONTROL;
    use axum::response::Response;
    use scomp_acp_bridge::{HarnessError, HarnessStatus, ReplayedItem};

    fn parse(args: &[&str]) -> Option<Invocation> {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parse_args_accepts_commands_and_config_positions() {
        assert_eq!(
            parse(&["serve"]),
            Some(Invocation::Run {
                config: None,
                command: Command::Serve,
            })
        );
        assert_eq!(
            parse(&["stdio"]),
            Some(Invocation::Run {
                config: None,
                command: Command::Stdio,
            })
        );
        assert_eq!(
            parse(&["hash-password"]),
            Some(Invocation::Run {
                config: None,
                command: Command::HashPassword,
            })
        );
        assert_eq!(
            parse(&["--config", "a.toml", "serve"]),
            Some(Invocation::Run {
                config: Some(PathBuf::from("a.toml")),
                command: Command::Serve,
            })
        );
        assert_eq!(
            parse(&["stdio", "--config", "b.toml"]),
            Some(Invocation::Run {
                config: Some(PathBuf::from("b.toml")),
                command: Command::Stdio,
            })
        );
        assert_eq!(
            parse(&["init"]),
            Some(Invocation::Run {
                config: None,
                command: Command::Init(None),
            })
        );
        assert_eq!(
            parse(&["--config", "c.toml", "init", "--show"]),
            Some(Invocation::Run {
                config: Some(PathBuf::from("c.toml")),
                command: Command::Init(Some(InitMode::Show)),
            })
        );
        assert_eq!(
            parse(&[
                "init",
                "--database",
                "custom/scomp.db",
                "--permission-default",
                "allow",
                "--http-bind",
                "127.0.0.1:9000",
                "--admin-bind",
                "127.0.0.1:9001",
                "--password-hash-stdin",
            ]),
            Some(Invocation::Run {
                config: None,
                command: Command::Init(Some(InitMode::Update(InitUpdateArgs {
                    database: Some("custom/scomp.db".to_owned()),
                    permission_default: Some("allow".to_owned()),
                    http_bind: Some("127.0.0.1:9000".to_owned()),
                    admin_bind: Some("127.0.0.1:9001".to_owned()),
                    password_hash_stdin: true,
                }))),
            })
        );
    }

    #[test]
    fn parse_args_handles_help_and_version() {
        assert_eq!(parse(&["-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["-V"]), Some(Invocation::Version));
        assert_eq!(parse(&["--version"]), Some(Invocation::Version));
    }

    #[test]
    fn parse_args_rejects_invalid_combinations() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["unknown"]), None);
        assert_eq!(parse(&["serve", "stdio"]), None);
        assert_eq!(parse(&["serve", "serve"]), None);
        assert_eq!(parse(&["--config"]), None);
        assert_eq!(parse(&["serve", "--config"]), None);
        assert_eq!(parse(&["--show", "init"]), None);
        assert_eq!(parse(&["serve", "--show"]), None);
        assert_eq!(parse(&["serve", "--database", "a"]), None);
        assert_eq!(parse(&["init", "--show", "--show"]), None);
        assert_eq!(parse(&["init", "--show", "--password-hash-stdin"]), None);
        assert_eq!(parse(&["init", "--password-hash-stdin", "--show"]), None);
        assert_eq!(
            parse(&["init", "--password-hash-stdin", "--password-hash-stdin"]),
            None
        );
        assert_eq!(parse(&["init", "--database"]), None);
        assert_eq!(
            parse(&["init", "--http-bind", "a", "--http-bind", "b"]),
            None
        );
    }

    #[test]
    fn read_password_from_trims_newlines_and_rejects_empty() {
        assert_eq!(read_password_from(&b"secret\n"[..]).unwrap(), "secret");
        assert_eq!(read_password_from(&b"secret\r\n"[..]).unwrap(), "secret");
        assert!(matches!(
            read_password_from(&b"\n"[..]),
            Err(RunError::Admin(AdminError::Hash(_)))
        ));
        assert!(matches!(
            read_password_from(&b""[..]),
            Err(RunError::Admin(AdminError::Hash(_)))
        ));
    }

    fn sample_summary() -> config::InitSummary {
        config::InitSummary {
            exists: true,
            database: "data/scomp.db".to_owned(),
            permission_default: scomp_acp_bridge::PermissionDefault::Allow,
            http_bind: SocketAddr::from(([127, 0, 0, 1], 8787)),
            admin_bind: SocketAddr::from(([127, 0, 0, 1], 8788)),
            has_password: true,
        }
    }

    #[test]
    fn write_init_summary_formats_valid_summary() {
        let mut out = Vec::new();
        write_init_summary(&mut out, &sample_summary()).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "\
exists=true
database=data/scomp.db
permission_default=allow
http_bind=127.0.0.1:8787
admin_bind=127.0.0.1:8788
has_password=true
"
        );
    }

    #[test]
    fn write_init_summary_rejects_newlines_in_line_fields() {
        for sep in ["\n", "\r"] {
            let mut db = sample_summary();
            db.database = format!("data/{sep}scomp.db");
            let mut out = Vec::new();
            assert!(matches!(
                write_init_summary(&mut out, &db),
                Err(RunError::Config(ConfigError::Invalid { ref name, .. })) if name == "database"
            ));
            assert!(out.is_empty());
        }
    }

    #[test]
    fn build_init_update_and_execute_init_validate_typed_fields() {
        let update = build_init_update(
            InitUpdateArgs {
                database: Some("custom/scomp.db".to_owned()),
                permission_default: Some("allow".to_owned()),
                http_bind: Some("127.0.0.1:9000".to_owned()),
                admin_bind: Some("127.0.0.1:9001".to_owned()),
                password_hash_stdin: true,
            },
            &b"$argon2id$v=19$m=19456,t=2,p=1$salt$hash\r\n"[..],
        )
        .unwrap();
        assert_eq!(
            update,
            config::InitUpdate {
                database: Some("custom/scomp.db".to_owned()),
                permission_default: Some(scomp_acp_bridge::PermissionDefault::Allow),
                http_bind: Some(SocketAddr::from(([127, 0, 0, 1], 9000))),
                admin_bind: Some(SocketAddr::from(([127, 0, 0, 1], 9001))),
                password_hash: Some("$argon2id$v=19$m=19456,t=2,p=1$salt$hash".to_owned()),
            }
        );

        let no_env = |_: &str| None;
        let bad_perm = execute_init(
            None,
            Some(InitMode::Update(InitUpdateArgs {
                permission_default: Some("maybe".to_owned()),
                ..InitUpdateArgs::default()
            })),
            &no_env,
        );
        assert!(matches!(
            bad_perm,
            Err(RunError::Config(ConfigError::Invalid { ref name, .. }))
                if name == "assistant.permission_default"
        ));

        let bad_http = execute_init(
            None,
            Some(InitMode::Update(InitUpdateArgs {
                http_bind: Some("not-a-socket-addr".to_owned()),
                ..InitUpdateArgs::default()
            })),
            &no_env,
        );
        assert!(matches!(
            bad_http,
            Err(RunError::Config(ConfigError::Invalid { ref name, .. })) if name == "http.bind"
        ));

        let bad_admin = execute_init(
            None,
            Some(InitMode::Update(InitUpdateArgs {
                admin_bind: Some("not-a-socket-addr".to_owned()),
                ..InitUpdateArgs::default()
            })),
            &no_env,
        );
        assert!(matches!(
            bad_admin,
            Err(RunError::Config(ConfigError::Invalid { ref name, .. })) if name == "admin.bind"
        ));

        for bad_stdin in [&b""[..], &b"\n"[..], &b"   \n"[..]] {
            let bad_pw = build_init_update(
                InitUpdateArgs {
                    password_hash_stdin: true,
                    ..InitUpdateArgs::default()
                },
                bad_stdin,
            );
            assert!(matches!(
                bad_pw,
                Err(RunError::Config(ConfigError::Invalid { ref name, .. }))
                    if name == "admin.password_hash"
            ));
        }
    }

    #[test]
    fn resolve_harness_workdir_enforces_jail() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(base.join("sub/agent")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let canonical_base = base.canonicalize().unwrap();

        assert_eq!(
            resolve_harness_workdir(&base, None).unwrap(),
            canonical_base
        );
        assert_eq!(
            resolve_harness_workdir(&base, Some(".")).unwrap(),
            canonical_base
        );
        assert_eq!(
            resolve_harness_workdir(&base, Some("sub/agent")).unwrap(),
            canonical_base.join("sub/agent")
        );

        for invalid in ["/etc", "../outside"] {
            assert!(matches!(
                resolve_harness_workdir(&base, Some(invalid)),
                Err(RunError::Config(ConfigError::Invalid { ref name, .. }))
                    if name == "harness.workdir"
            ));
        }

        #[cfg(unix)]
        {
            let link = base.join("escape_link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            for escape in ["escape_link", "escape_link/nonexistent"] {
                assert!(matches!(
                    resolve_harness_workdir(&base, Some(escape)),
                    Err(RunError::Config(ConfigError::Invalid { ref name, .. }))
                        if name == "harness.workdir"
                ));
            }
        }
    }

    fn setup_test_config(dir: &tempfile::TempDir) -> Config {
        let workdir = dir.path().join("assistant");
        std::fs::create_dir_all(&workdir).unwrap();
        std::fs::write(workdir.join(AGENTS_FILE), "test assistant").unwrap();
        Config {
            database: dir.path().join("scomp.db"),
            assistant: config::AssistantConfig {
                workdir,
                turn_timeout_secs: 60,
                permission_default: scomp_acp_bridge::PermissionDefault::Reject,
            },
            http: config::HttpConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                allowed_hosts: vec!["localhost".to_owned()],
                allowed_origins: Vec::new(),
            },
            admin: config::AdminConfig {
                bind: SocketAddr::from(([127, 0, 0, 1], 0)),
                password_hash: None,
            },
            tasks: config::TasksConfig {
                retention_margin_secs: 300,
                poll_interval_ms: 500,
            },
            oauth: config::OAuthConfig::default(),
        }
    }

    #[tokio::test]
    async fn setup_rejects_invalid_sqlite_harness_before_starting_internal_memory() {
        let missing_default_dir = tempfile::tempdir().unwrap();
        let missing_default = setup_test_config(&missing_default_dir);
        let store = Store::open(&missing_default.database).unwrap();
        let current = store.router_config_get().unwrap();
        store
            .router_config_update(&scomp_storage::RouterConfigInput {
                strategy: current.strategy,
                default_harness: None,
                allow_conversation_reroute: current.allow_conversation_reroute,
                classifier: current.classifier,
                audit: current.audit,
            })
            .unwrap();
        drop(store);
        assert!(matches!(
            setup(&missing_default).await,
            Err(RunError::Config(ConfigError::Invalid { ref name, ref message }))
                if name == "router_config.default_harness" && message.contains("no default harness")
        ));

        let unknown_dir = tempfile::tempdir().unwrap();
        let unknown = setup_test_config(&unknown_dir);
        drop(Store::open(&unknown.database).unwrap());
        let connection = rusqlite::Connection::open(&unknown.database).unwrap();
        connection
            .pragma_update(None, "foreign_keys", "OFF")
            .unwrap();
        connection
            .execute(
                "UPDATE router_config SET default_harness = 'missing' WHERE id = 1",
                [],
            )
            .unwrap();
        drop(connection);
        assert!(matches!(
            setup(&unknown).await,
            Err(RunError::Config(ConfigError::Invalid { ref name, ref message }))
                if name == "router_config.default_harness" && message.contains("not found")
        ));

        let disabled_dir = tempfile::tempdir().unwrap();
        let disabled = setup_test_config(&disabled_dir);
        drop(Store::open(&disabled.database).unwrap());
        let connection = rusqlite::Connection::open(&disabled.database).unwrap();
        connection
            .execute(
                "UPDATE acp_harnesses SET enabled = 0 WHERE name = 'agy'",
                [],
            )
            .unwrap();
        drop(connection);
        assert!(matches!(
            setup(&disabled).await,
            Err(RunError::Config(ConfigError::Invalid { ref name, ref message }))
                if name == "router_config.default_harness" && message.contains("disabled")
        ));
    }

    enum StubLoadResult {
        Ok(scomp_acp_bridge::LoadedSession),
        LoadUnsupported,
        Busy,
        TimedOut(u64),
        LoadTimedOut(u64),
        Protocol(String),
        Spawn(String),
        ReplayTooLarge,
    }

    struct StubHarness(StubLoadResult);

    impl StubHarness {
        fn with_result(result: StubLoadResult) -> Self {
            Self(result)
        }
    }

    impl Harness for StubHarness {
        fn ask<'a>(
            &'a self,
            _turn: scomp_acp_bridge::Turn,
            _progress: tokio::sync::mpsc::UnboundedSender<scomp_acp_bridge::Progress>,
        ) -> scomp_acp_bridge::BoxFuture<'a, Result<scomp_acp_bridge::TurnOutcome, HarnessError>>
        {
            Box::pin(async { Err(HarnessError::Refused) })
        }

        fn load_session<'a>(
            &'a self,
            _session_id: String,
        ) -> scomp_acp_bridge::BoxFuture<'a, Result<scomp_acp_bridge::LoadedSession, HarnessError>>
        {
            let outcome = match &self.0 {
                StubLoadResult::Ok(session) => Ok(session.clone()),
                StubLoadResult::LoadUnsupported => Err(HarnessError::LoadUnsupported),
                StubLoadResult::Busy => Err(HarnessError::Busy),
                StubLoadResult::TimedOut(secs) => Err(HarnessError::TimedOut(*secs)),
                StubLoadResult::LoadTimedOut(secs) => Err(HarnessError::LoadTimedOut(*secs)),
                StubLoadResult::Protocol(msg) => Err(HarnessError::Protocol(msg.clone())),
                StubLoadResult::Spawn(reason) => Err(HarnessError::Spawn {
                    command: "fake".to_owned(),
                    reason: reason.clone(),
                }),
                StubLoadResult::ReplayTooLarge => Err(HarnessError::ReplayTooLarge),
            };
            Box::pin(async move { outcome })
        }

        fn shutdown(&self) -> scomp_acp_bridge::BoxFuture<'_, ()> {
            Box::pin(async {})
        }

        fn status(&self) -> HarnessStatus {
            HarnessStatus {
                spawned: false,
                active_turns: 0,
            }
        }
    }

    fn test_history_app(store: &Store, harness_name: &str, harness: Arc<dyn Harness>) -> Router {
        test_history_app_with_security(
            store,
            harness_name,
            harness,
            vec!["localhost".to_owned()],
            Vec::new(),
        )
    }

    fn test_history_app_with_oauth(
        store: &Store,
        harness_name: &str,
        harness: Arc<dyn Harness>,
        allowed_hosts: Vec<String>,
        allowed_origins: Vec<String>,
        oauth_config: &OAuthConfig,
    ) -> Router {
        let dir = tempfile::tempdir().unwrap();
        let admin_state = AdminState::new(store.clone(), None, dir.path().to_path_buf()).unwrap();
        let parts = oauth_parts(
            oauth_config,
            oauth_bind(),
            store,
            admin_state,
            &allowed_hosts,
            &allowed_origins,
        )
        .unwrap();
        let auth_state = McpAuthState {
            store: store.clone(),
            oauth: parts.as_ref().map(|surfaces| surfaces.auth_info.clone()),
        };
        let app = protected_router(
            Router::new(),
            HistoryState::new(store.clone(), Arc::from(harness_name), harness),
            HttpSecurity::new(allowed_hosts.clone(), allowed_origins.clone()),
            auth_state,
        );
        match parts {
            Some(surfaces) => surfaces.mount_public(app),
            None => app,
        }
    }

    #[tokio::test]
    async fn history_route_accepts_oauth_token() {
        let store = Store::open_in_memory().unwrap();
        let harness: Arc<dyn Harness> = Arc::new(StubHarness::with_result(StubLoadResult::Ok(
            scomp_acp_bridge::LoadedSession {
                session_id: "sess-1".to_owned(),
                items: vec![],
            },
        )));
        let app = test_history_app_with_oauth(
            &store,
            "fake",
            harness,
            vec!["localhost".to_owned()],
            Vec::new(),
            &oauth_enabled_config(),
        );
        store
            .conversation_insert("conv-1", "fake", "sess-1")
            .unwrap();
        // Static Bearer still accepted on history routes.
        let (_, static_token) = store.token_create("history-static").unwrap();
        let response =
            send_history_get(&app, "conv-1", Some(&format!("Bearer {static_token}"))).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_store(&response);
        // OAuth access token bound to the resource is accepted.
        let pair = store
            .oauth_token_issue(
                "client-1",
                OAUTH_RESOURCE,
                "mcp",
                scomp_storage::OAuthTokenTtl {
                    access_secs: 3600,
                    refresh_secs: 2_592_000,
                },
                now_secs(),
            )
            .unwrap();
        let response = send_history_get(
            &app,
            "conv-1",
            Some(&format!("Bearer {}", pair.access_token)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_store(&response);
        // Missing token → 401 with resource_metadata.
        let response = send_history_get(&app, "conv-1", None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        assert!(header.contains("resource_metadata="));
        // Garbage token → 401 with error="invalid_token".
        let response = send_history_get(&app, "conv-1", Some("Bearer garbage")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        assert!(header.contains("error=\"invalid_token\""));
    }

    fn test_history_app_with_security(
        store: &Store,
        harness_name: &str,
        harness: Arc<dyn Harness>,
        allowed_hosts: Vec<String>,
        allowed_origins: Vec<String>,
    ) -> Router {
        test_history_app_with_oauth(
            store,
            harness_name,
            harness,
            allowed_hosts,
            allowed_origins,
            &OAuthConfig::default(),
        )
    }

    async fn send_history_get(app: &Router, conversation_id: &str, auth: Option<&str>) -> Response {
        send_history_request(app, conversation_id, auth, Some("localhost"), None).await
    }

    async fn send_history_request(
        app: &Router,
        conversation_id: &str,
        auth: Option<&str>,
        host: Option<&str>,
        origin: Option<&str>,
    ) -> Response {
        use tower::ServiceExt;

        let mut builder =
            axum::http::Request::builder().uri(format!("/conversations/{conversation_id}/history"));
        if let Some(host) = host {
            builder = builder.header(axum::http::header::HOST, host);
        }
        if let Some(origin) = origin {
            builder = builder.header(axum::http::header::ORIGIN, origin);
        }
        if let Some(auth) = auth {
            builder = builder.header(axum::http::header::AUTHORIZATION, auth);
        }
        app.clone()
            .oneshot(builder.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn assert_no_store(response: &Response) {
        assert_eq!(
            response
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store")
        );
    }

    #[tokio::test]
    async fn history_route_enforces_bearer_auth() {
        let store = Store::open_in_memory().unwrap();
        let (created, token) = store.token_create("history-test").unwrap();
        store
            .conversation_insert("conv-1", "fake", "sess-1")
            .unwrap();
        let app = test_history_app(
            &store,
            "fake",
            Arc::new(StubHarness::with_result(StubLoadResult::Ok(
                scomp_acp_bridge::LoadedSession {
                    session_id: "sess-1".to_owned(),
                    items: vec![],
                },
            ))),
        );

        let auth_header = format!("Bearer {token}");
        for auth in [None, Some("Bearer invalid")] {
            let resp = send_history_get(&app, "conv-1", auth).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok()),
                Some("Bearer")
            );
        }

        let ok = send_history_get(&app, "conv-1", Some(&auth_header)).await;
        assert_eq!(ok.status(), StatusCode::OK);
        assert_no_store(&ok);

        assert!(store.token_revoke(created.id).unwrap());
        let revoked = send_history_get(&app, "conv-1", Some(&auth_header)).await;
        assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            revoked
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );
    }

    #[tokio::test]
    async fn history_route_returns_exact_json_and_no_store() {
        let store = Store::open_in_memory().unwrap();
        let (_, token) = store.token_create("history-ok").unwrap();
        store
            .conversation_insert("conv-1", "fake", "sess-1")
            .unwrap();
        let items = vec![
            ReplayedItem::Message {
                role: scomp_acp_bridge::MessageRole::User,
                text: "hello".to_owned(),
            },
            ReplayedItem::Message {
                role: scomp_acp_bridge::MessageRole::Assistant,
                text: "world".to_owned(),
            },
        ];
        let app = test_history_app(
            &store,
            "fake",
            Arc::new(StubHarness::with_result(StubLoadResult::Ok(
                scomp_acp_bridge::LoadedSession {
                    session_id: "sess-1".to_owned(),
                    items,
                },
            ))),
        );

        let resp = send_history_get(&app, "conv-1", Some(&format!("Bearer {token}"))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_no_store(&resp);
        let body = response_json(resp).await;
        assert_eq!(
            body,
            serde_json::json!({
                "conversation_id": "conv-1",
                "harness": "fake",
                "session_id": "sess-1",
                "items": [
                    { "kind": "message", "role": "user", "text": "hello" },
                    { "kind": "message", "role": "assistant", "text": "world" }
                ]
            })
        );
    }

    #[tokio::test]
    async fn history_route_returns_404_and_409_for_unknown_or_mismatch() {
        let store = Store::open_in_memory().unwrap();
        let (_, token) = store.token_create("history-lookup").unwrap();
        store
            .conversation_insert("conv-other", "other", "sess-2")
            .unwrap();
        let app = test_history_app(
            &store,
            "fake",
            Arc::new(StubHarness::with_result(StubLoadResult::Ok(
                scomp_acp_bridge::LoadedSession {
                    session_id: "sess-2".to_owned(),
                    items: vec![],
                },
            ))),
        );
        let auth = format!("Bearer {token}");

        let missing = send_history_get(&app, "missing", Some(&auth)).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_no_store(&missing);
        assert_eq!(
            response_json(missing).await,
            serde_json::json!({ "error": "conversation not found" })
        );

        let mismatch = send_history_get(&app, "conv-other", Some(&auth)).await;
        assert_eq!(mismatch.status(), StatusCode::CONFLICT);
        assert_no_store(&mismatch);
        let body = response_json(mismatch).await;
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("belongs to harness other, but the active harness is fake")
        );
    }

    #[tokio::test]
    async fn history_route_enforces_host_and_origin() {
        let store = Store::open_in_memory().unwrap();
        let (_, token) = store.token_create("history-security").unwrap();
        store
            .conversation_insert("conv-1", "fake", "sess-1")
            .unwrap();
        let app = test_history_app_with_security(
            &store,
            "fake",
            Arc::new(StubHarness::with_result(StubLoadResult::Ok(
                scomp_acp_bridge::LoadedSession {
                    session_id: "sess-1".to_owned(),
                    items: Vec::new(),
                },
            ))),
            vec!["localhost".to_owned()],
            vec!["https://app.example".to_owned()],
        );
        let auth = format!("Bearer {token}");

        for (host, origin, expected) in [
            (Some("evil.example"), None, StatusCode::FORBIDDEN),
            (None, None, StatusCode::BAD_REQUEST),
            (
                Some("localhost"),
                Some("https://evil.example"),
                StatusCode::FORBIDDEN,
            ),
            (
                Some("localhost"),
                Some("https://app.example"),
                StatusCode::OK,
            ),
            (Some("localhost"), None, StatusCode::OK),
        ] {
            let response = send_history_request(&app, "conv-1", Some(&auth), host, origin).await;
            assert_eq!(response.status(), expected);
        }
    }

    #[tokio::test]
    async fn history_route_maps_harness_errors_with_no_store() {
        let cases = [
            (
                StubLoadResult::LoadUnsupported,
                StatusCode::NOT_IMPLEMENTED,
                HarnessError::LoadUnsupported.to_string(),
            ),
            (
                StubLoadResult::Busy,
                StatusCode::CONFLICT,
                HarnessError::Busy.to_string(),
            ),
            (
                StubLoadResult::TimedOut(12),
                StatusCode::GATEWAY_TIMEOUT,
                HarnessError::TimedOut(12).to_string(),
            ),
            (
                StubLoadResult::LoadTimedOut(12),
                StatusCode::GATEWAY_TIMEOUT,
                HarnessError::LoadTimedOut(12).to_string(),
            ),
            (
                StubLoadResult::Protocol("boom".to_owned()),
                StatusCode::BAD_GATEWAY,
                "harness session loading failed".to_owned(),
            ),
            (
                StubLoadResult::Spawn("secret spawn detail".to_owned()),
                StatusCode::BAD_GATEWAY,
                "harness session loading failed".to_owned(),
            ),
            (
                StubLoadResult::ReplayTooLarge,
                StatusCode::BAD_GATEWAY,
                HarnessError::ReplayTooLarge.to_string(),
            ),
        ];

        for (result, expected_status, expected_message) in cases {
            let store = Store::open_in_memory().unwrap();
            let (_, token) = store.token_create("history-err").unwrap();
            store
                .conversation_insert("conv-1", "fake", "sess-1")
                .unwrap();
            let app = test_history_app(&store, "fake", Arc::new(StubHarness::with_result(result)));

            let resp = send_history_get(&app, "conv-1", Some(&format!("Bearer {token}"))).await;
            assert_eq!(resp.status(), expected_status);
            assert_no_store(&resp);
            assert_eq!(
                response_json(resp).await,
                serde_json::json!({ "error": expected_message })
            );
        }
    }

    const OAUTH_ISSUER: &str = "http://127.0.0.1:8787";
    const OAUTH_RESOURCE: &str = "http://127.0.0.1:8787/mcp";

    fn oauth_enabled_config() -> OAuthConfig {
        OAuthConfig {
            enabled: true,
            issuer: Some(OAUTH_ISSUER.to_owned()),
            ..OAuthConfig::default()
        }
    }

    fn oauth_bind() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 8787))
    }

    /// Builds the app through the same `oauth_parts` assembly `start_serve`
    /// uses (D17 included), with a stub `/mcp` route behind the real auth
    /// middleware.
    fn test_mcp_app(store: &Store, oauth_config: &OAuthConfig) -> Router {
        let dir = tempfile::tempdir().unwrap();
        let admin_state = AdminState::new(store.clone(), None, dir.path().to_path_buf()).unwrap();
        let parts = oauth_parts(
            oauth_config,
            oauth_bind(),
            store,
            admin_state,
            &["localhost".to_owned()],
            &[],
        )
        .unwrap();
        let auth_state = McpAuthState {
            store: store.clone(),
            oauth: parts.as_ref().map(|surfaces| surfaces.auth_info.clone()),
        };
        let app = Router::new()
            .route("/mcp", axum::routing::post(|| async { StatusCode::OK }))
            .layer(middleware::from_fn_with_state(auth_state, require_mcp_auth));
        match parts {
            Some(surfaces) => surfaces.mount_public(app),
            None => app,
        }
    }

    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        app.clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn oauth_enabled_mcp_401_carries_resource_metadata() {
        let store = Store::open_in_memory().unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        assert_eq!(
            header,
            "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\""
        );
    }

    #[tokio::test]
    async fn oauth_enabled_accepts_static_and_oauth_tokens() {
        let store = Store::open_in_memory().unwrap();
        let (_, static_token) = store.token_create("static").unwrap();
        let pair = store
            .oauth_token_issue(
                "client-1",
                OAUTH_RESOURCE,
                "mcp",
                scomp_storage::OAuthTokenTtl {
                    access_secs: 3600,
                    refresh_secs: 2_592_000,
                },
                now_secs(),
            )
            .unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        let auth = format!("Bearer {static_token}");
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let auth = format!("Bearer {}", pair.access_token);
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        // The OAuth access token is also accepted on history routes.
        let harness: Arc<dyn Harness> = Arc::new(StubHarness(StubLoadResult::ReplayTooLarge));
        let history_app = history_router(
            HistoryState::new(store.clone(), Arc::from("fake"), harness),
            HttpSecurity::new(vec!["localhost".to_owned()], Vec::new()),
        )
        .layer(middleware::from_fn_with_state(
            McpAuthState {
                store: store.clone(),
                oauth: Some(oauth::OAuthAuthInfo {
                    issuer: OAUTH_ISSUER.to_owned(),
                    resource: OAUTH_RESOURCE.to_owned(),
                }),
            },
            require_mcp_auth,
        ));
        let auth = format!("Bearer {}", pair.access_token);
        let response = send_history_get(&history_app, "conv-1", Some(&auth)).await;
        assert_ne!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn oauth_enabled_rejects_wrong_resource_and_garbage_tokens() {
        let store = Store::open_in_memory().unwrap();
        let pair = store
            .oauth_token_issue(
                "client-1",
                "http://other.test/mcp",
                "mcp",
                scomp_storage::OAuthTokenTtl {
                    access_secs: 3600,
                    refresh_secs: 2_592_000,
                },
                now_secs(),
            )
            .unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        for token in [pair.access_token, "garbage".to_owned()] {
            let auth = format!("Bearer {token}");
            let response = request(
                &app,
                "POST",
                "/mcp",
                &[("host", "localhost"), ("authorization", &auth)],
                Body::empty(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap();
            assert!(header.contains("error=\"invalid_token\""));
        }
    }

    #[tokio::test]
    async fn oauth_endpoints_are_public_without_bearer() {
        let store = Store::open_in_memory().unwrap();
        store
            .oauth_client_insert(&scomp_storage::OAuthClientInput {
                client_id: "client-1".to_owned(),
                name: "Test client".to_owned(),
                redirect_uris: vec!["https://a.test/cb".to_owned()],
                token_endpoint_auth_method: "none".to_owned(),
            })
            .unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        for uri in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
        ] {
            let response = request(&app, "GET", uri, &[("host", "localhost")], Body::empty()).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
        }
        let response = request(
            &app,
            "POST",
            "/oauth/register",
            &[("host", "localhost"), ("content-type", "application/json")],
            Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = request(
            &app,
            "GET",
            "/oauth/authorize?response_type=code&client_id=client-1&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_challenge=abc&code_challenge_method=S256",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = request(
            &app,
            "POST",
            "/oauth/token",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn oauth_security_rejects_foreign_host_and_origin() {
        let store = Store::open_in_memory().unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        let response = request(
            &app,
            "GET",
            "/.well-known/oauth-protected-resource",
            &[("host", "evil.test")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = request(
            &app,
            "POST",
            "/oauth/register",
            &[
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("origin", "http://evil.test"),
            ],
            Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        // Same-issuer Origin passes the augmented allowlist.
        let response = request(
            &app,
            "POST",
            "/oauth/register",
            &[
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("origin", OAUTH_ISSUER),
            ],
            Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn oauth_disabled_mode_is_legacy() {
        let store = Store::open_in_memory().unwrap();
        let (_, static_token) = store.token_create("static").unwrap();
        let app = test_mcp_app(&store, &OAuthConfig::default());
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()[axum::http::header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap(),
            "Bearer"
        );
        let auth = format!("Bearer {static_token}");
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        // OAuth routes are not merged while disabled: the request falls
        // through to the router fallback, which the auth layer (pre-existing
        // behavior, unchanged) answers with the legacy bare `Bearer` 401.
        let response = request(
            &app,
            "GET",
            "/.well-known/oauth-protected-resource",
            &[("host", "localhost")],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()[axum::http::header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn oauth_enabled_rejects_expired_token() {
        let store = Store::open_in_memory().unwrap();
        // Issued in the past with a 1 h TTL: already expired at verify time.
        let pair = store
            .oauth_token_issue(
                "client-1",
                OAUTH_RESOURCE,
                "mcp",
                scomp_storage::OAuthTokenTtl {
                    access_secs: 3600,
                    refresh_secs: 2_592_000,
                },
                now_secs() - 7200,
            )
            .unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        let auth = format!("Bearer {}", pair.access_token);
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn oauth_enabled_rejects_revoked_token() {
        let store = Store::open_in_memory().unwrap();
        let pair = store
            .oauth_token_issue(
                "client-1",
                OAUTH_RESOURCE,
                "mcp",
                scomp_storage::OAuthTokenTtl {
                    access_secs: 3600,
                    refresh_secs: 2_592_000,
                },
                now_secs(),
            )
            .unwrap();
        store.oauth_family_revoke(&pair.family_id).unwrap();
        let app = test_mcp_app(&store, &oauth_enabled_config());
        let auth = format!("Bearer {}", pair.access_token);
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
