//! Core HTTP protocol verification scenarios (`tools-contract`, `http-auth`, `ask-progress`).

use tokio::sync::broadcast;

use super::{
    ASK_TIMEOUT, ScenarioContext, ScenarioOutcome, ask_turn, is_conversation_id, step,
    with_http_target, with_sandbox,
};
use crate::mcp_client::{McpEndpoint, list_tools, probe_http_auth};
use crate::model::{
    AuthProbeRequest, AuthProbeResponse, SandboxOptions, ScenarioStep, TargetMode, WorkbenchError,
    WorkbenchEvent,
};
use crate::sandbox::resolve_external_mcp_url;

pub(super) async fn run_tools_contract(ctx: &ScenarioContext) -> ScenarioOutcome {
    with_http_target(ctx, async |mcp_url, bearer_token, _| {
        verify_tools_list(mcp_url, bearer_token).await
    })
    .await
}

async fn verify_tools_list(mcp_url: &str, bearer_token: Option<&str>) -> ScenarioOutcome {
    let endpoint = McpEndpoint::http(mcp_url, bearer_token);
    let tools = list_tools(&endpoint).await?;
    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    names.sort_unstable();
    let expected = [
        "ask_assistant",
        "memory_delete",
        "memory_get",
        "memory_list",
        "memory_set",
    ];
    let passed = names == expected;
    let detail = format!("advertised tools: {names:?}");
    let summary = if passed {
        format!("tools/list returned exact contract {expected:?}")
    } else {
        format!("expected {expected:?}, got {names:?}")
    };
    Ok((summary, vec![step("Verify tools/list", passed, detail)]))
}

pub(super) async fn run_http_auth(ctx: &ScenarioContext) -> ScenarioOutcome {
    match ctx.target {
        TargetMode::Sandbox => {
            with_sandbox(
                ctx,
                SandboxOptions::default(),
                async |sandbox, mcp_url, valid_token| {
                    let created = sandbox.create_token("scenario-revoked").await?;
                    let revoked = sandbox.revoke_token(created.token.id).await?;
                    if !revoked {
                        return Err(WorkbenchError::Sandbox(
                            "newly created token could not be revoked".to_owned(),
                        ));
                    }
                    let probe = probe_http_auth(&AuthProbeRequest {
                        mcp_url: mcp_url.to_owned(),
                        valid_token: Some(valid_token.to_owned()),
                        revoked_token: Some(created.secret),
                        custom_origin: None,
                        custom_host: None,
                    })
                    .await?;
                    Ok(auth_probe_to_steps(probe))
                },
            )
            .await
        }
        TargetMode::External => {
            let mcp_url =
                resolve_external_mcp_url(ctx.mcp_url.as_deref(), None, ctx.config_path.as_deref())?;
            let probe = probe_http_auth(&AuthProbeRequest {
                mcp_url,
                valid_token: ctx.bearer_token.clone(),
                revoked_token: None,
                custom_origin: None,
                custom_host: None,
            })
            .await?;
            Ok(auth_probe_to_steps(probe))
        }
    }
}

fn auth_probe_to_steps(probe: AuthProbeResponse) -> (String, Vec<ScenarioStep>) {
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

pub(super) async fn run_ask_progress(ctx: &ScenarioContext) -> ScenarioOutcome {
    with_http_target(ctx, async |mcp_url, bearer_token, is_sandbox| {
        verify_ask_progress(mcp_url, bearer_token, is_sandbox, ctx.broadcaster.clone()).await
    })
    .await
}

async fn verify_ask_progress(
    mcp_url: &str,
    bearer_token: Option<&str>,
    expect_echo: bool,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> ScenarioOutcome {
    let resp = ask_turn(
        mcp_url,
        bearer_token,
        "scenario-ask-progress",
        "hello",
        None,
        ASK_TIMEOUT,
        broadcaster,
    )
    .await?;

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
