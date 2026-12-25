//! Guided end-to-end verification scenarios for Scomp Core.

mod concurrency;
mod contract;
mod integrations;
mod sessions;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::mcp_client::{AskParams, McpEndpoint, ask};
use crate::model::{
    AskResponse, SandboxOptions, ScenarioId, ScenarioReport, ScenarioStep, TargetMode,
    WorkbenchError, WorkbenchEvent,
};
use crate::sandbox::{SandboxManager, require_fake_agent, resolve_external_mcp_url};

pub(super) const ASK_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const BUSY_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);

/// Canonical sorted list of MCP tools advertised by `scomp-core`, derived from
/// [`EXPECTED_MCP_TOOL_DESCRIPTIONS`].
pub const EXPECTED_MCP_TOOLS: [&str; 8] = {
    let mut names = [""; EXPECTED_MCP_TOOL_DESCRIPTIONS.len()];
    let mut i = 0;
    while i < EXPECTED_MCP_TOOL_DESCRIPTIONS.len() {
        names[i] = EXPECTED_MCP_TOOL_DESCRIPTIONS[i].0;
        i += 1;
    }
    names
};

/// Verbatim `tools/list` descriptions advertised by `scomp-core`, paired with the sorted tool
/// names from [`EXPECTED_MCP_TOOLS`]. Mirrors `crates/server-core/src/mcp/assistant.rs` and
/// `crates/server-core/src/mcp/memory.rs`.
pub const EXPECTED_MCP_TOOL_DESCRIPTIONS: [(&str, &str); 8] = [
    (
        "ask_assistant",
        "Ask the user's technical coding and operations assistant for repository questions, code inspection, debugging help, architecture discussions, or system operations. Call this in priority whenever the user asks about a personal project, code, a repository, or system operations outside a formal build workflow. For framing a new feature, refactor, or bug fix, call clarify first; for end-to-end implementation after approval, call ship. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation.",
    ),
    (
        "clarify",
        "Frame and refine a new feature, task, refactor, or bug fix before planning or coding. Runs parallel read-only exploration across the codebase, dependencies, docs, and project memory first instead of guessing or interrogating the user, then produces a single structured alignment brief (Goal, Scope, Approach, Validation, Decisions, Hypotheses, and minimal Open questions) and stops for user validation without modifying files or branches. Call this in priority whenever the user introduces a coding change to build or wants to clarify scope before implementation; pass the returned conversation_id to iterate on the brief, then hand off to ship once the user validates it.",
    ),
    (
        "forget",
        "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context.",
    ),
    (
        "guide",
        "Return the global workflow guide for using these tools together, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory.",
    ),
    (
        "note",
        "Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session. Prefer lowercase <scope>.<name> snake_case keys (e.g. identity.*, preferences.*, project.*, workflow.*), and call search first to reuse an existing key before inventing a new one. Canonical context keys: identity.assistant_name, identity.user_name, preferences.language, preferences.style.",
    ),
    (
        "recall",
        "Retrieve a durable fact, decision, or preference from the user's canonical shared memory by exact key. Shared across all of the user's agents and persisted across restarts. Call this BEFORE guessing or re-asking whenever a known key may hold prior context — prefer this over local or session-only memory.",
    ),
    (
        "search",
        "Browse keys stored in the user's canonical shared memory, optionally filtered by key prefix, to discover existing context shared across all of the user's agents and surviving restarts. Call this FIRST at the start of a task or when you don't know the exact key, before relying on local memory or asking the user to repeat themselves.",
    ),
    (
        "ship",
        "Execute a validated clarify brief or explicitly approved coding task end-to-end without intermediate approval gates. Automatically creates a dedicated feature branch from develop (leaving develop and main untouched) and runs a full autonomous delivery pipeline: technical specification with strict file whitelists, parallel implementation waves, independent code review and fix cycles, automated local validation (lint, tests, build), and a final brief-alignment audit, returning a concise report ready for a PR. Call this in priority once the user validates a brief or gives explicit go-ahead to implement, passing the clarify conversation_id when available; if the scope is not yet framed or approved, call clarify first.",
    ),
];

/// Collects and sorts tool names for comparison against [`EXPECTED_MCP_TOOLS`].
#[must_use]
pub fn sorted_tool_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = names.into_iter().collect();
    out.sort_unstable();
    out
}

pub(super) type ScenarioOutcome = Result<(String, Vec<ScenarioStep>), WorkbenchError>;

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
    let outcome = if ctx.target == TargetMode::External && id.requires_sandbox() {
        require_sandbox_only(id)
    } else {
        match id {
            ScenarioId::ToolsContract => contract::run_tools_contract(ctx).await,
            ScenarioId::HttpAuth => contract::run_http_auth(ctx).await,
            ScenarioId::AskProgress => contract::run_ask_progress(ctx).await,
            ScenarioId::ConversationResume => sessions::run_conversation_resume(ctx).await,
            ScenarioId::RestartResume => sessions::run_restart_resume(ctx).await,
            ScenarioId::ConcurrentBusy => concurrency::run_concurrent_busy(ctx).await,
            ScenarioId::TimeoutCancel => concurrency::run_timeout_cancel(ctx).await,
            ScenarioId::Permissions => integrations::run_permissions(ctx).await,
            ScenarioId::MemoryRoundtrip => integrations::run_memory_roundtrip(ctx).await,
            ScenarioId::StdioRoundtrip => integrations::run_stdio_roundtrip(ctx).await,
        }
    };

    let report = match outcome {
        Ok((summary, steps)) => finalize_report(id, started, summary, steps),
        Err(err) => {
            let msg = err.to_string();
            finalize_report(
                id,
                started,
                msg.clone(),
                vec![ScenarioStep {
                    label: "Scenario execution".to_owned(),
                    passed: false,
                    detail: msg,
                }],
            )
        }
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

pub(super) fn step(
    label: impl Into<String>,
    passed: bool,
    detail: impl Into<String>,
) -> ScenarioStep {
    ScenarioStep {
        label: label.into(),
        passed,
        detail: detail.into(),
    }
}

/// Runs `f` against a freshly started sandbox and guarantees shutdown on exit.
pub(super) async fn with_sandbox<T, F>(
    ctx: &ScenarioContext,
    options: SandboxOptions,
    f: F,
) -> Result<T, WorkbenchError>
where
    F: AsyncFnOnce(&SandboxManager, &str, &str) -> Result<T, WorkbenchError>,
{
    let fake_bin = require_fake_agent(ctx.fake_agent_bin.as_deref(), None)?;
    let sandbox = SandboxManager::new();
    let result = async {
        let status = sandbox.start(&fake_bin, options).await?;
        let mcp_url = status
            .mcp_url
            .ok_or_else(|| WorkbenchError::Sandbox("sandbox started without mcp_url".to_owned()))?;
        let token = status.default_token.ok_or_else(|| {
            WorkbenchError::Sandbox("sandbox started without default_token".to_owned())
        })?;
        f(&sandbox, &mcp_url, &token).await
    }
    .await;
    sandbox.stop().await;
    result
}

/// Dispatches an HTTP scenario against either an ephemeral sandbox or an external server.
pub(super) async fn with_http_target<F>(ctx: &ScenarioContext, f: F) -> ScenarioOutcome
where
    F: AsyncFnOnce(&str, Option<&str>, bool) -> ScenarioOutcome,
{
    match ctx.target {
        TargetMode::Sandbox => {
            with_sandbox(ctx, SandboxOptions::default(), async |_, mcp_url, token| {
                f(mcp_url, Some(token), true).await
            })
            .await
        }
        TargetMode::External => {
            let mcp_url =
                resolve_external_mcp_url(ctx.mcp_url.as_deref(), None, ctx.config_path.as_deref())?;
            f(&mcp_url, ctx.bearer_token.as_deref(), false).await
        }
    }
}

fn require_sandbox_only(id: ScenarioId) -> ScenarioOutcome {
    let msg = format!(
        "scenario \"{}\" requires --target sandbox (fake-acp-agent)",
        id.as_str()
    );
    Ok((msg.clone(), vec![step("Target mode check", false, msg)]))
}

pub(super) fn is_conversation_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn parse_session_answer(
    answer: &str,
    expected_resumed: bool,
    expected_cancelled: u32,
) -> Result<String, WorkbenchError> {
    let rest = answer.strip_prefix("session ").ok_or_else(|| {
        WorkbenchError::Mcp(format!("unexpected session answer prefix: \"{answer}\""))
    })?;
    let (session_id, tail) = rest
        .split_once(' ')
        .ok_or_else(|| WorkbenchError::Mcp(format!("malformed session answer: \"{answer}\"")))?;
    let expected_tail = format!("resumed={expected_resumed} cancelled={expected_cancelled}");
    if tail != expected_tail {
        return Err(WorkbenchError::Mcp(format!(
            "expected \"{expected_tail}\", got \"{tail}\" in \"{answer}\""
        )));
    }
    Ok(session_id.to_owned())
}

pub(super) async fn ask_turn(
    mcp_url: &str,
    bearer_token: Option<&str>,
    request_id: &str,
    question: &str,
    conversation_id: Option<&str>,
    timeout: Duration,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> Result<AskResponse, WorkbenchError> {
    let endpoint = McpEndpoint::http(mcp_url, bearer_token);
    ask(
        &endpoint,
        AskParams {
            request_id,
            question,
            conversation_id,
            timeout: Some(timeout),
            cancel_token: None,
            broadcaster,
        },
    )
    .await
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
