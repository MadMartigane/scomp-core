//! Harness policy, shared memory, and stdio transport scenarios (`permissions`, `memory-roundtrip`, `stdio-roundtrip`).

use std::path::Path;

use scomp_storage::{GLOBAL_SECTOR, Store};
use tokio::sync::broadcast;

use super::{
    ASK_TIMEOUT, ScenarioContext, ScenarioOutcome, ask_turn, is_conversation_id, step, with_sandbox,
};
use crate::mcp_client::{McpEndpoint, ProgressRelay, ask_with_client, connect};
use crate::model::{PermissionPolicy, SandboxOptions, TargetMode, WorkbenchError, WorkbenchEvent};
use crate::sandbox::{require_scomp_core, resolve_external_mcp_url, resolve_stdio_config_path};

pub(super) async fn run_permissions(ctx: &ScenarioContext) -> ScenarioOutcome {
    let reject_opts = SandboxOptions {
        permission_default: PermissionPolicy::Reject,
        ..SandboxOptions::default()
    };
    with_sandbox(ctx, reject_opts, async |sandbox, mcp_url, token| {
        let mut steps = Vec::new();

        let reject_resp = ask_turn(
            mcp_url,
            Some(token),
            "scenario-perm-reject",
            "permission",
            None,
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
        let reject_ok =
            reject_resp.ok && reject_resp.answer.as_deref() == Some("permission: reject");
        steps.push(step(
            "permission_default = \"reject\"",
            reject_ok,
            format!("answer={:?}", reject_resp.answer),
        ));

        let allow_opts = SandboxOptions {
            permission_default: PermissionPolicy::Allow,
            ..SandboxOptions::default()
        };
        let restarted = sandbox.restart(Some(allow_opts)).await?;
        let allow_url = restarted.mcp_url.ok_or_else(|| {
            WorkbenchError::Sandbox("restarted sandbox missing mcp_url".to_owned())
        })?;

        let allow_resp = ask_turn(
            &allow_url,
            Some(token),
            "scenario-perm-allow",
            "permission",
            None,
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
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
    })
    .await
}

pub(super) async fn run_memory_roundtrip(ctx: &ScenarioContext) -> ScenarioOutcome {
    match ctx.target {
        TargetMode::Sandbox => {
            with_sandbox(
                ctx,
                SandboxOptions::default(),
                async |sandbox, mcp_url, token| {
                    let mut steps = Vec::new();

                    let resp = ask_turn(
                        mcp_url,
                        Some(token),
                        "scenario-memory-roundtrip",
                        "memory-roundtrip",
                        None,
                        ASK_TIMEOUT,
                        ctx.broadcaster.clone(),
                    )
                    .await?;
                    let answer_ok = resp.ok && resp.answer.as_deref() == Some("memory: fake-value");
                    steps.push(step(
                        "Harness memory_set + memory_get",
                        answer_ok,
                        format!("answer={:?}", resp.answer),
                    ));

                    let db_path = sandbox.db_path().await.ok_or_else(|| {
                        WorkbenchError::Sandbox("sandbox missing db_path".to_owned())
                    })?;
                    let store = Store::open(&db_path)
                        .map_err(|err| WorkbenchError::Store(err.to_string()))?;
                    let entry = store
                        .memory_get(GLOBAL_SECTOR, "fake-key")
                        .map_err(|err| WorkbenchError::Store(err.to_string()))?;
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
                },
            )
            .await
        }
        TargetMode::External => {
            let mcp_url =
                resolve_external_mcp_url(ctx.mcp_url.as_deref(), None, ctx.config_path.as_deref())?;
            let prompt = "Store the key \"workbench-probe\" with content \"workbench-ok\" in shared memory using memory_set, then read it back with memory_get and reply with its content.";
            let resp = ask_turn(
                &mcp_url,
                ctx.bearer_token.as_deref(),
                "scenario-memory-external",
                prompt,
                None,
                ASK_TIMEOUT,
                ctx.broadcaster.clone(),
            )
            .await?;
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

pub(super) async fn run_stdio_roundtrip(ctx: &ScenarioContext) -> ScenarioOutcome {
    let scomp_core_bin = require_scomp_core(ctx.scomp_core_bin.as_deref(), None)?;
    match ctx.target {
        TargetMode::Sandbox => {
            with_sandbox(ctx, SandboxOptions::default(), async |sandbox, _, _| {
                let config_path = sandbox.config_path().await.ok_or_else(|| {
                    WorkbenchError::Sandbox("sandbox missing config_path".to_owned())
                })?;
                verify_stdio_session(&scomp_core_bin, &config_path, true, ctx.broadcaster.clone())
                    .await
            })
            .await
        }
        TargetMode::External => {
            let config_path = resolve_stdio_config_path(ctx.config_path.as_deref(), None)?;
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
) -> ScenarioOutcome {
    let relay = ProgressRelay::new("scenario-stdio-roundtrip", broadcaster);
    let endpoint = McpEndpoint::stdio(scomp_core_bin, config_path);
    let client = connect(&endpoint, relay.clone()).await?;

    let mut steps = Vec::new();
    let outcome = async {
        let tools = client
            .list_all_tools()
            .await
            .map_err(|err| WorkbenchError::Mcp(format!("stdio tools/list failed: {err}")))?;
        let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        names.sort_unstable();
        let tools_ok = names
            == [
                "ask_assistant",
                "memory_delete",
                "memory_get",
                "memory_list",
                "memory_set",
            ];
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
        .await?;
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
            .await?;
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
