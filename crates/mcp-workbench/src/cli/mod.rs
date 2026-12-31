//! CLI command execution and entrypoint for `scomp-mcp-workbench`.

mod parse;

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{broadcast, oneshot};

use crate::mcp_client::{AskParams, McpEndpoint, ask, probe_http_auth};
use crate::model::{
    AuthProbeRequest, TransportMode, WorkbenchConfig, WorkbenchError, WorkbenchEvent,
};
use crate::sandbox::{require_scomp_core, resolve_external_mcp_url, resolve_stdio_config_path};
use crate::scenarios::{self, ScenarioContext};
use crate::web;
use parse::{AskArgs, Command, Invocation, ProbeAuthArgs, ServeArgs, VerifyArgs, parse_args};

const LOG_ENV: &str = "SCOMP_LOG";
const EXIT_FAILURE: u8 = 1;
const EXIT_USAGE: u8 = 2;

const USAGE: &str = "\
Usage: scomp-mcp-workbench <command> [options]

Commands:
  serve       Start the dev MCP Client Simulator web UI
  ask         Send a single async task (kind=ask) over HTTP or stdio
  verify      Run automated MCP end-to-end verification scenarios
  probe-auth  Probe HTTP Bearer token, Origin, and Host enforcement

Serve options:
  --bind <addr>            Loopback bind address (default: 127.0.0.1:8790)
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
  <question>               Question to send via task_create (kind=ask)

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

fn resolve_ask_endpoint(args: &AskArgs) -> Result<McpEndpoint, WorkbenchError> {
    match args.transport {
        TransportMode::Http => {
            let mcp_url =
                resolve_external_mcp_url(args.mcp_url.as_deref(), None, args.config.as_deref())?;
            Ok(McpEndpoint::http(mcp_url, args.token.as_deref()))
        }
        TransportMode::Stdio => {
            let scomp_core_bin = require_scomp_core(None, None)?;
            let config_path = resolve_stdio_config_path(args.config.as_deref(), None)?;
            Ok(McpEndpoint::stdio(scomp_core_bin, config_path))
        }
    }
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

fn write_pretty_json<T: Serialize>(value: &T) -> Result<(), WorkbenchError> {
    let encoded = serde_json::to_string_pretty(value)
        .map_err(|err| WorkbenchError::InvalidInput(format!("failed to serialize JSON: {err}")))?;
    let _ = writeln!(std::io::stdout(), "{encoded}");
    Ok(())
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
    let endpoint = resolve_ask_endpoint(&args)?;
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

    let response = ask(
        &endpoint,
        AskParams {
            request_id: "cli-ask",
            question: &args.question,
            conversation_id: args.conversation_id.as_deref(),
            timeout,
            cancel_token: None,
            broadcaster: Some(tx),
        },
    )
    .await;

    let _ = done_tx.send(());
    let _ = printer.await;

    let resp = response?;
    if !resp.ok {
        let err_msg = resp
            .error
            .unwrap_or_else(|| "task returned an error".to_owned());
        return Err(WorkbenchError::Mcp(err_msg));
    }

    let payload = serde_json::json!({
        "answer": resp.answer,
        "conversation_id": resp.conversation_id,
        "duration_ms": resp.duration_ms,
        "progress_count": resp.progress.len(),
    });
    write_pretty_json(&payload)?;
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
        write_pretty_json(&reports)?;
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

/// Entry point of the `scomp-mcp-workbench` binary.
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
