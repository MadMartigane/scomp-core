//! Protected `/api/router/*` CRUD endpoints for ACP harnesses, router policy, and routing rules.

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use scomp_storage::{
    AuditSettings, ClassifierKind, ClassifierSettings, ExecutionMode, HarnessCapabilities,
    HarnessEnvEntry, HarnessEnvUpdate, HarnessHealthCheck, HarnessInput, HarnessRecord,
    PermissionMode, RouterConfigInput, RouterConfigRecord, RouterRuleInput, RouterRuleRecord,
    RouterStrategy,
};

use crate::AdminState;
use crate::routes::ApiError;

const IDENTIFIER_MAX_BYTES: usize = 64;
const COMMAND_MAX_CHARS: usize = 256;
const MODEL_MAX_CHARS: usize = 256;
const ARGS_MAX_COUNT: usize = 64;
const ARG_MAX_CHARS: usize = 1024;
const ENV_MAX_COUNT: usize = 64;
const ENV_KEY_MAX_BYTES: usize = 128;
const ENV_VALUE_MAX_CHARS: usize = 4096;
const LIST_MAX_ITEMS: usize = 64;
const LIST_ENTRY_MAX_CHARS: usize = 128;
const ENDPOINT_MAX_CHARS: usize = 2048;

fn default_true() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RedactedEnvMarker {
    #[serde(alias = "unchanged")]
    set: bool,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum EnvEntryInput {
    Plain(String),
    Marker(RedactedEnvMarker),
}

#[derive(serde::Serialize)]
struct HarnessResponse {
    name: String,
    command: String,
    model: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, RedactedEnvMarker>,
    enabled: bool,
    workdir: Option<String>,
    turn_timeout_secs: Option<u64>,
    turn_idle_timeout_secs: Option<u64>,
    permission_default: Option<PermissionMode>,
    capabilities: HarnessCapabilities,
    health_check: HarnessHealthCheck,
    created_at: String,
    updated_at: String,
}

impl From<HarnessRecord> for HarnessResponse {
    fn from(record: HarnessRecord) -> Self {
        let env = record
            .env
            .into_keys()
            .map(|key| (key, RedactedEnvMarker { set: true }))
            .collect();
        Self {
            name: record.name,
            command: record.command,
            model: record.model,
            args: record.args,
            env,
            enabled: record.enabled,
            workdir: record.workdir,
            turn_timeout_secs: record.turn_timeout_secs,
            turn_idle_timeout_secs: record.turn_idle_timeout_secs,
            permission_default: record.permission_default,
            capabilities: record.capabilities,
            health_check: record.health_check,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateHarnessRequest {
    name: String,
    command: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    workdir: Option<String>,
    #[serde(default)]
    turn_timeout_secs: Option<u64>,
    #[serde(default)]
    turn_idle_timeout_secs: Option<u64>,
    #[serde(default)]
    permission_default: Option<PermissionMode>,
    #[serde(default)]
    capabilities: HarnessCapabilities,
    #[serde(default)]
    health_check: HarnessHealthCheck,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateHarnessRequest {
    command: String,
    #[serde(default)]
    model: Option<String>,
    args: Vec<String>,
    #[serde(default)]
    env: Option<BTreeMap<String, EnvEntryInput>>,
    enabled: bool,
    workdir: Option<String>,
    turn_timeout_secs: Option<u64>,
    turn_idle_timeout_secs: Option<u64>,
    permission_default: Option<PermissionMode>,
    capabilities: HarnessCapabilities,
    health_check: HarnessHealthCheck,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRouterConfigRequest {
    strategy: RouterStrategy,
    default_harness: Option<String>,
    allow_conversation_reroute: bool,
    classifier: ClassifierSettings,
    audit: AuditSettings,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRuleRequest {
    id: String,
    #[serde(default)]
    position: i64,
    #[serde(default)]
    match_domains: Vec<String>,
    #[serde(default)]
    match_keywords: Vec<String>,
    #[serde(default)]
    match_mime_types: Vec<String>,
    target_harness: String,
    #[serde(default)]
    fallback_harnesses: Vec<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    permission_override: Option<PermissionMode>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRuleRequest {
    position: i64,
    match_domains: Vec<String>,
    match_keywords: Vec<String>,
    match_mime_types: Vec<String>,
    target_harness: String,
    fallback_harnesses: Vec<String>,
    timeout_secs: Option<u64>,
    permission_override: Option<PermissionMode>,
}

fn harness_not_found() -> ApiError {
    ApiError::not_found("harness not found")
}

fn rule_not_found() -> ApiError {
    ApiError::not_found("routing rule not found")
}

fn reject_nul(value: &str, field: &str) -> Result<(), ApiError> {
    if value.contains('\0') {
        return Err(ApiError::bad_request(format!(
            "{field} must not contain NUL bytes"
        )));
    }
    Ok(())
}

fn validate_identifier(raw: &str, field: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > IDENTIFIER_MAX_BYTES
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ApiError::bad_request(format!(
            "{field} must be 1 to 64 characters of [A-Za-z0-9_-]"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_command(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    reject_nul(trimmed, "command")?;
    if !(1..=COMMAND_MAX_CHARS).contains(&trimmed.chars().count()) {
        return Err(ApiError::bad_request("command must be 1 to 256 characters"));
    }
    if !crate::SUPPORTED_HARNESS_COMMANDS.contains(&trimmed) {
        return Err(ApiError::bad_request(format!(
            "command must be one of: {}",
            crate::SUPPORTED_HARNESS_COMMANDS.join(", ")
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_command_update(raw: &str, existing: &str) -> Result<String, ApiError> {
    if raw == existing {
        return Ok(existing.to_owned());
    }
    validate_command(raw)
}

fn normalize_optional_string(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn validate_model(raw: Option<String>) -> Result<Option<String>, ApiError> {
    let model = normalize_optional_string(raw);
    if let Some(value) = model.as_deref() {
        reject_nul(value, "model")?;
        if value.chars().count() > MODEL_MAX_CHARS {
            return Err(ApiError::bad_request(format!(
                "model must be at most {MODEL_MAX_CHARS} characters"
            )));
        }
    }
    Ok(model)
}

fn validate_workdir(
    base_workdir: &std::path::Path,
    raw: Option<String>,
) -> Result<Option<String>, ApiError> {
    let (normalized, _) = crate::resolve_jailed_workdir(base_workdir, raw.as_deref())
        .map_err(|err| ApiError::bad_request(err.to_string()))?;
    Ok(normalized)
}

fn normalize_list_entry(raw: &str, field: &str, max_chars: usize) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!(
            "{field} entries must not be empty"
        )));
    }
    reject_nul(trimmed, &format!("{field} entries"))?;
    if trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(format!(
            "{field} entries must be at most {max_chars} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn normalize_args(args: Vec<String>) -> Result<Vec<String>, ApiError> {
    if args.len() > ARGS_MAX_COUNT {
        return Err(ApiError::bad_request(format!(
            "args must contain at most {ARGS_MAX_COUNT} entries"
        )));
    }
    args.into_iter()
        .map(|arg| normalize_list_entry(&arg, "args", ARG_MAX_CHARS))
        .collect()
}

fn normalize_string_list(items: Vec<String>, field: &str) -> Result<Vec<String>, ApiError> {
    if items.len() > LIST_MAX_ITEMS {
        return Err(ApiError::bad_request(format!(
            "{field} must contain at most {LIST_MAX_ITEMS} entries"
        )));
    }
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let entry = normalize_list_entry(&item, field, LIST_ENTRY_MAX_CHARS)?;
        if !seen.insert(entry.to_ascii_lowercase()) {
            return Err(ApiError::bad_request(format!(
                "{field} must not contain duplicate entry '{entry}'"
            )));
        }
        out.push(entry);
    }
    Ok(out)
}

fn is_valid_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_disallowed_env_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("LD_PRELOAD")
        || key.eq_ignore_ascii_case("LD_AUDIT")
        || key.eq_ignore_ascii_case("LD_LIBRARY_PATH")
        || key
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("DYLD_"))
}

fn validate_env_key(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("env keys must not be empty"));
    }
    if trimmed.len() > ENV_KEY_MAX_BYTES || !is_valid_env_key(trimmed) {
        return Err(ApiError::bad_request(format!(
            "env key '{trimmed}' must match [A-Za-z_][A-Za-z0-9_]* and be at most {ENV_KEY_MAX_BYTES} bytes"
        )));
    }
    if is_disallowed_env_key(trimmed) {
        return Err(ApiError::bad_request(format!(
            "env key '{trimmed}' is not allowed"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_env_value(key: &str, value: &str) -> Result<(), ApiError> {
    reject_nul(value, "env values")?;
    if value.chars().count() > ENV_VALUE_MAX_CHARS {
        return Err(ApiError::bad_request(format!(
            "env value for '{key}' must be at most {ENV_VALUE_MAX_CHARS} characters"
        )));
    }
    Ok(())
}

fn normalize_env_entries<V, T>(
    env: BTreeMap<String, V>,
    mut convert: impl FnMut(&str, V) -> Result<T, ApiError>,
) -> Result<BTreeMap<String, T>, ApiError> {
    if env.len() > ENV_MAX_COUNT {
        return Err(ApiError::bad_request(format!(
            "env must contain at most {ENV_MAX_COUNT} entries"
        )));
    }
    let mut normalized = BTreeMap::new();
    for (raw_key, raw_value) in env {
        let key = validate_env_key(&raw_key)?;
        let value = convert(&key, raw_value)?;
        if normalized.insert(key.clone(), value).is_some() {
            return Err(ApiError::bad_request(format!("duplicate env key '{key}'")));
        }
    }
    Ok(normalized)
}

fn validate_env(env: BTreeMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
    normalize_env_entries(env, |key, value| {
        validate_env_value(key, &value)?;
        Ok(value)
    })
}

fn validate_env_for_enabled_harness(env: &BTreeMap<String, String>) -> Result<(), ApiError> {
    for (key, value) in env {
        if value == scomp_storage::VIBE_HOME_PLACEHOLDER {
            return Err(ApiError::bad_request(format!(
                "env key '{key}' still contains the pending-init placeholder '{value}'; run 'just init' or replace it before enabling the harness"
            )));
        }
    }
    if let Some(vibe_home) = env.get("VIBE_HOME")
        && !std::path::Path::new(vibe_home).is_absolute()
    {
        return Err(ApiError::bad_request(
            "env key 'VIBE_HOME' must be an absolute path when enabling the harness",
        ));
    }
    Ok(())
}

fn resolve_effective_env(
    existing: &BTreeMap<String, String>,
    env_update: &HarnessEnvUpdate,
) -> Result<BTreeMap<String, String>, ApiError> {
    match env_update {
        HarnessEnvUpdate::KeepAll => Ok(existing.clone()),
        HarnessEnvUpdate::Replace(entries) => {
            let mut resolved = BTreeMap::new();
            for (key, entry) in entries {
                match entry {
                    HarnessEnvEntry::Set(value) => {
                        resolved.insert(key.clone(), value.clone());
                    }
                    HarnessEnvEntry::Preserve => {
                        let existing_val = existing.get(key).ok_or_else(|| {
                            ApiError::bad_request(format!(
                                "cannot preserve unknown env key '{key}'"
                            ))
                        })?;
                        resolved.insert(key.clone(), existing_val.clone());
                    }
                }
            }
            Ok(resolved)
        }
    }
}

fn validate_env_update(
    env: Option<BTreeMap<String, EnvEntryInput>>,
) -> Result<HarnessEnvUpdate, ApiError> {
    let Some(env) = env else {
        return Ok(HarnessEnvUpdate::KeepAll);
    };
    let entries = normalize_env_entries(env, |key, entry| match entry {
        EnvEntryInput::Plain(value) => {
            validate_env_value(key, &value)?;
            Ok(HarnessEnvEntry::Set(value))
        }
        EnvEntryInput::Marker(marker) => {
            if !marker.set {
                return Err(ApiError::bad_request(
                    "env preserve marker must have set: true",
                ));
            }
            Ok(HarnessEnvEntry::Preserve)
        }
    })?;
    Ok(HarnessEnvUpdate::Replace(entries))
}

fn validate_positive_u64(value: u64, field: &str) -> Result<u64, ApiError> {
    if value == 0 {
        return Err(ApiError::bad_request(format!("{field} must be at least 1")));
    }
    if i64::try_from(value).is_err() {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {}",
            i64::MAX
        )));
    }
    Ok(value)
}

fn validate_positive_u32(value: u32, field: &str) -> Result<u32, ApiError> {
    if value == 0 {
        return Err(ApiError::bad_request(format!("{field} must be at least 1")));
    }
    Ok(value)
}

fn validate_positive_opt_u64(value: Option<u64>, field: &str) -> Result<Option<u64>, ApiError> {
    if let Some(v) = value {
        validate_positive_u64(v, field)?;
    }
    Ok(value)
}

fn validate_bounded_opt_u64(
    value: Option<u64>,
    field: &str,
    max: u64,
) -> Result<Option<u64>, ApiError> {
    let value = validate_positive_opt_u64(value, field)?;
    if let Some(v) = value
        && v > max
    {
        return Err(ApiError::bad_request(format!(
            "{field} must be at most {max}"
        )));
    }
    Ok(value)
}

fn validate_positive_opt_u32(value: Option<u32>, field: &str) -> Result<Option<u32>, ApiError> {
    if matches!(value, Some(0)) {
        return Err(ApiError::bad_request(format!("{field} must be at least 1")));
    }
    Ok(value)
}

struct HarnessFields {
    command: String,
    model: Option<String>,
    args: Vec<String>,
    enabled: bool,
    workdir: Option<String>,
    turn_timeout_secs: Option<u64>,
    turn_idle_timeout_secs: Option<u64>,
    permission_default: Option<PermissionMode>,
    capabilities: HarnessCapabilities,
    health_check: HarnessHealthCheck,
}

fn build_harness_input(
    base_workdir: &std::path::Path,
    fields: HarnessFields,
    env: BTreeMap<String, String>,
) -> Result<HarnessInput, ApiError> {
    let command = fields.command;
    let model = validate_model(fields.model)?;
    let args = normalize_args(fields.args)?;
    let workdir = validate_workdir(base_workdir, fields.workdir)?;
    let turn_timeout_secs = validate_bounded_opt_u64(
        fields.turn_timeout_secs,
        "turn_timeout_secs",
        scomp_storage::MAX_TTL_SECS,
    )?;
    let turn_idle_timeout_secs = validate_bounded_opt_u64(
        fields.turn_idle_timeout_secs,
        "turn_idle_timeout_secs",
        scomp_storage::MAX_TTL_SECS,
    )?;
    // Write-time cross-validation: a request carrying BOTH overrides must keep
    // the idle window within the total cap. Single-sided overrides are accepted
    // and resolved/clamped at runtime (see resolve_turn_timeouts in crates/server-core/src/lib.rs).
    if let (Some(cap), Some(idle)) = (turn_timeout_secs, turn_idle_timeout_secs)
        && idle > cap
    {
        return Err(ApiError::bad_request(
            "turn_idle_timeout_secs must be at most turn_timeout_secs",
        ));
    }
    let domains = normalize_string_list(fields.capabilities.domains, "capabilities.domains")?;
    let tags = normalize_string_list(fields.capabilities.tags, "capabilities.tags")?;
    let languages = normalize_string_list(fields.capabilities.languages, "capabilities.languages")?;
    let max_concurrent_sessions = validate_positive_opt_u32(
        fields.capabilities.max_concurrent_sessions,
        "capabilities.max_concurrent_sessions",
    )?;
    let interval_secs = validate_positive_u64(
        fields.health_check.interval_secs,
        "health_check.interval_secs",
    )?;
    let failure_threshold = validate_positive_u32(
        fields.health_check.failure_threshold,
        "health_check.failure_threshold",
    )?;
    let cooldown_secs = validate_positive_u64(
        fields.health_check.cooldown_secs,
        "health_check.cooldown_secs",
    )?;

    Ok(HarnessInput {
        command,
        model,
        args,
        env,
        enabled: fields.enabled,
        workdir,
        turn_timeout_secs,
        turn_idle_timeout_secs,
        permission_default: fields.permission_default,
        capabilities: HarnessCapabilities {
            domains,
            tags,
            languages,
            priority: fields.capabilities.priority,
            max_concurrent_sessions,
        },
        health_check: HarnessHealthCheck {
            interval_secs,
            failure_threshold,
            cooldown_secs,
        },
    })
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_unspecified() || ip.is_link_local() || ip.is_broadcast() || ip.is_multicast()
}

fn is_disallowed_classifier_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ipv4(mapped);
            }
            v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80 || v6.is_multicast()
        }
    }
}

/// Validates a configured `classifier.endpoint` URL at the admin API boundary.
///
/// Policy:
/// - Plain `http://` and internal/private/loopback hosts (e.g. `classifier.internal`,
///   `localhost`, `127.0.0.1`, RFC 1918 addresses) are permitted because self-hosted
///   deployments commonly run sidecar or internal classifiers on private networks.
/// - Embedded userinfo (`user:pass@host`) is rejected so credentials are never stored
///   or echoed in cleartext.
/// - Unspecified (`0.0.0.0`, `::`), link-local / cloud-metadata (`169.254.0.0/16`,
///   `fe80::/10`, including IPv4-mapped IPv6), multicast, and broadcast IP literals
///   are rejected.
/// - Request-time DNS resolution in `ExternalHttpClassifier` (when implemented in
///   `crates/acp-router`) MUST re-apply equivalent post-DNS SSRF checks against
///   resolved socket addresses and restrict unsafe redirects.
fn validate_classifier_endpoint(url: &str) -> Result<(), ApiError> {
    if url.chars().count() > ENDPOINT_MAX_CHARS {
        return Err(ApiError::bad_request(format!(
            "classifier.endpoint must be at most {ENDPOINT_MAX_CHARS} characters"
        )));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ApiError::bad_request(
            "classifier.endpoint must not contain whitespace or control characters",
        ));
    }
    let uri: Uri = url.parse().map_err(|_| {
        ApiError::bad_request("classifier.endpoint must be a valid http:// or https:// URL")
    })?;
    let is_http = uri
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
    if !is_http {
        return Err(ApiError::bad_request(
            "classifier.endpoint must use http:// or https://",
        ));
    }
    let Some(authority) = uri.authority() else {
        return Err(ApiError::bad_request(
            "classifier.endpoint must include a host",
        ));
    };
    if authority.as_str().contains('@') {
        return Err(ApiError::bad_request(
            "classifier.endpoint must not include userinfo",
        ));
    }
    if authority.as_str().ends_with(':') {
        return Err(ApiError::bad_request(
            "classifier.endpoint has an empty port",
        ));
    }
    let host = authority.host();
    if host.is_empty() {
        return Err(ApiError::bad_request(
            "classifier.endpoint must include a host",
        ));
    }
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .trim_end_matches('.');
    if let Ok(ip) = bare_host.parse::<IpAddr>()
        && is_disallowed_classifier_ip(ip)
    {
        return Err(ApiError::bad_request(
            "classifier.endpoint host IP address is not allowed",
        ));
    }
    Ok(())
}

fn validate_classifier(mut settings: ClassifierSettings) -> Result<ClassifierSettings, ApiError> {
    settings.timeout_ms = validate_positive_u64(settings.timeout_ms, "classifier.timeout_ms")?;
    settings.endpoint = normalize_optional_string(settings.endpoint);
    if let Some(ref url) = settings.endpoint {
        validate_classifier_endpoint(url)?;
    }
    if matches!(
        settings.kind,
        ClassifierKind::ExternalHttp | ClassifierKind::Composite
    ) && settings.endpoint.is_none()
    {
        return Err(ApiError::bad_request(
            "classifier.endpoint is required for external_http and composite classifiers",
        ));
    }
    Ok(settings)
}

fn validate_audit(settings: AuditSettings) -> Result<AuditSettings, ApiError> {
    validate_positive_u32(settings.channel_capacity, "audit.channel_capacity")?;
    validate_positive_u64(settings.block_timeout_ms, "audit.block_timeout_ms")?;
    validate_positive_u32(settings.batch_size, "audit.batch_size")?;
    validate_positive_u64(settings.flush_interval_ms, "audit.flush_interval_ms")?;

    if settings.sinks.is_empty() {
        return Err(ApiError::bad_request(
            "audit.sinks must contain at least one sink",
        ));
    }

    let mut seen_sinks = Vec::with_capacity(settings.sinks.len());
    for sink in &settings.sinks {
        if seen_sinks.contains(sink) {
            return Err(ApiError::bad_request(
                "audit.sinks must not contain duplicate entries",
            ));
        }
        seen_sinks.push(*sink);
    }

    Ok(settings)
}

fn build_rule_input(req: UpdateRuleRequest) -> Result<RouterRuleInput, ApiError> {
    let target_harness = req.target_harness.trim().to_owned();
    if target_harness.is_empty() {
        return Err(ApiError::bad_request("target_harness must not be empty"));
    }
    reject_nul(&target_harness, "target_harness")?;

    if req.fallback_harnesses.len() > LIST_MAX_ITEMS {
        return Err(ApiError::bad_request(format!(
            "fallback_harnesses must contain at most {LIST_MAX_ITEMS} entries"
        )));
    }
    let mut seen_fallbacks = HashSet::with_capacity(req.fallback_harnesses.len());
    let mut fallback_harnesses = Vec::with_capacity(req.fallback_harnesses.len());
    for raw_fallback in req.fallback_harnesses {
        let fallback =
            normalize_list_entry(&raw_fallback, "fallback_harnesses", IDENTIFIER_MAX_BYTES)?;
        if fallback == target_harness {
            return Err(ApiError::bad_request(format!(
                "fallback_harnesses must not include target_harness '{target_harness}'"
            )));
        }
        if !seen_fallbacks.insert(fallback.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate fallback harness '{fallback}'"
            )));
        }
        fallback_harnesses.push(fallback);
    }

    let match_domains = normalize_string_list(req.match_domains, "match_domains")?;
    let match_keywords = normalize_string_list(req.match_keywords, "match_keywords")?;
    let match_mime_types = normalize_string_list(req.match_mime_types, "match_mime_types")?;
    let timeout_secs = validate_positive_opt_u64(req.timeout_secs, "timeout_secs")?;

    Ok(RouterRuleInput {
        execution_mode: ExecutionMode::AcpRoute,
        position: req.position,
        match_domains,
        match_keywords,
        match_mime_types,
        target_harness: Some(target_harness),
        fallback_harnesses,
        timeout_secs,
        permission_override: req.permission_override,
    })
}

#[derive(serde::Serialize)]
struct HarnessOptionsResponse {
    allowed_commands: Vec<&'static str>,
    base_workdir: String,
    default_workdir: &'static str,
}

async fn harness_options(State(state): State<AdminState>) -> Json<HarnessOptionsResponse> {
    Json(HarnessOptionsResponse {
        allowed_commands: crate::SUPPORTED_HARNESS_COMMANDS.to_vec(),
        base_workdir: state.base_workdir.display().to_string(),
        default_workdir: crate::DEFAULT_HARNESS_WORKDIR,
    })
}

async fn list_harnesses(
    State(state): State<AdminState>,
) -> Result<Json<Vec<HarnessResponse>>, ApiError> {
    let harnesses = state
        .store
        .harness_list()?
        .into_iter()
        .map(HarnessResponse::from)
        .collect();
    Ok(Json(harnesses))
}

async fn create_harness(
    State(state): State<AdminState>,
    Json(body): Json<CreateHarnessRequest>,
) -> Result<(StatusCode, Json<HarnessResponse>), ApiError> {
    let name = validate_identifier(&body.name, "name")?;
    let env = validate_env(body.env)?;
    if body.enabled {
        validate_env_for_enabled_harness(&env)?;
    }
    let command = validate_command(&body.command)?;
    let input = build_harness_input(
        &state.base_workdir,
        HarnessFields {
            command,
            model: body.model,
            args: body.args,
            enabled: body.enabled,
            workdir: body.workdir,
            turn_timeout_secs: body.turn_timeout_secs,
            turn_idle_timeout_secs: body.turn_idle_timeout_secs,
            permission_default: body.permission_default,
            capabilities: body.capabilities,
            health_check: body.health_check,
        },
        env,
    )?;
    let created = state.store.harness_create(&name, &input)?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

async fn get_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessResponse>, ApiError> {
    let record = state
        .store
        .harness_get(&name)?
        .ok_or_else(harness_not_found)?;
    Ok(Json(record.into()))
}

async fn update_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    Json(body): Json<UpdateHarnessRequest>,
) -> Result<Json<HarnessResponse>, ApiError> {
    let env_update = validate_env_update(body.env)?;
    let existing = state
        .store
        .harness_get(&name)?
        .ok_or_else(harness_not_found)?;
    if body.enabled {
        let effective_env = resolve_effective_env(&existing.env, &env_update)?;
        validate_env_for_enabled_harness(&effective_env)?;
    }
    let command = validate_command_update(&body.command, &existing.command)?;
    let input = build_harness_input(
        &state.base_workdir,
        HarnessFields {
            command,
            model: body.model,
            args: body.args,
            enabled: body.enabled,
            workdir: body.workdir,
            turn_timeout_secs: body.turn_timeout_secs,
            turn_idle_timeout_secs: body.turn_idle_timeout_secs,
            permission_default: body.permission_default,
            capabilities: body.capabilities,
            health_check: body.health_check,
        },
        BTreeMap::new(),
    )?;
    let updated = state
        .store
        .harness_update_with_env(&name, &input, &env_update)?;
    Ok(Json(updated.into()))
}

async fn enable_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessResponse>, ApiError> {
    let existing = state
        .store
        .harness_get(&name)?
        .ok_or_else(harness_not_found)?;
    validate_env_for_enabled_harness(&existing.env)?;
    Ok(Json(state.store.harness_set_enabled(&name, true)?.into()))
}

async fn disable_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessResponse>, ApiError> {
    Ok(Json(state.store.harness_set_enabled(&name, false)?.into()))
}

async fn delete_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.store.harness_delete(&name)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_router_config(
    State(state): State<AdminState>,
) -> Result<Json<RouterConfigRecord>, ApiError> {
    Ok(Json(state.store.router_config_get()?))
}

async fn update_router_config(
    State(state): State<AdminState>,
    Json(body): Json<UpdateRouterConfigRequest>,
) -> Result<Json<RouterConfigRecord>, ApiError> {
    let default_harness = normalize_optional_string(body.default_harness);
    if let Some(ref name) = default_harness {
        reject_nul(name, "default_harness")?;
    }
    let classifier = validate_classifier(body.classifier)?;
    let audit = validate_audit(body.audit)?;

    let input = RouterConfigInput {
        strategy: body.strategy,
        default_harness,
        allow_conversation_reroute: body.allow_conversation_reroute,
        classifier,
        audit,
    };
    Ok(Json(state.store.router_config_update(&input)?))
}

async fn list_rules(
    State(state): State<AdminState>,
) -> Result<Json<Vec<RouterRuleRecord>>, ApiError> {
    Ok(Json(state.store.router_rule_list()?))
}

async fn create_rule(
    State(state): State<AdminState>,
    Json(body): Json<CreateRuleRequest>,
) -> Result<(StatusCode, Json<RouterRuleRecord>), ApiError> {
    let id = validate_identifier(&body.id, "id")?;
    let input = build_rule_input(UpdateRuleRequest {
        position: body.position,
        match_domains: body.match_domains,
        match_keywords: body.match_keywords,
        match_mime_types: body.match_mime_types,
        target_harness: body.target_harness,
        fallback_harnesses: body.fallback_harnesses,
        timeout_secs: body.timeout_secs,
        permission_override: body.permission_override,
    })?;
    let created = state.store.router_rule_create(&id, &input)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_rule(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<RouterRuleRecord>, ApiError> {
    let record = state
        .store
        .router_rule_get(&id)?
        .ok_or_else(rule_not_found)?;
    Ok(Json(record))
}

async fn update_rule(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateRuleRequest>,
) -> Result<Json<RouterRuleRecord>, ApiError> {
    let input = build_rule_input(body)?;
    Ok(Json(state.store.router_rule_update(&id, &input)?))
}

async fn delete_rule(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.store.router_rule_delete(&id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(rule_not_found())
    }
}

/// Protected `/api/router/*` routes.
pub(crate) fn routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/api/router/harnesses",
            get(list_harnesses).post(create_harness),
        )
        .route("/api/router/harness-options", get(harness_options))
        .route(
            "/api/router/harnesses/{name}",
            get(get_harness).put(update_harness).delete(delete_harness),
        )
        .route("/api/router/harnesses/{name}/enable", post(enable_harness))
        .route(
            "/api/router/harnesses/{name}/disable",
            post(disable_harness),
        )
        .route(
            "/api/router/config",
            get(get_router_config).put(update_router_config),
        )
        .route("/api/router/rules", get(list_rules).post(create_rule))
        .route(
            "/api/router/rules/{id}",
            get(get_rule).put(update_rule).delete(delete_rule),
        )
}
