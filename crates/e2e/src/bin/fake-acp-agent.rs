//! Deterministic ACP v1 agent used by the end-to-end tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ContentBlock, ContentChunk, Implementation,
    InitializeRequest, InitializeResponse, LoadSessionRequest, LoadSessionResponse,
    McpCapabilities, McpServer, NewSessionRequest, NewSessionResponse, PermissionOption,
    PermissionOptionKind, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, ResumeSessionRequest, ResumeSessionResponse, SessionCapabilities,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionId, SessionNotification, SessionResumeCapabilities,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
    ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::{Agent, Client, Result, Stdio};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use tokio::sync::Notify;

struct FakeSession {
    mcp_servers: Vec<McpServer>,
    turns: Vec<(String, String)>,
    model: String,
    resumed: bool,
    cancelled: u32,
    cancel: Arc<Notify>,
}

impl FakeSession {
    fn new(mcp_servers: Vec<McpServer>, resumed: bool) -> Self {
        Self {
            mcp_servers,
            turns: Vec::new(),
            model: "default-model".to_owned(),
            resumed,
            cancelled: 0,
            cancel: Arc::new(Notify::new()),
        }
    }
}

fn model_config_options(current: &str) -> Vec<SessionConfigOption> {
    let mut option = SessionConfigOption::select(
        "model",
        "Model",
        current.to_owned(),
        vec![SessionConfigSelectOption::new(
            current.to_owned(),
            current.to_owned(),
        )],
    );
    option.category = Some(SessionConfigOptionCategory::Model);
    vec![option]
}

type Sessions = Arc<Mutex<HashMap<String, FakeSession>>>;

fn lock(sessions: &Sessions) -> Result<std::sync::MutexGuard<'_, HashMap<String, FakeSession>>> {
    sessions
        .lock()
        .map_err(|_| agent_client_protocol::Error::internal_error())
}

fn send_chunk(connection: &ConnectionTo<Client>, id: &SessionId, text: &str) -> Result<()> {
    connection.send_notification(SessionNotification::new(
        id.clone(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text))),
    ))
}

async fn connect_mcp(
    servers: Vec<McpServer>,
) -> std::result::Result<rmcp::service::RunningService<rmcp::RoleClient, ()>, String> {
    let Some(McpServer::Http(server)) = servers.into_iter().next() else {
        return Err("no http mcp server".to_owned());
    };
    let token = server
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("authorization"))
        .map(|header| header.value.trim_start_matches("Bearer ").to_owned())
        .ok_or("no authorization header")?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(server.url).auth_header(token),
    );
    ().serve(transport).await.map_err(|e| e.to_string())
}

async fn call_mcp(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &'static str,
    arguments: serde_json::Value,
) -> std::result::Result<rmcp::model::CallToolResult, String> {
    let mut params = CallToolRequestParams::new(name);
    params.arguments = arguments.as_object().cloned();
    client.call_tool(params).await.map_err(|e| e.to_string())
}

async fn memory_roundtrip(servers: Vec<McpServer>) -> std::result::Result<String, String> {
    let client = connect_mcp(servers).await?;
    call_mcp(
        &client,
        "note",
        serde_json::json!({"key": "fake-key", "content": "fake-value"}),
    )
    .await?;
    let got = call_mcp(&client, "recall", serde_json::json!({"key": "fake-key"})).await?;
    let content = got
        .structured_content
        .as_ref()
        .and_then(|value| value.get("content"))
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .ok_or("no content in recall result")?;
    let _ = client.cancel().await;
    Ok(format!("memory: {content}"))
}

async fn memory_lifecycle(servers: Vec<McpServer>) -> std::result::Result<String, String> {
    let client = connect_mcp(servers).await?;
    for (key, content) in [("alpha/one", "v1"), ("alpha/two", "v2"), ("beta/one", "v3")] {
        call_mcp(
            &client,
            "note",
            serde_json::json!({"key": key, "content": content}),
        )
        .await?;
    }

    let alpha = call_mcp(&client, "search", serde_json::json!({"prefix": "alpha/"})).await?;
    let alpha_entries = alpha
        .structured_content
        .as_ref()
        .and_then(|v| v.get("entries"))
        .and_then(|v| v.as_array())
        .ok_or("missing entries in alpha search")?;
    if alpha_entries.len() != 2 {
        return Err(format!(
            "expected 2 alpha entries, got {}",
            alpha_entries.len()
        ));
    }

    let all = call_mcp(&client, "search", serde_json::json!({})).await?;
    let all_entries = all
        .structured_content
        .as_ref()
        .and_then(|v| v.get("entries"))
        .and_then(|v| v.as_array())
        .ok_or("missing entries in full search")?;
    if all_entries.len() < 3 {
        return Err(format!(
            "expected at least 3 entries, got {}",
            all_entries.len()
        ));
    }

    let first_del = call_mcp(&client, "forget", serde_json::json!({"key": "alpha/one"})).await?;
    if first_del
        .structured_content
        .as_ref()
        .and_then(|v| v.get("deleted"))
        .and_then(|v| v.as_bool())
        != Some(true)
    {
        return Err("expected first forget to return deleted: true".to_owned());
    }

    let second_del = call_mcp(&client, "forget", serde_json::json!({"key": "alpha/one"})).await?;
    if second_del
        .structured_content
        .as_ref()
        .and_then(|v| v.get("deleted"))
        .and_then(|v| v.as_bool())
        != Some(false)
    {
        return Err("expected second forget to return deleted: false".to_owned());
    }

    let missing = call_mcp(&client, "recall", serde_json::json!({"key": "alpha/one"})).await?;
    if missing.is_error != Some(true) {
        return Err("expected recall on deleted key to fail".to_owned());
    }

    let _ = client.cancel().await;
    Ok("memory-lifecycle: ok".to_owned())
}

async fn run_prompt(
    sessions: Sessions,
    slow_release: Arc<Notify>,
    connection: ConnectionTo<Client>,
    session_id: SessionId,
    question: String,
) -> Result<StopReason> {
    let key = session_id.to_string();
    let (previous, resumed, cancelled, cancel, servers, model) = {
        let guard = lock(&sessions)?;
        let session = guard
            .get(&key)
            .ok_or_else(agent_client_protocol::Error::invalid_params)?;
        (
            session
                .turns
                .iter()
                .map(|(question, _)| question.clone())
                .collect::<Vec<_>>(),
            session.resumed,
            session.cancelled,
            Arc::clone(&session.cancel),
            session.mcp_servers.clone(),
            session.model.clone(),
        )
    };
    let answer = match question.as_str() {
        "history" => format!("history: {}", previous.join(" | ")),
        "model" => format!("model: {model}"),
        "session" => format!("session {key} resumed={resumed} cancelled={cancelled}"),
        "memory-roundtrip" => memory_roundtrip(servers)
            .await
            .unwrap_or_else(|error| format!("memory error: {error}")),
        "memory-lifecycle" => memory_lifecycle(servers)
            .await
            .unwrap_or_else(|error| format!("memory error: {error}")),
        "refuse" => return Ok(StopReason::Refusal),
        "slow-busy" => {
            send_chunk(&connection, &session_id, "slow-busy: ")?;
            slow_release.notified().await;
            send_chunk(&connection, &session_id, "done")?;
            record(&sessions, &key, &question, "slow-busy: done")?;
            return Ok(StopReason::EndTurn);
        }
        "release-slow" => {
            slow_release.notify_one();
            "released".to_owned()
        }
        "permission" => {
            let request = RequestPermissionRequest::new(
                session_id.clone(),
                ToolCallUpdate::new(
                    ToolCallId::new("fake-tool-call"),
                    ToolCallUpdateFields::new().title("fake action"),
                ),
                vec![
                    PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                    PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
                ],
            );
            match connection.send_request(request).block_task().await?.outcome {
                RequestPermissionOutcome::Selected(selected) => {
                    format!("permission: {}", selected.option_id)
                }
                _ => "permission: cancelled".to_owned(),
            }
        }
        "sleep" => {
            cancel.notified().await;
            if let Some(session) = lock(&sessions)?.get_mut(&key) {
                session.cancelled += 1;
            }
            return Ok(StopReason::Cancelled);
        }
        "progress-loop" => {
            // Emits a sign-of-life chunk every ~200 ms (rearming the harness
            // idle deadline) until session/cancel arrives, then mirrors
            // "sleep": count the cancel and report StopReason::Cancelled.
            loop {
                tokio::select! {
                    _ = cancel.notified() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                        send_chunk(&connection, &session_id, "progress")?;
                    }
                }
            }
            if let Some(session) = lock(&sessions)?.get_mut(&key) {
                session.cancelled += 1;
            }
            return Ok(StopReason::Cancelled);
        }
        other => {
            send_chunk(&connection, &session_id, "echo: ")?;
            send_chunk(&connection, &session_id, other)?;
            let assistant = format!("echo: {other}");
            record(&sessions, &key, &question, &assistant)?;
            return Ok(StopReason::EndTurn);
        }
    };
    send_chunk(&connection, &session_id, &answer)?;
    record(&sessions, &key, &question, &answer)?;
    Ok(StopReason::EndTurn)
}

fn record(sessions: &Sessions, key: &str, question: &str, assistant: &str) -> Result<()> {
    if let Some(session) = lock(sessions)?.get_mut(key) {
        session
            .turns
            .push((question.to_owned(), assistant.to_owned()));
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let load_only = args.iter().any(|arg| arg == "--load-only");
    let no_load = args.iter().any(|arg| arg == "--no-load");
    let load_hang = args.iter().any(|arg| arg == "--load-hang");
    let load_stream_hang = args.iter().any(|arg| arg == "--load-stream-hang");
    let load_delay_ms = args
        .windows(2)
        .find(|pair| pair[0] == "--load-delay-ms")
        .and_then(|pair| pair[1].parse::<u64>().ok())
        .unwrap_or(0);
    let cancel_log = args
        .windows(2)
        .find(|pair| pair[0] == "--cancel-log")
        .map(|pair| PathBuf::from(&pair[1]));
    let sessions: Sessions = Arc::default();
    let slow_release = Arc::new(Notify::new());
    let counter = Arc::new(Mutex::new(0_u32));

    let new_sessions = Arc::clone(&sessions);
    let resume_sessions = Arc::clone(&sessions);
    let load_sessions = Arc::clone(&sessions);
    let config_sessions = Arc::clone(&sessions);
    let cancel_sessions = Arc::clone(&sessions);
    let prompt_sessions = Arc::clone(&sessions);

    Agent
        .v1()
        .name("fake-acp-agent")
        .on_receive_request(
            async move |request: InitializeRequest, responder, _connection| {
                let session_capabilities = if load_only || no_load {
                    SessionCapabilities::new()
                } else {
                    SessionCapabilities::new().resume(SessionResumeCapabilities::new())
                };
                responder.respond(
                    InitializeResponse::new(request.protocol_version)
                        .agent_capabilities(
                            AgentCapabilities::new()
                                .load_session(!no_load)
                                .mcp_capabilities(McpCapabilities::new().http(true))
                                .session_capabilities(session_capabilities),
                        )
                        .agent_info(Implementation::new("fake-acp-agent", "0.0.0")),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, _connection| {
                let number = {
                    let mut counter = counter
                        .lock()
                        .map_err(|_| agent_client_protocol::Error::internal_error())?;
                    *counter += 1;
                    *counter
                };
                let id = format!("fake-session-{}-{number}", std::process::id());
                let session = FakeSession::new(request.mcp_servers, false);
                let options = model_config_options(&session.model);
                lock(&new_sessions)?.insert(id.clone(), session);
                responder.respond(NewSessionResponse::new(id).config_options(options))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ResumeSessionRequest, responder, _connection| {
                if load_only || no_load {
                    return responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found());
                }
                let session = FakeSession::new(request.mcp_servers, true);
                let options = model_config_options(&session.model);
                lock(&resume_sessions)?.insert(request.session_id.to_string(), session);
                responder.respond(ResumeSessionResponse::new().config_options(options))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest,
                        responder,
                        connection: ConnectionTo<Client>| {
                if no_load {
                    return responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found());
                }
                if load_hang && request.session_id.0.as_ref() == "hang" {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                }
                if load_stream_hang && request.session_id.0.as_ref() == "hang" {
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                    while tokio::time::Instant::now() < deadline {
                        connection.send_notification(SessionNotification::new(
                            request.session_id.clone(),
                            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(
                                "replaying",
                            ))),
                        ))?;
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                }
                let (turns_to_replay, options) = {
                    let mut guard = lock(&load_sessions)?;
                    let session = match guard.entry(request.session_id.to_string()) {
                        std::collections::hash_map::Entry::Occupied(entry) => {
                            let existing = entry.into_mut();
                            existing.mcp_servers = request.mcp_servers;
                            existing.resumed = true;
                            existing
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(FakeSession::new(request.mcp_servers, true))
                        }
                    };
                    (session.turns.clone(), model_config_options(&session.model))
                };
                for (user_text, assistant_text) in turns_to_replay {
                    connection.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(
                            user_text.as_str(),
                        ))),
                    ))?;
                    connection.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(
                            assistant_text.as_str(),
                        ))),
                    ))?;
                }
                if load_delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(load_delay_ms)).await;
                }
                responder.respond(LoadSessionResponse::new().config_options(options))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest, responder, _connection| {
                let mut guard = lock(&config_sessions)?;
                let Some(session) = guard.get_mut(&request.session_id.to_string()) else {
                    return responder
                        .respond_with_error(agent_client_protocol::Error::invalid_params());
                };
                match (request.config_id.0.as_ref(), request.value) {
                    ("model", SessionConfigOptionValue::ValueId { value }) => {
                        session.model = value.0.to_string();
                        let options = model_config_options(&session.model);
                        responder.respond(SetSessionConfigOptionResponse::new(options))
                    }
                    _ => {
                        responder.respond_with_error(agent_client_protocol::Error::invalid_params())
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: CancelNotification, _connection| {
                if let Some(path) = cancel_log.as_deref() {
                    std::fs::write(path, b"cancel\n")
                        .map_err(|_| agent_client_protocol::Error::internal_error())?;
                }
                if let Some(session) =
                    lock(&cancel_sessions)?.get(&notification.session_id.to_string())
                {
                    session.cancel.notify_one();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection: ConnectionTo<Client>| {
                let question = request
                    .prompt
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::Text(text) => Some(text.text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let sessions = Arc::clone(&prompt_sessions);
                let slow_release = Arc::clone(&slow_release);
                let task_connection = connection.clone();
                connection.spawn(async move {
                    match run_prompt(
                        sessions,
                        slow_release,
                        task_connection,
                        request.session_id,
                        question,
                    )
                    .await
                    {
                        Ok(reason) => responder.respond(PromptResponse::new(reason)),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(Stdio::new())
        .await
}
