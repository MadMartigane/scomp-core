//! ACP client harness: one lazily started agent process serving many turns.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ClientCapabilities, ContentBlock, HttpHeader,
    Implementation, InitializeRequest, LoadSessionRequest, McpServer, McpServerHttp,
    NewSessionRequest, PermissionOption, PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigId, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigValueId, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio::task::JoinHandle;

use crate::{BoxFuture, Harness, HarnessError, PermissionDefault, Progress, Turn, TurnOutcome};

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_GRACE: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

type Sinks = Arc<Mutex<HashMap<SessionId, UnboundedSender<SessionUpdate>>>>;
type Handshake = Result<(ConnectionTo<Agent>, AgentCapabilities), String>;

/// An HTTP MCP server handed to the harness in `session/new`.
#[derive(Debug, Clone)]
pub struct HttpMcpServer {
    pub name: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct AcpHarnessConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Absolute session working directory.
    pub workdir: PathBuf,
    pub turn_timeout: Duration,
    pub permission_default: PermissionDefault,
    pub mcp_servers: Vec<HttpMcpServer>,
    /// Optional ACP model ID applied via `session/set_config_option` whenever
    /// a session is created, resumed, or loaded.
    pub model: Option<String>,
}

struct Live {
    connection: ConnectionTo<Agent>,
    capabilities: AgentCapabilities,
    sessions: HashSet<SessionId>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), agent_client_protocol::Error>>,
}

pub struct AcpHarness {
    config: AcpHarnessConfig,
    sinks: Sinks,
    live: AsyncMutex<Option<Live>>,
}

impl AcpHarness {
    /// Creates the harness without starting any process.
    #[must_use]
    pub fn new(config: AcpHarnessConfig) -> Self {
        Self {
            config,
            sinks: Arc::default(),
            live: AsyncMutex::new(None),
        }
    }

    fn spawn_error(&self, reason: impl Into<String>) -> HarnessError {
        HarnessError::Spawn {
            command: self.config.command.clone(),
            reason: reason.into(),
        }
    }

    /// Starts the harness process unless a live connection exists.
    async fn start(&self) -> Result<Live, HarnessError> {
        let agent = AcpAgent::new(
            AcpAgentConfig::new(&self.config.command)
                .args(self.config.args.clone())
                .envs(self.config.env.clone()),
        );
        let sinks = Arc::clone(&self.sinks);
        let permission_default = self.config.permission_default;
        let (ready_tx, ready_rx) = oneshot::channel::<Handshake>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let connection_task = Client
            .v1()
            .name("scomp-core")
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    route_update(&sinks, notification);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, _cx| {
                    let outcome = choose_permission(&request.options, permission_default);
                    tracing::info!(
                        tool = ?request.tool_call.fields.title,
                        ?outcome,
                        "answered harness permission request"
                    );
                    responder.respond(RequestPermissionResponse::new(outcome))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |connection: ConnectionTo<Agent>| {
                let request = InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("scomp-core", env!("CARGO_PKG_VERSION")))
                    .client_capabilities(ClientCapabilities::default());
                match connection.send_request(request).block_task().await {
                    Ok(response) => {
                        let _ =
                            ready_tx.send(Ok((connection.clone(), response.agent_capabilities)));
                        let _ = stop_rx.await;
                        Ok(())
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        Err(error)
                    }
                }
            });
        let mut task = tokio::spawn(connection_task);

        match tokio::time::timeout(INITIALIZE_TIMEOUT, ready_rx).await {
            Ok(Ok(Ok((connection, capabilities)))) => Ok(Live {
                connection,
                capabilities,
                sessions: HashSet::new(),
                stop: stop_tx,
                task,
            }),
            Ok(Ok(Err(reason))) => Err(self.spawn_error(reason)),
            Ok(Err(_)) => {
                let reason = match (&mut task).await {
                    Ok(Err(error)) => error.to_string(),
                    Ok(Ok(())) => "the connection closed before initialization".to_owned(),
                    Err(error) => error.to_string(),
                };
                Err(self.spawn_error(reason))
            }
            Err(_) => {
                task.abort();
                Err(self.spawn_error(format!(
                    "no initialize response within {}s",
                    INITIALIZE_TIMEOUT.as_secs()
                )))
            }
        }
    }

    /// Returns the connection, its capabilities and whether the session is
    /// already live, starting or restarting the harness process as needed.
    async fn connection_for(
        &self,
        session_id: Option<&SessionId>,
    ) -> Result<(ConnectionTo<Agent>, AgentCapabilities, bool), HarnessError> {
        let mut guard = self.live.lock().await;
        if guard
            .as_ref()
            .is_none_or(|live| live.connection.termination().is_some())
        {
            if let Some(dead) = guard.take() {
                dead.task.abort();
            }
            *guard = Some(self.start().await?);
        }
        let live = guard
            .as_ref()
            .ok_or_else(|| self.spawn_error("harness connection unavailable"))?;
        let known = session_id.is_some_and(|id| live.sessions.contains(id));
        Ok((live.connection.clone(), live.capabilities.clone(), known))
    }

    async fn remember_session(&self, session_id: &SessionId) {
        if let Some(live) = self.live.lock().await.as_mut() {
            live.sessions.insert(session_id.clone());
        }
    }

    fn mcp_servers(&self, capabilities: &AgentCapabilities) -> Vec<McpServer> {
        if self.config.mcp_servers.is_empty() {
            return Vec::new();
        }
        if !capabilities.mcp_capabilities.http {
            tracing::warn!(
                "harness does not accept HTTP MCP servers; shared memory is unavailable"
            );
            return Vec::new();
        }
        self.config
            .mcp_servers
            .iter()
            .map(|server| {
                let headers = server
                    .headers
                    .iter()
                    .map(|(name, value)| HttpHeader::new(name, value))
                    .collect::<Vec<_>>();
                McpServer::Http(McpServerHttp::new(&server.name, &server.url).headers(headers))
            })
            .collect()
    }

    /// Applies the configured model via `session/set_config_option` when set.
    async fn apply_model_option(
        &self,
        connection: &ConnectionTo<Agent>,
        session_id: &SessionId,
        config_options: Option<&[SessionConfigOption]>,
    ) -> Result<(), HarnessError> {
        let Some(model) = self.config.model.as_ref() else {
            return Ok(());
        };
        let config_id = model_config_id(config_options);
        connection
            .send_request(SetSessionConfigOptionRequest::new(
                session_id.clone(),
                config_id,
                SessionConfigOptionValue::ValueId {
                    value: SessionConfigValueId::new(model.as_str()),
                },
            ))
            .block_task()
            .await
            .map_err(protocol_error)?;
        tracing::debug!(%session_id, %model, "applied ACP session model");
        Ok(())
    }

    /// Opens a new session, or resumes the given one when not live yet.
    async fn open_session(
        &self,
        connection: &ConnectionTo<Agent>,
        capabilities: &AgentCapabilities,
        requested: Option<SessionId>,
        already_live: bool,
    ) -> Result<SessionId, HarnessError> {
        let mcp_servers = self.mcp_servers(capabilities);
        let workdir = self.config.workdir.clone();
        let (session_id, config_options) = match requested {
            None => {
                let response = connection
                    .send_request(NewSessionRequest::new(workdir).mcp_servers(mcp_servers))
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (response.session_id, response.config_options)
            }
            Some(id) if already_live => return Ok(id),
            Some(id) if capabilities.session_capabilities.resume.is_some() => {
                let response = connection
                    .send_request(
                        ResumeSessionRequest::new(id.clone(), workdir).mcp_servers(mcp_servers),
                    )
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (id, response.config_options)
            }
            Some(id) if capabilities.load_session => {
                let response = connection
                    .send_request(
                        LoadSessionRequest::new(id.clone(), workdir).mcp_servers(mcp_servers),
                    )
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (id, response.config_options)
            }
            Some(_) => return Err(HarnessError::ResumeUnsupported),
        };
        self.apply_model_option(connection, &session_id, config_options.as_deref())
            .await?;
        self.remember_session(&session_id).await;
        Ok(session_id)
    }

    async fn ask_inner(
        &self,
        turn: Turn,
        progress: UnboundedSender<Progress>,
    ) -> Result<TurnOutcome, HarnessError> {
        let requested = turn.session_id.map(SessionId::new);
        let (connection, capabilities, already_live) =
            self.connection_for(requested.as_ref()).await?;
        let session_id = self
            .open_session(&connection, &capabilities, requested, already_live)
            .await?;

        let (updates_tx, mut updates) = mpsc::unbounded_channel();
        let mut turn_guard = TurnGuard::register(
            Arc::clone(&self.sinks),
            connection.clone(),
            session_id.clone(),
            updates_tx,
        )?;

        let prompt = connection
            .send_request(PromptRequest::new(
                session_id.clone(),
                vec![ContentBlock::Text(TextContent::new(turn.question))],
            ))
            .block_task();
        tokio::pin!(prompt);
        let deadline = tokio::time::sleep(self.config.turn_timeout);
        tokio::pin!(deadline);

        let mut answer = String::new();
        let stop_reason = loop {
            tokio::select! {
                response = &mut prompt => {
                    turn_guard.completed();
                    break response.map_err(protocol_error)?.stop_reason;
                }
                Some(update) = updates.recv() => {
                    record_update(&update, &mut answer, &progress);
                }
                () = &mut deadline => {
                    turn_guard.cancel();
                    let _ = tokio::time::timeout(CANCEL_GRACE, &mut prompt).await;
                    return Err(HarnessError::TimedOut(self.config.turn_timeout.as_secs()));
                }
            }
        };
        drain_updates(&mut updates, &mut answer, &progress);

        match stop_reason {
            StopReason::Refusal => Err(HarnessError::Refused),
            StopReason::Cancelled => Err(HarnessError::Cancelled),
            _ => Ok(TurnOutcome {
                session_id: session_id.to_string(),
                answer,
            }),
        }
    }

    async fn shutdown_inner(&self) {
        let Some(live) = self.live.lock().await.take() else {
            return;
        };
        let _ = live.stop.send(());
        match tokio::time::timeout(SHUTDOWN_TIMEOUT, live.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => tracing::warn!(%error, "harness connection ended with an error"),
            Ok(Err(error)) => tracing::warn!(%error, "harness connection task failed"),
            Err(_) => tracing::warn!(
                "harness did not exit within {}s",
                SHUTDOWN_TIMEOUT.as_secs()
            ),
        }
    }
}

impl Harness for AcpHarness {
    fn ask<'a>(
        &'a self,
        turn: Turn,
        progress: UnboundedSender<Progress>,
    ) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>> {
        Box::pin(self.ask_inner(turn, progress))
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.shutdown_inner())
    }
}

/// Owns the update sink of a running turn and cancels the turn when dropped
/// before completion (for example when the MCP request is dropped).
struct TurnGuard {
    sinks: Sinks,
    connection: ConnectionTo<Agent>,
    session_id: SessionId,
    needs_cancel: bool,
}

impl TurnGuard {
    fn register(
        sinks: Sinks,
        connection: ConnectionTo<Agent>,
        session_id: SessionId,
        sink: UnboundedSender<SessionUpdate>,
    ) -> Result<Self, HarnessError> {
        {
            let mut registered = sinks
                .lock()
                .map_err(|_| HarnessError::Protocol("update sinks lock poisoned".to_owned()))?;
            if registered.contains_key(&session_id) {
                return Err(HarnessError::Busy);
            }
            registered.insert(session_id.clone(), sink);
        }
        Ok(Self {
            sinks,
            connection,
            session_id,
            needs_cancel: true,
        })
    }

    fn completed(&mut self) {
        self.needs_cancel = false;
    }

    /// Sends `session/cancel` once.
    fn cancel(&mut self) {
        if std::mem::take(&mut self.needs_cancel) {
            let notification = CancelNotification::new(self.session_id.clone());
            if let Err(error) = self.connection.send_notification(notification) {
                tracing::warn!(%error, "failed to send session/cancel");
            }
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.cancel();
        if let Ok(mut registered) = self.sinks.lock() {
            registered.remove(&self.session_id);
        }
    }
}

fn model_config_id(config_options: Option<&[SessionConfigOption]>) -> SessionConfigId {
    config_options
        .into_iter()
        .flatten()
        .find(|opt| opt.category == Some(SessionConfigOptionCategory::Model))
        .map_or_else(|| SessionConfigId::new("model"), |opt| opt.id.clone())
}

fn protocol_error(error: agent_client_protocol::Error) -> HarnessError {
    HarnessError::Protocol(error.to_string())
}

/// Forwards a notification to the turn that owns its session; never blocks.
fn route_update(sinks: &Sinks, notification: SessionNotification) {
    let Ok(registered) = sinks.lock() else {
        return;
    };
    if let Some(sink) = registered.get(&notification.session_id) {
        let _ = sink.send(notification.update);
    }
}

fn record_update(
    update: &SessionUpdate,
    answer: &mut String,
    progress: &UnboundedSender<Progress>,
) {
    let kind = match update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            if let ContentBlock::Text(text) = &chunk.content {
                answer.push_str(&text.text);
            }
            Progress::Message
        }
        SessionUpdate::AgentThoughtChunk(_) => Progress::Thought,
        SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => Progress::ToolCall,
        _ => Progress::Other,
    };
    let _ = progress.send(kind);
}

fn drain_updates(
    updates: &mut UnboundedReceiver<SessionUpdate>,
    answer: &mut String,
    progress: &UnboundedSender<Progress>,
) {
    while let Ok(update) = updates.try_recv() {
        record_update(&update, answer, progress);
    }
}

fn choose_permission(
    options: &[PermissionOption],
    default: PermissionDefault,
) -> RequestPermissionOutcome {
    let preferred = match default {
        PermissionDefault::Reject => [
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ],
        PermissionDefault::Allow => [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ],
    };
    preferred
        .iter()
        .find_map(|kind| options.iter().find(|option| option.kind == *kind))
        .map_or(RequestPermissionOutcome::Cancelled, |option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption::new(id.to_owned(), id, kind)
    }

    fn selected_id(outcome: &RequestPermissionOutcome) -> Option<String> {
        match outcome {
            RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.to_string()),
            _ => None,
        }
    }

    #[test]
    fn reject_prefers_reject_once() {
        let options = [
            option("allow_once", PermissionOptionKind::AllowOnce),
            option("reject_always", PermissionOptionKind::RejectAlways),
            option("reject_once", PermissionOptionKind::RejectOnce),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert_eq!(selected_id(&outcome).as_deref(), Some("reject_once"));
    }

    #[test]
    fn reject_falls_back_to_reject_always() {
        let options = [
            option("allow_once", PermissionOptionKind::AllowOnce),
            option("reject_always", PermissionOptionKind::RejectAlways),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert_eq!(selected_id(&outcome).as_deref(), Some("reject_always"));
    }

    #[test]
    fn reject_without_reject_option_cancels() {
        let options = [option("allow_once", PermissionOptionKind::AllowOnce)];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert!(matches!(outcome, RequestPermissionOutcome::Cancelled));
    }

    #[test]
    fn allow_prefers_allow_once() {
        let options = [
            option("reject_once", PermissionOptionKind::RejectOnce),
            option("allow_always", PermissionOptionKind::AllowAlways),
            option("allow_once", PermissionOptionKind::AllowOnce),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Allow);
        assert_eq!(selected_id(&outcome).as_deref(), Some("allow_once"));
    }

    fn select_option(
        id: &str,
        category: Option<SessionConfigOptionCategory>,
    ) -> SessionConfigOption {
        use agent_client_protocol::v1::schema::SessionConfigSelectOption;

        let mut option = SessionConfigOption::select(
            id.to_owned(),
            id,
            "default",
            vec![SessionConfigSelectOption::new("default", "Default")],
        );
        option.category = category;
        option
    }

    #[test]
    fn model_config_id_prefers_model_category() {
        let options = [
            select_option("mode", Some(SessionConfigOptionCategory::Mode)),
            select_option(
                "thought_level",
                Some(SessionConfigOptionCategory::ThoughtLevel),
            ),
            select_option("llm_model", Some(SessionConfigOptionCategory::Model)),
        ];
        assert_eq!(model_config_id(Some(&options)).0.as_ref(), "llm_model");
    }

    #[test]
    fn model_config_id_falls_back_to_model() {
        assert_eq!(model_config_id(None).0.as_ref(), "model");

        let options = [
            select_option("mode", Some(SessionConfigOptionCategory::Mode)),
            select_option(
                "thought_level",
                Some(SessionConfigOptionCategory::ThoughtLevel),
            ),
        ];
        assert_eq!(model_config_id(Some(&options)).0.as_ref(), "model");
    }
}
