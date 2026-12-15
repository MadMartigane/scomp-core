//! Guided end-to-end verification scenarios for Scomp Core.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use scomp_core::config;
use scomp_storage::{GLOBAL_SECTOR, Store};
use tokio::sync::broadcast;

use crate::mcp_client::{
    ProgressRelay, ask_http, ask_with_client, connect_http, connect_stdio, finish_cancellable_ask,
    list_tools_http, parse_ask_result, probe_http_auth, start_cancellable_ask,
};
use crate::model::{
    AuthProbeRequest, SandboxOptions, ScenarioId, ScenarioReport, ScenarioStep, TargetMode,
    WorkbenchConfig, WorkbenchEvent,
};
use crate::sandbox::{SandboxManager, resolve_fake_agent, resolve_scomp_core};

const ASK_TIMEOUT: Duration = Duration::from_secs(60);
const BUSY_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);

/// Execution context for running guided verification scenarios.
#[derive(Debug, Clone, Default)]
pub struct ScenarioContext {
    pub target: TargetMode,
    pub mcp_url: Option<String>,
    pub bearer_token: Option<String>,
    pub config_path: Option<PathBuf>,
    pub fake_agent_bin: Option<PathBuf>,
    pub scomp_core_bin: Option<PathBuf>,
    pub broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
}

/// Runs a single verification scenario and broadcasts [`WorkbenchEvent::ScenarioFinished`].
pub async fn run_scenario(id: ScenarioId, ctx: &ScenarioContext) -> ScenarioReport {
    let started = Instant::now();
    let outcome = match id {
        ScenarioId::ToolsContract => run_tools_contract(ctx).await,
        ScenarioId::HttpAuth => run_http_auth(ctx).await,
        ScenarioId::AskProgress => run_ask_progress(ctx).await,
        ScenarioId::ConversationResume => run_conversation_resume(ctx).await,
        ScenarioId::RestartResume => run_restart_resume(ctx).await,
        ScenarioId::ConcurrentBusy => run_concurrent_busy(ctx).await,
        ScenarioId::TimeoutCancel => run_timeout_cancel(ctx).await,
        ScenarioId::Permissions => run_permissions(ctx).await,
        ScenarioId::MemoryRoundtrip => run_memory_roundtrip(ctx).await,
        ScenarioId::StdioRoundtrip => run_stdio_roundtrip(ctx).await,
    };

    let report = match outcome {
        Ok((summary, steps)) => finalize_report(id, started, summary, steps),
        Err(err) => finalize_report(
            id,
            started,
            err.clone(),
            vec![ScenarioStep {
                label: "Scenario execution".to_owned(),
                passed: false,
                detail: err,
            }],
        ),
    };

    if let Some(tx) = &ctx.broadcaster {
        let _ = tx.send(WorkbenchEvent::ScenarioFinished(report.clone()));
    }
    report
}

/// Runs all 10 verification scenarios in canonical order.
pub async fn run_all(ctx: &ScenarioContext) -> Vec<ScenarioReport> {
    let mut reports = Vec::with_capacity(ScenarioId::all().len());
    for &id in ScenarioId::all() {
        reports.push(run_scenario(id, ctx).await);
    }
    reports
}

/// Formats a single [`ScenarioReport`] as a concise status line.
#[must_use]
pub fn format_report_line(report: &ScenarioReport) -> String {
    let badge = if report.passed { "PASS" } else { "FAIL" };
    format!(
        "[{badge}] {:<20} ({:>4} ms) - {}",
        report.id.as_str(),
        report.duration_ms,
        report.summary
    )
}

/// Formats a slice of [`ScenarioReport`]s as a multi-line human-readable summary.
#[must_use]
pub fn format_reports_table(reports: &[ScenarioReport]) -> String {
    let mut out = String::new();
    let passed_count = reports.iter().filter(|r| r.passed).count();
    for report in reports {
        let _ = writeln!(out, "{}", format_report_line(report));
        if !report.passed {
            for step in report.steps.iter().filter(|s| !s.passed) {
                let _ = writeln!(
                    out,
                    "       step \"{}\" failed: {}",
                    step.label, step.detail
                );
            }
        }
    }
    let _ = write!(
        out,
        "Summary: {passed_count}/{} scenarios passed",
        reports.len()
    );
    out
}

fn finalize_report(
    id: ScenarioId,
    started: Instant,
    summary: String,
    steps: Vec<ScenarioStep>,
) -> ScenarioReport {
    let passed = !steps.is_empty() && steps.iter().all(|step| step.passed);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    ScenarioReport {
        id,
        title: id.title().to_owned(),
        passed,
        duration_ms,
        summary,
        steps,
    }
}

fn step(label: impl Into<String>, passed: bool, detail: impl Into<String>) -> ScenarioStep {
    ScenarioStep {
        label: label.into(),
        passed,
        detail: detail.into(),
    }
}

fn workbench_cfg_for_bins(ctx: &ScenarioContext) -> WorkbenchConfig {
    WorkbenchConfig {
        fake_agent_bin: ctx.fake_agent_bin.clone(),
        scomp_core_bin: ctx.scomp_core_bin.clone(),
        ..WorkbenchConfig::default()
    }
}

fn find_fake_agent(ctx: &ScenarioContext) -> Result<PathBuf, String> {
    resolve_fake_agent(&workbench_cfg_for_bins(ctx)).ok_or_else(|| {
        "fake-acp-agent binary not found; build scomp-e2e or set SCOMP_WORKBENCH_FAKE_AGENT"
            .to_owned()
    })
}

fn find_scomp_core(ctx: &ScenarioContext) -> Result<PathBuf, String> {
    resolve_scomp_core(&workbench_cfg_for_bins(ctx)).ok_or_else(|| {
        "scomp-core binary not found; build scomp-core or set SCOMP_WORKBENCH_SCOMP_CORE".to_owned()
    })
}

async fn start_sandbox(
    sandbox: &SandboxManager,
    ctx: &ScenarioContext,
    options: SandboxOptions,
) -> Result<(String, String), String> {
    let fake_bin = find_fake_agent(ctx)?;
    let status = sandbox
        .start(&fake_bin, options)
        .await
        .map_err(|err| format!("failed to start sandbox: {err}"))?;
    let mcp_url = status
        .mcp_url
        .ok_or_else(|| "sandbox started without mcp_url".to_owned())?;
    let token = status
        .default_token
        .ok_or_else(|| "sandbox started without default_token".to_owned())?;
    Ok((mcp_url, token))
}

fn resolve_external_mcp_url(ctx: &ScenarioContext) -> Result<String, String> {
    if let Some(url) = ctx
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(url.to_owned());
    }
    let cfg = config::load(ctx.config_path.as_deref(), &|key| std::env::var(key).ok())
        .map_err(|err| format!("failed to resolve external mcp_url from config: {err}"))?;
    Ok(format!("http://{}/mcp", cfg.http.bind))
}

fn resolve_external_config_path(ctx: &ScenarioContext) -> Result<PathBuf, String> {
    if let Some(path) = &ctx.config_path {
        if path.is_file() {
            return Ok(path.clone());
        }
        return Err(format!("config file not found: {}", path.display()));
    }
    let default_path = PathBuf::from("scomp.toml");
    if default_path.is_file() {
        return Ok(default_path);
    }
    Err("no external config_path provided and ./scomp.toml does not exist".to_owned())
}

fn require_sandbox_only(id: ScenarioId) -> Result<(String, Vec<ScenarioStep>), String> {
    let msg = format!(
        "scenario \"{}\" requires --target sandbox (fake-acp-agent)",
        id.as_str()
    );
    Ok((msg.clone(), vec![step("Target mode check", false, msg)]))
}

fn is_conversation_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_session_answer(
    answer: &str,
    expected_resumed: bool,
    expected_cancelled: u32,
) -> Result<String, String> {
    let rest = answer
        .strip_prefix("session ")
        .ok_or_else(|| format!("unexpected session answer prefix: \"{answer}\""))?;
    let (session_id, tail) = rest
        .split_once(' ')
        .ok_or_else(|| format!("malformed session answer: \"{answer}\""))?;
    let expected_tail = format!("resumed={expected_resumed} cancelled={expected_cancelled}");
    if tail != expected_tail {
        return Err(format!(
            "expected \"{expected_tail}\", got \"{tail}\" in \"{answer}\""
        ));
    }
    Ok(session_id.to_owned())
}

async fn run_tools_contract(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let (mcp_url, token) =
                    start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                verify_tools_list(&mcp_url, Some(&token)).await
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let mcp_url = resolve_external_mcp_url(ctx)?;
            verify_tools_list(&mcp_url, ctx.bearer_token.as_deref()).await
        }
    }
}

async fn verify_tools_list(
    mcp_url: &str,
    bearer_token: Option<&str>,
) -> Result<(String, Vec<ScenarioStep>), String> {
    let tools = list_tools_http(mcp_url, bearer_token)
        .await
        .map_err(|err| format!("tools/list failed: {err}"))?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let passed = names == ["ask_assistant"];
    let detail = format!("advertised tools: {names:?}");
    let summary = if passed {
        "tools/list returned exact contract [\"ask_assistant\"]".to_owned()
    } else {
        format!("expected [\"ask_assistant\"], got {names:?}")
    };
    Ok((summary, vec![step("Verify tools/list", passed, detail)]))
}

async fn run_http_auth(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let (mcp_url, valid_token) =
                    start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                let created = sandbox
                    .create_token("scenario-revoked")
                    .await
                    .map_err(|err| format!("failed to create secondary token: {err}"))?;
                let revoked = sandbox
                    .revoke_token(created.token.id)
                    .await
                    .map_err(|err| format!("failed to revoke secondary token: {err}"))?;
                if !revoked {
                    return Err("newly created token could not be revoked".to_owned());
                }
                let probe = probe_http_auth(&AuthProbeRequest {
                    mcp_url,
                    valid_token: Some(valid_token),
                    revoked_token: Some(created.secret),
                    custom_origin: None,
                    custom_host: None,
                })
                .await
                .map_err(|err| format!("auth probe failed: {err}"))?;
                Ok(auth_probe_to_steps(probe))
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let mcp_url = resolve_external_mcp_url(ctx)?;
            let probe = probe_http_auth(&AuthProbeRequest {
                mcp_url,
                valid_token: ctx.bearer_token.clone(),
                revoked_token: None,
                custom_origin: None,
                custom_host: None,
            })
            .await
            .map_err(|err| format!("auth probe failed: {err}"))?;
            Ok(auth_probe_to_steps(probe))
        }
    }
}

fn auth_probe_to_steps(probe: crate::model::AuthProbeResponse) -> (String, Vec<ScenarioStep>) {
    let total = probe.cases.len();
    let passed_count = probe.cases.iter().filter(|c| c.passed).count();
    let steps = probe
        .cases
        .into_iter()
        .map(|case| step(case.label, case.passed, case.detail))
        .collect();
    let summary = format!("{passed_count}/{total} HTTP auth/Origin/Host checks passed");
    (summary, steps)
}

async fn run_ask_progress(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let (mcp_url, token) =
                    start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                verify_ask_progress(&mcp_url, Some(&token), true, ctx.broadcaster.clone()).await
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let mcp_url = resolve_external_mcp_url(ctx)?;
            verify_ask_progress(
                &mcp_url,
                ctx.bearer_token.as_deref(),
                false,
                ctx.broadcaster.clone(),
            )
            .await
        }
    }
}

async fn verify_ask_progress(
    mcp_url: &str,
    bearer_token: Option<&str>,
    expect_echo: bool,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> Result<(String, Vec<ScenarioStep>), String> {
    let resp = ask_http(
        mcp_url,
        bearer_token,
        "scenario-ask-progress",
        "hello",
        None,
        Some(ASK_TIMEOUT),
        None,
        broadcaster,
    )
    .await
    .map_err(|err| format!("ask_assistant failed: {err}"))?;

    let mut steps = Vec::new();
    let answer = resp.answer.clone().unwrap_or_default();
    let answer_ok = if expect_echo {
        resp.ok && answer == "echo: hello"
    } else {
        resp.ok && !answer.trim().is_empty()
    };
    steps.push(step(
        "ask_assistant answer",
        answer_ok,
        if resp.ok {
            format!("answer=\"{answer}\"")
        } else {
            format!("error={:?}", resp.error)
        },
    ));

    let conv_id = resp.conversation_id.clone().unwrap_or_default();
    let conv_ok = is_conversation_id(&conv_id);
    steps.push(step(
        "Valid 32-hex conversation_id",
        conv_ok,
        format!("conversation_id=\"{conv_id}\""),
    ));

    let progress_ok = !resp.progress.is_empty();
    steps.push(step(
        "Live notifications/progress",
        progress_ok,
        format!("received {} progress event(s)", resp.progress.len()),
    ));

    let all_ok = steps.iter().all(|s| s.passed);
    let summary = if all_ok {
        format!(
            "Received answer and {} progress event(s) in {} ms",
            resp.progress.len(),
            resp.duration_ms
        )
    } else {
        "ask_assistant or progress assertions failed".to_owned()
    };
    Ok((summary, steps))
}

async fn run_conversation_resume(
    ctx: &ScenarioContext,
) -> Result<(String, Vec<ScenarioStep>), String> {
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let (mcp_url, token) =
                    start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                verify_conversation_resume(&mcp_url, Some(&token), true, ctx.broadcaster.clone())
                    .await
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let mcp_url = resolve_external_mcp_url(ctx)?;
            verify_conversation_resume(
                &mcp_url,
                ctx.bearer_token.as_deref(),
                false,
                ctx.broadcaster.clone(),
            )
            .await
        }
    }
}

async fn verify_conversation_resume(
    mcp_url: &str,
    bearer_token: Option<&str>,
    is_sandbox: bool,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> Result<(String, Vec<ScenarioStep>), String> {
    let mut steps = Vec::new();
    let first = ask_http(
        mcp_url,
        bearer_token,
        "scenario-resume-1",
        "first",
        None,
        Some(ASK_TIMEOUT),
        None,
        broadcaster.clone(),
    )
    .await
    .map_err(|err| format!("turn 1 failed: {err}"))?;

    let conv_id = first.conversation_id.clone().unwrap_or_default();
    let turn1_ok = first.ok && is_conversation_id(&conv_id);
    steps.push(step(
        "Turn 1 creates conversation",
        turn1_ok,
        format!("ok={}, conversation_id=\"{conv_id}\"", first.ok),
    ));
    if !turn1_ok {
        return Ok(("Turn 1 failed to create conversation".to_owned(), steps));
    }

    let follow_up_prompt = if is_sandbox {
        "history"
    } else {
        "Reply with one word confirming this is a resumed conversation."
    };
    let second = ask_http(
        mcp_url,
        bearer_token,
        "scenario-resume-2",
        follow_up_prompt,
        Some(&conv_id),
        Some(ASK_TIMEOUT),
        None,
        broadcaster.clone(),
    )
    .await
    .map_err(|err| format!("turn 2 failed: {err}"))?;

    let second_answer = second.answer.clone().unwrap_or_default();
    let turn2_ok = if is_sandbox {
        second.ok && second_answer == "history: first"
    } else {
        second.ok
            && !second_answer.trim().is_empty()
            && second.conversation_id.as_deref() == Some(conv_id.as_str())
    };
    steps.push(step(
        "Turn 2 resumes conversation",
        turn2_ok,
        format!(
            "ok={}, conversation_id={:?}, answer=\"{second_answer}\"",
            second.ok, second.conversation_id
        ),
    ));

    let unknown = ask_http(
        mcp_url,
        bearer_token,
        "scenario-resume-unknown",
        "history",
        Some("0000"),
        Some(ASK_TIMEOUT),
        None,
        broadcaster,
    )
    .await
    .map_err(|err| format!("unknown conversation_id check failed: {err}"))?;

    let err_text = unknown.error.clone().unwrap_or_default();
    let unknown_ok = !unknown.ok && err_text.contains("unknown conversation_id: 0000");
    steps.push(step(
        "Reject unknown conversation_id",
        unknown_ok,
        format!("ok={}, error=\"{err_text}\"", unknown.ok),
    ));

    let all_ok = steps.iter().all(|s| s.passed);
    let summary = if all_ok {
        format!("Resumed conversation {conv_id} and rejected unknown id \"0000\"")
    } else {
        "Conversation resume check failed".to_owned()
    };
    Ok((summary, steps))
}

async fn run_restart_resume(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    if ctx.target == TargetMode::External {
        return require_sandbox_only(ScenarioId::RestartResume);
    }

    let sandbox = SandboxManager::new();
    let result = async {
        let (mcp_url, token) = start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
        let mut steps = Vec::new();

        let turn1 = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-restart-1",
            "session",
            None,
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("pre-restart turn failed: {err}"))?;
        let conv_id = turn1.conversation_id.clone().unwrap_or_default();
        let answer1 = turn1.answer.clone().unwrap_or_default();
        let session_before = parse_session_answer(&answer1, false, 0)?;
        steps.push(step(
            "Pre-restart session",
            turn1.ok && is_conversation_id(&conv_id),
            format!("conversation_id={conv_id}, acp_session={session_before}"),
        ));

        let restarted = sandbox
            .restart(None)
            .await
            .map_err(|err| format!("sandbox restart failed: {err}"))?;
        let new_mcp_url = restarted
            .mcp_url
            .ok_or_else(|| "restarted sandbox missing mcp_url".to_owned())?;
        steps.push(step(
            "Restart sandbox preserving SQLite DB",
            restarted.running && restarted.restart_count == 1,
            format!(
                "new mcp_url={new_mcp_url}, restarts={}",
                restarted.restart_count
            ),
        ));

        let turn2 = ask_http(
            &new_mcp_url,
            Some(&token),
            "scenario-restart-2",
            "session",
            Some(&conv_id),
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("post-restart turn failed: {err}"))?;
        let answer2 = turn2.answer.clone().unwrap_or_default();
        let session_after = parse_session_answer(&answer2, true, 0)?;
        let match_ok = turn2.ok && session_after == session_before;
        steps.push(step(
            "Post-restart resume",
            match_ok,
            format!("acp_session={session_after}, answer=\"{answer2}\""),
        ));

        let summary = if match_ok {
            format!("Conversation {conv_id} resumed ACP session {session_before} across restart")
        } else {
            "Post-restart ACP session mismatch".to_owned()
        };
        Ok((summary, steps))
    }
    .await;
    sandbox.stop().await;
    result
}

async fn run_concurrent_busy(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    if ctx.target == TargetMode::External {
        return require_sandbox_only(ScenarioId::ConcurrentBusy);
    }

    let sandbox = SandboxManager::new();
    let result = async {
        let (mcp_url, token) = start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
        let mut steps = Vec::new();

        let seed = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-busy-seed",
            "hello",
            None,
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("seed turn failed: {err}"))?;
        let conv_id = seed
            .conversation_id
            .ok_or_else(|| "seed turn did not return conversation_id".to_owned())?;
        steps.push(step(
            "Seed conversation",
            seed.ok && is_conversation_id(&conv_id),
            format!("conversation_id={conv_id}"),
        ));

        let relay = ProgressRelay::new("scenario-slow-busy", ctx.broadcaster.clone());
        let client = connect_http(&mcp_url, Some(&token), relay.clone())
            .await
            .map_err(|err| format!("failed to connect slow-busy client: {err}"))?;
        let (_, slow_handle) = start_cancellable_ask(&client, "slow-busy", Some(&conv_id))
            .await
            .map_err(|err| format!("failed to start slow-busy: {err}"))?;

        let slow_fut = async {
            finish_cancellable_ask(slow_handle)
                .await
                .map_err(|err| format!("slow-busy request failed: {err}"))
        };
        let busy_and_release_fut = async {
            tokio::time::timeout(BUSY_PROGRESS_TIMEOUT, relay.wait_for_events(1))
                .await
                .map_err(|_| "timed out waiting for slow-busy progress event".to_owned())?
                .map_err(|err| format!("progress watch failed: {err}"))?;

            let busy_resp = ask_http(
                &mcp_url,
                Some(&token),
                "scenario-busy-probe",
                "hello",
                Some(&conv_id),
                Some(ASK_TIMEOUT),
                None,
                ctx.broadcaster.clone(),
            )
            .await
            .map_err(|err| format!("concurrent busy probe failed: {err}"))?;

            let release_resp = ask_http(
                &mcp_url,
                Some(&token),
                "scenario-busy-release",
                "release-slow",
                None,
                Some(ASK_TIMEOUT),
                None,
                ctx.broadcaster.clone(),
            )
            .await
            .map_err(|err| format!("release-slow failed: {err}"))?;

            Ok::<_, String>((busy_resp, release_resp))
        };

        let (slow_res, busy_release_res) = tokio::join!(slow_fut, busy_and_release_fut);
        let _ = client.cancel().await;

        let (busy_resp, release_resp) = busy_release_res?;
        let busy_err = busy_resp.error.clone().unwrap_or_default();
        let busy_ok =
            !busy_resp.ok && busy_err.contains("a turn is already running in this conversation");
        steps.push(step(
            "Concurrent turn returns Busy",
            busy_ok,
            format!("ok={}, error=\"{busy_err}\"", busy_resp.ok),
        ));

        let release_ok = release_resp.ok;
        steps.push(step(
            "Send release-slow",
            release_ok,
            format!("answer={:?}", release_resp.answer),
        ));

        let slow_tool_result = slow_res?;
        let slow_parsed = parse_ask_result(
            "scenario-slow-busy".to_owned(),
            &slow_tool_result,
            0,
            relay.events().await,
        );
        let slow_ok = slow_parsed.ok && slow_parsed.answer.as_deref() == Some("slow-busy: done");
        steps.push(step(
            "In-flight slow-busy completes",
            slow_ok,
            format!("answer={:?}", slow_parsed.answer),
        ));

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            "Concurrent turn returned Busy and slow-busy completed after release-slow".to_owned()
        } else {
            "Concurrent Busy check failed".to_owned()
        };
        Ok((summary, steps))
    }
    .await;
    sandbox.stop().await;
    result
}

async fn run_timeout_cancel(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    if ctx.target == TargetMode::External {
        return require_sandbox_only(ScenarioId::TimeoutCancel);
    }

    let sandbox = SandboxManager::new();
    let opts = SandboxOptions {
        turn_timeout_secs: 1,
        ..SandboxOptions::default()
    };
    let result = async {
        let (mcp_url, token) = start_sandbox(&sandbox, ctx, opts).await?;
        let mut steps = Vec::new();

        let seed = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-timeout-seed",
            "hello",
            None,
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("seed turn failed: {err}"))?;
        let conv_id = seed
            .conversation_id
            .ok_or_else(|| "seed turn did not return conversation_id".to_owned())?;
        steps.push(step(
            "Seed conversation",
            seed.ok && is_conversation_id(&conv_id),
            format!("conversation_id={conv_id}"),
        ));

        let sleep_resp = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-timeout-sleep",
            "sleep",
            Some(&conv_id),
            Some(Duration::from_secs(15)),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("sleep turn failed: {err}"))?;
        let expected_err = "turn timed out after 1s and was cancelled";
        let timeout_ok = !sleep_resp.ok && sleep_resp.error.as_deref() == Some(expected_err);
        steps.push(step(
            "Server times out and cancels sleep turn",
            timeout_ok,
            format!("error={:?}", sleep_resp.error),
        ));

        let session_resp = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-timeout-verify",
            "session",
            Some(&conv_id),
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("post-timeout session check failed: {err}"))?;
        let session_answer = session_resp.answer.clone().unwrap_or_default();
        let cancelled_ok =
            session_resp.ok && parse_session_answer(&session_answer, false, 1).is_ok();
        steps.push(step(
            "Verify ACP cancelled=1",
            cancelled_ok,
            format!("answer=\"{session_answer}\""),
        ));

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            "Turn timed out after 1s and ACP session recorded cancelled=1".to_owned()
        } else {
            "Timeout cancellation check failed".to_owned()
        };
        Ok((summary, steps))
    }
    .await;
    sandbox.stop().await;
    result
}

async fn run_permissions(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    if ctx.target == TargetMode::External {
        return require_sandbox_only(ScenarioId::Permissions);
    }

    let sandbox = SandboxManager::new();
    let result = async {
        let reject_opts = SandboxOptions {
            permission_default: "reject".to_owned(),
            ..SandboxOptions::default()
        };
        let (mcp_url, token) = start_sandbox(&sandbox, ctx, reject_opts).await?;
        let mut steps = Vec::new();

        let reject_resp = ask_http(
            &mcp_url,
            Some(&token),
            "scenario-perm-reject",
            "permission",
            None,
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("permission reject turn failed: {err}"))?;
        let reject_ok =
            reject_resp.ok && reject_resp.answer.as_deref() == Some("permission: reject");
        steps.push(step(
            "permission_default = \"reject\"",
            reject_ok,
            format!("answer={:?}", reject_resp.answer),
        ));

        let allow_opts = SandboxOptions {
            permission_default: "allow".to_owned(),
            ..SandboxOptions::default()
        };
        let restarted = sandbox
            .restart(Some(allow_opts))
            .await
            .map_err(|err| format!("sandbox restart with allow failed: {err}"))?;
        let allow_url = restarted
            .mcp_url
            .ok_or_else(|| "restarted sandbox missing mcp_url".to_owned())?;

        let allow_resp = ask_http(
            &allow_url,
            Some(&token),
            "scenario-perm-allow",
            "permission",
            None,
            Some(ASK_TIMEOUT),
            None,
            ctx.broadcaster.clone(),
        )
        .await
        .map_err(|err| format!("permission allow turn failed: {err}"))?;
        let allow_ok = allow_resp.ok && allow_resp.answer.as_deref() == Some("permission: allow");
        steps.push(step(
            "permission_default = \"allow\"",
            allow_ok,
            format!("answer={:?}", allow_resp.answer),
        ));

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            "Verified permission_default=reject and permission_default=allow".to_owned()
        } else {
            "Permission default check failed".to_owned()
        };
        Ok((summary, steps))
    }
    .await;
    sandbox.stop().await;
    result
}

async fn run_memory_roundtrip(
    ctx: &ScenarioContext,
) -> Result<(String, Vec<ScenarioStep>), String> {
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let (mcp_url, token) =
                    start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                let mut steps = Vec::new();

                let resp = ask_http(
                    &mcp_url,
                    Some(&token),
                    "scenario-memory-roundtrip",
                    "memory-roundtrip",
                    None,
                    Some(ASK_TIMEOUT),
                    None,
                    ctx.broadcaster.clone(),
                )
                .await
                .map_err(|err| format!("memory-roundtrip turn failed: {err}"))?;
                let answer_ok = resp.ok && resp.answer.as_deref() == Some("memory: fake-value");
                steps.push(step(
                    "Harness memory_set + memory_get",
                    answer_ok,
                    format!("answer={:?}", resp.answer),
                ));

                let db_path = sandbox
                    .db_path()
                    .await
                    .ok_or_else(|| "sandbox missing db_path".to_owned())?;
                let store = Store::open(&db_path).map_err(|err| format!("Store::open: {err}"))?;
                let entry = store
                    .memory_get(GLOBAL_SECTOR, "fake-key")
                    .map_err(|err| format!("memory_get: {err}"))?;
                let db_ok = entry
                    .as_ref()
                    .is_some_and(|item| item.content == "fake-value");
                steps.push(step(
                    "SQLite global memory persisted",
                    db_ok,
                    format!(
                        "fake-key={:?}",
                        entry.as_ref().map(|item| item.content.as_str())
                    ),
                ));

                let all_ok = steps.iter().all(|s| s.passed);
                let summary = if all_ok {
                    "Harness wrote and read global memory key \"fake-key\"".to_owned()
                } else {
                    "Memory roundtrip verification failed".to_owned()
                };
                Ok((summary, steps))
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let mcp_url = resolve_external_mcp_url(ctx)?;
            let prompt = "Store the key \"workbench-probe\" with content \"workbench-ok\" in shared memory using memory_set, then read it back with memory_get and reply with its content.";
            let resp = ask_http(
                &mcp_url,
                ctx.bearer_token.as_deref(),
                "scenario-memory-external",
                prompt,
                None,
                Some(ASK_TIMEOUT),
                None,
                ctx.broadcaster.clone(),
            )
            .await
            .map_err(|err| format!("external memory roundtrip failed: {err}"))?;
            let answer = resp.answer.clone().unwrap_or_default();
            let ok = resp.ok && !answer.trim().is_empty();
            let steps = vec![step(
                "External memory roundtrip turn",
                ok,
                format!("ok={}, answer=\"{answer}\"", resp.ok),
            )];
            let summary = if ok {
                "External harness completed memory roundtrip turn".to_owned()
            } else {
                format!("External memory roundtrip failed: {:?}", resp.error)
            };
            Ok((summary, steps))
        }
    }
}

async fn run_stdio_roundtrip(ctx: &ScenarioContext) -> Result<(String, Vec<ScenarioStep>), String> {
    let scomp_core_bin = find_scomp_core(ctx)?;
    match ctx.target {
        TargetMode::Sandbox => {
            let sandbox = SandboxManager::new();
            let result = async {
                let _ = start_sandbox(&sandbox, ctx, SandboxOptions::default()).await?;
                let config_path = sandbox
                    .config_path()
                    .await
                    .ok_or_else(|| "sandbox missing config_path".to_owned())?;
                verify_stdio_session(&scomp_core_bin, &config_path, true, ctx.broadcaster.clone())
                    .await
            }
            .await;
            sandbox.stop().await;
            result
        }
        TargetMode::External => {
            let config_path = resolve_external_config_path(ctx)?;
            verify_stdio_session(
                &scomp_core_bin,
                &config_path,
                false,
                ctx.broadcaster.clone(),
            )
            .await
        }
    }
}

async fn verify_stdio_session(
    scomp_core_bin: &Path,
    config_path: &Path,
    is_sandbox: bool,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> Result<(String, Vec<ScenarioStep>), String> {
    let relay = ProgressRelay::new("scenario-stdio-roundtrip", broadcaster);
    let client = connect_stdio(scomp_core_bin, config_path, relay.clone())
        .await
        .map_err(|err| format!("stdio connect failed: {err}"))?;

    let mut steps = Vec::new();
    let outcome = async {
        let tools = client
            .list_all_tools()
            .await
            .map_err(|err| format!("stdio tools/list failed: {err}"))?;
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        let tools_ok = names == ["ask_assistant"];
        steps.push(step(
            "Stdio tools/list",
            tools_ok,
            format!("advertised tools: {names:?}"),
        ));

        let turn1 = ask_with_client(
            &client,
            &relay,
            "scenario-stdio-1",
            "hello",
            None,
            Some(ASK_TIMEOUT),
            None,
        )
        .await
        .map_err(|err| format!("stdio turn 1 failed: {err}"))?;
        let conv_id = turn1.conversation_id.clone().unwrap_or_default();
        let turn1_answer = turn1.answer.clone().unwrap_or_default();
        let turn1_ok = if is_sandbox {
            turn1.ok && turn1_answer == "echo: hello" && is_conversation_id(&conv_id)
        } else {
            turn1.ok && !turn1_answer.trim().is_empty() && is_conversation_id(&conv_id)
        };
        steps.push(step(
            "Stdio turn 1",
            turn1_ok,
            format!("conversation_id={conv_id}, answer=\"{turn1_answer}\""),
        ));

        if turn1_ok {
            let prompt2 = if is_sandbox {
                "history"
            } else {
                "Reply with one word confirming this is a resumed stdio conversation."
            };
            let turn2 = ask_with_client(
                &client,
                &relay,
                "scenario-stdio-2",
                prompt2,
                Some(&conv_id),
                Some(ASK_TIMEOUT),
                None,
            )
            .await
            .map_err(|err| format!("stdio turn 2 failed: {err}"))?;
            let turn2_answer = turn2.answer.clone().unwrap_or_default();
            let turn2_ok = if is_sandbox {
                turn2.ok && turn2_answer == "history: hello"
            } else {
                turn2.ok
                    && !turn2_answer.trim().is_empty()
                    && turn2.conversation_id.as_deref() == Some(conv_id.as_str())
            };
            steps.push(step(
                "Stdio turn 2 resume",
                turn2_ok,
                format!("answer=\"{turn2_answer}\""),
            ));
        }

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            format!("Stdio transport verified tools/list and resumed {conv_id}")
        } else {
            "Stdio roundtrip check failed".to_owned()
        };
        Ok((summary, steps))
    }
    .await;

    let _ = client.cancel().await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn scenario_id_sandbox_classification_matches_plan() {
        let expected_sandbox_only = [
            ScenarioId::RestartResume,
            ScenarioId::ConcurrentBusy,
            ScenarioId::TimeoutCancel,
            ScenarioId::Permissions,
        ];
        for &id in ScenarioId::all() {
            assert_eq!(
                id.requires_sandbox(),
                expected_sandbox_only.contains(&id),
                "unexpected requires_sandbox() for {id}"
            );
        }
    }

    #[test]
    fn parse_session_answer_extracts_session_id_and_checks_flags() -> TestResult {
        let id = parse_session_answer(
            "session fake-session-12-1 resumed=false cancelled=0",
            false,
            0,
        )?;
        assert_eq!(id, "fake-session-12-1");

        let resumed_id = parse_session_answer(
            "session fake-session-12-1 resumed=true cancelled=1",
            true,
            1,
        )?;
        assert_eq!(resumed_id, "fake-session-12-1");

        assert!(parse_session_answer("bad prefix", false, 0).is_err());
        assert!(parse_session_answer("session abc resumed=false cancelled=0", true, 0).is_err());
        Ok(())
    }

    #[test]
    fn conversation_id_validator_accepts_32_lowercase_hex() {
        assert!(is_conversation_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_conversation_id("0000"));
        assert!(!is_conversation_id("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!is_conversation_id("0123456789abcdef0123456789abcdeg"));
    }

    #[test]
    fn report_formatting_renders_pass_fail_and_failed_steps() {
        let pass = finalize_report(
            ScenarioId::ToolsContract,
            Instant::now(),
            "tools/list ok".to_owned(),
            vec![step("Verify tools/list", true, "[\"ask_assistant\"]")],
        );
        assert!(pass.passed);
        assert!(format_report_line(&pass).starts_with("[PASS] tools-contract"));

        let fail = finalize_report(
            ScenarioId::HttpAuth,
            Instant::now(),
            "1/2 checks passed".to_owned(),
            vec![
                step("Missing Authorization header", true, "HTTP 401"),
                step("Untrusted Origin", false, "expected 403, got 200"),
            ],
        );
        assert!(!fail.passed);
        let table = format_reports_table(&[pass, fail]);
        assert!(table.contains("[PASS] tools-contract"));
        assert!(table.contains("[FAIL] http-auth"));
        assert!(table.contains("step \"Untrusted Origin\" failed: expected 403, got 200"));
        assert!(table.contains("Summary: 1/2 scenarios passed"));
    }

    #[tokio::test]
    async fn external_mode_rejects_sandbox_only_scenarios_cleanly() {
        let ctx = ScenarioContext {
            target: TargetMode::External,
            ..ScenarioContext::default()
        };
        for id in [
            ScenarioId::RestartResume,
            ScenarioId::ConcurrentBusy,
            ScenarioId::TimeoutCancel,
            ScenarioId::Permissions,
        ] {
            let report = run_scenario(id, &ctx).await;
            assert!(!report.passed);
            assert!(report.summary.contains("--target sandbox"));
            assert_eq!(report.steps.len(), 1);
            assert!(!report.steps[0].passed);
        }
    }
}
