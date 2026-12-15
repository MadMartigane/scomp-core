//! Conversation persistence and restart resume scenarios (`conversation-resume`, `restart-resume`).

use tokio::sync::broadcast;

use super::{
    ASK_TIMEOUT, ScenarioContext, ScenarioOutcome, ask_turn, is_conversation_id,
    parse_session_answer, step, with_http_target, with_sandbox,
};
use crate::model::{SandboxOptions, WorkbenchError, WorkbenchEvent};

pub(super) async fn run_conversation_resume(ctx: &ScenarioContext) -> ScenarioOutcome {
    with_http_target(ctx, async |mcp_url, bearer_token, is_sandbox| {
        verify_conversation_resume(mcp_url, bearer_token, is_sandbox, ctx.broadcaster.clone()).await
    })
    .await
}

async fn verify_conversation_resume(
    mcp_url: &str,
    bearer_token: Option<&str>,
    is_sandbox: bool,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
) -> ScenarioOutcome {
    let mut steps = Vec::new();
    let first = ask_turn(
        mcp_url,
        bearer_token,
        "scenario-resume-1",
        "first",
        None,
        ASK_TIMEOUT,
        broadcaster.clone(),
    )
    .await?;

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
    let second = ask_turn(
        mcp_url,
        bearer_token,
        "scenario-resume-2",
        follow_up_prompt,
        Some(&conv_id),
        ASK_TIMEOUT,
        broadcaster.clone(),
    )
    .await?;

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

    let unknown = ask_turn(
        mcp_url,
        bearer_token,
        "scenario-resume-unknown",
        "history",
        Some("0000"),
        ASK_TIMEOUT,
        broadcaster,
    )
    .await?;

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

pub(super) async fn run_restart_resume(ctx: &ScenarioContext) -> ScenarioOutcome {
    with_sandbox(
        ctx,
        SandboxOptions::default(),
        async |sandbox, mcp_url, token| {
            let mut steps = Vec::new();

            let turn1 = ask_turn(
                mcp_url,
                Some(token),
                "scenario-restart-1",
                "session",
                None,
                ASK_TIMEOUT,
                ctx.broadcaster.clone(),
            )
            .await?;
            let conv_id = turn1.conversation_id.clone().unwrap_or_default();
            let answer1 = turn1.answer.clone().unwrap_or_default();
            let session_before = parse_session_answer(&answer1, false, 0)?;
            steps.push(step(
                "Pre-restart session",
                turn1.ok && is_conversation_id(&conv_id),
                format!("conversation_id={conv_id}, acp_session={session_before}"),
            ));

            let restarted = sandbox.restart(None).await?;
            let new_mcp_url = restarted.mcp_url.ok_or_else(|| {
                WorkbenchError::Sandbox("restarted sandbox missing mcp_url".to_owned())
            })?;
            steps.push(step(
                "Restart sandbox preserving SQLite DB",
                restarted.running && restarted.restart_count == 1,
                format!(
                    "new mcp_url={new_mcp_url}, restarts={}",
                    restarted.restart_count
                ),
            ));

            let turn2 = ask_turn(
                &new_mcp_url,
                Some(token),
                "scenario-restart-2",
                "session",
                Some(&conv_id),
                ASK_TIMEOUT,
                ctx.broadcaster.clone(),
            )
            .await?;
            let answer2 = turn2.answer.clone().unwrap_or_default();
            let session_after = parse_session_answer(&answer2, true, 0)?;
            let match_ok = turn2.ok && session_after == session_before;
            steps.push(step(
                "Post-restart resume",
                match_ok,
                format!("acp_session={session_after}, answer=\"{answer2}\""),
            ));

            let summary = if match_ok {
                format!(
                    "Conversation {conv_id} resumed ACP session {session_before} across restart"
                )
            } else {
                "Post-restart ACP session mismatch".to_owned()
            };
            Ok((summary, steps))
        },
    )
    .await
}
