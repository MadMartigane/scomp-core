//! Native `rmcp` Streamable HTTP and stdio client, progress relay, and HTTP auth probe.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, NumberOrString, ProgressNotificationParam, ProgressToken,
};
use rmcp::service::{NotificationContext, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use tokio::sync::{Mutex, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::model::{
    AskResponse, AuthProbeCase, AuthProbeRequest, AuthProbeResponse, ProgressCategory,
    ProgressEvent, ToolSummary, WorkbenchError, WorkbenchEvent,
};

const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const TOOLS_LIST_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;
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

/// Captures `notifications/progress` events for an MCP turn and optionally broadcasts them.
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

    async fn record_status_message(&self, task_id: &str, message: &str, step: f64) {
        let param = ProgressNotificationParam::new(
            ProgressToken(NumberOrString::String(task_id.into())),
            step,
        )
        .with_message(message.to_owned());
        self.record_progress(param).await;
    }
}

impl ClientHandler for ProgressRelay {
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

/// Parameters for executing a single async `task_create` (`kind="ask"`) turn via [`ask`].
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
            relay
                .serve(transport)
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
            relay
                .serve(child)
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

/// Builds `CallToolRequestParams` for `task_create`.
#[must_use]
pub fn task_create_params(
    kind: &str,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolRequestParams {
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "kind".to_owned(),
        serde_json::Value::String(kind.to_owned()),
    );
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
    CallToolRequestParams::new("task_create").with_arguments(arguments)
}

/// Builds `CallToolRequestParams` for `task_get`.
#[must_use]
pub fn task_get_params(task_id: &str) -> CallToolRequestParams {
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "task_id".to_owned(),
        serde_json::Value::String(task_id.to_owned()),
    );
    CallToolRequestParams::new("task_get").with_arguments(arguments)
}

/// Builds `CallToolRequestParams` for `task_cancel`.
#[must_use]
pub fn task_cancel_params(task_id: &str) -> CallToolRequestParams {
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "task_id".to_owned(),
        serde_json::Value::String(task_id.to_owned()),
    );
    CallToolRequestParams::new("task_cancel").with_arguments(arguments)
}

/// Builds `CallToolRequestParams` for `task_list`.
#[must_use]
pub fn task_list_params() -> CallToolRequestParams {
    CallToolRequestParams::new("task_list")
}

/// Sends a tool call and returns the raw [`CallToolResult`].
async fn call_tool_raw(
    client: &RunningService<RoleClient, ProgressRelay>,
    params: CallToolRequestParams,
) -> Result<CallToolResult, WorkbenchError> {
    let tool_name = params.name.clone();
    client
        .call_tool(params)
        .await
        .map_err(|err| WorkbenchError::Mcp(format!("{tool_name} failed: {err}")))
}

/// Calls `task_create` and deserializes its typed payload.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if the RPC fails, returns an error, or has invalid fields.
pub async fn call_task_create(
    client: &RunningService<RoleClient, ProgressRelay>,
    kind: &str,
    question: &str,
    conversation_id: Option<&str>,
) -> Result<crate::model::TaskCreated, WorkbenchError> {
    let result = call_tool_raw(client, task_create_params(kind, question, conversation_id)).await?;
    deserialize_tool_output("task_create", &result)
}

/// Calls `task_get` and deserializes its typed payload.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if the RPC fails, returns an error, or has invalid fields.
pub async fn call_task_get(
    client: &RunningService<RoleClient, ProgressRelay>,
    task_id: &str,
) -> Result<crate::model::TaskSnapshot, WorkbenchError> {
    let result = call_tool_raw(client, task_get_params(task_id)).await?;
    deserialize_tool_output("task_get", &result)
}

/// Calls `task_cancel` and deserializes its typed payload.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if the RPC fails, returns an error, or has invalid fields.
pub async fn call_task_cancel(
    client: &RunningService<RoleClient, ProgressRelay>,
    task_id: &str,
) -> Result<crate::model::TaskCancelled, WorkbenchError> {
    let result = call_tool_raw(client, task_cancel_params(task_id)).await?;
    deserialize_tool_output("task_cancel", &result)
}

/// Calls `task_list` and deserializes its typed payload.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if the RPC fails, returns an error, or has invalid fields.
pub async fn call_task_list(
    client: &RunningService<RoleClient, ProgressRelay>,
) -> Result<crate::model::TaskListResponse, WorkbenchError> {
    let result = call_tool_raw(client, task_list_params()).await?;
    deserialize_tool_output("task_list", &result)
}

fn deserialize_tool_output<T: serde::de::DeserializeOwned>(
    tool_name: &str,
    result: &CallToolResult,
) -> Result<T, WorkbenchError> {
    let value = extract_structured_or_error(tool_name, result)?;
    serde_json::from_value(value)
        .map_err(|err| WorkbenchError::Mcp(format!("{tool_name} returned invalid payload: {err}")))
}

fn extract_structured_or_error(
    tool_name: &str,
    result: &CallToolResult,
) -> Result<serde_json::Value, WorkbenchError> {
    if result.is_error == Some(true) {
        let error_text = extract_text_content(result)
            .unwrap_or_else(|| format!("{tool_name} returned an error"));
        return Err(WorkbenchError::Mcp(error_text));
    }
    if let Some(value) = result.structured_content.clone() {
        return Ok(value);
    }
    let text = extract_text_content(result)
        .ok_or_else(|| WorkbenchError::Mcp(format!("{tool_name} returned empty content")))?;
    serde_json::from_str(&text)
        .map_err(|err| WorkbenchError::Mcp(format!("{tool_name} returned invalid JSON: {err}")))
}

async fn poll_task_to_terminal(
    client: &RunningService<RoleClient, ProgressRelay>,
    task_id: &str,
    relay: Option<&ProgressRelay>,
    cancel_token: Option<&CancellationToken>,
    initial_status_message: &str,
    timeout: Option<Duration>,
    poll_interval: Duration,
) -> Result<crate::model::TaskSnapshot, WorkbenchError> {
    let deadline = timeout.and_then(|dur| Instant::now().checked_add(dur));
    let mut progress_step = 0.0_f64;
    let mut last_status_message = initial_status_message.to_owned();

    loop {
        let snapshot = run_with_cancel_and_deadline(
            call_task_get(client, task_id),
            client,
            task_id,
            cancel_token,
            deadline,
            timeout,
        )
        .await??;

        if let Some(relay) = relay
            && !snapshot.status_message.is_empty()
            && snapshot.status_message != last_status_message
        {
            progress_step += 1.0;
            last_status_message.clone_from(&snapshot.status_message);
            relay
                .record_status_message(task_id, &snapshot.status_message, progress_step)
                .await;
        }

        if snapshot.status.is_terminal() {
            return Ok(snapshot);
        }

        run_with_cancel_and_deadline(
            tokio::time::sleep(poll_interval),
            client,
            task_id,
            cancel_token,
            deadline,
            timeout,
        )
        .await?;
    }
}

/// Polls `task_get` until the task reaches a terminal state or `timeout` elapses.
///
/// # Errors
///
/// Returns [`WorkbenchError::Mcp`] if polling fails or the timeout expires.
pub async fn wait_for_task_terminal(
    client: &RunningService<RoleClient, ProgressRelay>,
    task_id: &str,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<crate::model::TaskSnapshot, WorkbenchError> {
    poll_task_to_terminal(
        client,
        task_id,
        None,
        None,
        "",
        Some(timeout),
        poll_interval,
    )
    .await
}

async fn run_with_cancel_and_deadline<F, T>(
    fut: F,
    client: &RunningService<RoleClient, ProgressRelay>,
    task_id: &str,
    cancel_token: Option<&CancellationToken>,
    deadline: Option<Instant>,
    timeout: Option<Duration>,
) -> Result<T, WorkbenchError>
where
    F: std::future::Future<Output = T>,
{
    tokio::select! {
        val = fut => Ok(val),
        () = async {
            if let Some(token) = cancel_token {
                token.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            let _ = call_task_cancel(client, task_id).await;
            Err(WorkbenchError::Cancelled)
        }
        () = async {
            if let Some(end) = deadline {
                tokio::time::sleep_until(end.into()).await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            let _ = call_task_cancel(client, task_id).await;
            let secs = timeout.map_or(0, |d| d.as_secs());
            Err(WorkbenchError::Mcp(format!("task timed out after {secs}s")))
        }
    }
}

/// Executes an async task (`kind="ask"`) by calling `task_create` and polling `task_get` until
/// a terminal state is reached, forwarding post-create `status_message` transitions to `relay`.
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

    let create_result =
        call_tool_raw(client, task_create_params("ask", question, conversation_id)).await?;
    if create_result.is_error == Some(true) {
        let error_text = extract_text_content(&create_result)
            .unwrap_or_else(|| "task_create returned an error".to_owned());
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        return Ok(AskResponse {
            request_id: request_id.to_owned(),
            ok: false,
            answer: None,
            conversation_id: None,
            error: Some(error_text),
            duration_ms,
            progress: relay.events().await,
        });
    }

    let created: crate::model::TaskCreated =
        deserialize_tool_output("task_create", &create_result)?;
    let poll_interval = Duration::from_millis(created.poll_interval_ms.clamp(25, 250));

    // Seed last_status_message from task_create without recording its synthetic "starting" label
    // as a real ACP progress event.
    let snapshot = poll_task_to_terminal(
        client,
        &created.task_id,
        Some(relay),
        cancel_token.as_ref(),
        &created.status_message,
        timeout,
        poll_interval,
    )
    .await?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let progress = relay.events().await;
    Ok(parse_task_snapshot(
        request_id.to_owned(),
        &snapshot,
        duration_ms,
        progress,
    ))
}

/// Connects to an [`McpEndpoint`], executes an async `ask` task, and closes the client cleanly.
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

/// Converts a terminal [`crate::model::TaskSnapshot`] into an [`AskResponse`].
#[must_use]
pub fn parse_task_snapshot(
    request_id: String,
    snapshot: &crate::model::TaskSnapshot,
    duration_ms: u64,
    progress: Vec<ProgressEvent>,
) -> AskResponse {
    if snapshot.status == crate::model::TaskStatus::Completed {
        AskResponse {
            request_id,
            ok: true,
            answer: snapshot.answer.clone(),
            conversation_id: snapshot.conversation_id.clone(),
            error: None,
            duration_ms,
            progress,
        }
    } else {
        let error = snapshot.error.clone().or_else(|| {
            Some(format!(
                "task ended with status: {}",
                snapshot.status.as_str()
            ))
        });
        AskResponse {
            request_id,
            ok: false,
            answer: None,
            conversation_id: snapshot.conversation_id.clone(),
            error,
            duration_ms,
            progress,
        }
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
    use tokio::net::TcpListener;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn task_params_build_expected_arguments() -> TestResult {
        let params = task_create_params("ask", "hello", None);
        assert_eq!(params.name.as_ref(), "task_create");
        let args = params.arguments.as_ref().ok_or("missing arguments map")?;
        assert_eq!(args.get("kind").and_then(|v| v.as_str()), Some("ask"));
        assert_eq!(args.get("question").and_then(|v| v.as_str()), Some("hello"));
        assert!(!args.contains_key("conversation_id"));

        let params_with_conv = task_create_params("clarify", "follow up", Some("  abc123  "));
        let args_with_conv = params_with_conv
            .arguments
            .as_ref()
            .ok_or("missing arguments map")?;
        assert_eq!(
            args_with_conv.get("kind").and_then(|v| v.as_str()),
            Some("clarify")
        );
        assert_eq!(
            args_with_conv
                .get("conversation_id")
                .and_then(|v| v.as_str()),
            Some("abc123")
        );

        let params_empty_conv = task_create_params("ask", "ignore blank", Some("   "));
        let args_empty_conv = params_empty_conv
            .arguments
            .as_ref()
            .ok_or("missing arguments map")?;
        assert!(!args_empty_conv.contains_key("conversation_id"));

        let get_params = task_get_params("t-1");
        assert_eq!(get_params.name.as_ref(), "task_get");
        assert_eq!(
            get_params
                .arguments
                .as_ref()
                .and_then(|a| a.get("task_id"))
                .and_then(|v| v.as_str()),
            Some("t-1")
        );

        let cancel_params = task_cancel_params("t-2");
        assert_eq!(cancel_params.name.as_ref(), "task_cancel");
        assert_eq!(
            cancel_params
                .arguments
                .as_ref()
                .and_then(|a| a.get("task_id"))
                .and_then(|v| v.as_str()),
            Some("t-2")
        );

        assert_eq!(task_list_params().name.as_ref(), "task_list");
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

    #[test]
    fn parse_task_snapshot_handles_completed_failed_and_cancelled() -> TestResult {
        use crate::model::{TaskSnapshot, TaskStatus};

        let completed = TaskSnapshot {
            task_id: "t-1".to_owned(),
            kind: "ask".to_owned(),
            status: TaskStatus::Completed,
            status_message: "completed".to_owned(),
            created_at: None,
            updated_at: None,
            conversation_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
            answer: Some("echo: hello".to_owned()),
            error: None,
        };

        let parsed_ok = parse_task_snapshot("req-1".to_owned(), &completed, 42, Vec::new());
        assert!(parsed_ok.ok);
        assert_eq!(parsed_ok.answer.as_deref(), Some("echo: hello"));
        assert_eq!(
            parsed_ok.conversation_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert!(parsed_ok.error.is_none());
        assert_eq!(parsed_ok.duration_ms, 42);

        let failed = TaskSnapshot {
            task_id: "t-2".to_owned(),
            kind: "ask".to_owned(),
            status: TaskStatus::Failed,
            status_message: "failed".to_owned(),
            created_at: None,
            updated_at: None,
            conversation_id: None,
            answer: None,
            error: Some("a turn is already running in this conversation".to_owned()),
        };
        let parsed_err = parse_task_snapshot("req-2".to_owned(), &failed, 15, Vec::new());
        assert!(!parsed_err.ok);
        assert!(parsed_err.answer.is_none());
        assert!(parsed_err.conversation_id.is_none());
        assert_eq!(
            parsed_err.error.as_deref(),
            Some("a turn is already running in this conversation")
        );

        let cancelled = TaskSnapshot {
            task_id: "t-3".to_owned(),
            kind: "ask".to_owned(),
            status: TaskStatus::Cancelled,
            status_message: "cancelled".to_owned(),
            created_at: None,
            updated_at: None,
            conversation_id: None,
            answer: None,
            error: None,
        };
        let parsed_cancel = parse_task_snapshot("req-3".to_owned(), &cancelled, 5, Vec::new());
        assert!(!parsed_cancel.ok);
        assert_eq!(
            parsed_cancel.error.as_deref(),
            Some("task ended with status: cancelled")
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
