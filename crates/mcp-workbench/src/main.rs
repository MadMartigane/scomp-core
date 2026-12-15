//! CLI entrypoint for `scomp-mcp-workbench`.

#![forbid(unsafe_code)]

use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use scomp_core::config;
use scomp_mcp_workbench::mcp_client::{ask_http, ask_stdio, probe_http_auth};
use scomp_mcp_workbench::model::{
    AuthProbeRequest, DEFAULT_WORKBENCH_BIND, ScenarioId, TargetMode, TransportMode,
    WorkbenchConfig, WorkbenchError, WorkbenchEvent,
};
use scomp_mcp_workbench::sandbox::resolve_scomp_core;
use scomp_mcp_workbench::scenarios::{self, ScenarioContext};
use scomp_mcp_workbench::web;
use tokio::sync::{broadcast, oneshot};

const LOG_ENV: &str = "SCOMP_LOG";
const EXIT_FAILURE: u8 = 1;
const EXIT_USAGE: u8 = 2;

const USAGE: &str = "\
Usage: scomp-mcp-workbench <command> [options]

Commands:
  serve       Start the dev MCP Client Simulator web UI
  ask         Send a single ask_assistant turn over HTTP or stdio
  verify      Run automated MCP end-to-end verification scenarios
  probe-auth  Probe HTTP Bearer token, Origin, and Host enforcement

Serve options:
  --bind <addr>            Bind address (default: 127.0.0.1:8790)
  --config <path>          Path to scomp.toml
  --mcp-url <url>          Real Server (scomp-core) MCP URL
  --admin-url <url>        Real Server (scomp-core) Admin URL
  --sandbox-fake           Auto-start Fake Agent (fake-acp-agent) server
  --fake-agent <path>      Path to fake-acp-agent binary
  --scomp-core <path>      Path to scomp-core binary

Ask options:
  --transport <http|stdio> MCP transport (default: http)
  --mcp-url <url>          Scomp Core MCP URL (http transport)
  --token <bearer>         Bearer token (http transport)
  --config <path>          Path to scomp.toml
  --conversation-id <id>   Resume an existing conversation ID
  --timeout <secs>         Turn timeout in seconds
  <question>               Question to send to ask_assistant

Verify options:
  [all|<scenario-id>]      Scenario to run (default: all)
  --target <sandbox|external>
                           Target mode: sandbox (Fake Agent) or external (Real Server) (default: sandbox)
  --config <path>          Path to scomp.toml
  --mcp-url <url>          Real Server (scomp-core) MCP URL
  --token <bearer>         Bearer token for Real Server (external) target
  --fake-agent <path>      Path to fake-acp-agent binary
  --scomp-core <path>      Path to scomp-core binary
  --json                   Print JSON report array to stdout

Probe-auth options:
  --mcp-url <url>          Scomp Core MCP URL (required)
  --token <bearer>         Valid Bearer token to verify 200 OK
  --revoked-token <bearer> Revoked Bearer token to verify 401
  --origin <origin>        Untrusted Origin header to probe
  --host <host>            Untrusted Host header to probe

General options:
  -h, --help               Print this help message
  -V, --version            Print version information
";

#[derive(Debug, PartialEq, Eq)]
struct ServeArgs {
    bind: SocketAddr,
    config: Option<PathBuf>,
    mcp_url: Option<String>,
    admin_url: Option<String>,
    sandbox_fake: bool,
    fake_agent: Option<PathBuf>,
    scomp_core: Option<PathBuf>,
}

impl Default for ServeArgs {
    fn default() -> Self {
        Self {
            bind: DEFAULT_WORKBENCH_BIND,
            config: None,
            mcp_url: None,
            admin_url: None,
            sandbox_fake: false,
            fake_agent: None,
            scomp_core: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Default)]
struct AskArgs {
    transport: TransportMode,
    mcp_url: Option<String>,
    token: Option<String>,
    config: Option<PathBuf>,
    conversation_id: Option<String>,
    timeout_secs: Option<u64>,
    question: String,
}

#[derive(Debug, PartialEq, Eq, Default)]
struct VerifyArgs {
    scenario: Option<ScenarioId>,
    target: TargetMode,
    config: Option<PathBuf>,
    mcp_url: Option<String>,
    token: Option<String>,
    fake_agent: Option<PathBuf>,
    scomp_core: Option<PathBuf>,
    json: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ProbeAuthArgs {
    mcp_url: String,
    token: Option<String>,
    revoked_token: Option<String>,
    origin: Option<String>,
    host: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve(ServeArgs),
    Ask(AskArgs),
    Verify(VerifyArgs),
    ProbeAuth(ProbeAuthArgs),
}

#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Help,
    Version,
    Run(Command),
}

fn set_unique<T>(slot: &mut Option<T>, value: T) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value);
    Some(())
}

fn next_non_empty(args: &mut impl Iterator<Item = String>) -> Option<String> {
    let val = args.next()?;
    if val.is_empty() { None } else { Some(val) }
}

fn parse_transport(raw: &str) -> Option<TransportMode> {
    match raw {
        "http" => Some(TransportMode::Http),
        "stdio" => Some(TransportMode::Stdio),
        _ => None,
    }
}

fn parse_target(raw: &str) -> Option<TargetMode> {
    match raw {
        "sandbox" => Some(TargetMode::Sandbox),
        "external" => Some(TargetMode::External),
        _ => None,
    }
}

fn parse_serve_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut args = args;
    let mut bind = None;
    let mut config = None;
    let mut mcp_url = None;
    let mut admin_url = None;
    let mut sandbox_fake = false;
    let mut fake_agent = None;
    let mut scomp_core = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Invocation::Help),
            "-V" | "--version" => return Some(Invocation::Version),
            "--bind" => {
                let raw = next_non_empty(&mut args)?;
                let addr: SocketAddr = raw.parse().ok()?;
                set_unique(&mut bind, addr)?;
            }
            "--config" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut config, PathBuf::from(raw))?;
            }
            "--mcp-url" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut mcp_url, raw)?;
            }
            "--admin-url" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut admin_url, raw)?;
            }
            "--sandbox-fake" => {
                if sandbox_fake {
                    return None;
                }
                sandbox_fake = true;
            }
            "--fake-agent" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut fake_agent, PathBuf::from(raw))?;
            }
            "--scomp-core" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut scomp_core, PathBuf::from(raw))?;
            }
            _ => return None,
        }
    }

    Some(Invocation::Run(Command::Serve(ServeArgs {
        bind: bind.unwrap_or(DEFAULT_WORKBENCH_BIND),
        config,
        mcp_url,
        admin_url,
        sandbox_fake,
        fake_agent,
        scomp_core,
    })))
}

fn parse_ask_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut args = args;
    let mut transport = None;
    let mut mcp_url = None;
    let mut token = None;
    let mut config = None;
    let mut conversation_id = None;
    let mut timeout_secs = None;
    let mut question = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Invocation::Help),
            "-V" | "--version" => return Some(Invocation::Version),
            "--transport" => {
                let raw = next_non_empty(&mut args)?;
                let mode = parse_transport(&raw)?;
                set_unique(&mut transport, mode)?;
            }
            "--mcp-url" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut mcp_url, raw)?;
            }
            "--token" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut token, raw)?;
            }
            "--config" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut config, PathBuf::from(raw))?;
            }
            "--conversation-id" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut conversation_id, raw)?;
            }
            "--timeout" => {
                let raw = next_non_empty(&mut args)?;
                let secs: u64 = raw.parse().ok()?;
                if secs == 0 {
                    return None;
                }
                set_unique(&mut timeout_secs, secs)?;
            }
            "--" => {
                let raw = args.next()?;
                if raw.trim().is_empty() || args.next().is_some() {
                    return None;
                }
                set_unique(&mut question, raw)?;
                break;
            }
            flag if flag.starts_with('-') => return None,
            positional => {
                if positional.trim().is_empty() {
                    return None;
                }
                set_unique(&mut question, positional.to_owned())?;
            }
        }
    }

    let question = question?;
    Some(Invocation::Run(Command::Ask(AskArgs {
        transport: transport.unwrap_or(TransportMode::Http),
        mcp_url,
        token,
        config,
        conversation_id,
        timeout_secs,
        question,
    })))
}

fn parse_verify_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut args = args;
    let mut scenario_slot: Option<Option<ScenarioId>> = None;
    let mut target = None;
    let mut config = None;
    let mut mcp_url = None;
    let mut token = None;
    let mut fake_agent = None;
    let mut scomp_core = None;
    let mut json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Invocation::Help),
            "-V" | "--version" => return Some(Invocation::Version),
            "--target" => {
                let raw = next_non_empty(&mut args)?;
                let mode = parse_target(&raw)?;
                set_unique(&mut target, mode)?;
            }
            "--config" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut config, PathBuf::from(raw))?;
            }
            "--mcp-url" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut mcp_url, raw)?;
            }
            "--token" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut token, raw)?;
            }
            "--fake-agent" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut fake_agent, PathBuf::from(raw))?;
            }
            "--scomp-core" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut scomp_core, PathBuf::from(raw))?;
            }
            "--json" => {
                if json {
                    return None;
                }
                json = true;
            }
            flag if flag.starts_with('-') => return None,
            "all" => set_unique(&mut scenario_slot, None)?,
            raw => {
                let id = ScenarioId::from_str(raw).ok()?;
                set_unique(&mut scenario_slot, Some(id))?;
            }
        }
    }

    Some(Invocation::Run(Command::Verify(VerifyArgs {
        scenario: scenario_slot.flatten(),
        target: target.unwrap_or(TargetMode::Sandbox),
        config,
        mcp_url,
        token,
        fake_agent,
        scomp_core,
        json,
    })))
}

fn parse_probe_auth_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut args = args;
    let mut mcp_url = None;
    let mut token = None;
    let mut revoked_token = None;
    let mut origin = None;
    let mut host = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Invocation::Help),
            "-V" | "--version" => return Some(Invocation::Version),
            "--mcp-url" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut mcp_url, raw)?;
            }
            "--token" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut token, raw)?;
            }
            "--revoked-token" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut revoked_token, raw)?;
            }
            "--origin" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut origin, raw)?;
            }
            "--host" => {
                let raw = next_non_empty(&mut args)?;
                set_unique(&mut host, raw)?;
            }
            _ => return None,
        }
    }

    let mcp_url = mcp_url?;
    if mcp_url.trim().is_empty() {
        return None;
    }

    Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
        mcp_url,
        token,
        revoked_token,
        origin,
        host,
    })))
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Option<Invocation> {
    let mut args = args.into_iter();
    let first = args.next()?;
    match first.as_str() {
        "-h" | "--help" => Some(Invocation::Help),
        "-V" | "--version" => Some(Invocation::Version),
        "serve" => parse_serve_args(args),
        "ask" => parse_ask_args(args),
        "verify" => parse_verify_args(args),
        "probe-auth" => parse_probe_auth_args(args),
        _ => None,
    }
}

fn init_logging(default_level: tracing::Level) {
    let level = std::env::var(LOG_ENV)
        .ok()
        .and_then(|value| value.parse::<tracing::Level>().ok())
        .unwrap_or(default_level);
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level)
        .with_ansi(std::io::stderr().is_terminal())
        .try_init();
}

fn resolve_http_mcp_url(
    explicit: Option<&str>,
    config_path: Option<&PathBuf>,
) -> Result<String, WorkbenchError> {
    if let Some(url) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(url.to_owned());
    }
    let cfg = config::load(config_path.map(PathBuf::as_path), &|key| {
        std::env::var(key).ok()
    })
    .map_err(|err| WorkbenchError::Config(format!("failed to load scomp config: {err}")))?;
    Ok(format!("http://{}/mcp", cfg.http.bind))
}

fn resolve_stdio_config_path(config_path: Option<PathBuf>) -> Result<PathBuf, WorkbenchError> {
    if let Some(path) = config_path {
        if path.is_file() {
            return Ok(path);
        }
        return Err(WorkbenchError::Config(format!(
            "config file not found: {}",
            path.display()
        )));
    }
    let default_path = PathBuf::from("scomp.toml");
    if default_path.is_file() {
        return Ok(default_path);
    }
    Err(WorkbenchError::Config(
        "no --config provided and ./scomp.toml does not exist".to_owned(),
    ))
}

fn print_progress_event(event: &WorkbenchEvent) {
    if let WorkbenchEvent::Progress(ev) = event {
        let total_suffix = ev.total.map(|t| format!("/{t:.0}")).unwrap_or_default();
        let msg = ev.message.as_deref().unwrap_or("");
        let _ = writeln!(
            std::io::stderr(),
            "[progress] {:.0}{total_suffix} {msg}",
            ev.progress
        );
    }
}

async fn run_serve(args: ServeArgs) -> Result<ExitCode, WorkbenchError> {
    let config = WorkbenchConfig {
        bind: args.bind,
        config_path: args.config,
        mcp_url: args.mcp_url,
        admin_url: args.admin_url,
        fake_agent_bin: args.fake_agent,
        scomp_core_bin: args.scomp_core,
        auto_start_sandbox: args.sandbox_fake,
    };
    web::serve(config).await?;
    Ok(ExitCode::SUCCESS)
}

async fn run_ask(args: AskArgs) -> Result<ExitCode, WorkbenchError> {
    let timeout = args.timeout_secs.map(Duration::from_secs);
    let (tx, mut rx) = broadcast::channel::<WorkbenchEvent>(64);
    let (done_tx, mut done_rx) = oneshot::channel::<()>();

    let printer = tokio::spawn(async move {
        loop {
            tokio::select! {
                recv = rx.recv() => {
                    match recv {
                        Ok(event) => print_progress_event(&event),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = &mut done_rx => {
                    while let Ok(event) = rx.try_recv() {
                        print_progress_event(&event);
                    }
                    break;
                }
            }
        }
    });

    let response = match args.transport {
        TransportMode::Http => {
            let mcp_url = resolve_http_mcp_url(args.mcp_url.as_deref(), args.config.as_ref())?;
            ask_http(
                &mcp_url,
                args.token.as_deref(),
                "cli-ask",
                &args.question,
                args.conversation_id.as_deref(),
                timeout,
                None,
                Some(tx),
            )
            .await
        }
        TransportMode::Stdio => {
            let scomp_core_bin =
                resolve_scomp_core(&WorkbenchConfig::default()).ok_or_else(|| {
                    WorkbenchError::Config(
                        "scomp-core binary not found; build scomp-core or set SCOMP_WORKBENCH_SCOMP_CORE"
                            .to_owned(),
                    )
                })?;
            let config_path = resolve_stdio_config_path(args.config)?;
            ask_stdio(
                &scomp_core_bin,
                &config_path,
                "cli-ask",
                &args.question,
                args.conversation_id.as_deref(),
                timeout,
                None,
                Some(tx),
            )
            .await
        }
    };

    let _ = done_tx.send(());
    let _ = printer.await;

    let resp = response?;
    if !resp.ok {
        let err_msg = resp
            .error
            .unwrap_or_else(|| "ask_assistant returned an error".to_owned());
        return Err(WorkbenchError::Mcp(err_msg));
    }

    let payload = serde_json::json!({
        "answer": resp.answer,
        "conversation_id": resp.conversation_id,
        "duration_ms": resp.duration_ms,
        "progress_count": resp.progress.len(),
    });
    let encoded = serde_json::to_string_pretty(&payload)
        .map_err(|err| WorkbenchError::InvalidInput(format!("failed to serialize JSON: {err}")))?;
    let _ = writeln!(std::io::stdout(), "{encoded}");
    Ok(ExitCode::SUCCESS)
}

async fn run_verify(args: VerifyArgs) -> Result<ExitCode, WorkbenchError> {
    let ctx = ScenarioContext {
        target: args.target,
        mcp_url: args.mcp_url,
        bearer_token: args.token,
        config_path: args.config,
        fake_agent_bin: args.fake_agent,
        scomp_core_bin: args.scomp_core,
        broadcaster: None,
    };

    let reports = match args.scenario {
        Some(id) => vec![scenarios::run_scenario(id, &ctx).await],
        None => scenarios::run_all(&ctx).await,
    };

    let all_passed = reports.iter().all(|r| r.passed);
    if args.json {
        let encoded = serde_json::to_string_pretty(&reports).map_err(|err| {
            WorkbenchError::InvalidInput(format!("failed to serialize JSON: {err}"))
        })?;
        let _ = writeln!(std::io::stdout(), "{encoded}");
    } else {
        let table = scenarios::format_reports_table(&reports);
        let _ = writeln!(std::io::stdout(), "{table}");
    }

    if all_passed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(EXIT_FAILURE))
    }
}

async fn run_probe_auth(args: ProbeAuthArgs) -> Result<ExitCode, WorkbenchError> {
    let req = AuthProbeRequest {
        mcp_url: args.mcp_url,
        valid_token: args.token,
        revoked_token: args.revoked_token,
        custom_origin: args.origin,
        custom_host: args.host,
    };
    let resp = probe_http_auth(&req).await?;
    for case in &resp.cases {
        let badge = if case.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            std::io::stdout(),
            "[{badge}] {} (expected {}, got {}) - {}",
            case.label,
            case.expected_status,
            case.actual_status,
            case.detail
        );
    }

    if resp.all_passed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(EXIT_FAILURE))
    }
}

async fn execute(command: Command) -> Result<ExitCode, WorkbenchError> {
    match command {
        Command::Serve(args) => run_serve(args).await,
        Command::Ask(args) => run_ask(args).await,
        Command::Verify(args) => run_verify(args).await,
        Command::ProbeAuth(args) => run_probe_auth(args).await,
    }
}

fn main() -> ExitCode {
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
                "scomp-mcp-workbench {}",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        Invocation::Run(command) => {
            let default_level = match command {
                Command::Serve(_) => tracing::Level::INFO,
                Command::Ask(_) | Command::Verify(_) | Command::ProbeAuth(_) => {
                    tracing::Level::WARN
                }
            };
            init_logging(default_level);

            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "scomp-mcp-workbench: failed to start async runtime: {err}"
                    );
                    return ExitCode::from(EXIT_FAILURE);
                }
            };

            match runtime.block_on(execute(command)) {
                Ok(code) => code,
                Err(err) => {
                    let _ = writeln!(std::io::stderr(), "scomp-mcp-workbench: error: {err}");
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
    fn parse_help_and_version() {
        assert_eq!(parse(&["-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["serve", "--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["ask", "-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["verify", "--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["probe-auth", "-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["-V"]), Some(Invocation::Version));
        assert_eq!(parse(&["--version"]), Some(Invocation::Version));
    }

    #[test]
    fn parse_serve_defaults_and_flags() {
        assert_eq!(
            parse(&["serve"]),
            Some(Invocation::Run(Command::Serve(ServeArgs::default())))
        );

        assert_eq!(
            parse(&[
                "serve",
                "--bind",
                "127.0.0.1:9900",
                "--config",
                "/tmp/scomp.toml",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--admin-url",
                "http://127.0.0.1:8081",
                "--sandbox-fake",
                "--fake-agent",
                "/tmp/fake-acp-agent",
                "--scomp-core",
                "/tmp/scomp-core",
            ]),
            Some(Invocation::Run(Command::Serve(ServeArgs {
                bind: SocketAddr::from(([127, 0, 0, 1], 9900)),
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                admin_url: Some("http://127.0.0.1:8081".to_owned()),
                sandbox_fake: true,
                fake_agent: Some(PathBuf::from("/tmp/fake-acp-agent")),
                scomp_core: Some(PathBuf::from("/tmp/scomp-core")),
            })))
        );
    }

    #[test]
    fn parse_ask_defaults_and_flags() {
        assert_eq!(
            parse(&["ask", "hello world"]),
            Some(Invocation::Run(Command::Ask(AskArgs {
                transport: TransportMode::Http,
                question: "hello world".to_owned(),
                ..AskArgs::default()
            })))
        );

        assert_eq!(
            parse(&[
                "ask",
                "--transport",
                "stdio",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "secret-token",
                "--config",
                "/tmp/scomp.toml",
                "--conversation-id",
                "conv-123",
                "--timeout",
                "45",
                "--",
                "-leading-dash-question",
            ]),
            Some(Invocation::Run(Command::Ask(AskArgs {
                transport: TransportMode::Stdio,
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                token: Some("secret-token".to_owned()),
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                conversation_id: Some("conv-123".to_owned()),
                timeout_secs: Some(45),
                question: "-leading-dash-question".to_owned(),
            })))
        );
    }

    #[test]
    fn parse_verify_defaults_and_flags() {
        assert_eq!(
            parse(&["verify"]),
            Some(Invocation::Run(Command::Verify(VerifyArgs::default())))
        );

        assert_eq!(
            parse(&["verify", "all", "--target", "external", "--json"]),
            Some(Invocation::Run(Command::Verify(VerifyArgs {
                scenario: None,
                target: TargetMode::External,
                json: true,
                ..VerifyArgs::default()
            })))
        );

        assert_eq!(
            parse(&[
                "verify",
                "tools-contract",
                "--target",
                "sandbox",
                "--config",
                "/tmp/scomp.toml",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "tok",
                "--fake-agent",
                "/tmp/fake",
                "--scomp-core",
                "/tmp/core",
            ]),
            Some(Invocation::Run(Command::Verify(VerifyArgs {
                scenario: Some(ScenarioId::ToolsContract),
                target: TargetMode::Sandbox,
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                token: Some("tok".to_owned()),
                fake_agent: Some(PathBuf::from("/tmp/fake")),
                scomp_core: Some(PathBuf::from("/tmp/core")),
                json: false,
            })))
        );
    }

    #[test]
    fn parse_probe_auth_flags() {
        assert_eq!(
            parse(&["probe-auth", "--mcp-url", "http://127.0.0.1:8080/mcp"]),
            Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
                mcp_url: "http://127.0.0.1:8080/mcp".to_owned(),
                token: None,
                revoked_token: None,
                origin: None,
                host: None,
            })))
        );

        assert_eq!(
            parse(&[
                "probe-auth",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "valid",
                "--revoked-token",
                "revoked",
                "--origin",
                "http://evil.example",
                "--host",
                "evil.example",
            ]),
            Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
                mcp_url: "http://127.0.0.1:8080/mcp".to_owned(),
                token: Some("valid".to_owned()),
                revoked_token: Some("revoked".to_owned()),
                origin: Some("http://evil.example".to_owned()),
                host: Some("evil.example".to_owned()),
            })))
        );
    }

    #[test]
    fn parse_rejects_invalid_invocations() {
        // Missing or unknown subcommand
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["unknown"]), None);

        // Serve invalid args
        assert_eq!(parse(&["serve", "--bind", "not-an-addr"]), None);
        assert_eq!(parse(&["serve", "--bind"]), None);
        assert_eq!(parse(&["serve", "--sandbox-fake", "--sandbox-fake"]), None);
        assert_eq!(parse(&["serve", "extra"]), None);

        // Ask invalid args
        assert_eq!(parse(&["ask"]), None);
        assert_eq!(parse(&["ask", "   "]), None);
        assert_eq!(parse(&["ask", "q1", "q2"]), None);
        assert_eq!(parse(&["ask", "--transport", "grpc", "hello"]), None);
        assert_eq!(parse(&["ask", "--timeout", "0", "hello"]), None);
        assert_eq!(parse(&["ask", "--timeout", "abc", "hello"]), None);
        assert_eq!(parse(&["ask", "--unknown", "hello"]), None);

        // Verify invalid args
        assert_eq!(parse(&["verify", "nonexistent-scenario"]), None);
        assert_eq!(parse(&["verify", "all", "tools-contract"]), None);
        assert_eq!(parse(&["verify", "--target", "remote"]), None);
        assert_eq!(parse(&["verify", "--json", "--json"]), None);
        assert_eq!(parse(&["verify", "--unknown"]), None);

        // Probe-auth invalid args
        assert_eq!(parse(&["probe-auth"]), None);
        assert_eq!(parse(&["probe-auth", "--mcp-url", ""]), None);
        assert_eq!(parse(&["probe-auth", "--mcp-url", "   "]), None);
        assert_eq!(
            parse(&[
                "probe-auth",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "extra"
            ]),
            None
        );
    }
}
