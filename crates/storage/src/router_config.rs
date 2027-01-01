use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::{Store, StoreError};

const HARNESS_COLUMNS: &str = "name, command, args_json, env_json, enabled, workdir, \
    turn_timeout_secs, turn_idle_timeout_secs, permission_default, cap_domains_json, cap_tags_json, \
    cap_languages_json, cap_priority, cap_max_concurrent_sessions, \
    hc_interval_secs, hc_failure_threshold, hc_cooldown_secs, created_at, updated_at, model";

const ROUTER_CONFIG_COLUMNS: &str = "strategy, default_harness, allow_conversation_reroute, \
    classifier_kind, classifier_timeout_ms, classifier_endpoint, \
    audit_channel_capacity, audit_drop_policy, audit_block_timeout_ms, \
    audit_sinks_json, audit_batch_size, audit_flush_interval_ms, updated_at";

const ROUTER_RULE_COLUMNS: &str = "id, origin, execution_mode, position, match_domains_json, match_keywords_json, \
    match_mime_types_json, target_harness, fallback_harnesses_json, \
    timeout_secs, permission_override, created_at, updated_at";

/// Origin of a routing rule/procedure: system-managed (read-only) or user-managed (personal).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    System,
    #[default]
    User,
}

impl RuleOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "system" => Ok(Self::System),
            "user" => Ok(Self::User),
            _ => Err(StoreError::InvalidData(format!("unknown rule origin: {s}"))),
        }
    }
}

/// Execution mode of a routing rule/procedure.
///
/// Future ACP router evaluators MUST filter to `ExecutionMode::AcpRoute` so direct
/// in-process MCP procedures (`ExecutionMode::McpDirect`) are skipped during ACP routing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    AcpRoute,
    McpDirect,
}

impl ExecutionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AcpRoute => "acp_route",
            Self::McpDirect => "mcp_direct",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "acp_route" => Ok(Self::AcpRoute),
            "mcp_direct" => Ok(Self::McpDirect),
            _ => Err(StoreError::InvalidData(format!(
                "unknown execution mode: {s}"
            ))),
        }
    }
}

/// Default permission decision for ACP tool/permission requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Reject,
    Allow,
}

impl PermissionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Allow => "allow",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "reject" => Ok(Self::Reject),
            "allow" => Ok(Self::Allow),
            _ => Err(StoreError::InvalidData(format!(
                "unknown permission mode: {s}"
            ))),
        }
    }
}

/// Strategy used by the MCP -> ACP router to select a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouterStrategy {
    CapabilityFirst,
    RulesOnly,
    DefaultOnly,
}

impl RouterStrategy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CapabilityFirst => "capability_first",
            Self::RulesOnly => "rules_only",
            Self::DefaultOnly => "default_only",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "capability_first" => Ok(Self::CapabilityFirst),
            "rules_only" => Ok(Self::RulesOnly),
            "default_only" => Ok(Self::DefaultOnly),
            _ => Err(StoreError::InvalidData(format!(
                "unknown router strategy: {s}"
            ))),
        }
    }
}

/// Classifier backend used to categorize incoming requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifierKind {
    Rules,
    ExternalHttp,
    Composite,
}

impl ClassifierKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::ExternalHttp => "external_http",
            Self::Composite => "composite",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "rules" => Ok(Self::Rules),
            "external_http" => Ok(Self::ExternalHttp),
            "composite" => Ok(Self::Composite),
            _ => Err(StoreError::InvalidData(format!(
                "unknown classifier kind: {s}"
            ))),
        }
    }
}

/// Backpressure policy when the router audit channel is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditDropPolicy {
    DropNewest,
    BlockWithTimeout,
}

impl AuditDropPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DropNewest => "drop_newest",
            Self::BlockWithTimeout => "block_with_timeout",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "drop_newest" => Ok(Self::DropNewest),
            "block_with_timeout" => Ok(Self::BlockWithTimeout),
            _ => Err(StoreError::InvalidData(format!(
                "unknown audit drop policy: {s}"
            ))),
        }
    }
}

/// Destination sink for router audit events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSinkKind {
    TracingJson,
    SqliteBatch,
}

impl AuditSinkKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TracingJson => "tracing_json",
            Self::SqliteBatch => "sqlite_batch",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, StoreError> {
        match s {
            "tracing_json" => Ok(Self::TracingJson),
            "sqlite_batch" => Ok(Self::SqliteBatch),
            _ => Err(StoreError::InvalidData(format!(
                "unknown audit sink kind: {s}"
            ))),
        }
    }
}

/// Capability metadata advertised by an ACP harness for capability-first routing.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessCapabilities {
    pub domains: Vec<String>,
    pub tags: Vec<String>,
    pub languages: Vec<String>,
    pub priority: i32,
    pub max_concurrent_sessions: Option<u32>,
}

/// Health-check parameters for an ACP harness.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessHealthCheck {
    pub interval_secs: u64,
    pub failure_threshold: u32,
    pub cooldown_secs: u64,
}

impl Default for HarnessHealthCheck {
    fn default() -> Self {
        Self {
            interval_secs: 30,
            failure_threshold: 3,
            cooldown_secs: 60,
        }
    }
}

/// How a single environment variable entry is updated on a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEnvEntry {
    /// Set or replace the variable with a new plaintext value.
    Set(String),
    /// Preserve the currently stored plaintext value (fails if the key is not currently set).
    Preserve,
}

/// Environment variable update policy for [`Store::harness_update_with_env`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEnvUpdate {
    /// Keep all existing environment variables unchanged.
    KeepAll,
    /// Replace the environment map, preserving any [`HarnessEnvEntry::Preserve`] keys.
    Replace(BTreeMap<String, HarnessEnvEntry>),
}

/// Input payload for creating or updating an ACP harness.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HarnessInput {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub model: Option<String>,
    pub enabled: bool,
    pub workdir: Option<String>,
    pub turn_timeout_secs: Option<u64>,
    pub turn_idle_timeout_secs: Option<u64>,
    pub permission_default: Option<PermissionMode>,
    pub capabilities: HarnessCapabilities,
    pub health_check: HarnessHealthCheck,
}

/// Stored ACP harness record.
///
/// Note: `env` is persisted unencrypted in `acp_harnesses.env_json` for runtime child-process
/// spawning; external-facing HTTP APIs must redact `env` values rather than returning this field
/// verbatim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HarnessRecord {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub model: Option<String>,
    pub enabled: bool,
    pub workdir: Option<String>,
    pub turn_timeout_secs: Option<u64>,
    pub turn_idle_timeout_secs: Option<u64>,
    pub permission_default: Option<PermissionMode>,
    pub capabilities: HarnessCapabilities,
    pub health_check: HarnessHealthCheck,
    pub created_at: String,
    pub updated_at: String,
}

/// Classifier settings within the global router configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClassifierSettings {
    pub kind: ClassifierKind,
    pub timeout_ms: u64,
    pub endpoint: Option<String>,
}

impl Default for ClassifierSettings {
    fn default() -> Self {
        Self {
            kind: ClassifierKind::Rules,
            timeout_ms: 500,
            endpoint: None,
        }
    }
}

/// Audit logging settings within the global router configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditSettings {
    pub channel_capacity: u32,
    pub drop_policy: AuditDropPolicy,
    pub block_timeout_ms: u64,
    pub sinks: Vec<AuditSinkKind>,
    pub batch_size: u32,
    pub flush_interval_ms: u64,
}

impl Default for AuditSettings {
    fn default() -> Self {
        Self {
            channel_capacity: 1024,
            drop_policy: AuditDropPolicy::DropNewest,
            block_timeout_ms: 50,
            sinks: vec![AuditSinkKind::TracingJson],
            batch_size: 64,
            flush_interval_ms: 500,
        }
    }
}

/// Input payload for updating the singleton router configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RouterConfigInput {
    pub strategy: RouterStrategy,
    pub default_harness: Option<String>,
    pub allow_conversation_reroute: bool,
    pub classifier: ClassifierSettings,
    pub audit: AuditSettings,
}

/// Stored singleton router configuration record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RouterConfigRecord {
    pub strategy: RouterStrategy,
    pub default_harness: Option<String>,
    pub allow_conversation_reroute: bool,
    pub classifier: ClassifierSettings,
    pub audit: AuditSettings,
    pub updated_at: String,
}

/// Input payload for creating or updating an MCP -> ACP routing rule.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RouterRuleInput {
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    pub position: i64,
    pub match_domains: Vec<String>,
    pub match_keywords: Vec<String>,
    pub match_mime_types: Vec<String>,
    pub target_harness: Option<String>,
    pub fallback_harnesses: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub permission_override: Option<PermissionMode>,
}

/// Stored MCP -> ACP routing rule record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RouterRuleRecord {
    pub id: String,
    pub origin: RuleOrigin,
    pub execution_mode: ExecutionMode,
    pub position: i64,
    pub match_domains: Vec<String>,
    pub match_keywords: Vec<String>,
    pub match_mime_types: Vec<String>,
    pub target_harness: Option<String>,
    pub fallback_harnesses: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub permission_override: Option<PermissionMode>,
    pub created_at: String,
    pub updated_at: String,
}

/// References to a harness from router configuration or routing rules.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HarnessReferences {
    pub is_default_harness: bool,
    pub rule_ids: Vec<String>,
}

impl HarnessReferences {
    /// Returns `true` when no router policy or routing rule references the harness.
    pub fn is_empty(&self) -> bool {
        !self.is_default_harness && self.rule_ids.is_empty()
    }
}

fn to_sqlite_i64(value: u64, field: &str) -> Result<i64, StoreError> {
    i64::try_from(value)
        .map_err(|_| StoreError::InvalidData(format!("{field} exceeds SQLite integer range")))
}

pub(crate) fn from_sqlite_u64(value: i64, field: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::InvalidData(format!("{field} must be non-negative")))
}

fn from_sqlite_u32(value: i64, field: &str) -> Result<u32, StoreError> {
    u32::try_from(value).map_err(|_| StoreError::InvalidData(format!("{field} out of u32 range")))
}

fn from_sqlite_i32(value: i64, field: &str) -> Result<i32, StoreError> {
    i32::try_from(value).map_err(|_| StoreError::InvalidData(format!("{field} out of i32 range")))
}

pub(crate) fn from_sqlite_bool(value: i64, field: &str) -> Result<bool, StoreError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(StoreError::InvalidData(format!(
            "{field} must be 0 or 1, got {value}"
        ))),
    }
}

pub(crate) fn map_insert_error(err: rusqlite::Error, conflict_msg: String) -> StoreError {
    if let rusqlite::Error::SqliteFailure(ffi_err, _) = &err
        && ffi_err.code == rusqlite::ErrorCode::ConstraintViolation
        && matches!(
            ffi_err.extended_code.get(),
            rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY | rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        )
    {
        return StoreError::Conflict(conflict_msg);
    }
    StoreError::Sqlite(err)
}

pub(crate) fn collect_rows<T>(
    rows: impl Iterator<Item = rusqlite::Result<Result<T, StoreError>>>,
) -> Result<Vec<T>, StoreError> {
    let mut out = Vec::new();
    for row in rows {
        out.push(row??);
    }
    Ok(out)
}

impl HarnessRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let name: String = row.get(0)?;
        let command: String = row.get(1)?;
        let args_json: String = row.get(2)?;
        let env_json: String = row.get(3)?;
        let enabled_raw: i64 = row.get(4)?;
        let workdir: Option<String> = row.get(5)?;
        let turn_timeout_raw: Option<i64> = row.get(6)?;
        let turn_idle_timeout_raw: Option<i64> = row.get(7)?;
        let permission_raw: Option<String> = row.get(8)?;
        let cap_domains_json: String = row.get(9)?;
        let cap_tags_json: String = row.get(10)?;
        let cap_languages_json: String = row.get(11)?;
        let cap_priority_raw: i64 = row.get(12)?;
        let cap_max_sessions_raw: Option<i64> = row.get(13)?;
        let hc_interval_raw: i64 = row.get(14)?;
        let hc_threshold_raw: i64 = row.get(15)?;
        let hc_cooldown_raw: i64 = row.get(16)?;
        let created_at: String = row.get(17)?;
        let updated_at: String = row.get(18)?;
        let model: Option<String> = row.get(19)?;

        Ok((|| {
            let args: Vec<String> = serde_json::from_str(&args_json)?;
            let env: BTreeMap<String, String> = serde_json::from_str(&env_json)?;
            let enabled = from_sqlite_bool(enabled_raw, "enabled")?;
            let turn_timeout_secs = turn_timeout_raw
                .map(|v| from_sqlite_u64(v, "turn_timeout_secs"))
                .transpose()?;
            let turn_idle_timeout_secs = turn_idle_timeout_raw
                .map(|v| from_sqlite_u64(v, "turn_idle_timeout_secs"))
                .transpose()?;
            let permission_default = permission_raw
                .as_deref()
                .map(PermissionMode::from_db)
                .transpose()?;
            let domains: Vec<String> = serde_json::from_str(&cap_domains_json)?;
            let tags: Vec<String> = serde_json::from_str(&cap_tags_json)?;
            let languages: Vec<String> = serde_json::from_str(&cap_languages_json)?;
            let priority = from_sqlite_i32(cap_priority_raw, "cap_priority")?;
            let max_concurrent_sessions = cap_max_sessions_raw
                .map(|v| from_sqlite_u32(v, "cap_max_concurrent_sessions"))
                .transpose()?;
            let interval_secs = from_sqlite_u64(hc_interval_raw, "hc_interval_secs")?;
            let failure_threshold = from_sqlite_u32(hc_threshold_raw, "hc_failure_threshold")?;
            let cooldown_secs = from_sqlite_u64(hc_cooldown_raw, "hc_cooldown_secs")?;

            Ok(Self {
                name,
                command,
                args,
                env,
                model,
                enabled,
                workdir,
                turn_timeout_secs,
                turn_idle_timeout_secs,
                permission_default,
                capabilities: HarnessCapabilities {
                    domains,
                    tags,
                    languages,
                    priority,
                    max_concurrent_sessions,
                },
                health_check: HarnessHealthCheck {
                    interval_secs,
                    failure_threshold,
                    cooldown_secs,
                },
                created_at,
                updated_at,
            })
        })())
    }
}

impl RouterConfigRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let strategy_raw: String = row.get(0)?;
        let default_harness: Option<String> = row.get(1)?;
        let allow_reroute_raw: i64 = row.get(2)?;
        let classifier_kind_raw: String = row.get(3)?;
        let classifier_timeout_raw: i64 = row.get(4)?;
        let classifier_endpoint: Option<String> = row.get(5)?;
        let audit_capacity_raw: i64 = row.get(6)?;
        let audit_drop_policy_raw: String = row.get(7)?;
        let audit_block_timeout_raw: i64 = row.get(8)?;
        let audit_sinks_json: String = row.get(9)?;
        let audit_batch_size_raw: i64 = row.get(10)?;
        let audit_flush_interval_raw: i64 = row.get(11)?;
        let updated_at: String = row.get(12)?;

        Ok((|| {
            let strategy = RouterStrategy::from_db(&strategy_raw)?;
            let allow_conversation_reroute =
                from_sqlite_bool(allow_reroute_raw, "allow_conversation_reroute")?;
            let kind = ClassifierKind::from_db(&classifier_kind_raw)?;
            let timeout_ms = from_sqlite_u64(classifier_timeout_raw, "classifier_timeout_ms")?;
            let channel_capacity = from_sqlite_u32(audit_capacity_raw, "audit_channel_capacity")?;
            let drop_policy = AuditDropPolicy::from_db(&audit_drop_policy_raw)?;
            let block_timeout_ms =
                from_sqlite_u64(audit_block_timeout_raw, "audit_block_timeout_ms")?;
            let sinks: Vec<AuditSinkKind> = serde_json::from_str(&audit_sinks_json)?;
            let batch_size = from_sqlite_u32(audit_batch_size_raw, "audit_batch_size")?;
            let flush_interval_ms =
                from_sqlite_u64(audit_flush_interval_raw, "audit_flush_interval_ms")?;

            Ok(Self {
                strategy,
                default_harness,
                allow_conversation_reroute,
                classifier: ClassifierSettings {
                    kind,
                    timeout_ms,
                    endpoint: classifier_endpoint,
                },
                audit: AuditSettings {
                    channel_capacity,
                    drop_policy,
                    block_timeout_ms,
                    sinks,
                    batch_size,
                    flush_interval_ms,
                },
                updated_at,
            })
        })())
    }
}

impl RouterRuleRecord {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Result<Self, StoreError>> {
        let id: String = row.get(0)?;
        let origin_raw: String = row.get(1)?;
        let execution_mode_raw: String = row.get(2)?;
        let position: i64 = row.get(3)?;
        let match_domains_json: String = row.get(4)?;
        let match_keywords_json: String = row.get(5)?;
        let match_mime_types_json: String = row.get(6)?;
        let target_harness: Option<String> = row.get(7)?;
        let fallback_harnesses_json: String = row.get(8)?;
        let timeout_raw: Option<i64> = row.get(9)?;
        let permission_raw: Option<String> = row.get(10)?;
        let created_at: String = row.get(11)?;
        let updated_at: String = row.get(12)?;

        Ok((|| {
            let origin = RuleOrigin::from_db(&origin_raw)?;
            let execution_mode = ExecutionMode::from_db(&execution_mode_raw)?;
            let match_domains: Vec<String> = serde_json::from_str(&match_domains_json)?;
            let match_keywords: Vec<String> = serde_json::from_str(&match_keywords_json)?;
            let match_mime_types: Vec<String> = serde_json::from_str(&match_mime_types_json)?;
            let fallback_harnesses: Vec<String> = serde_json::from_str(&fallback_harnesses_json)?;
            let timeout_secs = timeout_raw
                .map(|v| from_sqlite_u64(v, "timeout_secs"))
                .transpose()?;
            let permission_override = permission_raw
                .as_deref()
                .map(PermissionMode::from_db)
                .transpose()?;

            Ok(Self {
                id,
                origin,
                execution_mode,
                position,
                match_domains,
                match_keywords,
                match_mime_types,
                target_harness,
                fallback_harnesses,
                timeout_secs,
                permission_override,
                created_at,
                updated_at,
            })
        })())
    }
}

struct SerializedHarness {
    args_json: String,
    env_json: String,
    enabled: i64,
    turn_timeout_secs: Option<i64>,
    turn_idle_timeout_secs: Option<i64>,
    permission_default: Option<&'static str>,
    cap_domains_json: String,
    cap_tags_json: String,
    cap_languages_json: String,
    cap_priority: i64,
    cap_max_concurrent_sessions: Option<i64>,
    hc_interval_secs: i64,
    hc_failure_threshold: i64,
    hc_cooldown_secs: i64,
}

fn serialize_harness(
    input: &HarnessInput,
    env: &BTreeMap<String, String>,
) -> Result<SerializedHarness, StoreError> {
    Ok(SerializedHarness {
        args_json: serde_json::to_string(&input.args)?,
        env_json: serde_json::to_string(env)?,
        enabled: i64::from(input.enabled),
        turn_timeout_secs: input
            .turn_timeout_secs
            .map(|v| to_sqlite_i64(v, "turn_timeout_secs"))
            .transpose()?,
        turn_idle_timeout_secs: input
            .turn_idle_timeout_secs
            .map(|v| to_sqlite_i64(v, "turn_idle_timeout_secs"))
            .transpose()?,
        permission_default: input
            .permission_default
            .as_ref()
            .map(PermissionMode::as_str),
        cap_domains_json: serde_json::to_string(&input.capabilities.domains)?,
        cap_tags_json: serde_json::to_string(&input.capabilities.tags)?,
        cap_languages_json: serde_json::to_string(&input.capabilities.languages)?,
        cap_priority: i64::from(input.capabilities.priority),
        cap_max_concurrent_sessions: input.capabilities.max_concurrent_sessions.map(i64::from),
        hc_interval_secs: to_sqlite_i64(input.health_check.interval_secs, "hc_interval_secs")?,
        hc_failure_threshold: i64::from(input.health_check.failure_threshold),
        hc_cooldown_secs: to_sqlite_i64(input.health_check.cooldown_secs, "hc_cooldown_secs")?,
    })
}

fn update_harness_row(
    conn: &Connection,
    name: &str,
    input: &HarnessInput,
    serialized: &SerializedHarness,
) -> Result<Option<HarnessRecord>, StoreError> {
    let row = conn
        .query_row(
            &format!(
                "UPDATE acp_harnesses SET
                     command = ?2,
                     args_json = ?3,
                     env_json = ?4,
                     enabled = ?5,
                     workdir = ?6,
                     turn_timeout_secs = ?7,
                     turn_idle_timeout_secs = ?8,
                     permission_default = ?9,
                     cap_domains_json = ?10,
                     cap_tags_json = ?11,
                     cap_languages_json = ?12,
                     cap_priority = ?13,
                     cap_max_concurrent_sessions = ?14,
                     hc_interval_secs = ?15,
                     hc_failure_threshold = ?16,
                     hc_cooldown_secs = ?17,
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     model = ?18
                 WHERE name = ?1
                 RETURNING {HARNESS_COLUMNS}"
            ),
            params![
                name,
                input.command,
                serialized.args_json,
                serialized.env_json,
                serialized.enabled,
                input.workdir,
                serialized.turn_timeout_secs,
                serialized.turn_idle_timeout_secs,
                serialized.permission_default,
                serialized.cap_domains_json,
                serialized.cap_tags_json,
                serialized.cap_languages_json,
                serialized.cap_priority,
                serialized.cap_max_concurrent_sessions,
                serialized.hc_interval_secs,
                serialized.hc_failure_threshold,
                serialized.hc_cooldown_secs,
                input.model,
            ],
            HarnessRecord::from_row,
        )
        .optional()?;
    row.transpose()
}

fn resolve_env_update(
    existing: BTreeMap<String, String>,
    env_update: &HarnessEnvUpdate,
) -> Result<BTreeMap<String, String>, StoreError> {
    match env_update {
        HarnessEnvUpdate::KeepAll => Ok(existing),
        HarnessEnvUpdate::Replace(entries) => {
            let mut next = BTreeMap::new();
            for (key, entry) in entries {
                match entry {
                    HarnessEnvEntry::Set(value) => {
                        next.insert(key.clone(), value.clone());
                    }
                    HarnessEnvEntry::Preserve => {
                        let existing_val = existing.get(key).ok_or_else(|| {
                            StoreError::InvalidInput(format!(
                                "cannot preserve unknown env key '{key}'"
                            ))
                        })?;
                        next.insert(key.clone(), existing_val.clone());
                    }
                }
            }
            Ok(next)
        }
    }
}

struct SerializedRule {
    match_domains_json: String,
    match_keywords_json: String,
    match_mime_types_json: String,
    fallback_harnesses_json: String,
    timeout_secs: Option<i64>,
    permission_override: Option<&'static str>,
}

fn serialize_rule(input: &RouterRuleInput) -> Result<SerializedRule, StoreError> {
    Ok(SerializedRule {
        match_domains_json: serde_json::to_string(&input.match_domains)?,
        match_keywords_json: serde_json::to_string(&input.match_keywords)?,
        match_mime_types_json: serde_json::to_string(&input.match_mime_types)?,
        fallback_harnesses_json: serde_json::to_string(&input.fallback_harnesses)?,
        timeout_secs: input
            .timeout_secs
            .map(|v| to_sqlite_i64(v, "timeout_secs"))
            .transpose()?,
        permission_override: input
            .permission_override
            .as_ref()
            .map(PermissionMode::as_str),
    })
}

fn ensure_harness_exists_tx(conn: &Connection, name: &str) -> Result<(), StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM acp_harnesses WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound("harness not found".to_owned()));
    }
    Ok(())
}

fn check_rule_mutable_tx(conn: &Connection, id: &str) -> Result<bool, StoreError> {
    let origin_raw: Option<String> = conn
        .query_row(
            "SELECT origin FROM router_rules WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(origin_raw) = origin_raw else {
        return Ok(false);
    };
    if RuleOrigin::from_db(&origin_raw)? == RuleOrigin::System {
        return Err(StoreError::Forbidden(format!(
            "system routing rule '{id}' is read-only and cannot be modified or deleted"
        )));
    }
    Ok(true)
}

fn validate_enabled_harness_tx(
    conn: &Connection,
    name: &str,
    field: &str,
) -> Result<(), StoreError> {
    let enabled_raw: Option<i64> = conn
        .query_row(
            "SELECT enabled FROM acp_harnesses WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = enabled_raw else {
        return Err(StoreError::InvalidInput(format!(
            "{field} references unknown harness '{name}'"
        )));
    };
    if !from_sqlite_bool(raw, "enabled")? {
        return Err(StoreError::InvalidInput(format!(
            "{field} references disabled harness '{name}'"
        )));
    }
    Ok(())
}

fn validate_rule_target_tx(
    conn: &Connection,
    execution_mode: ExecutionMode,
    target_harness: Option<&str>,
    fallback_harnesses: &[String],
) -> Result<(), StoreError> {
    match execution_mode {
        ExecutionMode::AcpRoute => {
            let Some(target) = target_harness else {
                return Err(StoreError::InvalidInput(
                    "target_harness is required for acp_route rules".to_owned(),
                ));
            };
            validate_enabled_harness_tx(conn, target, "target_harness")?;
            for fallback in fallback_harnesses {
                if fallback == target {
                    return Err(StoreError::InvalidInput(format!(
                        "fallback_harnesses must not include target_harness '{target}'"
                    )));
                }
                validate_enabled_harness_tx(conn, fallback, "fallback_harnesses")?;
            }
            Ok(())
        }
        ExecutionMode::McpDirect => {
            if target_harness.is_some() {
                return Err(StoreError::InvalidInput(
                    "target_harness must be null for mcp_direct procedures".to_owned(),
                ));
            }
            if !fallback_harnesses.is_empty() {
                return Err(StoreError::InvalidInput(
                    "fallback_harnesses must be empty for mcp_direct procedures".to_owned(),
                ));
            }
            Ok(())
        }
    }
}

fn harness_references_conn(conn: &Connection, name: &str) -> Result<HarnessReferences, StoreError> {
    let default_harness: Option<String> = conn
        .query_row(
            "SELECT default_harness FROM router_config WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let is_default_harness = default_harness.as_deref() == Some(name);

    let mut statement = conn.prepare(
        "SELECT id, target_harness, fallback_harnesses_json \
         FROM router_rules WHERE execution_mode = 'acp_route' \
         ORDER BY position ASC, id ASC",
    )?;
    let mut rows = statement.query([])?;
    let mut rule_ids = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let target_harness: Option<String> = row.get(1)?;
        let fallback_json: String = row.get(2)?;
        let fallback_harnesses: Vec<String> = serde_json::from_str(&fallback_json)?;
        if target_harness.as_deref() == Some(name) || fallback_harnesses.iter().any(|h| h == name) {
            rule_ids.push(id);
        }
    }

    Ok(HarnessReferences {
        is_default_harness,
        rule_ids,
    })
}

fn ensure_harness_unreferenced_tx(
    conn: &Connection,
    name: &str,
    action: &str,
) -> Result<(), StoreError> {
    let refs = harness_references_conn(conn, name)?;
    if refs.is_empty() {
        return Ok(());
    }
    let mut reasons = Vec::new();
    if refs.is_default_harness {
        reasons.push("router_config.default_harness".to_owned());
    }
    if !refs.rule_ids.is_empty() {
        reasons.push(format!("router rules [{}]", refs.rule_ids.join(", ")));
    }
    Err(StoreError::Conflict(format!(
        "cannot {action} harness '{name}' while referenced by {}",
        reasons.join(" and ")
    )))
}

impl Store {
    /// Lists all configured ACP harnesses ordered by `name ASC`.
    pub fn harness_list(&self) -> Result<Vec<HarnessRecord>, StoreError> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {HARNESS_COLUMNS} FROM acp_harnesses ORDER BY name ASC"
            ))?;
            let rows = statement.query_map([], HarnessRecord::from_row)?;
            collect_rows(rows)
        })
    }

    /// Fetches a single ACP harness by name.
    pub fn harness_get(&self, name: &str) -> Result<Option<HarnessRecord>, StoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {HARNESS_COLUMNS} FROM acp_harnesses WHERE name = ?1"),
                    params![name],
                    HarnessRecord::from_row,
                )
                .optional()?;
            row.transpose()
        })
    }

    /// Creates a new ACP harness, returning `StoreError::Conflict` if `name` already exists.
    pub fn harness_create(
        &self,
        name: &str,
        input: &HarnessInput,
    ) -> Result<HarnessRecord, StoreError> {
        let s = serialize_harness(input, &input.env)?;
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "INSERT INTO acp_harnesses (
                         name, command, args_json, env_json, enabled, workdir,
                         turn_timeout_secs, turn_idle_timeout_secs, permission_default, cap_domains_json,
                         cap_tags_json, cap_languages_json, cap_priority,
                         cap_max_concurrent_sessions, hc_interval_secs,
                         hc_failure_threshold, hc_cooldown_secs, created_at, updated_at, model
                     ) VALUES (
                         ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?18
                     ) RETURNING {HARNESS_COLUMNS}"
                ),
                params![
                    name,
                    input.command,
                    s.args_json,
                    s.env_json,
                    s.enabled,
                    input.workdir,
                    s.turn_timeout_secs,
                    s.turn_idle_timeout_secs,
                    s.permission_default,
                    s.cap_domains_json,
                    s.cap_tags_json,
                    s.cap_languages_json,
                    s.cap_priority,
                    s.cap_max_concurrent_sessions,
                    s.hc_interval_secs,
                    s.hc_failure_threshold,
                    s.hc_cooldown_secs,
                    input.model,
                ],
                HarnessRecord::from_row,
            )
            .map_err(|err| map_insert_error(err, format!("harness '{name}' already exists")))?
        })
    }

    /// Updates an existing ACP harness by `name`, preserving `created_at`.
    ///
    /// Returns `StoreError::NotFound` if missing, or `StoreError::Conflict` if disabling a
    /// referenced harness.
    pub fn harness_update(
        &self,
        name: &str,
        input: &HarnessInput,
    ) -> Result<HarnessRecord, StoreError> {
        let serialized = serialize_harness(input, &input.env)?;
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_harness_exists_tx(&tx, name)?;
            if !input.enabled {
                ensure_harness_unreferenced_tx(&tx, name, "disable")?;
            }
            let updated = update_harness_row(&tx, name, input, &serialized)?
                .ok_or_else(|| StoreError::NotFound("harness not found".to_owned()))?;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Atomically updates an existing ACP harness by `name` while preserving or replacing
    /// environment secrets according to `env_update`.
    pub fn harness_update_with_env(
        &self,
        name: &str,
        input: &HarnessInput,
        env_update: &HarnessEnvUpdate,
    ) -> Result<HarnessRecord, StoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing_env_json: Option<String> = tx
                .query_row(
                    "SELECT env_json FROM acp_harnesses WHERE name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(existing_env_json) = existing_env_json else {
                return Err(StoreError::NotFound("harness not found".to_owned()));
            };
            if !input.enabled {
                ensure_harness_unreferenced_tx(&tx, name, "disable")?;
            }
            let existing_env: BTreeMap<String, String> = serde_json::from_str(&existing_env_json)?;
            let resolved_env = resolve_env_update(existing_env, env_update)?;
            let serialized = serialize_harness(input, &resolved_env)?;
            let updated = update_harness_row(&tx, name, input, &serialized)?
                .ok_or_else(|| StoreError::NotFound("harness not found".to_owned()))?;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Atomically sets a single environment variable `key = value` on harness `name`.
    ///
    /// When `enable_if_eq` is `Some(expected)` and the current value of `key` equals `expected`,
    /// also sets `enabled = true`. Leaves all other environment keys and non-env fields untouched.
    /// Returns `true` if `enabled` was flipped from `false` to `true`, or `StoreError::NotFound`
    /// if the harness does not exist.
    pub fn harness_set_env_key(
        &self,
        name: &str,
        key: &str,
        value: &str,
        enable_if_eq: Option<&str>,
    ) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT env_json, enabled FROM acp_harnesses WHERE name = ?1",
                    params![name],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((env_json, enabled_raw)) = row else {
                return Err(StoreError::NotFound("harness not found".to_owned()));
            };
            let mut env: BTreeMap<String, String> = serde_json::from_str(&env_json)?;
            let currently_enabled = from_sqlite_bool(enabled_raw, "enabled")?;
            let should_enable = enable_if_eq
                .is_some_and(|expected| env.get(key).map(String::as_str) == Some(expected));
            let flipped = should_enable && !currently_enabled;
            let next_enabled = currently_enabled || should_enable;
            env.insert(key.to_owned(), value.to_owned());
            let next_env_json = serde_json::to_string(&env)?;
            tx.execute(
                "UPDATE acp_harnesses SET
                     env_json = ?2,
                     enabled = ?3,
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE name = ?1",
                params![name, next_env_json, i64::from(next_enabled)],
            )?;
            tx.commit()?;
            Ok(flipped)
        })
    }

    /// Enables or disables an ACP harness by `name`.
    ///
    /// Returns `StoreError::NotFound` if missing, or `StoreError::Conflict` if disabling a
    /// referenced harness.
    pub fn harness_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<HarnessRecord, StoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_harness_exists_tx(&tx, name)?;
            if !enabled {
                ensure_harness_unreferenced_tx(&tx, name, "disable")?;
            }
            let updated = tx.query_row(
                &format!(
                    "UPDATE acp_harnesses SET
                         enabled = ?2,
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE name = ?1
                     RETURNING {HARNESS_COLUMNS}"
                ),
                params![name, i64::from(enabled)],
                HarnessRecord::from_row,
            )??;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Deletes an ACP harness by `name`.
    ///
    /// Returns `StoreError::NotFound` if missing, or `StoreError::Conflict` if referenced.
    pub fn harness_delete(&self, name: &str) -> Result<(), StoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            ensure_harness_exists_tx(&tx, name)?;
            ensure_harness_unreferenced_tx(&tx, name, "delete")?;
            tx.execute("DELETE FROM acp_harnesses WHERE name = ?1", params![name])?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Returns references to `name` in `router_config.default_harness` and `router_rules`.
    pub fn harness_references(&self, name: &str) -> Result<HarnessReferences, StoreError> {
        self.with_conn(|conn| harness_references_conn(conn, name))
    }

    /// Reads the singleton router configuration row.
    pub fn router_config_get(&self) -> Result<RouterConfigRecord, StoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {ROUTER_CONFIG_COLUMNS} FROM router_config WHERE id = 1"),
                [],
                RouterConfigRecord::from_row,
            )?
        })
    }

    /// Updates the singleton router configuration row, validating `default_harness` atomically.
    pub fn router_config_update(
        &self,
        input: &RouterConfigInput,
    ) -> Result<RouterConfigRecord, StoreError> {
        let strategy = input.strategy.as_str();
        let allow_reroute = i64::from(input.allow_conversation_reroute);
        let classifier_kind = input.classifier.kind.as_str();
        let classifier_timeout_ms =
            to_sqlite_i64(input.classifier.timeout_ms, "classifier_timeout_ms")?;
        let audit_channel_capacity = i64::from(input.audit.channel_capacity);
        let audit_drop_policy = input.audit.drop_policy.as_str();
        let audit_block_timeout_ms =
            to_sqlite_i64(input.audit.block_timeout_ms, "audit_block_timeout_ms")?;
        let audit_sinks_json = serde_json::to_string(&input.audit.sinks)?;
        let audit_batch_size = i64::from(input.audit.batch_size);
        let audit_flush_interval_ms =
            to_sqlite_i64(input.audit.flush_interval_ms, "audit_flush_interval_ms")?;

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(ref name) = input.default_harness {
                validate_enabled_harness_tx(&tx, name, "default_harness")?;
            }
            let updated = tx.query_row(
                &format!(
                    "UPDATE router_config SET
                         strategy = ?1,
                         default_harness = ?2,
                         allow_conversation_reroute = ?3,
                         classifier_kind = ?4,
                         classifier_timeout_ms = ?5,
                         classifier_endpoint = ?6,
                         audit_channel_capacity = ?7,
                         audit_drop_policy = ?8,
                         audit_block_timeout_ms = ?9,
                         audit_sinks_json = ?10,
                         audit_batch_size = ?11,
                         audit_flush_interval_ms = ?12,
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = 1
                     RETURNING {ROUTER_CONFIG_COLUMNS}"
                ),
                params![
                    strategy,
                    input.default_harness,
                    allow_reroute,
                    classifier_kind,
                    classifier_timeout_ms,
                    input.classifier.endpoint,
                    audit_channel_capacity,
                    audit_drop_policy,
                    audit_block_timeout_ms,
                    audit_sinks_json,
                    audit_batch_size,
                    audit_flush_interval_ms,
                ],
                RouterConfigRecord::from_row,
            )??;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Lists all routing rules ordered by `position ASC, id ASC`.
    pub fn router_rule_list(&self) -> Result<Vec<RouterRuleRecord>, StoreError> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {ROUTER_RULE_COLUMNS} FROM router_rules ORDER BY position ASC, id ASC"
            ))?;
            let rows = statement.query_map([], RouterRuleRecord::from_row)?;
            collect_rows(rows)
        })
    }

    /// Fetches a single routing rule by `id`.
    pub fn router_rule_get(&self, id: &str) -> Result<Option<RouterRuleRecord>, StoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {ROUTER_RULE_COLUMNS} FROM router_rules WHERE id = ?1"),
                    params![id],
                    RouterRuleRecord::from_row,
                )
                .optional()?;
            row.transpose()
        })
    }

    /// Creates a new personal (`user`) routing rule, validating referenced harnesses atomically.
    ///
    /// Returns `StoreError::InvalidInput` if any referenced harness is unknown or disabled, or
    /// `StoreError::Conflict` if `id` already exists.
    pub fn router_rule_create(
        &self,
        id: &str,
        input: &RouterRuleInput,
    ) -> Result<RouterRuleRecord, StoreError> {
        self.router_rule_create_with_origin(id, RuleOrigin::User, input)
    }

    /// Creates a new routing rule with an explicit [`RuleOrigin`] (`system` or `user`), validating
    /// referenced harnesses atomically.
    ///
    /// Returns `StoreError::InvalidInput` if any referenced harness is unknown or disabled, or
    /// `StoreError::Conflict` if `id` already exists.
    pub fn router_rule_create_with_origin(
        &self,
        id: &str,
        origin: RuleOrigin,
        input: &RouterRuleInput,
    ) -> Result<RouterRuleRecord, StoreError> {
        let s = serialize_rule(input)?;

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            validate_rule_target_tx(
                &tx,
                input.execution_mode,
                input.target_harness.as_deref(),
                &input.fallback_harnesses,
            )?;
            let created = tx
                .query_row(
                    &format!(
                        "INSERT INTO router_rules (
                             id, origin, execution_mode, position, match_domains_json,
                             match_keywords_json, match_mime_types_json, target_harness,
                             fallback_harnesses_json, timeout_secs, permission_override,
                             created_at, updated_at
                         ) VALUES (
                             ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                             strftime('%Y-%m-%dT%H:%M:%fZ','now')
                         ) RETURNING {ROUTER_RULE_COLUMNS}"
                    ),
                    params![
                        id,
                        origin.as_str(),
                        input.execution_mode.as_str(),
                        input.position,
                        s.match_domains_json,
                        s.match_keywords_json,
                        s.match_mime_types_json,
                        input.target_harness,
                        s.fallback_harnesses_json,
                        s.timeout_secs,
                        s.permission_override,
                    ],
                    RouterRuleRecord::from_row,
                )
                .map_err(|err| {
                    map_insert_error(err, format!("router rule '{id}' already exists"))
                })??;
            tx.commit()?;
            Ok(created)
        })
    }

    /// Updates an existing personal (`user`) routing rule by `id`, preserving `created_at` and
    /// validating referenced harnesses atomically.
    ///
    /// Returns `StoreError::Forbidden` if the target rule has `RuleOrigin::System`.
    pub fn router_rule_update(
        &self,
        id: &str,
        input: &RouterRuleInput,
    ) -> Result<RouterRuleRecord, StoreError> {
        let s = serialize_rule(input)?;

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !check_rule_mutable_tx(&tx, id)? {
                return Err(StoreError::NotFound("routing rule not found".to_owned()));
            }
            validate_rule_target_tx(
                &tx,
                input.execution_mode,
                input.target_harness.as_deref(),
                &input.fallback_harnesses,
            )?;
            let updated = tx.query_row(
                &format!(
                    "UPDATE router_rules SET
                         execution_mode = ?2,
                         position = ?3,
                         match_domains_json = ?4,
                         match_keywords_json = ?5,
                         match_mime_types_json = ?6,
                         target_harness = ?7,
                         fallback_harnesses_json = ?8,
                         timeout_secs = ?9,
                         permission_override = ?10,
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1
                     RETURNING {ROUTER_RULE_COLUMNS}"
                ),
                params![
                    id,
                    input.execution_mode.as_str(),
                    input.position,
                    s.match_domains_json,
                    s.match_keywords_json,
                    s.match_mime_types_json,
                    input.target_harness,
                    s.fallback_harnesses_json,
                    s.timeout_secs,
                    s.permission_override,
                ],
                RouterRuleRecord::from_row,
            )??;
            tx.commit()?;
            Ok(updated)
        })
    }

    /// Deletes a personal (`user`) routing rule by `id`; returns `true` when a row was removed.
    ///
    /// Returns `StoreError::Forbidden` if the target rule has `RuleOrigin::System`.
    pub fn router_rule_delete(&self, id: &str) -> Result<bool, StoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !check_rule_mutable_tx(&tx, id)? {
                return Ok(false);
            }
            let deleted = tx.execute("DELETE FROM router_rules WHERE id = ?1", params![id])?;
            tx.commit()?;
            Ok(deleted == 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn sample_harness() -> HarnessInput {
        HarnessInput {
            command: "codex-acp".to_string(),
            args: vec!["--stdio".to_string()],
            env: BTreeMap::from([("RUST_LOG".to_string(), "info".to_string())]),
            model: Some("test-model".to_string()),
            enabled: true,
            workdir: Some("/workspace".to_string()),
            turn_timeout_secs: Some(120),
            turn_idle_timeout_secs: Some(60),
            permission_default: Some(PermissionMode::Reject),
            capabilities: HarnessCapabilities {
                domains: vec!["code".to_string()],
                tags: vec!["fast".to_string()],
                languages: vec!["rust".to_string()],
                priority: 10,
                max_concurrent_sessions: Some(4),
            },
            health_check: HarnessHealthCheck {
                interval_secs: 15,
                failure_threshold: 2,
                cooldown_secs: 45,
            },
        }
    }

    fn sample_rule(position: i64, target: &str) -> RouterRuleInput {
        RouterRuleInput {
            execution_mode: ExecutionMode::AcpRoute,
            position,
            match_domains: vec!["code".to_string()],
            match_keywords: vec!["refactor".to_string()],
            match_mime_types: vec!["text/rust".to_string()],
            target_harness: Some(target.to_string()),
            fallback_harnesses: vec!["fallback-1".to_string()],
            timeout_secs: Some(90),
            permission_override: Some(PermissionMode::Allow),
        }
    }

    #[test]
    fn router_config_is_seeded_with_defaults() -> TestResult {
        let store = Store::open_in_memory()?;
        let config = store.router_config_get()?;
        assert_eq!(config.strategy, RouterStrategy::CapabilityFirst);
        assert_eq!(config.default_harness, Some("agy".to_string()));
        assert!(!config.allow_conversation_reroute);
        assert_eq!(config.classifier, ClassifierSettings::default());
        assert_eq!(config.audit, AuditSettings::default());
        assert!(!config.updated_at.is_empty());
        Ok(())
    }

    #[test]
    fn router_config_update_round_trip() -> TestResult {
        let store = Store::open_in_memory()?;
        store.harness_create("codex", &sample_harness())?;
        let input = RouterConfigInput {
            strategy: RouterStrategy::RulesOnly,
            default_harness: Some("codex".to_string()),
            allow_conversation_reroute: true,
            classifier: ClassifierSettings {
                kind: ClassifierKind::Composite,
                timeout_ms: 750,
                endpoint: Some("http://classifier.internal/classify".to_string()),
            },
            audit: AuditSettings {
                channel_capacity: 2048,
                drop_policy: AuditDropPolicy::BlockWithTimeout,
                block_timeout_ms: 100,
                sinks: vec![AuditSinkKind::TracingJson, AuditSinkKind::SqliteBatch],
                batch_size: 128,
                flush_interval_ms: 1000,
            },
        };

        let updated = store.router_config_update(&input)?;
        assert_eq!(updated.strategy, input.strategy);
        assert_eq!(updated.default_harness, input.default_harness);
        assert_eq!(
            updated.allow_conversation_reroute,
            input.allow_conversation_reroute
        );
        assert_eq!(updated.classifier, input.classifier);
        assert_eq!(updated.audit, input.audit);

        let fetched = store.router_config_get()?;
        assert_eq!(fetched, updated);
        Ok(())
    }

    #[test]
    fn harness_crud_and_conflict() -> TestResult {
        let store = Store::open_in_memory()?;
        let input = sample_harness();
        let created = store.harness_create("codex", &input)?;
        assert_eq!(created.name, "codex");
        assert_eq!(created.command, "codex-acp");
        assert_eq!(created.args, vec!["--stdio"]);
        assert_eq!(
            created.env.get("RUST_LOG").map(String::as_str),
            Some("info")
        );
        assert_eq!(created.model.as_deref(), Some("test-model"));
        assert!(created.enabled);
        assert_eq!(created.workdir.as_deref(), Some("/workspace"));
        assert_eq!(created.turn_timeout_secs, Some(120));
        assert_eq!(created.turn_idle_timeout_secs, Some(60));
        assert_eq!(created.permission_default, Some(PermissionMode::Reject));
        assert_eq!(created.capabilities, input.capabilities);
        assert_eq!(created.health_check, input.health_check);

        // Duplicate name -> Conflict
        let dup = store.harness_create("codex", &input);
        assert!(matches!(dup, Err(StoreError::Conflict(_))));

        // Get and list
        assert_eq!(store.harness_get("codex")?, Some(created.clone()));
        assert_eq!(store.harness_get("missing")?, None);
        store.harness_create("alpha", &sample_harness())?;
        let listed = store.harness_list()?;
        assert_eq!(
            listed.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
            vec!["agy", "alpha", "codex", "omp", "vibe"]
        );

        // Update preserves created_at
        let mut updated_input = sample_harness();
        updated_input.command = "codex-v2".to_string();
        updated_input.enabled = false;
        updated_input.capabilities.priority = 25;
        let updated = store.harness_update("codex", &updated_input)?;
        assert_eq!(updated.created_at, created.created_at);
        assert_eq!(updated.command, "codex-v2");
        assert!(!updated.enabled);
        assert_eq!(updated.capabilities.priority, 25);
        assert!(matches!(
            store.harness_update("missing", &updated_input),
            Err(StoreError::NotFound(_))
        ));

        // Enable / disable
        let reenabled = store.harness_set_enabled("codex", true)?;
        assert!(reenabled.enabled);
        assert!(matches!(
            store.harness_set_enabled("missing", false),
            Err(StoreError::NotFound(_))
        ));

        // Delete
        store.harness_delete("codex")?;
        assert!(matches!(
            store.harness_delete("codex"),
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(store.harness_get("codex")?, None);
        Ok(())
    }

    #[test]
    fn harness_turn_timeout_overrides_round_trip() -> TestResult {
        let store = Store::open_in_memory()?;

        // Create with both overrides set -> read back equal.
        let mut input = sample_harness();
        input.turn_timeout_secs = Some(120);
        input.turn_idle_timeout_secs = Some(60);
        let created = store.harness_create("idle-rt", &input)?;
        assert_eq!(created.turn_timeout_secs, Some(120));
        assert_eq!(created.turn_idle_timeout_secs, Some(60));
        let fetched = store.harness_get("idle-rt")?.ok_or("expected harness")?;
        assert_eq!(fetched, created);

        // Update clearing the idle override keeps the cap override.
        input.turn_idle_timeout_secs = None;
        let updated = store.harness_update("idle-rt", &input)?;
        assert_eq!(updated.turn_timeout_secs, Some(120));
        assert_eq!(updated.turn_idle_timeout_secs, None);
        let fetched = store.harness_get("idle-rt")?.ok_or("expected harness")?;
        assert_eq!(fetched.turn_idle_timeout_secs, None);

        // Update setting the idle override alone.
        input.turn_idle_timeout_secs = Some(30);
        let updated = store.harness_update("idle-rt", &input)?;
        assert_eq!(updated.turn_timeout_secs, Some(120));
        assert_eq!(updated.turn_idle_timeout_secs, Some(30));
        let fetched = store.harness_get("idle-rt")?.ok_or("expected harness")?;
        assert_eq!(fetched.turn_idle_timeout_secs, Some(30));
        Ok(())
    }

    #[test]
    fn harness_update_with_env_preserves_replaces_and_removes_keys() -> TestResult {
        let store = Store::open_in_memory()?;
        let mut initial = sample_harness();
        initial.env = BTreeMap::from([
            ("API_KEY".to_string(), "secret-1".to_string()),
            ("LOG_LEVEL".to_string(), "info".to_string()),
            ("OLD_VAR".to_string(), "drop-me".to_string()),
        ]);
        store.harness_create("codex", &initial)?;

        // KeepAll leaves existing env intact even if input.env differs.
        let mut keep_input = sample_harness();
        keep_input.command = "codex-v2".to_string();
        keep_input.env.clear();
        let kept =
            store.harness_update_with_env("codex", &keep_input, &HarnessEnvUpdate::KeepAll)?;
        assert_eq!(kept.command, "codex-v2");
        assert_eq!(kept.env, initial.env);

        // Replace preserves API_KEY, updates LOG_LEVEL, adds NEW_VAR, and removes OLD_VAR.
        let patch = HarnessEnvUpdate::Replace(BTreeMap::from([
            ("API_KEY".to_string(), HarnessEnvEntry::Preserve),
            (
                "LOG_LEVEL".to_string(),
                HarnessEnvEntry::Set("debug".to_string()),
            ),
            (
                "NEW_VAR".to_string(),
                HarnessEnvEntry::Set("added".to_string()),
            ),
        ]));
        let patched = store.harness_update_with_env("codex", &keep_input, &patch)?;
        assert_eq!(
            patched.env,
            BTreeMap::from([
                ("API_KEY".to_string(), "secret-1".to_string()),
                ("LOG_LEVEL".to_string(), "debug".to_string()),
                ("NEW_VAR".to_string(), "added".to_string()),
            ])
        );

        // Preserving a non-existent key fails with InvalidInput without mutating stored env.
        let bad_patch = HarnessEnvUpdate::Replace(BTreeMap::from([(
            "MISSING_KEY".to_string(),
            HarnessEnvEntry::Preserve,
        )]));
        let err = store.harness_update_with_env("codex", &keep_input, &bad_patch);
        assert!(matches!(err, Err(StoreError::InvalidInput(_))));
        assert_eq!(
            store.harness_get("codex")?.ok_or("expected harness")?.env,
            patched.env
        );

        // Unknown harness returns NotFound.
        assert!(matches!(
            store.harness_update_with_env("missing", &keep_input, &HarnessEnvUpdate::KeepAll),
            Err(StoreError::NotFound(_))
        ));

        Ok(())
    }

    #[test]
    fn harness_set_env_key_preserves_other_fields_and_flips_enabled_conditionally() -> TestResult {
        let store = Store::open_in_memory()?;
        let mut initial = sample_harness();
        initial.enabled = false;
        initial.model = Some("keep-model".to_string());
        initial.args = vec!["--flag".to_string()];
        initial.env = BTreeMap::from([
            ("API_KEY".to_string(), "secret-1".to_string()),
            (
                "VIBE_HOME".to_string(),
                crate::VIBE_HOME_PLACEHOLDER.to_string(),
            ),
        ]);
        store.harness_create("custom-vibe", &initial)?;

        // Mismatched sentinel leaves enabled = false.
        let flipped_wrong = store.harness_set_env_key(
            "custom-vibe",
            "VIBE_HOME",
            crate::VIBE_HOME_PLACEHOLDER,
            Some("OTHER_SENTINEL"),
        )?;
        assert!(!flipped_wrong);
        let after_wrong = store
            .harness_get("custom-vibe")?
            .ok_or("expected harness")?;
        assert!(!after_wrong.enabled);

        // Matching sentinel updates key, preserves other keys & non-env fields, and enables.
        let flipped = store.harness_set_env_key(
            "custom-vibe",
            "VIBE_HOME",
            "/abs/vibe",
            Some(crate::VIBE_HOME_PLACEHOLDER),
        )?;
        assert!(flipped);
        let updated = store
            .harness_get("custom-vibe")?
            .ok_or("expected harness")?;
        assert!(updated.enabled);
        assert_eq!(updated.model.as_deref(), Some("keep-model"));
        assert_eq!(updated.args, vec!["--flag"]);
        assert_eq!(updated.command, "codex-acp");
        assert_eq!(
            updated.env,
            BTreeMap::from([
                ("API_KEY".to_string(), "secret-1".to_string()),
                ("VIBE_HOME".to_string(), "/abs/vibe".to_string()),
            ])
        );

        // Manual disable + subsequent update does not re-enable because sentinel no longer matches.
        store.harness_set_enabled("custom-vibe", false)?;
        let flipped_again = store.harness_set_env_key(
            "custom-vibe",
            "VIBE_HOME",
            "/abs/vibe-2",
            Some(crate::VIBE_HOME_PLACEHOLDER),
        )?;
        assert!(!flipped_again);
        let after_rerun = store
            .harness_get("custom-vibe")?
            .ok_or("expected harness")?;
        assert!(!after_rerun.enabled);
        assert_eq!(
            after_rerun.env.get("VIBE_HOME").map(String::as_str),
            Some("/abs/vibe-2")
        );
        assert_eq!(
            after_rerun.env.get("API_KEY").map(String::as_str),
            Some("secret-1")
        );

        // Unknown harness returns NotFound.
        assert!(matches!(
            store.harness_set_env_key("missing", "K", "V", None),
            Err(StoreError::NotFound(_))
        ));

        Ok(())
    }

    #[test]
    fn router_rule_crud_ordering_and_conflict() -> TestResult {
        let store = Store::open_in_memory()?;
        store.harness_create("codex", &sample_harness())?;
        store.harness_create("claude", &sample_harness())?;
        store.harness_create("fallback-1", &sample_harness())?;

        let r_b = store.router_rule_create("rule-b", &sample_rule(10, "codex"))?;
        let r_a = store.router_rule_create("rule-a", &sample_rule(10, "claude"))?;
        let r_top = store.router_rule_create("rule-top", &sample_rule(1, "codex"))?;

        assert_eq!(r_b.id, "rule-b");
        assert_eq!(r_b.match_domains, vec!["code"]);
        assert_eq!(r_b.match_keywords, vec!["refactor"]);
        assert_eq!(r_b.match_mime_types, vec!["text/rust"]);
        assert_eq!(r_b.fallback_harnesses, vec!["fallback-1"]);
        assert_eq!(r_b.timeout_secs, Some(90));
        assert_eq!(r_b.permission_override, Some(PermissionMode::Allow));

        // Duplicate id -> Conflict
        let dup = store.router_rule_create("rule-a", &sample_rule(5, "codex"));
        assert!(matches!(dup, Err(StoreError::Conflict(_))));

        // Ordered by position ASC, id ASC
        let listed = store.router_rule_list()?;
        assert_eq!(
            listed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec![
                "system-ask-agent",
                "system-mcp-clarify",
                "system-mcp-forget",
                "system-mcp-note",
                "system-mcp-recall",
                "system-mcp-search",
                "system-mcp-ship",
                "rule-top",
                "rule-a",
                "rule-b",
            ]
        );

        assert_eq!(store.router_rule_get("rule-a")?, Some(r_a.clone()));
        assert_eq!(store.router_rule_get("missing")?, None);

        // Update preserves created_at
        let mut update_input = sample_rule(20, "claude");
        update_input.permission_override = None;
        let updated = store.router_rule_update("rule-top", &update_input)?;
        assert_eq!(updated.created_at, r_top.created_at);
        assert_eq!(updated.position, 20);
        assert_eq!(updated.target_harness.as_deref(), Some("claude"));
        assert_eq!(updated.permission_override, None);
        assert!(matches!(
            store.router_rule_update("missing", &update_input),
            Err(StoreError::NotFound(_))
        ));

        // Delete
        assert!(store.router_rule_delete("rule-b")?);
        assert!(!store.router_rule_delete("rule-b")?);
        assert_eq!(store.router_rule_get("rule-b")?, None);
        Ok(())
    }

    #[test]
    fn harness_references_checks_default_target_and_fallbacks() -> TestResult {
        let store = Store::open_in_memory()?;
        store.harness_create("primary", &sample_harness())?;
        store.harness_create("backup", &sample_harness())?;
        store.harness_create("other", &sample_harness())?;

        let mut cfg = store.router_config_get()?;
        cfg.default_harness = Some("primary".to_string());
        store.router_config_update(&RouterConfigInput {
            strategy: cfg.strategy,
            default_harness: cfg.default_harness,
            allow_conversation_reroute: cfg.allow_conversation_reroute,
            classifier: cfg.classifier,
            audit: cfg.audit,
        })?;

        let mut r1 = sample_rule(1, "primary");
        r1.fallback_harnesses = vec!["backup".to_string()];
        store.router_rule_create("r1", &r1)?;

        let mut r2 = sample_rule(2, "other");
        r2.fallback_harnesses = vec!["primary".to_string(), "backup".to_string()];
        store.router_rule_create("r2", &r2)?;

        let primary_refs = store.harness_references("primary")?;
        assert!(primary_refs.is_default_harness);
        assert_eq!(primary_refs.rule_ids, vec!["r1", "r2"]);
        assert!(!primary_refs.is_empty());

        let backup_refs = store.harness_references("backup")?;
        assert!(!backup_refs.is_default_harness);
        assert_eq!(backup_refs.rule_ids, vec!["r1", "r2"]);
        assert!(!backup_refs.is_empty());

        let unused_refs = store.harness_references("unused")?;
        assert!(!unused_refs.is_default_harness);
        assert!(unused_refs.rule_ids.is_empty());
        assert!(unused_refs.is_empty());

        // Transactional referential protection against disable and delete.
        assert!(matches!(
            store.harness_set_enabled("primary", false),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.harness_set_enabled("backup", false),
            Err(StoreError::Conflict(_))
        ));
        let mut disable_primary = sample_harness();
        disable_primary.enabled = false;
        assert!(matches!(
            store.harness_update("primary", &disable_primary),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.harness_update_with_env("primary", &disable_primary, &HarnessEnvUpdate::KeepAll),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.harness_delete("primary"),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            store.harness_delete("backup"),
            Err(StoreError::Conflict(_))
        ));

        Ok(())
    }

    #[test]
    fn transactional_validation_and_foreign_keys_enforce_referential_integrity() -> TestResult {
        let store = Store::open_in_memory()?;
        store.harness_create("enabled-h", &sample_harness())?;
        let mut disabled_input = sample_harness();
        disabled_input.enabled = false;
        store.harness_create("disabled-h", &disabled_input)?;

        // router_config_update rejects unknown or disabled default_harness.
        let cfg = store.router_config_get()?;
        for bad_default in ["missing-h", "disabled-h"] {
            let err = store.router_config_update(&RouterConfigInput {
                strategy: cfg.strategy,
                default_harness: Some(bad_default.to_string()),
                allow_conversation_reroute: cfg.allow_conversation_reroute,
                classifier: cfg.classifier.clone(),
                audit: cfg.audit.clone(),
            });
            assert!(matches!(err, Err(StoreError::InvalidInput(_))));
        }

        // router_rule_create rejects unknown/disabled target or fallback harnesses.
        let mut bad_target = sample_rule(1, "missing-h");
        bad_target.fallback_harnesses = vec![];
        assert!(matches!(
            store.router_rule_create("r-bad-target", &bad_target),
            Err(StoreError::InvalidInput(_))
        ));
        bad_target.target_harness = Some("disabled-h".to_string());
        assert!(matches!(
            store.router_rule_create("r-disabled-target", &bad_target),
            Err(StoreError::InvalidInput(_))
        ));
        bad_target.target_harness = None;
        assert!(matches!(
            store.router_rule_create("r-acp-null-target", &bad_target),
            Err(StoreError::InvalidInput(_))
        ));

        // McpDirect procedures accept null target & empty fallbacks and reject non-null / non-empty.
        let mcp_valid = RouterRuleInput {
            execution_mode: ExecutionMode::McpDirect,
            position: 1,
            match_domains: vec!["memory".to_string()],
            match_keywords: vec!["custom".to_string()],
            match_mime_types: vec![],
            target_harness: None,
            fallback_harnesses: vec![],
            timeout_secs: None,
            permission_override: None,
        };
        let created_mcp = store.router_rule_create("r-mcp-valid", &mcp_valid)?;
        assert_eq!(created_mcp.execution_mode, ExecutionMode::McpDirect);
        assert_eq!(created_mcp.target_harness, None);
        assert!(store.harness_references("enabled-h")?.rule_ids.is_empty());

        let mut mcp_bad_target = mcp_valid.clone();
        mcp_bad_target.target_harness = Some("enabled-h".to_string());
        assert!(matches!(
            store.router_rule_create("r-mcp-bad-target", &mcp_bad_target),
            Err(StoreError::InvalidInput(_))
        ));

        let mut mcp_bad_fb = mcp_valid.clone();
        mcp_bad_fb.fallback_harnesses = vec!["enabled-h".to_string()];
        assert!(matches!(
            store.router_rule_create("r-mcp-bad-fb", &mcp_bad_fb),
            Err(StoreError::InvalidInput(_))
        ));

        let mut bad_fallback = sample_rule(1, "enabled-h");
        bad_fallback.fallback_harnesses = vec!["disabled-h".to_string()];
        assert!(matches!(
            store.router_rule_create("r-disabled-fb", &bad_fallback),
            Err(StoreError::InvalidInput(_))
        ));
        bad_fallback.fallback_harnesses = vec!["enabled-h".to_string()];
        assert!(matches!(
            store.router_rule_create("r-self-fb", &bad_fallback),
            Err(StoreError::InvalidInput(_))
        ));

        // Create a valid rule, then verify update checks target/fallback harnesses atomically.
        let mut valid_rule = sample_rule(1, "enabled-h");
        valid_rule.fallback_harnesses = vec![];
        store.router_rule_create("r-valid", &valid_rule)?;

        let mut update_disabled = valid_rule.clone();
        update_disabled.target_harness = Some("disabled-h".to_string());
        assert!(matches!(
            store.router_rule_update("r-valid", &update_disabled),
            Err(StoreError::InvalidInput(_))
        ));

        // Direct SQLite writes violating FK or CHECK constraints are also rejected by the schema.
        store.with_conn(|conn| {
            let cfg_fk = conn.execute(
                "UPDATE router_config SET default_harness = 'no-such-harness' WHERE id = 1",
                [],
            );
            assert!(cfg_fk.is_err());

            let rule_fk = conn.execute(
                "INSERT INTO router_rules (id, position, target_harness, created_at, updated_at)
                 VALUES ('sql-fk', 1, 'no-such-harness', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(rule_fk.is_err());

            let mcp_check_target = conn.execute(
                "INSERT INTO router_rules (id, origin, execution_mode, position, target_harness, created_at, updated_at)
                 VALUES ('sql-mcp-target', 'system', 'mcp_direct', 1, 'enabled-h', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(mcp_check_target.is_err());

            let mcp_check_fb = conn.execute(
                "INSERT INTO router_rules (id, origin, execution_mode, position, target_harness, fallback_harnesses_json, created_at, updated_at)
                 VALUES ('sql-mcp-fb', 'system', 'mcp_direct', 1, NULL, '[\"enabled-h\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            );
            assert!(mcp_check_fb.is_err());

            let del_fk = conn.execute(
                "DELETE FROM acp_harnesses WHERE name = 'enabled-h'",
                [],
            );
            assert!(del_fk.is_err());
            Ok(())
        })?;

        Ok(())
    }

    #[test]
    fn system_rules_are_read_only_while_user_rules_remain_mutable() -> TestResult {
        let store = Store::open_in_memory()?;
        store.harness_create("h1", &sample_harness())?;

        let mut sys_input = sample_rule(0, "h1");
        sys_input.fallback_harnesses = vec![];
        let sys_rule =
            store.router_rule_create_with_origin("sys-memory", RuleOrigin::System, &sys_input)?;
        assert_eq!(sys_rule.origin, RuleOrigin::System);

        let mut user_input = sample_rule(1, "h1");
        user_input.fallback_harnesses = vec![];
        let user_rule = store.router_rule_create("user-custom", &user_input)?;
        assert_eq!(user_rule.origin, RuleOrigin::User);

        // Router listing returns both system and user rules uniformly ordered by (position, id).
        let listed = store.router_rule_list()?;
        let ids: Vec<&str> = listed.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "sys-memory",
                "system-ask-agent",
                "system-mcp-clarify",
                "system-mcp-forget",
                "system-mcp-note",
                "system-mcp-recall",
                "system-mcp-search",
                "system-mcp-ship",
                "user-custom",
            ]
        );

        // System rules cannot be updated or deleted (including the 4 origin=system system-mcp-* memory rows; system-mcp-clarify/system-mcp-ship are origin=user per D1).
        for sys_id in [
            "sys-memory",
            "system-mcp-forget",
            "system-mcp-note",
            "system-mcp-recall",
            "system-mcp-search",
        ] {
            assert!(matches!(
                store.router_rule_update(sys_id, &sys_input),
                Err(StoreError::Forbidden(_))
            ));
            assert!(matches!(
                store.router_rule_delete(sys_id),
                Err(StoreError::Forbidden(_))
            ));
        }

        // User rules can be updated and deleted normally.
        let mut updated_user = user_input.clone();
        updated_user.position = 5;
        let updated = store.router_rule_update("user-custom", &updated_user)?;
        assert_eq!(updated.position, 5);
        assert_eq!(updated.origin, RuleOrigin::User);
        assert!(store.router_rule_delete("user-custom")?);

        // System rule is still intact.
        let still_there = store.router_rule_get("sys-memory")?.unwrap();
        assert_eq!(still_there.origin, RuleOrigin::System);

        Ok(())
    }
}
