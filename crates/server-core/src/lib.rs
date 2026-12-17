//! Scomp Core: a standalone MCP server forwarding questions to an ACP harness.
#![forbid(unsafe_code)]

pub mod config;
mod mcp;

use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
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
    base_workdir: PathBuf,
    harness: Arc<dyn Harness>,
    server: AssistantServer,
    internal_task: ServerTask,
    cancel: CancellationToken,
}

fn resolve_harness_workdir(base_workdir: &Path, raw: Option<&str>) -> Result<PathBuf, RunError> {
    let (_, resolved) =
        scomp_admin_api::resolve_jailed_workdir(base_workdir, raw).map_err(|err| {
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

    let cancel = CancellationToken::new();
    let InternalMcp { url, token, task } = memory::start(store.clone(), cancel.clone()).await?;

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

    let harness: Arc<dyn Harness> = Arc::new(AcpHarness::new(AcpHarnessConfig {
        command: harness_record.command,
        args: harness_record.args,
        env: harness_record.env,
        model: None,
        workdir: harness_workdir,
        turn_timeout: harness_timeout,
        permission_default: harness_permission,
        mcp_servers: vec![HttpMcpServer {
            name: mcp::MEMORY_SERVER_NAME.to_owned(),
            url,
            headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
        }],
    }));
    let server = AssistantServer::new(
        Arc::clone(&harness),
        Arc::from(default_harness_name.as_str()),
        store.clone(),
    );
    Ok(Core {
        store,
        base_workdir: workdir,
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

    let admin_router = scomp_admin_api::router(AdminState::new(
        core.store,
        admin.password_hash,
        core.base_workdir,
    )?);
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

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("scomp-core-{prefix}-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolve_harness_workdir_enforces_jail() {
        let root = TempDirGuard::new("workdir-jail");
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
}
