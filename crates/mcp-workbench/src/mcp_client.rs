//! Native `rmcp` Streamable HTTP and stdio client, progress relay, and HTTP auth probe.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities,
    ClientConfig, GetTaskParams, Implementation, NumberOrString, ProgressNotificationParam,
    ProgressToken, ProtocolVersion, Task, TaskPayload,
};
use rmcp::service::{NotificationContext, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, ClientLifecycleMode, RoleClient, serve_client_with_lifecycle};
use tokio::sync::{Mutex, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::model::{
    AskResponse, AuthProbeCase, AuthProbeRequest, AuthProbeResponse, ProgressCategory,
    ProgressEvent, ToolSummary, WorkbenchError, WorkbenchEvent,
};

const MCP_PROTOCOL_VERSION: &str = "2026-07-28";
const DEFAULT_TASK_POLL_INTERVAL_MS: u64 = 250;
const TOOLS_LIST_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"mcp-workbench-probe","version":"0.1.0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;
const DEFAULT_UNTRUSTED_ORIGIN: &str = "http://evil.example";
const DEFAULT_UNTRUSTED_HOST: &str = "evil.example";
pub(crate) const HTTP_CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Builds a `reqwest::Client` that never follows redirects and enforces `timeout`.
///
/// # Errors
///
/// Returns [`WorkbenchError::Http`] if building the underlying HTTP client fails.
pub(crate) fn build_http_client(timeout: Duration) -> Result<reqwest::Client, WorkbenchError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| WorkbenchError::Http(format!("failed to build HTTP client: {err}")))
}

pub(crate) fn map_http_err(context: &str, err: reqwest::Error) -> WorkbenchError {
    if err.is_timeout() {
        WorkbenchError::Http(format!("{context} timed out: {err}"))
    } else {
        WorkbenchError::Http(format!("{context} failed: {err}"))
    }
}

/// Captures task `statusMessage` updates (and `notifications/progress`) for an MCP turn.
#[derive(Clone)]
pub struct ProgressRelay {
    request_id: String,
    events: Arc<Mutex<Vec<ProgressEvent>>>,
    broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
    notify_tx: watch::Sender<usize>,
}

impl ProgressRelay {
    /// Creates a new progress relay for `request_id`.
    #[must_use]
    pub fn new(
        request_id: impl Into<String>,
        broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
    ) -> Self {
        let (notify_tx, _) = watch::channel(0_usize);
        Self {
            request_id: request_id.into(),
            events: Arc::new(Mutex::new(Vec::new())),
            broadcaster,
            notify_tx,
        }
    }

    /// Returns all progress events captured so far.
    pub async fn events(&self) -> Vec<ProgressEvent> {
        self.events.lock().await.clone()
    }

    /// Waits until at least `min_count` progress events have been observed.
    ///
    /// # Errors
    ///
    /// Returns [`WorkbenchError::Mcp`] if the watch channel closes before `min_count` is reached.
    pub async fn wait_for_events(&self, min_count: usize) -> Result<(), WorkbenchError> {
        let mut rx = self.notify_tx.subscribe();
        rx.wait_for(|&count| count >= min_count)
            .await
            .map(|_| ())
            .map_err(|err| WorkbenchError::Mcp(format!("progress watch closed: {err}")))
    }

    /// Records a progress event synthesized from a SEP-2663 task `statusMessage`.
    pub async fn record_status_message(&self, task_id: &str, message: &str) {
        let category = ProgressCategory::from_label(message);
        let event = {
            let mut guard = self.events.lock().await;
            let seq = u32::try_from(guard.len().saturating_add(1)).unwrap_or(u32::MAX);
            let ev = ProgressEvent {
                request_id: self.request_id.clone(),
                progress_token: task_id.to_owned(),
                progress: f64::from(seq),
                total: None,
                message: Some(message.to_owned()),
                category,
                timestamp_ms: epoch_ms(),
            };
            guard.push(ev.clone());
            ev
        };
        self.notify_tx.send_modify(|count| {
            *count = count.saturating_add(1);
        });
        if let Some(tx) = &self.broadcaster {
            let _ = tx.send(WorkbenchEvent::Progress(event));
        }
    }

    async fn record_progress(&self, params: ProgressNotificationParam) {
        let category = ProgressCategory::from_label(params.message.as_deref().unwrap_or_default());
        let event = ProgressEvent {
            request_id: self.request_id.clone(),
            progress_token: format_progress_token(&params.progress_token),
            progress: params.progress,
            total: params.total,
            message: params.message,
            category,
            timestamp_ms: epoch_ms(),
        };

        self.events.lock().await.push(event.clone());
        self.notify_tx.send_modify(|count| {
            *count = count.saturating_add(1);
        });
        if let Some(tx) = &self.broadcaster {
            let _ = tx.send(WorkbenchEvent::Progress(event));
        }
    }
}

impl ClientHandler for ProgressRelay {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_tasks().build(),
            Implementation::new("scomp-mcp-workbench", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(ProtocolVersion::V_2026_07_28)
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.record_progress(params).await;
    }
}

/// Target MCP endpoint transport configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpEndpoint {
    /// Streamable HTTP MCP endpoint.
    Http {
        mcp_url: String,
        bearer_token: Option<String>,
    },
    /// Child-process `scomp-core stdio` MCP endpoint.
    Stdio {
        scomp_core_bin: PathBuf,
        config_path: PathBuf,
    },
}

impl McpEndpoint {
    /// Builds a Streamable HTTP MCP endpoint.
    #[must_use]
    pub fn http(mcp_url: impl Into<String>, bearer_token: Option<&str>) -> Self {
        Self::Http {
            mcp_url: mcp_url.into(),
            bearer_token: bearer_token.map(ToOwned::to_owned),
        }
    }

    /// Builds a child-process `scomp-core stdio` MCP endpoint.
    #[must_use]
    pub fn stdio(scomp_core_bin: impl Into<PathBuf>, config_path: impl Into<PathBuf>) -> Self {
        Self::Stdio {
            scomp_core_bin: scomp_core_bin.into(),
            config_path: config_path.into(),
        }
    }

    const fn tools_relay_id(&self) -> &'static str {
        match self {
            Self::Http { .. } => "tools-list-http",
            Self::Stdio { .. } => "tools-list-stdio",
        }
    }
}

/// Parameters for executing a single `ask_assistant` turn via [`ask`].
pub struct AskParams<'a> {
    pub request_id: &'a str,
    pub question: &'a str,
    pub conversation_id: Option<&'a str>,
    pub timeout: Option<Duration>,
    pub cancel_token: Option<CancellationToken>,
    pub broadcaster: Option<broadcast::Sender<WorkbenchEvent>>,
}

/// Connects to an `scomp-core` MCP endpoint over Streamable HTTP or child-process stdio.
///
/// # Errors
///
/// Returns [`WorkbenchError::InvalidInput`] if an HTTP `mcp_url` is empty, [`WorkbenchError::Io`]
/// if spawning `scomp-core` fails, or [`WorkbenchError::Mcp`] if the MCP handshake fails.
pub async fn connect(
    endpoint: &McpEndpoint,
    relay: ProgressRelay,
) -> Result<RunningService<RoleClient, ProgressRelay>, WorkbenchError> {
    match endpoint {
        McpEndpoint::Http {
            mcp_url,
            bearer_token,
        } => {
            let url = mcp_url.trim();
            if url.is_empty() {
                return Err(WorkbenchError::InvalidInput(
                    "mcp_url must not be empty".to_owned(),
                ));
            }

            let mut cfg = StreamableHttpClientTransportConfig::with_uri(url);
            if let Some(token) = bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                cfg = cfg.auth_header(token);
            }

            let transport = StreamableHttpClientTransport::from_config(cfg);
            serve_client_with_lifecycle(
                relay,
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .map_err(|err| WorkbenchError::Mcp(format!("failed to connect to {url}: {err}")))
        }
        McpEndpoint::Stdio {
            scomp_core_bin,
            config_path,
        } => {
            let mut command = tokio::process::Command::new(scomp_core_bin);
            command.arg("stdio").arg("--config").arg(config_path);
            for (name, _) in std::env::vars() {
                if name.starts_with("SCOMP_") {
                    command.env_remove(name);
                }
            }

            let child = TokioChildProcess::new(command)?;
            serve_client_with_lifecycle(
                relay,
                child,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .map_err(|err| WorkbenchError::Mcp(format!("failed to connect over stdio: {err}")))
        }
    }
}

/// Lists all MCP tools advertised by an [`McpEndpoint`].
///
/// # Errors
///
/// Returns [`WorkbenchError`] if connecting or calling `tools/list` fails.
pub async fn list_tools(endpoint: &McpEndpoint) -> Result<Vec<ToolSummary>, WorkbenchError> {
    let relay = ProgressRelay::new(endpoint.tools_relay_id(), None);
    let client = connect(endpoint, relay).await?;
    list_tools_with_client(client).await
}

async fn list_tools_with_client(
    client: RunningService<RoleClient, ProgressRelay>,
) -> Result<Vec<ToolSummary>, WorkbenchError> {
    let result = client
        .list_all_tools()
        .await
        .map_err(|err| WorkbenchError::Mcp(format!("tools/list failed: {err}")));
    let _ = client.cancel().await;
    let tools = result?;
    Ok(tools
        .into_iter()
        .map(|tool| ToolSummary {
            name: tool.name.into_owned(),
            description: tool.description.map(|desc| desc.into_owned()),
        })
        .collect())
}

/// Builds `CallToolRequestParams` for `ask_assistant`.
#[must_use]
pub fn ask_params(question: &str, conversation_id: Option<&str>) -> CallToolRequestParams {
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "question".to_owned(),
        serde_json::Value::String(question.to_owned()),
    );
    if let Some(id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) {
        arguments.insert(
            "conversation_id".to_owned(),
            serde_json::Value::String(id.to_owned()),
        );
    }
    CallToolRequestParams::new("ask_assistant").with_arguments(arguments)
}

/// Outcome of starting an `ask_assistant` call via `tools/call`.
pub enum StartedAsk {
    /// Server returned an immediate `CallToolResult` (e.g., pre-spawn validation error).
    Complete(CallToolResult),
    /// Server materialized an asynchronous SEP-2663 MCP task.
    Task(Task),
}

/// Starts an `ask_assistant` tool call via `call_tool_once`.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if sending the request fails or returns an unexpected response.
pub async fn start_cancellable_ask(
    client: &RunningService<RoleClient, ProgressRelay>,
    question: &str,
    conversation_id: Option<&str>,
) -> Result<StartedAsk, WorkbenchError> {
    match client
        .peer()
        .call_tool_once(ask_params(question, conversation_id))
        .await
    {
        Ok(CallToolResponse::Complete(result)) => Ok(StartedAsk::Complete(result)),
        Ok(CallToolResponse::Task(create)) => Ok(StartedAsk::Task(create.task)),
        Ok(other) => Err(WorkbenchError::Mcp(format!(
            "unexpected response for ask_assistant: {other:?}"
        ))),
        Err(err) => Err(WorkbenchError::Mcp(format!(
            "failed to send ask_assistant: {err}"
        ))),
    }
}

/// Polls a SEP-2663 MCP task until it reaches a terminal state, timeout, or cancellation.
///
/// # Errors
///
/// Returns [`WorkbenchError::Cancelled`] on cancellation, or [`WorkbenchError::Mcp`] on timeout,
/// task failure, or protocol error.
pub async fn poll_task_to_completion(
    client: &RunningService<RoleClient, ProgressRelay>,
    relay: &ProgressRelay,
    task: &Task,
    timeout: Option<Duration>,
    cancel_token: Option<CancellationToken>,
) -> Result<CallToolResult, WorkbenchError> {
    let poll_interval = Duration::from_millis(
        task.poll_interval_ms
            .unwrap_or(DEFAULT_TASK_POLL_INTERVAL_MS)
            .clamp(10, 1000),
    );
    let task_id = task.task_id.clone();
    let deadline = timeout.map(|dur| Instant::now() + dur);
    let mut last_status_message: Option<String> = None;

    loop {
        tokio::select! {
            () = wait_for_cancel(cancel_token.as_ref()) => {
                let _ = client
                    .peer()
                    .cancel_task(CancelTaskParams::new(task_id.clone()))
                    .await;
                return Err(WorkbenchError::Cancelled);
            }
            () = wait_for_deadline(deadline) => {
                let _ = client
                    .peer()
                    .cancel_task(CancelTaskParams::new(task_id.clone()))
                    .await;
                let secs = timeout.map_or(0, |d| d.as_secs());
                return Err(WorkbenchError::Mcp(format!(
                    "ask_assistant timed out after {secs}s"
                )));
            }
            info_res = client.peer().get_task(GetTaskParams::new(task_id.clone())) => {
                let info = info_res
                    .map_err(|err| WorkbenchError::Mcp(format!("tasks/get failed: {err}")))?;
                if let Some(msg) = info.task.task.status_message.as_deref()
                    && !msg.is_empty()
                    && msg != "working"
                    && last_status_message.as_deref() != Some(msg)
                {
                    last_status_message = Some(msg.to_owned());
                    relay.record_status_message(&task_id, msg).await;
                }
                match info.task.payload {
                    TaskPayload::Working | TaskPayload::InputRequired { .. } => {}
                    TaskPayload::Completed { result } => {
                        return serde_json::from_value(serde_json::Value::Object(result)).map_err(
                            |err| {
                                WorkbenchError::Mcp(format!(
                                    "failed to deserialize completed task result: {err}"
                                ))
                            },
                        );
                    }
                    TaskPayload::Failed { error } => {
                        let msg = error
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("task failed");
                        return Err(WorkbenchError::Mcp(msg.to_owned()));
                    }
                    TaskPayload::Cancelled => return Err(WorkbenchError::Cancelled),
                    _ => {
                        return Err(WorkbenchError::Mcp(format!(
                            "unexpected task status: {:?}",
                            info.task.status()
                        )));
                    }
                }
            }
        }

        tokio::select! {
            () = tokio::time::sleep(poll_interval) => {}
            () = wait_for_cancel(cancel_token.as_ref()) => {
                let _ = client
                    .peer()
                    .cancel_task(CancelTaskParams::new(task_id.clone()))
                    .await;
                return Err(WorkbenchError::Cancelled);
            }
            () = wait_for_deadline(deadline) => {
                let _ = client
                    .peer()
                    .cancel_task(CancelTaskParams::new(task_id.clone()))
                    .await;
                let secs = timeout.map_or(0, |d| d.as_secs());
                return Err(WorkbenchError::Mcp(format!(
                    "ask_assistant timed out after {secs}s"
                )));
            }
        }
    }
}

async fn wait_for_cancel(cancel_token: Option<&CancellationToken>) {
    if let Some(token) = cancel_token {
        token.cancelled().await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    if let Some(dl) = deadline {
        tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await;
    } else {
        std::future::pending::<()>().await;
    }
}

/// Calls `ask_assistant` using an existing `rmcp` client, supporting timeout and cancellation.
///
/// # Errors
///
/// Returns [`WorkbenchError::Cancelled`] when `cancel_token` fires, or [`WorkbenchError::Mcp`] on
/// transport, timeout, or protocol failure.
pub async fn ask_with_client(
    client: &RunningService<RoleClient, ProgressRelay>,
    relay: &ProgressRelay,
    request_id: &str,
    question: &str,
    conversation_id: Option<&str>,
    timeout: Option<Duration>,
    cancel_token: Option<CancellationToken>,
) -> Result<AskResponse, WorkbenchError> {
    let started = Instant::now();
    let result = match start_cancellable_ask(client, question, conversation_id).await? {
        StartedAsk::Complete(res) => res,
        StartedAsk::Task(task) => {
            poll_task_to_completion(client, relay, &task, timeout, cancel_token).await?
        }
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let progress = relay.events().await;
    Ok(parse_ask_result(
        request_id.to_owned(),
        &result,
        duration_ms,
        progress,
    ))
}

/// Connects to an [`McpEndpoint`], executes `ask_assistant`, and closes the client cleanly.
///
/// # Errors
///
/// Returns [`WorkbenchError`] if connection, execution, or cancellation fails.
pub async fn ask(
    endpoint: &McpEndpoint,
    params: AskParams<'_>,
) -> Result<AskResponse, WorkbenchError> {
    let relay = ProgressRelay::new(params.request_id, params.broadcaster);
    let client = connect(endpoint, relay.clone()).await?;
    let outcome = ask_with_client(
        &client,
        &relay,
        params.request_id,
        params.question,
        params.conversation_id,
        params.timeout,
        params.cancel_token,
    )
    .await;
    let _ = client.cancel().await;
    outcome
}

/// Converts a `CallToolResult` from `ask_assistant` into an [`AskResponse`].
#[must_use]
pub fn parse_ask_result(
    request_id: String,
    result: &CallToolResult,
    duration_ms: u64,
    progress: Vec<ProgressEvent>,
) -> AskResponse {
    if result.is_error == Some(true) {
        let error_text = extract_text_content(result)
            .unwrap_or_else(|| "ask_assistant returned an error".to_owned());
        return AskResponse {
            request_id,
            ok: false,
            answer: None,
            conversation_id: None,
            error: Some(error_text),
            duration_ms,
            progress,
        };
    }

    let structured = result.structured_content.as_ref();
    let answer = structured
        .and_then(|value| value.get("answer"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| extract_text_content(result));
    let conversation_id = structured
        .and_then(|value| value.get("conversation_id"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);

    AskResponse {
        request_id,
        ok: true,
        answer,
        conversation_id,
        error: None,
        duration_ms,
        progress,
    }
}

/// Probes HTTP Bearer token, `Origin`, and `Host` enforcement against an `scomp-core` MCP endpoint.
///
/// # Errors
///
/// Returns [`WorkbenchError::InvalidInput`] if `mcp_url` is empty, or [`WorkbenchError::Http`] if
/// an HTTP request fails to connect.
pub async fn probe_http_auth(req: &AuthProbeRequest) -> Result<AuthProbeResponse, WorkbenchError> {
    probe_http_auth_with_timeout(req, HTTP_CLIENT_TIMEOUT).await
}

async fn probe_http_auth_with_timeout(
    req: &AuthProbeRequest,
    timeout: Duration,
) -> Result<AuthProbeResponse, WorkbenchError> {
    let url = req.mcp_url.trim();
    if url.is_empty() {
        return Err(WorkbenchError::InvalidInput(
            "mcp_url must not be empty".to_owned(),
        ));
    }

    let http = build_http_client(timeout)?;
    let mut cases = Vec::new();

    cases.push(
        run_auth_probe_case(
            &http,
            url,
            "Missing Authorization header",
            401,
            None,
            None,
            None,
        )
        .await?,
    );

    cases.push(
        run_auth_probe_case(
            &http,
            url,
            "Invalid Bearer token",
            401,
            Some("invalid-dev-token"),
            None,
            None,
        )
        .await?,
    );

    if let Some(valid) = req
        .valid_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        cases.push(
            run_auth_probe_case(
                &http,
                url,
                "Valid Bearer token",
                200,
                Some(valid),
                None,
                None,
            )
            .await?,
        );

        let origin = req
            .custom_origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_UNTRUSTED_ORIGIN);
        cases.push(
            run_auth_probe_case(
                &http,
                url,
                &format!("Untrusted Origin ({origin})"),
                403,
                Some(valid),
                None,
                Some(origin),
            )
            .await?,
        );

        let host = req
            .custom_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_UNTRUSTED_HOST);
        cases.push(
            run_auth_probe_case(
                &http,
                url,
                &format!("Untrusted Host ({host})"),
                403,
                Some(valid),
                Some(host),
                None,
            )
            .await?,
        );
    }

    if let Some(revoked) = req
        .revoked_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        cases.push(
            run_auth_probe_case(
                &http,
                url,
                "Revoked Bearer token",
                401,
                Some(revoked),
                None,
                None,
            )
            .await?,
        );
    }

    let all_passed = cases.iter().all(|case| case.passed);
    Ok(AuthProbeResponse {
        mcp_url: url.to_owned(),
        cases,
        all_passed,
    })
}

async fn run_auth_probe_case(
    http: &reqwest::Client,
    url: &str,
    label: &str,
    expected_status: u16,
    bearer_token: Option<&str>,
    host: Option<&str>,
    origin: Option<&str>,
) -> Result<AuthProbeCase, WorkbenchError> {
    let mut request = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION)
        .header("Mcp-Method", "tools/list")
        .body(TOOLS_LIST_BODY);

    if let Some(token) = bearer_token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    if let Some(host_val) = host {
        request = request.header("Host", host_val);
    }
    if let Some(origin_val) = origin {
        request = request.header("Origin", origin_val);
    }

    let response = request
        .send()
        .await
        .map_err(|err| map_http_err(&format!("probe \"{label}\""), err))?;
    let actual_status = response.status().as_u16();
    let passed = actual_status == expected_status;
    let detail = if passed {
        format!("HTTP {actual_status} (matches expected {expected_status})")
    } else {
        format!("expected HTTP {expected_status}, got HTTP {actual_status}")
    };

    Ok(AuthProbeCase {
        label: label.to_owned(),
        expected_status,
        actual_status,
        passed,
        detail,
    })
}

fn extract_text_content(result: &CallToolResult) -> Option<String> {
    let parts: Vec<&str> = result
        .content
        .iter()
        .filter_map(|item| item.as_text().map(|text| text.text.as_str()))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn format_progress_token(token: &ProgressToken) -> String {
    match &token.0 {
        NumberOrString::Number(n) => n.to_string(),
        NumberOrString::String(s) => s.to_string(),
    }
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::{StatusCode, header::LOCATION};
    use axum::routing::{any, post};
    use rmcp::model::ContentBlock;
    use tokio::net::TcpListener;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn ask_params_builds_with_and_without_conversation_id() -> TestResult {
        let params = ask_params("hello", None);
        assert_eq!(params.name.as_ref(), "ask_assistant");
        let args = params.arguments.as_ref().ok_or("missing arguments map")?;
        assert_eq!(args.get("question").and_then(|v| v.as_str()), Some("hello"));
        assert!(!args.contains_key("conversation_id"));

        let params_with_conv = ask_params("follow up", Some("  abc123  "));
        let args_with_conv = params_with_conv
            .arguments
            .as_ref()
            .ok_or("missing arguments map")?;
        assert_eq!(
            args_with_conv
                .get("conversation_id")
                .and_then(|v| v.as_str()),
            Some("abc123")
        );

        let params_empty_conv = ask_params("ignore blank", Some("   "));
        let args_empty_conv = params_empty_conv
            .arguments
            .as_ref()
            .ok_or("missing arguments map")?;
        assert!(!args_empty_conv.contains_key("conversation_id"));
        Ok(())
    }

    #[tokio::test]
    async fn progress_relay_records_waits_and_broadcasts() -> TestResult {
        let (tx, mut rx) = broadcast::channel(8);
        let relay = ProgressRelay::new("req-42", Some(tx));

        let param = ProgressNotificationParam::new(
            ProgressToken(NumberOrString::String("tok-7".into())),
            2.0,
        )
        .with_total(5.0)
        .with_message("using tools");

        relay.record_progress(param).await;
        relay.wait_for_events(1).await?;

        let events = relay.events().await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].request_id, "req-42");
        assert_eq!(events[0].progress_token, "tok-7");
        assert_eq!(events[0].progress, 2.0);
        assert_eq!(events[0].total, Some(5.0));
        assert_eq!(events[0].message.as_deref(), Some("using tools"));
        assert_eq!(events[0].category, ProgressCategory::ToolCall);

        let broadcasted = rx.try_recv()?;
        match broadcasted {
            WorkbenchEvent::Progress(ev) => {
                assert_eq!(ev.request_id, "req-42");
                assert_eq!(ev.category, ProgressCategory::ToolCall);
            }
            _ => return Err("expected WorkbenchEvent::Progress".into()),
        }
        Ok(())
    }

    #[tokio::test]
    async fn progress_relay_records_status_message_and_broadcasts() -> TestResult {
        let (tx, mut rx) = broadcast::channel(8);
        let relay = ProgressRelay::new("req-task", Some(tx));

        relay.record_status_message("task-9", "thinking").await;
        relay
            .record_status_message("task-9", "writing answer")
            .await;
        relay.wait_for_events(2).await?;

        let events = relay.events().await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].progress_token, "task-9");
        assert_eq!(events[0].progress, 1.0);
        assert_eq!(events[0].total, None);
        assert_eq!(events[0].message.as_deref(), Some("thinking"));
        assert_eq!(events[0].category, ProgressCategory::Thought);
        assert_eq!(events[1].progress, 2.0);
        assert_eq!(events[1].message.as_deref(), Some("writing answer"));
        assert_eq!(events[1].category, ProgressCategory::Message);

        match rx.try_recv()? {
            WorkbenchEvent::Progress(ev) => {
                assert_eq!(ev.request_id, "req-task");
                assert_eq!(ev.progress_token, "task-9");
                assert_eq!(ev.category, ProgressCategory::Thought);
            }
            _ => return Err("expected WorkbenchEvent::Progress".into()),
        }
        Ok(())
    }

    #[test]
    fn parse_ask_result_handles_structured_success_and_error() -> TestResult {
        let mut success = CallToolResult::structured(serde_json::json!({
            "answer": "echo: hello",
            "conversation_id": "0123456789abcdef0123456789abcdef"
        }));
        success.is_error = Some(false);

        let parsed_ok = parse_ask_result("req-1".to_owned(), &success, 42, Vec::new());
        assert!(parsed_ok.ok);
        assert_eq!(parsed_ok.answer.as_deref(), Some("echo: hello"));
        assert_eq!(
            parsed_ok.conversation_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert!(parsed_ok.error.is_none());
        assert_eq!(parsed_ok.duration_ms, 42);

        let err_result = CallToolResult::error(vec![ContentBlock::text(
            "a turn is already running in this conversation",
        )]);
        let parsed_err = parse_ask_result("req-2".to_owned(), &err_result, 15, Vec::new());
        assert!(!parsed_err.ok);
        assert!(parsed_err.answer.is_none());
        assert!(parsed_err.conversation_id.is_none());
        assert_eq!(
            parsed_err.error.as_deref(),
            Some("a turn is already running in this conversation")
        );
        Ok(())
    }

    async fn assert_probe_observes_redirect_without_following(status: StatusCode) -> TestResult {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_handler = Arc::clone(&target_hits);
        let target_router = Router::new().fallback(any(move || {
            let hits = Arc::clone(&target_hits_handler);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }));
        let target_listener = TcpListener::bind("127.0.0.1:0").await?;
        let target_addr = target_listener.local_addr()?;
        let target_handle =
            tokio::spawn(async move { axum::serve(target_listener, target_router).await });

        let probe_hits = Arc::new(AtomicUsize::new(0));
        let probe_hits_handler = Arc::clone(&probe_hits);
        let location = format!("http://{target_addr}/redirected");
        let probe_router = Router::new().route(
            "/mcp",
            post(move || {
                let hits = Arc::clone(&probe_hits_handler);
                let location = location.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (status, [(LOCATION, location)])
                }
            }),
        );
        let probe_listener = TcpListener::bind("127.0.0.1:0").await?;
        let probe_addr = probe_listener.local_addr()?;
        let probe_handle =
            tokio::spawn(async move { axum::serve(probe_listener, probe_router).await });

        let resp = probe_http_auth(&AuthProbeRequest {
            mcp_url: format!("http://{probe_addr}/mcp"),
            valid_token: Some("valid-token".to_owned()),
            revoked_token: Some("revoked-token".to_owned()),
            custom_origin: None,
            custom_host: None,
        })
        .await?;

        probe_handle.abort();
        target_handle.abort();

        assert!(!resp.all_passed);
        assert_eq!(resp.cases.len(), 6);
        for case in &resp.cases {
            assert_eq!(case.actual_status, status.as_u16());
            assert!(!case.passed);
        }
        assert_eq!(probe_hits.load(Ordering::SeqCst), 6);
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "redirect target must not be contacted for {status}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn probe_http_auth_observes_3xx_without_following_redirects() -> TestResult {
        assert_probe_observes_redirect_without_following(StatusCode::FOUND).await?;
        assert_probe_observes_redirect_without_following(StatusCode::TEMPORARY_REDIRECT).await?;
        Ok(())
    }

    #[tokio::test]
    async fn probe_http_auth_times_out_on_stalled_endpoint() -> TestResult {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let shutdown = CancellationToken::new();
        let shutdown_clone = shutdown.clone();

        let server_task = tokio::spawn(async move {
            let mut streams = Vec::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        if let Ok((stream, _)) = accepted {
                            streams.push(stream);
                        }
                    }
                    () = shutdown_clone.cancelled() => break,
                }
            }
        });

        let req = AuthProbeRequest {
            mcp_url: format!("http://{addr}/mcp"),
            valid_token: None,
            revoked_token: None,
            custom_origin: None,
            custom_host: None,
        };

        let result = tokio::time::timeout(
            Duration::from_secs(2),
            probe_http_auth_with_timeout(&req, Duration::from_millis(50)),
        )
        .await?;

        shutdown.cancel();
        let _ = server_task.await;

        match result {
            Err(WorkbenchError::Http(msg)) => {
                assert!(
                    msg.contains("timed out"),
                    "expected timeout message in WorkbenchError::Http, got: {msg}"
                );
            }
            other => {
                return Err(format!("expected WorkbenchError::Http timeout, got {other:?}").into());
            }
        }
        Ok(())
    }
}
