//! Core HTTP protocol verification scenarios (`tools-contract`, `http-auth`, `ask-progress`).

use tokio::sync::broadcast;

use super::{
    ASK_TIMEOUT, EXPECTED_MCP_TOOL_DESCRIPTIONS, EXPECTED_MCP_TOOLS, ScenarioContext,
    ScenarioOutcome, ask_turn, is_conversation_id, sorted_tool_names, step, with_http_target,
    with_sandbox,
};
use crate::mcp_client::{McpEndpoint, ProgressRelay, connect, probe_http_auth};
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
    let relay = ProgressRelay::new("scenario-tools-contract", None);
    let client = connect(&endpoint, relay).await?;
    let result = client
        .list_all_tools()
        .await
        .map_err(|err| WorkbenchError::Mcp(format!("tools/list failed: {err}")));
    let _ = client.cancel().await;
    let tools = result?;

    let names = sorted_tool_names(tools.iter().map(|t| t.name.as_ref()));
    let mut advertised: Vec<(&str, &str)> = tools
        .iter()
        .map(|tool| {
            (
                tool.name.as_ref(),
                tool.description.as_deref().unwrap_or_default(),
            )
        })
        .collect();
    advertised.sort_unstable();

    let names_ok = names == EXPECTED_MCP_TOOLS;
    let descriptions_ok = advertised.as_slice() == EXPECTED_MCP_TOOL_DESCRIPTIONS;
    let kind_schema_detail = tools
        .iter()
        .find(|t| t.name.as_ref() == "task_create")
        .and_then(|t| t.input_schema.get("properties"))
        .and_then(|p| p.get("kind"))
        .and_then(serde_json::Value::as_object);
    let (kind_ok, kind_msg) = match kind_schema_detail {
        Some(kind) => {
            let has_enum = kind.contains_key("enum");
            let desc = kind
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let lists_defaults =
                desc.contains("ask") && desc.contains("clarify") && desc.contains("ship");
            (
                !has_enum && lists_defaults,
                format!("has_enum={has_enum}, description=\"{desc}\""),
            )
        }
        None => (
            false,
            "task_create.inputSchema.properties.kind missing".to_owned(),
        ),
    };

    let (_passed, summary) =
        contract_summary(names_ok, descriptions_ok, &names, advertised.as_slice());

    let detail = format!("advertised tools: {names:?}");
    let steps = vec![
        step("Verify tools/list", names_ok, detail),
        step(
            "Verify verbatim tool descriptions",
            descriptions_ok,
            format!("advertised descriptions: {advertised:?}"),
        ),
        step(
            "Verify task_create.kind schema (no enum, lists enabled kinds)",
            kind_ok,
            kind_msg,
        ),
    ];
    Ok((summary, steps))
}

fn contract_summary(
    names_ok: bool,
    descriptions_ok: bool,
    names: &[&str],
    advertised: &[(&str, &str)],
) -> (bool, String) {
    match (names_ok, descriptions_ok) {
        (true, true) => (
            true,
            format!(
                "tools/list returned exact contract {EXPECTED_MCP_TOOLS:?} with verbatim descriptions"
            ),
        ),
        (true, false) => {
            let mismatched: Vec<&str> = advertised
                .iter()
                .zip(EXPECTED_MCP_TOOL_DESCRIPTIONS.iter())
                .filter_map(|((name, desc), (_, expected_desc))| {
                    (desc != expected_desc).then_some(*name)
                })
                .collect();
            (
                false,
                format!(
                    "tools/list matched {EXPECTED_MCP_TOOLS:?} but description(s) mismatched for: {mismatched:?}"
                ),
            )
        }
        (false, _) => (
            false,
            format!("expected {EXPECTED_MCP_TOOLS:?} with verbatim descriptions, got {names:?}"),
        ),
    }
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
        "task_create/task_get answer",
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
        "Task status_message progress events",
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
        "task_create/task_get or progress assertions failed".to_owned()
    };
    Ok((summary, steps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_summary_reports_pass_description_mismatch_and_name_mismatch() {
        let (passed, summary) = contract_summary(
            true,
            true,
            &EXPECTED_MCP_TOOLS,
            &EXPECTED_MCP_TOOL_DESCRIPTIONS,
        );
        assert!(passed);
        assert!(summary.contains("returned exact contract"));

        let mut advertised = EXPECTED_MCP_TOOL_DESCRIPTIONS;
        advertised[5].1 = "drifted task_cancel description";
        advertised[6].1 = "drifted task_create description";
        let (passed, summary) =
            contract_summary(true, false, &EXPECTED_MCP_TOOLS, advertised.as_slice());
        assert!(!passed);
        assert_eq!(
            summary,
            format!(
                "tools/list matched {EXPECTED_MCP_TOOLS:?} but description(s) mismatched for: [\"task_cancel\", \"task_create\"]"
            )
        );

        let wrong_names = ["task_create"];
        let (passed, summary) = contract_summary(false, false, &wrong_names, &[]);
        assert!(!passed);
        assert_eq!(
            summary,
            format!(
                "expected {EXPECTED_MCP_TOOLS:?} with verbatim descriptions, got {wrong_names:?}"
            )
        );
    }
}
