//! Scomp Core: a standalone MCP server forwarding questions to an ACP harness.
#![forbid(unsafe_code)]

pub mod config;
mod mcp;

use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use scomp_acp_bridge::{AcpHarness, AcpHarnessConfig, Harness, HttpMcpServer};
use scomp_admin_api::{AdminError, AdminState};
use scomp_storage::{Store, StoreError};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use config::{Config, ConfigError};
use mcp::assistant::AssistantServer;
use mcp::auth::require_api_token;
use mcp::memory::{self, InternalMcp};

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
  --default-harness <name>       Set default_harness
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
    harness: Arc<dyn Harness>,
    tasks: Vec<ServerTask>,
}

impl Running {
    /// Stops the harness and every server, waiting up to 5 s for each task.
    pub async fn shutdown(self) {
        self.cancel.cancel();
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
    harness: Arc<dyn Harness>,
    server: AssistantServer,
    internal_task: ServerTask,
    cancel: CancellationToken,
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

    let cancel = CancellationToken::new();
    let InternalMcp { url, token, task } = memory::start(store.clone(), cancel.clone()).await?;

    let harness_config = &config.harnesses[&config.default_harness];
    let harness: Arc<dyn Harness> = Arc::new(AcpHarness::new(AcpHarnessConfig {
        command: harness_config.command.clone(),
        args: harness_config.args.clone(),
        env: harness_config.env.clone(),
        workdir,
        turn_timeout: Duration::from_secs(config.assistant.turn_timeout_secs),
        permission_default: config.assistant.permission_default,
        mcp_servers: vec![HttpMcpServer {
            name: mcp::MEMORY_SERVER_NAME.to_owned(),
            url,
            headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
        }],
    }));
    let server = AssistantServer::new(
        Arc::clone(&harness),
        Arc::from(config.default_harness.as_str()),
        store.clone(),
    );
    Ok(Core {
        store,
        harness,
        server,
        internal_task: task,
        cancel,
    })
}

fn spawn_server(listener: TcpListener, router: Router, cancel: CancellationToken) -> ServerTask {
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
    })
}

/// Starts the Streamable HTTP MCP endpoint and the admin server.
pub async fn start_serve(config: Config) -> Result<Running, RunError> {
    let core = setup(&config).await?;
    let Config { http, admin, .. } = config;

    let server = core.server;
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_allowed_hosts(http.allowed_hosts)
            .with_allowed_origins(http.allowed_origins)
            .enforce_origin_validation()
            .with_cancellation_token(core.cancel.child_token()),
    );
    let mcp_router =
        Router::new()
            .route_service("/mcp", service)
            .layer(axum::middleware::from_fn_with_state(
                core.store.clone(),
                require_api_token,
            ));
    let mcp_listener = TcpListener::bind(http.bind).await?;
    let mcp_addr = mcp_listener.local_addr()?;

    let admin_router = scomp_admin_api::router(AdminState::new(core.store, admin.password_hash)?);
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
    core.harness.shutdown().await;
    await_task(core.internal_task).await;
    outcome
}

#[derive(Debug, Default, PartialEq, Eq)]
struct InitArgs {
    show: bool,
    database: Option<String>,
    default_harness: Option<String>,
    permission_default: Option<String>,
    http_bind: Option<String>,
    admin_bind: Option<String>,
    password_hash_stdin: bool,
}

impl InitArgs {
    fn has_updates(&self) -> bool {
        self.database.is_some()
            || self.default_harness.is_some()
            || self.permission_default.is_some()
            || self.http_bind.is_some()
            || self.admin_bind.is_some()
            || self.password_hash_stdin
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve,
    Stdio,
    HashPassword,
    Init(InitArgs),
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
            "init" if command.is_none() => command = Some(Command::Init(InitArgs::default())),
            "--show" => match &mut command {
                Some(Command::Init(init)) if !init.show && !init.has_updates() => init.show = true,
                _ => return None,
            },
            "--database" => match &mut command {
                Some(Command::Init(init)) if !init.show => {
                    set_unique(&mut init.database, args.next())?;
                }
                _ => return None,
            },
            "--default-harness" => match &mut command {
                Some(Command::Init(init)) if !init.show => {
                    set_unique(&mut init.default_harness, args.next())?;
                }
                _ => return None,
            },
            "--permission-default" => match &mut command {
                Some(Command::Init(init)) if !init.show => {
                    set_unique(&mut init.permission_default, args.next())?;
                }
                _ => return None,
            },
            "--http-bind" => match &mut command {
                Some(Command::Init(init)) if !init.show => {
                    set_unique(&mut init.http_bind, args.next())?;
                }
                _ => return None,
            },
            "--admin-bind" => match &mut command {
                Some(Command::Init(init)) if !init.show => {
                    set_unique(&mut init.admin_bind, args.next())?;
                }
                _ => return None,
            },
            "--password-hash-stdin" => match &mut command {
                Some(Command::Init(init)) if !init.show && !init.password_hash_stdin => {
                    init.password_hash_stdin = true;
                }
                _ => return None,
            },
            _ => return None,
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

fn write_init_summary(
    mut writer: impl Write,
    summary: &config::InitSummary,
) -> Result<(), RunError> {
    writeln!(writer, "exists={}", summary.exists)?;
    writeln!(writer, "database={}", summary.database)?;
    writeln!(writer, "default_harness={}", summary.default_harness)?;
    writeln!(writer, "permission_default={}", summary.permission_default)?;
    writeln!(writer, "http_bind={}", summary.http_bind)?;
    writeln!(writer, "admin_bind={}", summary.admin_bind)?;
    writeln!(writer, "has_password={}", summary.has_password)?;
    for harness in &summary.harnesses {
        writeln!(writer, "harness={}", harness.name)?;
        writeln!(writer, "harness_cmd={}", harness.command)?;
    }
    Ok(())
}

fn execute_init(
    config_path: Option<&PathBuf>,
    init: InitArgs,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), RunError> {
    if init.show {
        let summary = config::inspect_init(config_path.map(PathBuf::as_path), env)?;
        return write_init_summary(std::io::stdout(), &summary);
    }
    let password_hash = if init.password_hash_stdin {
        let Some(hash) = read_trimmed_line(std::io::stdin().lock())? else {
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
    let update = config::InitUpdate {
        database: init.database,
        default_harness: init.default_harness,
        permission_default: init.permission_default,
        http_bind: init.http_bind,
        admin_bind: init.admin_bind,
        password_hash,
    };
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
            parse(&["--config", "c.toml", "init", "--show"]),
            Some(Invocation::Run {
                config: Some(PathBuf::from("c.toml")),
                command: Command::Init(InitArgs {
                    show: true,
                    ..InitArgs::default()
                }),
            })
        );
        assert_eq!(
            parse(&[
                "init",
                "--database",
                "custom/scomp.db",
                "--default-harness",
                "agy",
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
                command: Command::Init(InitArgs {
                    show: false,
                    database: Some("custom/scomp.db".to_owned()),
                    default_harness: Some("agy".to_owned()),
                    permission_default: Some("allow".to_owned()),
                    http_bind: Some("127.0.0.1:9000".to_owned()),
                    admin_bind: Some("127.0.0.1:9001".to_owned()),
                    password_hash_stdin: true,
                }),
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
        assert_eq!(parse(&["init", "--show", "--default-harness", "omp"]), None);
        assert_eq!(parse(&["init", "--default-harness", "omp", "--show"]), None);
        assert_eq!(parse(&["init", "--default-harness"]), None);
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
}
