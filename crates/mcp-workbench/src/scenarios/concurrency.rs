//! Concurrency and turn cancellation scenarios (`concurrent-busy`, `timeout-cancel`).

use std::time::Duration;

use super::{
    ASK_TIMEOUT, BUSY_PROGRESS_TIMEOUT, ScenarioContext, ScenarioOutcome, ask_turn,
    is_conversation_id, parse_session_answer, step, with_sandbox,
};
use crate::mcp_client::{
    McpEndpoint, ProgressRelay, call_task_cancel, call_task_create, call_task_get, connect,
    wait_for_task_terminal,
};
use crate::model::{SandboxOptions, WorkbenchError};

pub(super) async fn run_concurrent_busy(ctx: &ScenarioContext) -> ScenarioOutcome {
    with_sandbox(ctx, SandboxOptions::default(), async |_, mcp_url, token| {
        let mut steps = Vec::new();

        let seed = ask_turn(
            mcp_url,
            Some(token),
            "scenario-busy-seed",
            "hello",
            None,
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
        let conv_id = seed.conversation_id.ok_or_else(|| {
            WorkbenchError::Mcp("seed turn did not return conversation_id".to_owned())
        })?;
        steps.push(step(
            "Seed conversation",
            seed.ok && is_conversation_id(&conv_id),
            format!("conversation_id={conv_id}"),
        ));

        let relay = ProgressRelay::new("scenario-slow-busy", ctx.broadcaster.clone());
        let endpoint = McpEndpoint::http(mcp_url, Some(token));
        let client = connect(&endpoint, relay).await?;

        let created = call_task_create(&client, "ask", "slow-busy", Some(&conv_id)).await?;
        let slow_task_id = created
            .get("task_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| WorkbenchError::Mcp("slow-busy task_create missing task_id".to_owned()))?
            .to_owned();

        // Wait until the slow-busy turn has started and acquired the ACP session lock.
        let started = std::time::Instant::now();
        loop {
            let snap = call_task_get(&client, &slow_task_id).await?;
            let status_msg = snap
                .get("status_message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if status_msg != "starting" {
                break;
            }
            if started.elapsed() > BUSY_PROGRESS_TIMEOUT {
                let _ = client.cancel().await;
                return Err(WorkbenchError::Mcp(
                    "timed out waiting for slow-busy task to advance beyond starting".to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let busy_resp = ask_turn(
            mcp_url,
            Some(token),
            "scenario-busy-probe",
            "hello",
            Some(&conv_id),
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;

        let busy_err = busy_resp.error.clone().unwrap_or_default();
        let busy_ok =
            !busy_resp.ok && busy_err.contains("a turn is already running in this conversation");
        steps.push(step(
            "Concurrent turn returns Busy",
            busy_ok,
            format!("ok={}, error=\"{busy_err}\"", busy_resp.ok),
        ));

        let release_resp = ask_turn(
            mcp_url,
            Some(token),
            "scenario-busy-release",
            "release-slow",
            None,
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
        let release_ok = release_resp.ok;
        steps.push(step(
            "Send release-slow",
            release_ok,
            format!("answer={:?}", release_resp.answer),
        ));

        let slow_snap = wait_for_task_terminal(
            &client,
            &slow_task_id,
            ASK_TIMEOUT,
            Duration::from_millis(50),
        )
        .await?;
        let _ = client.cancel().await;

        let slow_status = slow_snap
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let slow_answer = slow_snap.get("answer").and_then(serde_json::Value::as_str);
        let slow_ok = slow_status == "completed" && slow_answer == Some("slow-busy: done");
        steps.push(step(
            "In-flight slow-busy completes",
            slow_ok,
            format!("status={slow_status}, answer={slow_answer:?}"),
        ));

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            "Concurrent turn returned Busy and slow-busy completed after release-slow".to_owned()
        } else {
            "Concurrent Busy check failed".to_owned()
        };
        Ok((summary, steps))
    })
    .await
}

pub(super) async fn run_timeout_cancel(ctx: &ScenarioContext) -> ScenarioOutcome {
    let opts = SandboxOptions {
        turn_timeout_secs: 1,
        ..SandboxOptions::default()
    };
    with_sandbox(ctx, opts, async |sandbox, mcp_url, token| {
        let mut steps = Vec::new();

        let seed = ask_turn(
            mcp_url,
            Some(token),
            "scenario-timeout-seed",
            "hello",
            None,
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
        let conv_id = seed.conversation_id.ok_or_else(|| {
            WorkbenchError::Mcp("seed turn did not return conversation_id".to_owned())
        })?;
        steps.push(step(
            "Seed conversation",
            seed.ok && is_conversation_id(&conv_id),
            format!("conversation_id={conv_id}"),
        ));

        let sleep_resp = ask_turn(
            mcp_url,
            Some(token),
            "scenario-timeout-sleep",
            "sleep",
            Some(&conv_id),
            Duration::from_secs(15),
            ctx.broadcaster.clone(),
        )
        .await?;
        let expected_err = "turn timed out after 1s and was cancelled";
        let timeout_ok = !sleep_resp.ok && sleep_resp.error.as_deref() == Some(expected_err);
        steps.push(step(
            "Server times out and cancels sleep turn",
            timeout_ok,
            format!("error={:?}", sleep_resp.error),
        ));

        let session_resp = ask_turn(
            mcp_url,
            Some(token),
            "scenario-timeout-verify",
            "session",
            Some(&conv_id),
            ASK_TIMEOUT,
            ctx.broadcaster.clone(),
        )
        .await?;
        let session_answer = session_resp.answer.clone().unwrap_or_default();
        let cancelled_ok =
            session_resp.ok && parse_session_answer(&session_answer, false, 1).is_ok();
        steps.push(step(
            "Verify ACP cancelled=1",
            cancelled_ok,
            format!("answer=\"{session_answer}\""),
        ));

        let restarted = sandbox
            .restart(Some(SandboxOptions {
                turn_timeout_secs: 30,
                ..SandboxOptions::default()
            }))
            .await?;
        let cancel_url = restarted.mcp_url.ok_or_else(|| {
            WorkbenchError::Sandbox("restarted sandbox missing mcp_url".to_owned())
        })?;
        let endpoint = McpEndpoint::http(&cancel_url, Some(token));
        let client = connect(&endpoint, ProgressRelay::new("scenario-task-cancel", None)).await?;
        let created = call_task_create(&client, "ask", "sleep", None).await?;
        let task_id = created
            .get("task_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| WorkbenchError::Mcp("task_create missing task_id".to_owned()))?
            .to_owned();
        let cancel_res = call_task_cancel(&client, &task_id).await?;
        let _ = client.cancel().await;
        let cancel_ok =
            cancel_res.get("status").and_then(serde_json::Value::as_str) == Some("cancelled");
        steps.push(step(
            "task_cancel cancels active sleep task",
            cancel_ok,
            format!("response={cancel_res}"),
        ));

        let all_ok = steps.iter().all(|s| s.passed);
        let summary = if all_ok {
            "Turn timed out after 1s (cancelled=1) and task_cancel stopped active task".to_owned()
        } else {
            "Timeout or task_cancel check failed".to_owned()
        };
        Ok((summary, steps))
    })
    .await
}
