//! Protected `/api/router/*` CRUD endpoints for ACP harnesses, router policy, and routing rules.

use std::collections::{BTreeMap, HashSet};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use scomp_storage::{
    AuditDropPolicy, AuditSettings, AuditSinkKind, ClassifierKind, ClassifierSettings,
    HarnessCapabilities, HarnessHealthCheck, HarnessInput, HarnessRecord, PermissionMode,
    RouterConfigInput, RouterConfigRecord, RouterRuleInput, RouterRuleRecord, RouterStrategy,
    Store,
};

use crate::AdminState;
use crate::routes::ApiError;

const IDENTIFIER_MAX_BYTES: usize = 64;
const COMMAND_MAX_CHARS: usize = 256;

fn default_true() -> bool {
    true
}

fn default_hc_interval() -> u64 {
    30
}

fn default_hc_threshold() -> u32 {
    3
}

fn default_hc_cooldown() -> u64 {
    60
}

fn default_strategy() -> RouterStrategy {
    RouterStrategy::CapabilityFirst
}

fn default_classifier_kind() -> ClassifierKind {
    ClassifierKind::Rules
}

fn default_classifier_timeout() -> u64 {
    500
}

fn default_audit_capacity() -> u32 {
    1024
}

fn default_audit_drop_policy() -> AuditDropPolicy {
    AuditDropPolicy::DropNewest
}

fn default_audit_block_timeout() -> u64 {
    50
}

fn default_audit_sinks() -> Vec<AuditSinkKind> {
    vec![AuditSinkKind::TracingJson]
}

fn default_audit_batch_size() -> u32 {
    64
}

fn default_audit_flush_interval() -> u64 {
    500
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilitiesDto {
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    max_concurrent_sessions: Option<u32>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HealthCheckDto {
    #[serde(default = "default_hc_interval")]
    interval_secs: u64,
    #[serde(default = "default_hc_threshold")]
    failure_threshold: u32,
    #[serde(default = "default_hc_cooldown")]
    cooldown_secs: u64,
}

impl Default for HealthCheckDto {
    fn default() -> Self {
        Self {
            interval_secs: default_hc_interval(),
            failure_threshold: default_hc_threshold(),
            cooldown_secs: default_hc_cooldown(),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateHarnessRequest {
    name: String,
    command: String,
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
    permission_default: Option<PermissionMode>,
    #[serde(default)]
    capabilities: CapabilitiesDto,
    #[serde(default)]
    health_check: HealthCheckDto,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateHarnessRequest {
    command: String,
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
    permission_default: Option<PermissionMode>,
    #[serde(default)]
    capabilities: CapabilitiesDto,
    #[serde(default)]
    health_check: HealthCheckDto,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifierDto {
    #[serde(default = "default_classifier_kind")]
    kind: ClassifierKind,
    #[serde(default = "default_classifier_timeout")]
    timeout_ms: u64,
    #[serde(default)]
    endpoint: Option<String>,
}

impl Default for ClassifierDto {
    fn default() -> Self {
        Self {
            kind: default_classifier_kind(),
            timeout_ms: default_classifier_timeout(),
            endpoint: None,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditDto {
    #[serde(default = "default_audit_capacity")]
    channel_capacity: u32,
    #[serde(default = "default_audit_drop_policy")]
    drop_policy: AuditDropPolicy,
    #[serde(default = "default_audit_block_timeout")]
    block_timeout_ms: u64,
    #[serde(default = "default_audit_sinks")]
    sinks: Vec<AuditSinkKind>,
    #[serde(default = "default_audit_batch_size")]
    batch_size: u32,
    #[serde(default = "default_audit_flush_interval")]
    flush_interval_ms: u64,
}

impl Default for AuditDto {
    fn default() -> Self {
        Self {
            channel_capacity: default_audit_capacity(),
            drop_policy: default_audit_drop_policy(),
            block_timeout_ms: default_audit_block_timeout(),
            sinks: default_audit_sinks(),
            batch_size: default_audit_batch_size(),
            flush_interval_ms: default_audit_flush_interval(),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRouterConfigRequest {
    #[serde(default = "default_strategy")]
    strategy: RouterStrategy,
    #[serde(default)]
    default_harness: Option<String>,
    #[serde(default)]
    allow_conversation_reroute: bool,
    #[serde(default)]
    classifier: ClassifierDto,
    #[serde(default)]
    audit: AuditDto,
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

fn harness_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "harness not found")
}

fn rule_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "routing rule not found")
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
    if !(1..=COMMAND_MAX_CHARS).contains(&trimmed.chars().count()) {
        return Err(ApiError::bad_request("command must be 1 to 256 characters"));
    }
    Ok(trimmed.to_owned())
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

fn validate_env(env: BTreeMap<String, String>) -> Result<BTreeMap<String, String>, ApiError> {
    let mut normalized = BTreeMap::new();
    for (key, value) in env {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request("env keys must not be empty"));
        }
        if normalized.insert(trimmed.to_owned(), value).is_some() {
            return Err(ApiError::bad_request(format!(
                "duplicate env key '{trimmed}'"
            )));
        }
    }
    Ok(normalized)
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

fn validate_positive_opt_u32(value: Option<u32>, field: &str) -> Result<Option<u32>, ApiError> {
    if matches!(value, Some(0)) {
        return Err(ApiError::bad_request(format!("{field} must be at least 1")));
    }
    Ok(value)
}

fn build_harness_input(name: String, req: UpdateHarnessRequest) -> Result<HarnessInput, ApiError> {
    let command = validate_command(&req.command)?;
    let env = validate_env(req.env)?;
    let workdir = normalize_optional_string(req.workdir);
    let turn_timeout_secs = validate_positive_opt_u64(req.turn_timeout_secs, "turn_timeout_secs")?;
    let max_concurrent_sessions = validate_positive_opt_u32(
        req.capabilities.max_concurrent_sessions,
        "capabilities.max_concurrent_sessions",
    )?;
    let interval_secs =
        validate_positive_u64(req.health_check.interval_secs, "health_check.interval_secs")?;
    let failure_threshold = validate_positive_u32(
        req.health_check.failure_threshold,
        "health_check.failure_threshold",
    )?;
    let cooldown_secs =
        validate_positive_u64(req.health_check.cooldown_secs, "health_check.cooldown_secs")?;

    Ok(HarnessInput {
        name,
        command,
        args: req.args,
        env,
        enabled: req.enabled,
        workdir,
        turn_timeout_secs,
        permission_default: req.permission_default,
        capabilities: HarnessCapabilities {
            domains: req.capabilities.domains,
            tags: req.capabilities.tags,
            languages: req.capabilities.languages,
            priority: req.capabilities.priority,
            max_concurrent_sessions,
        },
        health_check: HarnessHealthCheck {
            interval_secs,
            failure_threshold,
            cooldown_secs,
        },
    })
}

fn validate_enabled_harness(store: &Store, name: &str, field: &str) -> Result<(), ApiError> {
    let Some(harness) = store.harness_get(name)? else {
        return Err(ApiError::bad_request(format!(
            "{field} references unknown harness '{name}'"
        )));
    };
    if !harness.enabled {
        return Err(ApiError::bad_request(format!(
            "{field} references disabled harness '{name}'"
        )));
    }
    Ok(())
}

fn ensure_harness_unreferenced(store: &Store, name: &str, action: &str) -> Result<(), ApiError> {
    let refs = store.harness_references(name)?;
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
    Err(ApiError::conflict(format!(
        "cannot {action} harness '{name}' while referenced by {}",
        reasons.join(" and ")
    )))
}

fn validate_classifier(dto: ClassifierDto) -> Result<ClassifierSettings, ApiError> {
    let timeout_ms = validate_positive_u64(dto.timeout_ms, "classifier.timeout_ms")?;
    let endpoint = normalize_optional_string(dto.endpoint);
    if let Some(ref url) = endpoint
        && !url.starts_with("http://")
        && !url.starts_with("https://")
    {
        return Err(ApiError::bad_request(
            "classifier.endpoint must start with http:// or https://",
        ));
    }
    if matches!(
        dto.kind,
        ClassifierKind::ExternalHttp | ClassifierKind::Composite
    ) && endpoint.is_none()
    {
        return Err(ApiError::bad_request(
            "classifier.endpoint is required for external_http and composite classifiers",
        ));
    }
    Ok(ClassifierSettings {
        kind: dto.kind,
        timeout_ms,
        endpoint,
    })
}

fn validate_audit(dto: AuditDto) -> Result<AuditSettings, ApiError> {
    let channel_capacity = validate_positive_u32(dto.channel_capacity, "audit.channel_capacity")?;
    let block_timeout_ms = validate_positive_u64(dto.block_timeout_ms, "audit.block_timeout_ms")?;
    let batch_size = validate_positive_u32(dto.batch_size, "audit.batch_size")?;
    let flush_interval_ms =
        validate_positive_u64(dto.flush_interval_ms, "audit.flush_interval_ms")?;

    let mut seen_sinks = Vec::with_capacity(dto.sinks.len());
    for sink in &dto.sinks {
        if seen_sinks.contains(sink) {
            return Err(ApiError::bad_request(
                "audit.sinks must not contain duplicate entries",
            ));
        }
        seen_sinks.push(*sink);
    }

    Ok(AuditSettings {
        channel_capacity,
        drop_policy: dto.drop_policy,
        block_timeout_ms,
        sinks: dto.sinks,
        batch_size,
        flush_interval_ms,
    })
}

fn build_rule_input(
    store: &Store,
    id: String,
    req: UpdateRuleRequest,
) -> Result<RouterRuleInput, ApiError> {
    let target_harness = req.target_harness.trim().to_owned();
    if target_harness.is_empty() {
        return Err(ApiError::bad_request("target_harness must not be empty"));
    }
    validate_enabled_harness(store, &target_harness, "target_harness")?;

    let mut seen_fallbacks = HashSet::new();
    let mut fallback_harnesses = Vec::with_capacity(req.fallback_harnesses.len());
    for raw_fallback in req.fallback_harnesses {
        let fallback = raw_fallback.trim().to_owned();
        if fallback.is_empty() {
            return Err(ApiError::bad_request(
                "fallback_harnesses entries must not be empty",
            ));
        }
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
        validate_enabled_harness(store, &fallback, "fallback_harnesses")?;
        fallback_harnesses.push(fallback);
    }

    let timeout_secs = validate_positive_opt_u64(req.timeout_secs, "timeout_secs")?;

    Ok(RouterRuleInput {
        id,
        position: req.position,
        match_domains: req.match_domains,
        match_keywords: req.match_keywords,
        match_mime_types: req.match_mime_types,
        target_harness,
        fallback_harnesses,
        timeout_secs,
        permission_override: req.permission_override,
    })
}

async fn list_harnesses(
    State(state): State<AdminState>,
) -> Result<Json<Vec<HarnessRecord>>, ApiError> {
    Ok(Json(state.store.harness_list()?))
}

async fn create_harness(
    State(state): State<AdminState>,
    Json(body): Json<CreateHarnessRequest>,
) -> Result<(StatusCode, Json<HarnessRecord>), ApiError> {
    let name = validate_identifier(&body.name, "name")?;
    let input = build_harness_input(
        name,
        UpdateHarnessRequest {
            command: body.command,
            args: body.args,
            env: body.env,
            enabled: body.enabled,
            workdir: body.workdir,
            turn_timeout_secs: body.turn_timeout_secs,
            permission_default: body.permission_default,
            capabilities: body.capabilities,
            health_check: body.health_check,
        },
    )?;
    let created = state.store.harness_create(&input)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessRecord>, ApiError> {
    let record = state
        .store
        .harness_get(&name)?
        .ok_or_else(harness_not_found)?;
    Ok(Json(record))
}

async fn update_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    Json(body): Json<UpdateHarnessRequest>,
) -> Result<Json<HarnessRecord>, ApiError> {
    if state.store.harness_get(&name)?.is_none() {
        return Err(harness_not_found());
    }
    let input = build_harness_input(name.clone(), body)?;
    if !input.enabled {
        ensure_harness_unreferenced(&state.store, &name, "disable")?;
    }
    let updated = state
        .store
        .harness_update(&name, &input)?
        .ok_or_else(harness_not_found)?;
    Ok(Json(updated))
}

async fn enable_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessRecord>, ApiError> {
    let updated = state
        .store
        .harness_set_enabled(&name, true)?
        .ok_or_else(harness_not_found)?;
    Ok(Json(updated))
}

async fn disable_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<HarnessRecord>, ApiError> {
    if state.store.harness_get(&name)?.is_none() {
        return Err(harness_not_found());
    }
    ensure_harness_unreferenced(&state.store, &name, "disable")?;
    let updated = state
        .store
        .harness_set_enabled(&name, false)?
        .ok_or_else(harness_not_found)?;
    Ok(Json(updated))
}

async fn delete_harness(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.store.harness_get(&name)?.is_none() {
        return Err(harness_not_found());
    }
    ensure_harness_unreferenced(&state.store, &name, "delete")?;
    if state.store.harness_delete(&name)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(harness_not_found())
    }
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
        validate_enabled_harness(&state.store, name, "default_harness")?;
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
    let input = build_rule_input(
        &state.store,
        id,
        UpdateRuleRequest {
            position: body.position,
            match_domains: body.match_domains,
            match_keywords: body.match_keywords,
            match_mime_types: body.match_mime_types,
            target_harness: body.target_harness,
            fallback_harnesses: body.fallback_harnesses,
            timeout_secs: body.timeout_secs,
            permission_override: body.permission_override,
        },
    )?;
    let created = state.store.router_rule_create(&input)?;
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
    if state.store.router_rule_get(&id)?.is_none() {
        return Err(rule_not_found());
    }
    let input = build_rule_input(&state.store, id.clone(), body)?;
    let updated = state
        .store
        .router_rule_update(&id, &input)?
        .ok_or_else(rule_not_found)?;
    Ok(Json(updated))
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
