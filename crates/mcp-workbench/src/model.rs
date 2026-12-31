//! Shared serializable data transfer objects and error types for the dev MCP workbench.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::str::FromStr;

use scomp_storage::{ApiToken, Conversation, MemoryEntry};
use serde::{Deserialize, Serialize};

/// Default bind address for the dev-only workbench web server.
pub const DEFAULT_WORKBENCH_BIND: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8790));

/// Errors raised by workbench operations.
#[derive(Debug, thiserror::Error)]
pub enum WorkbenchError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("MCP client error: {0}")]
    Mcp(String),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("storage error: {0}")]
    Store(String),
    #[error("sandbox error: {0}")]
    Sandbox(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("{message}")]
    Upstream { status: u16, message: String },
}

/// Runtime configuration for the workbench server and CLI.
#[derive(Debug, Clone)]
pub struct WorkbenchConfig {
    pub bind: SocketAddr,
    pub config_path: Option<PathBuf>,
    pub mcp_url: Option<String>,
    pub admin_url: Option<String>,
    pub fake_agent_bin: Option<PathBuf>,
    pub scomp_core_bin: Option<PathBuf>,
    pub auto_start_sandbox: bool,
}

impl Default for WorkbenchConfig {
    fn default() -> Self {
        Self {
            bind: DEFAULT_WORKBENCH_BIND,
            config_path: None,
            mcp_url: None,
            admin_url: None,
            fake_agent_bin: None,
            scomp_core_bin: None,
            auto_start_sandbox: false,
        }
    }
}

/// MCP transport used by the workbench client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    #[default]
    Http,
    Stdio,
}

/// Target Scomp Core instance for playground actions and verification scenarios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetMode {
    #[default]
    Sandbox,
    External,
}

/// Category derived from `scomp_acp_bridge::Progress::label()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressCategory {
    Thought,
    ToolCall,
    Message,
    Other,
}

impl ProgressCategory {
    /// Maps an ACP progress label from `scomp_acp_bridge::Progress::label()` to a category.
    #[must_use]
    pub fn from_label(label: &str) -> Self {
        match label {
            "thinking" => Self::Thought,
            "using tools" => Self::ToolCall,
            "writing answer" => Self::Message,
            _ => Self::Other,
        }
    }
}

/// Single `notifications/progress` event captured by the MCP client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub request_id: String,
    pub progress_token: String,
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
    pub category: ProgressCategory,
    pub timestamp_ms: u64,
}

/// Default answer to the harness `session/request_permission` prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionPolicy {
    #[default]
    Reject,
    Allow,
}

impl PermissionPolicy {
    /// Lowercase configuration representation.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Allow => "allow",
        }
    }
}

/// Configuration options for the managed `fake-acp-agent` sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxOptions {
    pub permission_default: PermissionPolicy,
    pub turn_timeout_secs: u64,
    pub load_only: bool,
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self {
            permission_default: PermissionPolicy::Reject,
            turn_timeout_secs: 30,
            load_only: false,
        }
    }
}

/// Current state of the managed `fake-acp-agent` sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SandboxStatus {
    pub running: bool,
    pub mcp_url: Option<String>,
    pub admin_url: Option<String>,
    pub database_path: Option<String>,
    pub default_token: Option<String>,
    pub default_token_id: Option<i64>,
    pub options: Option<SandboxOptions>,
    pub restart_count: u32,
}

/// Serializable descriptor of a verification scenario returned by `GET /api/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioDescriptor {
    pub id: ScenarioId,
    pub title: String,
    pub requires_sandbox: bool,
}

/// Overall workbench status returned by `GET /api/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResponse {
    pub workbench_bind: String,
    pub external_mcp_url: String,
    pub external_admin_url: String,
    pub config_path: String,
    pub config_exists: bool,
    pub fake_agent_available: bool,
    pub scomp_core_available: bool,
    pub sandbox: SandboxStatus,
    pub scenarios: Vec<ScenarioDescriptor>,
}

/// Request payload for `POST /api/mcp/ask`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRequest {
    pub request_id: Option<String>,
    pub transport: TransportMode,
    pub target: TargetMode,
    pub question: String,
    pub conversation_id: Option<String>,
    pub mcp_url: Option<String>,
    pub bearer_token: Option<String>,
    pub config_path: Option<String>,
    pub timeout_secs: Option<u64>,
}

/// Response payload for `POST /api/mcp/ask`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskResponse {
    pub request_id: String,
    pub ok: bool,
    pub answer: Option<String>,
    pub conversation_id: Option<String>,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub progress: Vec<ProgressEvent>,
}

/// Request payload for `POST /api/mcp/tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsListRequest {
    pub transport: TransportMode,
    pub target: TargetMode,
    pub mcp_url: Option<String>,
    pub bearer_token: Option<String>,
    pub config_path: Option<String>,
}

/// Summary of an MCP tool advertised by `tools/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSummary {
    pub name: String,
    pub description: Option<String>,
}

/// Response payload for `POST /api/mcp/tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsListResponse {
    pub tools: Vec<ToolSummary>,
}

/// Request payload for `POST /api/mcp/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CancelRequest {
    pub request_id: Option<String>,
}

/// Lifecycle state of an async MCP task returned by `task_*` tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    /// Returns `true` when the task has reached a terminal state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Working)
    }

    /// Lowercase wire representation matching the MCP JSON schema.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Response payload returned by `task_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCreated {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    pub poll_interval_ms: u64,
}

/// Detailed task view returned by `task_get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub answer: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Response payload returned by `task_cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCancelled {
    pub task_id: String,
    pub status: TaskStatus,
}

/// Compact task entry returned by `task_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
}

/// Response payload returned by `task_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskListResponse {
    pub tasks: Vec<TaskSummary>,
}

/// Request payload for `POST /api/mcp/probe-auth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProbeRequest {
    pub mcp_url: String,
    pub valid_token: Option<String>,
    pub revoked_token: Option<String>,
    pub custom_origin: Option<String>,
    pub custom_host: Option<String>,
}

/// Result of a single HTTP auth / Origin / Host probe check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProbeCase {
    pub label: String,
    pub expected_status: u16,
    pub actual_status: u16,
    pub passed: bool,
    pub detail: String,
}

/// Aggregate result of `POST /api/mcp/probe-auth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProbeResponse {
    pub mcp_url: String,
    pub cases: Vec<AuthProbeCase>,
    pub all_passed: bool,
}

/// Guided verification scenario identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScenarioId {
    ToolsContract,
    HttpAuth,
    AskProgress,
    ConversationResume,
    RestartResume,
    ConcurrentBusy,
    TimeoutCancel,
    Permissions,
    MemoryRoundtrip,
    StdioRoundtrip,
}

const ALL_SCENARIOS: &[ScenarioId] = &[
    ScenarioId::ToolsContract,
    ScenarioId::HttpAuth,
    ScenarioId::AskProgress,
    ScenarioId::ConversationResume,
    ScenarioId::RestartResume,
    ScenarioId::ConcurrentBusy,
    ScenarioId::TimeoutCancel,
    ScenarioId::Permissions,
    ScenarioId::MemoryRoundtrip,
    ScenarioId::StdioRoundtrip,
];

impl ScenarioId {
    /// Returns all supported scenarios in execution order.
    #[must_use]
    pub const fn all() -> &'static [ScenarioId] {
        ALL_SCENARIOS
    }

    /// Kebab-case identifier used by CLI and JSON APIs.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ToolsContract => "tools-contract",
            Self::HttpAuth => "http-auth",
            Self::AskProgress => "ask-progress",
            Self::ConversationResume => "conversation-resume",
            Self::RestartResume => "restart-resume",
            Self::ConcurrentBusy => "concurrent-busy",
            Self::TimeoutCancel => "timeout-cancel",
            Self::Permissions => "permissions",
            Self::MemoryRoundtrip => "memory-roundtrip",
            Self::StdioRoundtrip => "stdio-roundtrip",
        }
    }

    /// Human-readable scenario title.
    #[must_use]
    pub const fn title(&self) -> &'static str {
        match self {
            Self::ToolsContract => "MCP tools/list contract",
            Self::HttpAuth => "HTTP Bearer token, Origin, and Host validation",
            Self::AskProgress => "task_create/task_get and status_message progress",
            Self::ConversationResume => "Multi-turn conversation_id resume",
            Self::RestartResume => "Conversation resume across server restart",
            Self::ConcurrentBusy => "Concurrent turn Busy error and release",
            Self::TimeoutCancel => "Turn timeout and cancellation",
            Self::Permissions => "Harness permission_default reject vs allow",
            Self::MemoryRoundtrip => "Shared scomp-memory roundtrip",
            Self::StdioRoundtrip => "Stdio transport tools/list and resume",
        }
    }

    /// Whether the scenario requires the managed `fake-acp-agent` sandbox.
    #[must_use]
    pub const fn requires_sandbox(&self) -> bool {
        matches!(
            self,
            Self::RestartResume | Self::ConcurrentBusy | Self::TimeoutCancel | Self::Permissions
        )
    }

    /// Builds the serializable [`ScenarioDescriptor`] for this scenario.
    #[must_use]
    pub fn descriptor(&self) -> ScenarioDescriptor {
        ScenarioDescriptor {
            id: *self,
            title: self.title().to_owned(),
            requires_sandbox: self.requires_sandbox(),
        }
    }
}

impl fmt::Display for ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScenarioId {
    type Err = WorkbenchError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tools-contract" => Ok(Self::ToolsContract),
            "http-auth" => Ok(Self::HttpAuth),
            "ask-progress" => Ok(Self::AskProgress),
            "conversation-resume" => Ok(Self::ConversationResume),
            "restart-resume" => Ok(Self::RestartResume),
            "concurrent-busy" => Ok(Self::ConcurrentBusy),
            "timeout-cancel" => Ok(Self::TimeoutCancel),
            "permissions" => Ok(Self::Permissions),
            "memory-roundtrip" => Ok(Self::MemoryRoundtrip),
            "stdio-roundtrip" => Ok(Self::StdioRoundtrip),
            other => Err(WorkbenchError::InvalidInput(format!(
                "unknown scenario \"{other}\""
            ))),
        }
    }
}

/// Single verification step within a [`ScenarioReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioStep {
    pub label: String,
    pub passed: bool,
    pub detail: String,
}

/// Structured report returned after running a verification scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioReport {
    pub id: ScenarioId,
    pub title: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub summary: String,
    pub steps: Vec<ScenarioStep>,
}

/// Request payload for `POST /api/scenarios/run`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunScenarioRequest {
    pub scenario: Option<ScenarioId>,
    pub target: TargetMode,
    pub mcp_url: Option<String>,
    pub bearer_token: Option<String>,
    pub config_path: Option<String>,
}

/// Request payload for `POST /api/inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectRequest {
    pub target: TargetMode,
    pub config_path: Option<String>,
    pub admin_url: Option<String>,
    pub admin_password: Option<String>,
}

/// State snapshot returned by `POST /api/inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectResponse {
    pub source: String,
    pub memory: Vec<MemoryEntry>,
    pub conversations: Vec<Conversation>,
    pub tokens: Vec<ApiToken>,
}

/// Request payload for `POST /api/conversations/history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationHistoryRequest {
    pub target: TargetMode,
    pub conversation_id: String,
    pub mcp_url: Option<String>,
    pub bearer_token: Option<String>,
    pub config_path: Option<String>,
}

/// Response payload for `POST /api/conversations/history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationHistoryResponse {
    pub conversation_id: String,
    pub harness: String,
    pub session_id: String,
    pub items: Vec<scomp_acp_bridge::ReplayedItem>,
}

/// Request payload for `POST /api/sandbox/token`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreateTokenRequest {
    pub name: Option<String>,
}

/// Response payload for `POST /api/sandbox/token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TokenActionResponse {
    pub token: ApiToken,
    pub secret: String,
}

/// Request payload for `POST /api/sandbox/token/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeTokenRequest {
    pub id: i64,
}

/// Response payload for `POST /api/sandbox/token/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeTokenResponse {
    pub id: i64,
    pub revoked: bool,
}

/// Broadcast event streamed to browsers over `GET /api/events` SSE.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WorkbenchEvent {
    Progress(ProgressEvent),
    SandboxChanged(SandboxStatus),
    ScenarioFinished(ScenarioReport),
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn progress_category_maps_acp_labels() {
        assert_eq!(
            ProgressCategory::from_label("thinking"),
            ProgressCategory::Thought
        );
        assert_eq!(
            ProgressCategory::from_label("using tools"),
            ProgressCategory::ToolCall
        );
        assert_eq!(
            ProgressCategory::from_label("writing answer"),
            ProgressCategory::Message
        );
        assert_eq!(
            ProgressCategory::from_label("working"),
            ProgressCategory::Other
        );
        assert_eq!(
            ProgressCategory::from_label("anything else"),
            ProgressCategory::Other
        );
    }

    #[test]
    fn scenario_id_roundtrips_str_and_json() -> TestResult {
        assert_eq!(ScenarioId::all().len(), 10);
        for &id in ScenarioId::all() {
            let text = id.as_str();
            let parsed = ScenarioId::from_str(text)?;
            assert_eq!(parsed, id);
            assert_eq!(id.to_string(), text);

            let json = serde_json::to_string(&id)?;
            assert_eq!(json, format!("\"{text}\""));
            let decoded: ScenarioId = serde_json::from_str(&json)?;
            assert_eq!(decoded, id);
        }
        assert!("unknown-scenario".parse::<ScenarioId>().is_err());
        Ok(())
    }

    #[test]
    fn transport_and_target_serialize_lowercase() -> TestResult {
        assert_eq!(serde_json::to_string(&TransportMode::Http)?, "\"http\"");
        assert_eq!(serde_json::to_string(&TransportMode::Stdio)?, "\"stdio\"");
        assert_eq!(serde_json::to_string(&TargetMode::Sandbox)?, "\"sandbox\"");
        assert_eq!(
            serde_json::to_string(&TargetMode::External)?,
            "\"external\""
        );
        Ok(())
    }

    #[test]
    fn permission_policy_roundtrips_lowercase_and_rejects_invalid() -> TestResult {
        assert_eq!(PermissionPolicy::default(), PermissionPolicy::Reject);
        assert_eq!(PermissionPolicy::Reject.as_str(), "reject");
        assert_eq!(PermissionPolicy::Allow.as_str(), "allow");
        assert_eq!(
            serde_json::to_string(&PermissionPolicy::Reject)?,
            "\"reject\""
        );
        assert_eq!(
            serde_json::to_string(&PermissionPolicy::Allow)?,
            "\"allow\""
        );
        assert_eq!(
            serde_json::from_str::<PermissionPolicy>("\"reject\"")?,
            PermissionPolicy::Reject
        );
        assert_eq!(
            serde_json::from_str::<PermissionPolicy>("\"allow\"")?,
            PermissionPolicy::Allow
        );
        assert!(serde_json::from_str::<PermissionPolicy>("\"prompt\"").is_err());

        let valid_opts: SandboxOptions = serde_json::from_str(
            r#"{"permission_default":"allow","turn_timeout_secs":10,"load_only":true}"#,
        )?;
        assert_eq!(valid_opts.permission_default, PermissionPolicy::Allow);

        let invalid_opts = serde_json::from_str::<SandboxOptions>(
            r#"{"permission_default":"prompt","turn_timeout_secs":30,"load_only":false}"#,
        );
        assert!(invalid_opts.is_err());
        Ok(())
    }

    #[test]
    fn workbench_event_serializes_with_tag() -> TestResult {
        let event = WorkbenchEvent::Progress(ProgressEvent {
            request_id: "req-1".to_owned(),
            progress_token: "tok-1".to_owned(),
            progress: 1.0,
            total: Some(3.0),
            message: Some("thinking".to_owned()),
            category: ProgressCategory::Thought,
            timestamp_ms: 1234,
        });
        let value = serde_json::to_value(&event)?;
        assert_eq!(value["type"], "progress");
        assert_eq!(value["data"]["category"], "Thought");
        Ok(())
    }
}
