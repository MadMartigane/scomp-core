//! Axum dev web server, REST API, and SSE progress stream.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use axum::{Json, Router};
use scomp_core::config;
use tokio::sync::broadcast;
use tokio_stream::StreamExt as _;
use tokio_util::sync::CancellationToken;

use crate::mcp_client::{self, AskParams, McpEndpoint};
use crate::model::{
    AskRequest, AskResponse, AuthProbeRequest, AuthProbeResponse, CancelRequest,
    ConversationHistoryRequest, ConversationHistoryResponse, CreateTokenRequest, InspectRequest,
    InspectResponse, RevokeTokenRequest, RevokeTokenResponse, RunScenarioRequest, SandboxOptions,
    SandboxStatus, ScenarioId, ScenarioReport, StatusResponse, TargetMode, TokenActionResponse,
    ToolsListRequest, ToolsListResponse, TransportMode, WorkbenchConfig, WorkbenchError,
    WorkbenchEvent,
};
use crate::sandbox::{
    DEFAULT_CONFIG_FILE, SandboxManager, inspect_admin_api, inspect_external_config, inspect_store,
    load_conversation_history, require_fake_agent, require_scomp_core,
    resolve_external_admin_url as resolve_cfg_admin_url, resolve_external_admin_url_with_env,
    resolve_external_config_path_opt, resolve_external_config_path_opt_with_env,
    resolve_external_mcp_url as resolve_cfg_mcp_url, resolve_external_mcp_url_with_env,
    resolve_stdio_config_path as resolve_external_stdio_config_path, trim_non_empty,
    validate_conversation_id,
};
use crate::scenarios::{self, ScenarioContext};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const TRANSPORT_JS: &str = include_str!("../static/transport.js");
const SIMULATOR_JS: &str = include_str!("../static/simulator.js");
const SCENARIOS_JS: &str = include_str!("../static/scenarios.js");
const INSPECTOR_JS: &str = include_str!("../static/inspector.js");
const STYLE_CSS: &str = include_str!("../static/style.css");

const DEFAULT_EXTERNAL_MCP_URL: &str = "http://127.0.0.1:8787/mcp";
const DEFAULT_EXTERNAL_ADMIN_URL: &str = "http://127.0.0.1:8788";
const EVENTS_CHANNEL_CAPACITY: usize = 256;

static NEXT_REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Shared state for the dev-only workbench Axum router.
#[derive(Clone)]
pub struct AppState {
    pub config: WorkbenchConfig,
    pub sandbox: Arc<SandboxManager>,
    pub events_tx: broadcast::Sender<WorkbenchEvent>,
    pub in_flight: Arc<Mutex<HashMap<String, CancellationToken>>>,
    pub shutdown: CancellationToken,
}

impl AppState {
    /// Creates a new [`AppState`] with an idle [`SandboxManager`] and SSE broadcast channel.
    #[must_use]
    pub fn new(config: WorkbenchConfig) -> Self {
        let (events_tx, _) = broadcast::channel(EVENTS_CHANNEL_CAPACITY);
        Self {
            config,
            sandbox: Arc::new(SandboxManager::new()),
            events_tx,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            shutdown: CancellationToken::new(),
        }
    }
}

/// Builds the Axum [`Router`] for the dev workbench UI, REST API, and SSE stream.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/app.js", js_route(APP_JS))
        .route("/transport.js", js_route(TRANSPORT_JS))
        .route("/simulator.js", js_route(SIMULATOR_JS))
        .route("/scenarios.js", js_route(SCENARIOS_JS))
        .route("/inspector.js", js_route(INSPECTOR_JS))
        .route("/style.css", get(serve_style_css))
        .route("/api/status", get(handle_status))
        .route("/api/events", get(handle_events))
        .route("/api/sandbox/start", post(handle_sandbox_start))
        .route("/api/sandbox/restart", post(handle_sandbox_restart))
        .route("/api/sandbox/stop", post(handle_sandbox_stop))
        .route("/api/sandbox/token", post(handle_sandbox_token))
        .route(
            "/api/sandbox/token/revoke",
            post(handle_sandbox_token_revoke),
        )
        .route("/api/mcp/tools", post(handle_mcp_tools))
        .route("/api/mcp/ask", post(handle_mcp_ask))
        .route("/api/mcp/cancel", post(handle_mcp_cancel))
        .route("/api/mcp/probe-auth", post(handle_mcp_probe_auth))
        .route("/api/scenarios/run", post(handle_scenarios_run))
        .route("/api/inspect", post(handle_inspect))
        .route(
            "/api/conversations/history",
            post(handle_conversation_history),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            validate_host_and_origin,
        ))
        .with_state(state)
}

/// Starts the dev-only workbench HTTP server on a loopback address and blocks until `Ctrl+C`.
///
/// # Errors
///
/// Returns [`WorkbenchError`] if `config.bind` is non-loopback, auto-starting the sandbox fails,
/// binding the TCP listener fails, or serving HTTP fails.
pub async fn serve(config: WorkbenchConfig) -> Result<(), WorkbenchError> {
    if !config.bind.ip().is_loopback() {
        return Err(WorkbenchError::Config(format!(
            "workbench bind address must be loopback, got {}",
            config.bind
        )));
    }
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    let shutdown = CancellationToken::new();
    let signal_shutdown = shutdown.clone();
    let signal_task = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal_shutdown.cancel();
    });
    let result = serve_with_shutdown(listener, config, shutdown).await;
    signal_task.abort();
    result
}

/// Starts the dev-only workbench HTTP server on an existing loopback `listener` until `shutdown`
/// is cancelled.
///
/// # Errors
///
/// Returns [`WorkbenchError`] if `listener` is bound to a non-loopback address, auto-starting the
/// sandbox fails, or serving HTTP fails.
pub async fn serve_with_shutdown(
    listener: tokio::net::TcpListener,
    mut config: WorkbenchConfig,
    shutdown: CancellationToken,
) -> Result<(), WorkbenchError> {
    let local_addr = listener.local_addr()?;
    if !local_addr.ip().is_loopback() {
        return Err(WorkbenchError::Config(format!(
            "workbench bind address must be loopback, got {local_addr}"
        )));
    }
    config.bind = local_addr;

    let mut state = AppState::new(config.clone());
    state.shutdown = shutdown.clone();

    if config.auto_start_sandbox {
        let fake_bin = require_fake_agent(None, Some(&config))?;
        let status = state
            .sandbox
            .start(&fake_bin, SandboxOptions::default())
            .await?;
        let _ = state.events_tx.send(WorkbenchEvent::SandboxChanged(status));
    }

    tracing::info!("MCP Client Simulator listening on http://{local_addr}/");

    let sandbox_for_shutdown = Arc::clone(&state.sandbox);
    let serve_result = axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await;

    let _ = sandbox_for_shutdown.stop().await;
    serve_result.map_err(WorkbenchError::from)
}

fn lock_in_flight(
    in_flight: &Mutex<HashMap<String, CancellationToken>>,
) -> MutexGuard<'_, HashMap<String, CancellationToken>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

struct InFlightGuard {
    in_flight: Arc<Mutex<HashMap<String, CancellationToken>>>,
    request_id: String,
    cancel_token: CancellationToken,
}

impl InFlightGuard {
    fn register(
        in_flight: &Arc<Mutex<HashMap<String, CancellationToken>>>,
        request_id: String,
        cancel_token: CancellationToken,
    ) -> Result<Self, WorkbenchError> {
        let mut guard = lock_in_flight(in_flight);
        match guard.entry(request_id.clone()) {
            Entry::Occupied(_) => Err(WorkbenchError::Conflict(format!(
                "request_id \"{request_id}\" is already in flight"
            ))),
            Entry::Vacant(slot) => {
                slot.insert(cancel_token.clone());
                Ok(Self {
                    in_flight: Arc::clone(in_flight),
                    request_id,
                    cancel_token,
                })
            }
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.cancel_token.cancel();
        let mut guard = lock_in_flight(&self.in_flight);
        if guard
            .get(&self.request_id)
            .is_some_and(CancellationToken::is_cancelled)
        {
            guard.remove(&self.request_id);
        }
    }
}

fn forbidden_response(message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

fn authority_matches_bind(host: &str, port: Option<u16>, bind: SocketAddr) -> bool {
    if port.unwrap_or(80) != bind.port() {
        return false;
    }
    let normalized = strip_ipv6_brackets(host);
    if bind.ip().is_loopback() {
        if normalized.eq_ignore_ascii_case("localhost") {
            return true;
        }
        return normalized
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    }
    normalized.parse::<IpAddr>().is_ok_and(|ip| ip == bind.ip())
}

fn is_valid_host_header(headers: &HeaderMap, bind: SocketAddr) -> bool {
    let mut values = headers.get_all(HOST).iter();
    let Some(first) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || raw.contains('@') {
        return false;
    }
    let Ok(authority) = Authority::try_from(raw) else {
        return false;
    };
    authority_matches_bind(authority.host(), authority.port_u16(), bind)
}

fn is_valid_origin_header(headers: &HeaderMap, bind: SocketAddr) -> bool {
    let mut values = headers.get_all(ORIGIN).iter();
    let Some(first) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    if raw.eq_ignore_ascii_case("null")
        || raw.contains('@')
        || raw.contains('?')
        || raw.contains('#')
    {
        return false;
    }
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    if rest.contains('/') {
        return false;
    }
    let Ok(uri) = Uri::try_from(raw) else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    authority_matches_bind(authority.host(), authority.port_u16(), bind)
}

async fn validate_host_and_origin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if !is_valid_host_header(request.headers(), state.config.bind) {
        return forbidden_response("forbidden: invalid or disallowed Host header");
    }
    if !is_valid_origin_header(request.headers(), state.config.bind) {
        return forbidden_response("forbidden: disallowed Origin header");
    }
    next.run(request).await
}

struct ApiError(WorkbenchError);

impl From<WorkbenchError> for ApiError {
    fn from(err: WorkbenchError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            WorkbenchError::InvalidInput(_)
            | WorkbenchError::Config(_)
            | WorkbenchError::Sandbox(_) => StatusCode::BAD_REQUEST,
            WorkbenchError::Cancelled | WorkbenchError::Conflict(_) => StatusCode::CONFLICT,
            WorkbenchError::Mcp(_) | WorkbenchError::Http(_) => StatusCode::BAD_GATEWAY,
            WorkbenchError::Upstream { status, .. } => {
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            WorkbenchError::Io(_) | WorkbenchError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = serde_json::json!({ "error": self.0.to_string() });
        (status, Json(body)).into_response()
    }
}

fn static_asset_response(content_type: &'static str, body: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

async fn serve_index() -> Response {
    static_asset_response("text/html; charset=utf-8", INDEX_HTML)
}

fn js_route(body: &'static str) -> MethodRouter<AppState> {
    get(move || async move { static_asset_response("application/javascript; charset=utf-8", body) })
}

async fn serve_style_css() -> Response {
    static_asset_response("text/css; charset=utf-8", STYLE_CSS)
}

fn build_status_response(
    config: &WorkbenchConfig,
    sandbox: SandboxStatus,
    env: &dyn Fn(&str) -> Option<String>,
) -> StatusResponse {
    let config_path = resolve_external_config_path_opt_with_env(None, Some(config), env)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
    let config_exists = config_path.is_file();

    let external_mcp_url = resolve_external_mcp_url_with_env(None, Some(config), None, env)
        .unwrap_or_else(|_| DEFAULT_EXTERNAL_MCP_URL.to_owned());

    let external_admin_url = resolve_external_admin_url_with_env(None, Some(config), None, env)
        .unwrap_or_else(|_| DEFAULT_EXTERNAL_ADMIN_URL.to_owned());

    let scenarios = ScenarioId::all()
        .iter()
        .map(ScenarioId::descriptor)
        .collect();

    StatusResponse {
        workbench_bind: config.bind.to_string(),
        external_mcp_url,
        external_admin_url,
        config_path: config_path.display().to_string(),
        config_exists,
        fake_agent_available: require_fake_agent(None, Some(config)).is_ok(),
        scomp_core_available: require_scomp_core(None, Some(config)).is_ok(),
        sandbox,
        scenarios,
    }
}

async fn handle_status(State(state): State<AppState>) -> Json<StatusResponse> {
    let sandbox = state.sandbox.status().await;
    Json(build_status_response(&state.config, sandbox, &|key| {
        std::env::var(key).ok()
    }))
}

async fn handle_events(
    State(state): State<AppState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.events_tx.subscribe();
    let shutdown = state.shutdown.clone();
    let (tx, sse_rx) = tokio::sync::mpsc::channel(EVENTS_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                msg = rx.recv() => match msg {
                    Ok(event) => {
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(sse_rx).filter_map(|event| {
        let event_name = match &event {
            WorkbenchEvent::Progress(_) => "progress",
            WorkbenchEvent::SandboxChanged(_) => "sandbox_changed",
            WorkbenchEvent::ScenarioFinished(_) => "scenario_finished",
        };
        serde_json::to_string(&event)
            .ok()
            .map(|data| Ok(Event::default().event(event_name).data(data)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn handle_sandbox_start(
    State(state): State<AppState>,
    Json(options): Json<SandboxOptions>,
) -> Result<Json<SandboxStatus>, ApiError> {
    let fake_bin = require_fake_agent(None, Some(&state.config))?;
    let status = state.sandbox.start(&fake_bin, options).await?;
    let _ = state
        .events_tx
        .send(WorkbenchEvent::SandboxChanged(status.clone()));
    Ok(Json(status))
}

async fn handle_sandbox_restart(
    State(state): State<AppState>,
    Json(options): Json<Option<SandboxOptions>>,
) -> Result<Json<SandboxStatus>, ApiError> {
    let status = state.sandbox.restart(options).await?;
    let _ = state
        .events_tx
        .send(WorkbenchEvent::SandboxChanged(status.clone()));
    Ok(Json(status))
}

async fn handle_sandbox_stop(State(state): State<AppState>) -> Json<SandboxStatus> {
    let status = state.sandbox.stop().await;
    let _ = state
        .events_tx
        .send(WorkbenchEvent::SandboxChanged(status.clone()));
    Json(status)
}

async fn handle_sandbox_token(
    State(state): State<AppState>,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<TokenActionResponse>, ApiError> {
    let name = trim_non_empty(req.name.as_deref()).unwrap_or("workbench-dev");
    let created = state.sandbox.create_token(name).await?;
    Ok(Json(created))
}

async fn handle_sandbox_token_revoke(
    State(state): State<AppState>,
    Json(req): Json<RevokeTokenRequest>,
) -> Result<Json<RevokeTokenResponse>, ApiError> {
    let revoked = state.sandbox.revoke_token(req.id).await?;
    Ok(Json(RevokeTokenResponse {
        id: req.id,
        revoked,
    }))
}

async fn resolve_endpoint(
    state: &AppState,
    transport: TransportMode,
    target: TargetMode,
    explicit_url: Option<&str>,
    bearer_token: Option<&str>,
    explicit_config: Option<&str>,
) -> Result<McpEndpoint, WorkbenchError> {
    match transport {
        TransportMode::Http => {
            let mcp_url = resolve_mcp_url(state, target, explicit_url, explicit_config).await?;
            Ok(McpEndpoint::http(mcp_url, bearer_token))
        }
        TransportMode::Stdio => {
            let scomp_core_bin = require_scomp_core(None, Some(&state.config))?;
            let config_path = resolve_stdio_config_path(state, target, explicit_config).await?;
            Ok(McpEndpoint::stdio(scomp_core_bin, config_path))
        }
    }
}

async fn handle_mcp_tools(
    State(state): State<AppState>,
    Json(req): Json<ToolsListRequest>,
) -> Result<Json<ToolsListResponse>, ApiError> {
    let endpoint = resolve_endpoint(
        &state,
        req.transport,
        req.target,
        req.mcp_url.as_deref(),
        req.bearer_token.as_deref(),
        req.config_path.as_deref(),
    )
    .await?;
    let tools = mcp_client::list_tools(&endpoint).await?;
    Ok(Json(ToolsListResponse { tools }))
}

async fn handle_mcp_ask(
    State(state): State<AppState>,
    Json(req): Json<AskRequest>,
) -> Result<Json<AskResponse>, ApiError> {
    if req.question.trim().is_empty() {
        return Err(WorkbenchError::InvalidInput("question must not be empty".to_owned()).into());
    }

    let endpoint = resolve_endpoint(
        &state,
        req.transport,
        req.target,
        req.mcp_url.as_deref(),
        req.bearer_token.as_deref(),
        req.config_path.as_deref(),
    )
    .await?;

    let request_id =
        trim_non_empty(req.request_id.as_deref()).map_or_else(next_request_id, ToOwned::to_owned);

    let cancel_token = CancellationToken::new();
    let _in_flight_guard =
        InFlightGuard::register(&state.in_flight, request_id.clone(), cancel_token.clone())?;

    let timeout = req.timeout_secs.map(Duration::from_secs);
    let question = req.question;
    let conversation_id = req.conversation_id;
    let broadcaster = state.events_tx.clone();
    let task_request_id = request_id;

    let task = tokio::spawn(async move {
        mcp_client::ask(
            &endpoint,
            AskParams {
                request_id: &task_request_id,
                question: &question,
                conversation_id: conversation_id.as_deref(),
                timeout,
                cancel_token: Some(cancel_token),
                broadcaster: Some(broadcaster),
            },
        )
        .await
    });

    let outcome = task
        .await
        .map_err(|err| WorkbenchError::Mcp(format!("ask task failed: {err}")))??;
    Ok(Json(outcome))
}

async fn handle_mcp_cancel(
    State(state): State<AppState>,
    Json(req): Json<CancelRequest>,
) -> Json<serde_json::Value> {
    let mut guard = lock_in_flight(&state.in_flight);
    let cancelled_count = if let Some(id) = trim_non_empty(req.request_id.as_deref()) {
        if let Some(token) = guard.remove(id) {
            token.cancel();
            1_usize
        } else {
            0_usize
        }
    } else {
        let count = guard.len();
        for (_, token) in guard.drain() {
            token.cancel();
        }
        count
    };

    Json(serde_json::json!({ "cancelled": cancelled_count }))
}

async fn handle_mcp_probe_auth(
    State(state): State<AppState>,
    Json(req): Json<AuthProbeRequest>,
) -> Result<Json<AuthProbeResponse>, ApiError> {
    let probe_url = req.mcp_url.trim();
    if probe_url.is_empty() {
        return Err(WorkbenchError::InvalidInput("mcp_url must not be empty".to_owned()).into());
    }

    let is_active_sandbox = state
        .sandbox
        .status()
        .await
        .mcp_url
        .as_deref()
        .is_some_and(|sb_url| urls_match(probe_url, sb_url));

    if !is_active_sandbox {
        let _ =
            resolve_external_url_override(configured_mcp_url(&state), Some(probe_url), "mcp_url")?;
    }

    let resp = mcp_client::probe_http_auth(&req).await?;
    Ok(Json(resp))
}

async fn handle_scenarios_run(
    State(state): State<AppState>,
    Json(req): Json<RunScenarioRequest>,
) -> Result<Json<Vec<ScenarioReport>>, ApiError> {
    let (config_path, mcp_url) = match req.target {
        TargetMode::Sandbox => (None, None),
        TargetMode::External => {
            let cfg_path = resolve_external_config_override(&state, req.config_path.as_deref())?;
            let url = resolve_external_url_override(
                configured_mcp_url(&state),
                req.mcp_url.as_deref(),
                "mcp_url",
            )?;
            if url.is_none()
                && let Some(path) = cfg_path.as_deref()
                && let Ok(cfg) = config::load(Some(path), &|key| std::env::var(key).ok())
            {
                let _ = validate_loopback_url(&format!("http://{}/mcp", cfg.http.bind), "mcp_url")?;
            }
            (cfg_path, url)
        }
    };

    let ctx = ScenarioContext {
        target: req.target,
        mcp_url,
        bearer_token: req.bearer_token,
        config_path,
        fake_agent_bin: state.config.fake_agent_bin.clone(),
        scomp_core_bin: state.config.scomp_core_bin.clone(),
        broadcaster: Some(state.events_tx.clone()),
    };

    let reports = match req.scenario {
        Some(id) => vec![scenarios::run_scenario(id, &ctx).await],
        None => scenarios::run_all(&ctx).await,
    };
    Ok(Json(reports))
}

async fn handle_inspect(
    State(state): State<AppState>,
    Json(req): Json<InspectRequest>,
) -> Result<Json<InspectResponse>, ApiError> {
    let resp = match req.target {
        TargetMode::Sandbox => {
            let db_path = state
                .sandbox
                .db_path()
                .await
                .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
            let source = format!("sandbox:{}", db_path.display());
            inspect_store(&db_path, &source)?
        }
        TargetMode::External => {
            if let Some(password) = req.admin_password.as_deref().filter(|pw| !pw.is_empty()) {
                let admin_url = resolve_external_admin_url(
                    &state,
                    req.admin_url.as_deref(),
                    req.config_path.as_deref(),
                )?;
                inspect_admin_api(&admin_url, password).await?
            } else {
                let cfg_override =
                    resolve_external_config_override(&state, req.config_path.as_deref())?;
                let config_path =
                    resolve_external_config_path_opt(cfg_override.as_deref(), Some(&state.config));
                inspect_external_config(config_path.as_deref())?
            }
        }
    };
    Ok(Json(resp))
}

async fn handle_conversation_history(
    State(state): State<AppState>,
    Json(req): Json<ConversationHistoryRequest>,
) -> Result<Json<ConversationHistoryResponse>, ApiError> {
    let conv_id = validate_conversation_id(&req.conversation_id)?;
    let (mcp_url, bearer_token) = match req.target {
        TargetMode::Sandbox => {
            let status = state.sandbox.status().await;
            let url = status
                .mcp_url
                .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned()))?;
            let token = match trim_non_empty(req.bearer_token.as_deref()) {
                Some(explicit) => explicit.to_owned(),
                None => status.default_token.ok_or_else(|| {
                    WorkbenchError::Sandbox("sandbox has no active default token".to_owned())
                })?,
            };
            (url, token)
        }
        TargetMode::External => {
            let url = resolve_mcp_url(
                &state,
                TargetMode::External,
                req.mcp_url.as_deref(),
                req.config_path.as_deref(),
            )
            .await?;
            let token = trim_non_empty(req.bearer_token.as_deref())
                .ok_or_else(|| {
                    WorkbenchError::InvalidInput(
                        "bearer_token is required to load conversation history from an external server"
                            .to_owned(),
                    )
                })?
                .to_owned();
            (url, token)
        }
    };
    let history = load_conversation_history(&mcp_url, &bearer_token, conv_id).await?;
    Ok(Json(history))
}

fn urls_match(supplied: &str, configured: &str) -> bool {
    supplied.trim().trim_end_matches('/') == configured.trim().trim_end_matches('/')
}

fn paths_match(supplied: &Path, configured: &Path) -> bool {
    if supplied == configured {
        return true;
    }
    match (
        std::fs::canonicalize(supplied),
        std::fs::canonicalize(configured),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn validate_loopback_url(raw_url: &str, field_name: &str) -> Result<String, WorkbenchError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(WorkbenchError::InvalidInput(format!(
            "{field_name} must not be empty"
        )));
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|err| {
        WorkbenchError::InvalidInput(format!("invalid {field_name} \"{trimmed}\": {err}"))
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(WorkbenchError::InvalidInput(format!(
            "{field_name} must use http or https scheme"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WorkbenchError::InvalidInput(format!(
            "{field_name} must not contain userinfo"
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| WorkbenchError::InvalidInput(format!("{field_name} is missing a host")))?;
    let normalized = strip_ipv6_brackets(host);
    let is_loopback = normalized.eq_ignore_ascii_case("localhost")
        || normalized
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !is_loopback {
        return Err(WorkbenchError::InvalidInput(format!(
            "{field_name} host \"{host}\" must be a loopback address"
        )));
    }
    Ok(trimmed.to_owned())
}

fn configured_mcp_url(state: &AppState) -> Option<String> {
    if let Some(url) = &state.config.mcp_url {
        return Some(url.clone());
    }
    if let Some(cfg_path) = &state.config.config_path
        && let Ok(cfg) = config::load(Some(cfg_path), &|key| std::env::var(key).ok())
    {
        return Some(format!("http://{}/mcp", cfg.http.bind));
    }
    None
}

fn configured_admin_url(state: &AppState) -> Option<String> {
    if let Some(url) = &state.config.admin_url {
        return Some(url.clone());
    }
    if let Some(cfg_path) = &state.config.config_path
        && let Ok(cfg) = config::load(Some(cfg_path), &|key| std::env::var(key).ok())
    {
        return Some(format!("http://{}", cfg.admin.bind));
    }
    None
}

fn resolve_external_config_override(
    state: &AppState,
    explicit_config: Option<&str>,
) -> Result<Option<PathBuf>, WorkbenchError> {
    let supplied = trim_non_empty(explicit_config).map(PathBuf::from);
    match (&state.config.config_path, supplied) {
        (Some(configured), Some(supplied_path)) => {
            if paths_match(&supplied_path, configured) {
                Ok(Some(configured.clone()))
            } else {
                Err(WorkbenchError::InvalidInput(
                    "config_path override is disallowed when workbench has a configured config_path"
                        .to_owned(),
                ))
            }
        }
        (Some(configured), None) => Ok(Some(configured.clone())),
        (None, Some(supplied_path)) => Ok(Some(supplied_path)),
        (None, None) => Ok(None),
    }
}

fn resolve_external_url_override(
    configured: Option<String>,
    explicit: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, WorkbenchError> {
    if let Some(url) = trim_non_empty(explicit) {
        if let Some(target_url) = configured {
            if urls_match(url, &target_url) {
                return Ok(Some(target_url));
            }
            return Err(WorkbenchError::InvalidInput(format!(
                "{field_name} override is disallowed when workbench has a configured target"
            )));
        }
        return validate_loopback_url(url, field_name).map(Some);
    }
    Ok(configured)
}

async fn resolve_mcp_url(
    state: &AppState,
    target: TargetMode,
    explicit_url: Option<&str>,
    explicit_config: Option<&str>,
) -> Result<String, WorkbenchError> {
    match target {
        TargetMode::Sandbox => state
            .sandbox
            .status()
            .await
            .mcp_url
            .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned())),
        TargetMode::External => {
            let cfg_path = resolve_external_config_override(state, explicit_config)?;
            if let Some(url) =
                resolve_external_url_override(configured_mcp_url(state), explicit_url, "mcp_url")?
            {
                return Ok(url);
            }
            let url = resolve_cfg_mcp_url(None, Some(&state.config), cfg_path.as_deref())?;
            validate_loopback_url(&url, "mcp_url")
        }
    }
}

async fn resolve_stdio_config_path(
    state: &AppState,
    target: TargetMode,
    explicit_config: Option<&str>,
) -> Result<PathBuf, WorkbenchError> {
    match target {
        TargetMode::Sandbox => state
            .sandbox
            .config_path()
            .await
            .ok_or_else(|| WorkbenchError::Sandbox("sandbox is not running".to_owned())),
        TargetMode::External => {
            let cfg_path = resolve_external_config_override(state, explicit_config)?;
            resolve_external_stdio_config_path(cfg_path.as_deref(), Some(&state.config))
        }
    }
}

fn resolve_external_admin_url(
    state: &AppState,
    explicit_admin_url: Option<&str>,
    explicit_config: Option<&str>,
) -> Result<String, WorkbenchError> {
    let cfg_path = resolve_external_config_override(state, explicit_config)?;
    if let Some(url) =
        resolve_external_url_override(configured_admin_url(state), explicit_admin_url, "admin_url")?
    {
        return Ok(url);
    }
    let url = resolve_cfg_admin_url(None, Some(&state.config), cfg_path.as_deref())?;
    validate_loopback_url(&url, "admin_url")
}

fn next_request_id() -> String {
    let seq = NEXT_REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("req-{seq}")
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::model::ScenarioDescriptor;
    use axum::body::Body;
    use axum::http::Request;
    use scomp_storage::{GLOBAL_SECTOR, Store};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tower::ServiceExt as _;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const DEFAULT_HOST: &str = "127.0.0.1:8790";

    async fn read_body_string(response: Response) -> Result<String, Box<dyn std::error::Error>> {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok(String::from_utf8(bytes.to_vec())?)
    }

    fn get_req(uri: &str) -> Result<Request<Body>, Box<dyn std::error::Error>> {
        Ok(Request::builder()
            .uri(uri)
            .header(HOST, DEFAULT_HOST)
            .body(Body::empty())?)
    }

    fn post_json_req(
        uri: &str,
        body: impl Into<Body>,
    ) -> Result<Request<Body>, Box<dyn std::error::Error>> {
        Ok(Request::builder()
            .method("POST")
            .uri(uri)
            .header(HOST, DEFAULT_HOST)
            .header(CONTENT_TYPE, "application/json")
            .body(body.into())?)
    }

    #[tokio::test]
    async fn static_assets_serve_with_expected_headers() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        for (path, expected_ct, expected_snippet) in [
            ("/", "text/html", "Scomp Core"),
            ("/app.js", "javascript", "registerTransportCallbacks"),
            ("/transport.js", "javascript", "connectSse"),
            ("/simulator.js", "javascript", "sendAsk"),
            ("/scenarios.js", "javascript", "renderScenarios"),
            ("/inspector.js", "javascript", "refreshInspect"),
            ("/style.css", "text/css", ":root"),
        ] {
            let resp = app.clone().oneshot(get_req(path)?).await?;
            assert_eq!(resp.status(), StatusCode::OK);
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .ok_or("missing content-type")?;
            assert!(ct.contains(expected_ct), "unexpected content-type: {ct}");
            assert_eq!(
                resp.headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            let body = read_body_string(resp).await?;
            assert!(
                body.contains(expected_snippet),
                "{path} missing snippet {expected_snippet}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn index_html_uses_mcp_client_simulator_terminology_and_is_csp_safe() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        let index_resp = app.clone().oneshot(get_req("/")?).await?;
        assert_eq!(index_resp.status(), StatusCode::OK);
        let index_body = read_body_string(index_resp).await?;

        for expected in [
            "MCP Client Simulator",
            "1. Connection to scomp-core",
            "2. MCP Client Simulator",
            "3. System Verification",
            "Fake Agent (just box)",
            "Real Server (just dev-all / scomp.toml)",
        ] {
            assert!(
                index_body.contains(expected),
                "GET / missing expected text: {expected}"
            );
        }

        for legacy in [
            "Target &amp; Harness Controls",
            "Managed Sandbox",
            "External Server",
            "Guided Verification Suite",
        ] {
            assert!(
                !index_body.contains(legacy),
                "GET / should not contain legacy term: {legacy}"
            );
        }

        assert!(
            index_body.contains(r#"<script type="module" src="/app.js"></script>"#),
            "GET / missing external module /app.js script tag"
        );
        assert_eq!(
            index_body.matches("<script").count(),
            1,
            "GET / must not contain inline <script> tags"
        );
        assert!(
            !index_body.contains("onclick=") && !index_body.contains("onchange="),
            "GET / must not contain inline event handler attributes"
        );

        for js_path in [
            "/app.js",
            "/transport.js",
            "/simulator.js",
            "/scenarios.js",
            "/inspector.js",
        ] {
            let js_resp = app.clone().oneshot(get_req(js_path)?).await?;
            assert_eq!(js_resp.status(), StatusCode::OK, "GET {js_path} failed");
            let js_body = read_body_string(js_resp).await?;
            assert!(
                !js_body.contains("innerHTML"),
                "GET {js_path} must not use innerHTML"
            );
        }

        Ok(())
    }

    #[tokio::test]
    async fn status_endpoint_reports_idle_sandbox_and_defaults() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));
        let resp = app.oneshot(get_req("/api/status")?).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_body_string(resp).await?;
        let status: StatusResponse = serde_json::from_str(&body)?;
        assert_eq!(status.workbench_bind, "127.0.0.1:8790");
        assert!(!status.sandbox.running);
        assert_eq!(status.sandbox.restart_count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn error_responses_return_json_with_error_field() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        let ask_req = post_json_req(
            "/api/mcp/ask",
            serde_json::to_vec(&serde_json::json!({
                "transport": "http",
                "target": "sandbox",
                "question": "   "
            }))?,
        )?;
        let ask_resp = app.clone().oneshot(ask_req).await?;
        assert_eq!(ask_resp.status(), StatusCode::BAD_REQUEST);
        let ask_json: serde_json::Value = serde_json::from_str(&read_body_string(ask_resp).await?)?;
        assert!(
            ask_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("question must not be empty"))
        );

        let inspect_req = post_json_req(
            "/api/inspect",
            serde_json::to_vec(&serde_json::json!({
                "target": "sandbox"
            }))?,
        )?;
        let inspect_resp = app.oneshot(inspect_req).await?;
        assert_eq!(inspect_resp.status(), StatusCode::BAD_REQUEST);
        let inspect_json: serde_json::Value =
            serde_json::from_str(&read_body_string(inspect_resp).await?)?;
        assert!(
            inspect_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("sandbox is not running"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn cancel_endpoint_cancels_in_flight_tokens() -> TestResult {
        let state = AppState::new(WorkbenchConfig::default());
        let tok1 = CancellationToken::new();
        let tok2 = CancellationToken::new();
        {
            let mut guard = lock_in_flight(&state.in_flight);
            guard.insert("req-a".to_owned(), tok1.clone());
            guard.insert("req-b".to_owned(), tok2.clone());
        }

        let app = router(state.clone());
        let cancel_one = post_json_req("/api/mcp/cancel", r#"{"request_id":"req-a"}"#)?;
        let resp1 = app.clone().oneshot(cancel_one).await?;
        assert_eq!(resp1.status(), StatusCode::OK);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());

        let cancel_all = post_json_req("/api/mcp/cancel", r#"{}"#)?;
        let resp2 = app.oneshot(cancel_all).await?;
        assert_eq!(resp2.status(), StatusCode::OK);
        assert!(tok2.is_cancelled());
        assert!(lock_in_flight(&state.in_flight).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn status_scenarios_and_ui_gating_hooks_match_catalog() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        let status_resp = app.clone().oneshot(get_req("/api/status")?).await?;
        assert_eq!(status_resp.status(), StatusCode::OK);
        let status_body = read_body_string(status_resp).await?;

        let status_json: serde_json::Value = serde_json::from_str(&status_body)?;
        let scenarios_json = status_json["scenarios"]
            .as_array()
            .ok_or("GET /api/status missing scenarios array")?;
        assert_eq!(scenarios_json.len(), ScenarioId::all().len());
        for (entry, expected_id) in scenarios_json.iter().zip(ScenarioId::all()) {
            assert_eq!(entry["id"], expected_id.as_str());
            assert_eq!(entry["title"], expected_id.title());
            assert_eq!(entry["requires_sandbox"], expected_id.requires_sandbox());
        }

        let status: StatusResponse = serde_json::from_str(&status_body)?;
        let expected_descriptors: Vec<ScenarioDescriptor> = ScenarioId::all()
            .iter()
            .map(ScenarioId::descriptor)
            .collect();
        assert_eq!(status.scenarios, expected_descriptors);

        let scenarios_js_resp = app.clone().oneshot(get_req("/scenarios.js")?).await?;
        assert_eq!(scenarios_js_resp.status(), StatusCode::OK);
        let scenarios_js_body = read_body_string(scenarios_js_resp).await?;

        for hook in [
            "scenarioRunMode",
            "Running...",
            "Fake Agent only",
            "requires_sandbox",
        ] {
            assert!(
                scenarios_js_body.contains(hook),
                "GET /scenarios.js missing scenario run-gating hook: {hook}"
            );
        }

        for js_path in [
            "/app.js",
            "/transport.js",
            "/simulator.js",
            "/scenarios.js",
            "/inspector.js",
        ] {
            let resp = app.clone().oneshot(get_req(js_path)?).await?;
            assert_eq!(resp.status(), StatusCode::OK, "GET {js_path} failed");
            let body = read_body_string(resp).await?;
            assert!(
                !body.contains("const SCENARIOS"),
                "GET {js_path} must read scenarios from /api/status instead of hardcoding SCENARIOS"
            );
            assert!(
                !body.contains("innerHTML"),
                "GET {js_path} must not use innerHTML"
            );
        }

        let css_resp = app.oneshot(get_req("/style.css")?).await?;
        assert_eq!(css_resp.status(), StatusCode::OK);
        let css_body = read_body_string(css_resp).await?;

        for selector in [
            ".scenario-card.is-disabled",
            ".scenario-card.is-running",
            ".btn.is-running:disabled",
        ] {
            assert!(
                css_body.contains(selector),
                "GET /style.css missing scenario state selector: {selector}"
            );
        }

        Ok(())
    }

    struct TestAdminServer {
        addr: SocketAddr,
        handle: JoinHandle<()>,
    }

    impl Drop for TestAdminServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    fn seed_inspect_store(store: &Store) -> Result<(), Box<dyn std::error::Error>> {
        store.memory_set(GLOBAL_SECTOR, "ext-key", "ext-val")?;
        store.conversation_insert("ext-conv", "fake", "ext-sess")?;
        let _ = store.token_create("ext-tok")?;
        Ok(())
    }

    async fn spawn_test_admin_server(
        password: Option<&str>,
    ) -> Result<TestAdminServer, Box<dyn std::error::Error>> {
        let store = Store::open_in_memory()?;
        seed_inspect_store(&store)?;
        let password_hash = password.map(scomp_admin_api::hash_password).transpose()?;
        let admin_state =
            scomp_admin_api::AdminState::new(store, password_hash, std::env::temp_dir())?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, scomp_admin_api::router(admin_state)).await;
        });
        Ok(TestAdminServer { addr, handle })
    }

    async fn post_inspect_json(
        app: &Router,
        req: &InspectRequest,
    ) -> Result<(StatusCode, serde_json::Value), Box<dyn std::error::Error>> {
        let http_req = post_json_req("/api/inspect", serde_json::to_vec(req)?)?;
        let resp = app.clone().oneshot(http_req).await?;
        let status = resp.status();
        let json: serde_json::Value = serde_json::from_str(&read_body_string(resp).await?)?;
        Ok((status, json))
    }

    #[tokio::test]
    async fn inspect_external_admin_api_handles_success_401_and_503() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));
        let server = spawn_test_admin_server(Some("admin-secret")).await?;

        let (ok_status, ok_json) = post_inspect_json(
            &app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: None,
                admin_url: Some(format!("http://{}", server.addr)),
                admin_password: Some("admin-secret".to_owned()),
            },
        )
        .await?;
        assert_eq!(ok_status, StatusCode::OK);
        assert_eq!(ok_json["source"], format!("admin:http://{}", server.addr));
        assert_eq!(ok_json["memory"][0]["key"], "ext-key");
        assert_eq!(ok_json["memory"][0]["content"], "ext-val");
        assert_eq!(ok_json["conversations"][0]["conversation_id"], "ext-conv");
        assert_eq!(ok_json["tokens"][0]["name"], "ext-tok");

        let (unauth_status, unauth_json) = post_inspect_json(
            &app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: None,
                admin_url: Some(format!("http://{}", server.addr)),
                admin_password: Some("wrong-secret".to_owned()),
            },
        )
        .await?;
        assert_eq!(unauth_status, StatusCode::BAD_GATEWAY);
        assert!(
            unauth_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("401")),
            "expected 401 in error message, got: {unauth_json}"
        );

        let unconfigured = spawn_test_admin_server(None).await?;
        let (unavail_status, unavail_json) = post_inspect_json(
            &app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: None,
                admin_url: Some(format!("http://{}", unconfigured.addr)),
                admin_password: Some("any".to_owned()),
            },
        )
        .await?;
        assert_eq!(unavail_status, StatusCode::BAD_GATEWAY);
        assert!(
            unavail_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("503")),
            "expected 503 in error message, got: {unavail_json}"
        );

        Ok(())
    }

    #[tokio::test]
    async fn inspect_external_config_handles_valid_and_missing_toml() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("external.db");
        let store = Store::open(&db_path)?;
        seed_inspect_store(&store)?;

        let config_path = dir.path().join("scomp.toml");
        std::fs::write(&config_path, "database = \"external.db\"\n")?;

        let (ok_status, ok_json) = post_inspect_json(
            &app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: Some(config_path.display().to_string()),
                admin_url: None,
                admin_password: None,
            },
        )
        .await?;
        assert_eq!(ok_status, StatusCode::OK);
        assert_eq!(ok_json["source"], format!("sqlite:{}", db_path.display()));
        assert_eq!(ok_json["memory"][0]["key"], "ext-key");
        assert_eq!(ok_json["conversations"][0]["conversation_id"], "ext-conv");
        assert_eq!(ok_json["tokens"][0]["name"], "ext-tok");

        let missing_path = dir.path().join("missing-scomp.toml");
        let (err_status, err_json) = post_inspect_json(
            &app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: Some(missing_path.display().to_string()),
                admin_url: None,
                admin_password: None,
            },
        )
        .await?;
        assert_eq!(err_status, StatusCode::BAD_REQUEST);
        assert!(
            err_json["error"].as_str().is_some_and(|s| !s.is_empty()),
            "expected error message for missing scomp.toml, got: {err_json}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn status_response_honors_scomp_config_and_workbench_precedence() -> TestResult {
        let dir = tempfile::tempdir()?;
        let env_toml = dir.path().join("env.toml");
        let cfg_toml = dir.path().join("workbench.toml");
        std::fs::write(
            &env_toml,
            "[http]\nbind = \"127.0.0.1:19401\"\n[admin]\nbind = \"127.0.0.1:19402\"\n",
        )?;
        std::fs::write(
            &cfg_toml,
            "[http]\nbind = \"127.0.0.1:19501\"\n[admin]\nbind = \"127.0.0.1:19502\"\n",
        )?;

        let env_str = env_toml.display().to_string();
        let env_with_scomp_config = |key: &str| match key {
            "SCOMP_CONFIG" => Some(env_str.clone()),
            _ => None,
        };

        // 1. Without WorkbenchConfig.config_path, SCOMP_CONFIG drives status URLs and config_path.
        let env_status = build_status_response(
            &WorkbenchConfig::default(),
            SandboxStatus::default(),
            &env_with_scomp_config,
        );
        assert_eq!(env_status.config_path, env_str);
        assert!(env_status.config_exists);
        assert_eq!(env_status.external_mcp_url, "http://127.0.0.1:19401/mcp");
        assert_eq!(env_status.external_admin_url, "http://127.0.0.1:19402");

        // 2. WorkbenchConfig.config_path overrides SCOMP_CONFIG.
        let cfg_config = WorkbenchConfig {
            config_path: Some(cfg_toml.clone()),
            ..WorkbenchConfig::default()
        };
        let cfg_status = build_status_response(
            &cfg_config,
            SandboxStatus::default(),
            &env_with_scomp_config,
        );
        assert_eq!(cfg_status.config_path, cfg_toml.display().to_string());
        assert!(cfg_status.config_exists);
        assert_eq!(cfg_status.external_mcp_url, "http://127.0.0.1:19501/mcp");
        assert_eq!(cfg_status.external_admin_url, "http://127.0.0.1:19502");

        // 3. Explicit WorkbenchConfig URLs override config files, and GET /api/status matches.
        let url_app = router(AppState::new(WorkbenchConfig {
            config_path: Some(cfg_toml.clone()),
            mcp_url: Some("http://127.0.0.1:19601/mcp".to_owned()),
            admin_url: Some("http://127.0.0.1:19602".to_owned()),
            ..WorkbenchConfig::default()
        }));
        let http_resp = url_app.oneshot(get_req("/api/status")?).await?;
        assert_eq!(http_resp.status(), StatusCode::OK);
        let http_status: StatusResponse =
            serde_json::from_str(&read_body_string(http_resp).await?)?;
        assert_eq!(http_status.config_path, cfg_toml.display().to_string());
        assert_eq!(http_status.external_mcp_url, "http://127.0.0.1:19601/mcp");
        assert_eq!(http_status.external_admin_url, "http://127.0.0.1:19602");
        Ok(())
    }

    #[tokio::test]
    async fn host_and_origin_validation_blocks_dns_rebinding_and_csrf() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        for host in [
            "127.0.0.1:8790",
            "localhost:8790",
            "LOCALHOST:8790",
            "[::1]:8790",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/status")
                        .header(HOST, host)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "expected 200 for Host {host}"
            );
        }

        let missing_host = app
            .clone()
            .oneshot(Request::builder().uri("/api/status").body(Body::empty())?)
            .await?;
        assert_eq!(missing_host.status(), StatusCode::FORBIDDEN);

        for bad_host in [
            "evil.example:8790",
            "evil.localhost:8790",
            "127.0.0.1:9999",
            "127.0.0.1",
            "user@127.0.0.1:8790",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/status")
                        .header(HOST, bad_host)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for Host {bad_host}"
            );
        }

        for good_origin in [
            "http://127.0.0.1:8790",
            "http://localhost:8790",
            "http://[::1]:8790",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/mcp/cancel")
                        .header(HOST, DEFAULT_HOST)
                        .header(ORIGIN, good_origin)
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))?,
                )
                .await?;
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "expected 200 for Origin {good_origin}"
            );
        }

        for bad_origin in [
            "http://evil.example",
            "https://127.0.0.1:8790",
            "http://127.0.0.1:3000",
            "null",
            "http://127.0.0.1:8790/extra",
        ] {
            let post_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/mcp/cancel")
                        .header(HOST, DEFAULT_HOST)
                        .header(ORIGIN, bad_origin)
                        .header(CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))?,
                )
                .await?;
            assert_eq!(
                post_resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for POST Origin {bad_origin}"
            );

            let sse_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/events")
                        .header(HOST, DEFAULT_HOST)
                        .header(ORIGIN, bad_origin)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(
                sse_resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for SSE Origin {bad_origin}"
            );
        }

        Ok(())
    }

    #[tokio::test]
    async fn serve_rejects_non_loopback_bind() -> TestResult {
        let cfg = WorkbenchConfig {
            bind: "0.0.0.0:8790".parse()?,
            ..WorkbenchConfig::default()
        };
        let err = serve(cfg)
            .await
            .err()
            .ok_or("expected serve to reject 0.0.0.0 bind")?;
        assert!(
            err.to_string().contains("loopback"),
            "unexpected error for non-loopback bind: {err}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn configured_target_blocks_arbitrary_overrides_and_ssrf() -> TestResult {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("configured.db");
        let store = Store::open(&db_path)?;
        seed_inspect_store(&store)?;
        let configured_toml = dir.path().join("scomp.toml");
        std::fs::write(&configured_toml, "database = \"configured.db\"\n")?;

        let other_toml = dir.path().join("other.toml");
        std::fs::write(&other_toml, "database = \"configured.db\"\n")?;

        let configured_state = AppState::new(WorkbenchConfig {
            config_path: Some(configured_toml.clone()),
            mcp_url: Some("http://127.0.0.1:8787/mcp".to_owned()),
            admin_url: Some("http://127.0.0.1:8788".to_owned()),
            ..WorkbenchConfig::default()
        });
        let configured_app = router(configured_state);

        let (match_status, _) = post_inspect_json(
            &configured_app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: Some(configured_toml.display().to_string()),
                admin_url: None,
                admin_password: None,
            },
        )
        .await?;
        assert_eq!(match_status, StatusCode::OK);

        let (override_cfg_status, override_cfg_json) = post_inspect_json(
            &configured_app,
            &InspectRequest {
                target: TargetMode::External,
                config_path: Some(other_toml.display().to_string()),
                admin_url: None,
                admin_password: None,
            },
        )
        .await?;
        assert_eq!(override_cfg_status, StatusCode::BAD_REQUEST);
        assert!(
            override_cfg_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("config_path override"))
        );

        for (uri, payload) in [
            (
                "/api/mcp/tools",
                serde_json::json!({
                    "transport": "http",
                    "target": "external",
                    "mcp_url": "http://127.0.0.1:9999/mcp"
                }),
            ),
            (
                "/api/mcp/ask",
                serde_json::json!({
                    "transport": "http",
                    "target": "external",
                    "question": "hi",
                    "mcp_url": "http://127.0.0.1:9999/mcp"
                }),
            ),
            (
                "/api/mcp/probe-auth",
                serde_json::json!({
                    "mcp_url": "http://127.0.0.1:9999/mcp"
                }),
            ),
            (
                "/api/scenarios/run",
                serde_json::json!({
                    "scenario": "tools-contract",
                    "target": "external",
                    "mcp_url": "http://127.0.0.1:9999/mcp"
                }),
            ),
            (
                "/api/inspect",
                serde_json::json!({
                    "target": "external",
                    "admin_url": "http://127.0.0.1:9999",
                    "admin_password": "secret"
                }),
            ),
            (
                "/api/conversations/history",
                serde_json::json!({
                    "target": "external",
                    "conversation_id": "conv-1",
                    "mcp_url": "http://127.0.0.1:9999/mcp",
                    "bearer_token": "secret"
                }),
            ),
        ] {
            let resp = configured_app
                .clone()
                .oneshot(post_json_req(uri, serde_json::to_vec(&payload)?)?)
                .await?;
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 override rejection on {uri}"
            );
        }

        let unconfigured_app = router(AppState::new(WorkbenchConfig::default()));
        for (uri, payload) in [
            (
                "/api/mcp/tools",
                serde_json::json!({
                    "transport": "http",
                    "target": "external",
                    "mcp_url": "http://169.254.169.254/latest/meta-data"
                }),
            ),
            (
                "/api/mcp/ask",
                serde_json::json!({
                    "transport": "http",
                    "target": "external",
                    "question": "hi",
                    "mcp_url": "http://evil.example/mcp"
                }),
            ),
            (
                "/api/mcp/probe-auth",
                serde_json::json!({
                    "mcp_url": "http://10.0.0.1:8787/mcp"
                }),
            ),
            (
                "/api/scenarios/run",
                serde_json::json!({
                    "scenario": "tools-contract",
                    "target": "external",
                    "mcp_url": "http://evil.example/mcp"
                }),
            ),
            (
                "/api/inspect",
                serde_json::json!({
                    "target": "external",
                    "admin_url": "http://169.254.169.254",
                    "admin_password": "secret"
                }),
            ),
            (
                "/api/conversations/history",
                serde_json::json!({
                    "target": "external",
                    "conversation_id": "conv-1",
                    "mcp_url": "http://169.254.169.254/mcp",
                    "bearer_token": "secret"
                }),
            ),
        ] {
            let resp = unconfigured_app
                .clone()
                .oneshot(post_json_req(uri, serde_json::to_vec(&payload)?)?)
                .await?;
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 non-loopback SSRF rejection on {uri}"
            );
        }

        Ok(())
    }

    #[tokio::test]
    async fn ask_rejects_duplicate_request_id_and_cleans_up_on_drop() -> TestResult {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let stalled_addr = listener.local_addr()?;
        let shutdown = CancellationToken::new();
        let shutdown_clone = shutdown.clone();
        let accept_task = tokio::spawn(async move {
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

        let state = AppState::new(WorkbenchConfig::default());
        let app = router(state.clone());

        let first_req = post_json_req(
            "/api/mcp/ask",
            serde_json::to_vec(&serde_json::json!({
                "request_id": "dup-id",
                "transport": "http",
                "target": "external",
                "mcp_url": format!("http://{stalled_addr}/mcp"),
                "question": "hello"
            }))?,
        )?;

        let first_fut = app.clone().oneshot(first_req);
        let mut first_handle = tokio::spawn(first_fut);

        let registered_token = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(tok) = lock_in_flight(&state.in_flight).get("dup-id").cloned() {
                    return tok;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;

        let dup_req = post_json_req(
            "/api/mcp/ask",
            serde_json::to_vec(&serde_json::json!({
                "request_id": "dup-id",
                "transport": "http",
                "target": "external",
                "mcp_url": format!("http://{stalled_addr}/mcp"),
                "question": "hello again"
            }))?,
        )?;
        let dup_resp = app.oneshot(dup_req).await?;
        assert_eq!(dup_resp.status(), StatusCode::CONFLICT);
        let dup_json: serde_json::Value = serde_json::from_str(&read_body_string(dup_resp).await?)?;
        assert!(
            dup_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("already in flight"))
        );

        first_handle.abort();
        let _ = (&mut first_handle).await;

        assert!(registered_token.is_cancelled());
        assert!(
            !lock_in_flight(&state.in_flight).contains_key("dup-id"),
            "in_flight entry should be cleaned up when handler future drops"
        );

        shutdown.cancel();
        let _ = accept_task.await;
        Ok(())
    }

    struct MockHistoryServer {
        addr: SocketAddr,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockHistoryServer {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn spawn_mock_mcp_history_server(
        expected_token: &'static str,
        mode: &'static str,
    ) -> Result<MockHistoryServer, Box<dyn std::error::Error>> {
        let app = Router::new().route(
            "/conversations/{id}/history",
            get(
                move |headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>| async move {
                    let authorized = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .is_some_and(|token| token == expected_token);
                    if !authorized {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({ "error": "unauthorized" })),
                        );
                    }
                    if mode == "unsupported" {
                        return (
                            StatusCode::NOT_IMPLEMENTED,
                            Json(serde_json::json!({
                                "error": "harness does not support session/load"
                            })),
                        );
                    }
                    if id != "ext-conv" {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({ "error": "conversation not found" })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "conversation_id": "ext-conv",
                            "harness": "fake",
                            "session_id": "ext-sess",
                            "items": [
                                { "kind": "message", "role": "user", "text": "hello" },
                                { "kind": "message", "role": "assistant", "text": "hi there" }
                            ]
                        })),
                    )
                },
            ),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(MockHistoryServer { addr, handle })
    }

    #[test]
    fn validate_conversation_id_enforces_charset_and_length() {
        assert!(validate_conversation_id("conv-1_ABC").is_ok());
        assert!(validate_conversation_id(&"a".repeat(128)).is_ok());

        for bad in [
            "",
            "   ",
            "../secret",
            "conv/1",
            "conv?x=1",
            "conv#frag",
            "conv 1",
            "conv.1",
            &"a".repeat(129),
        ] {
            assert!(
                validate_conversation_id(bad).is_err(),
                "expected validate_conversation_id to reject {bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn conversation_history_handles_200_501_404_and_400() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        // 200 OK with replayed items and trailing /mcp stripped.
        let ok_server = spawn_mock_mcp_history_server("expected-token", "ok").await?;

        let ok_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "ext-conv",
                    "mcp_url": format!("http://{}/mcp", ok_server.addr),
                    "bearer_token": "expected-token"
                }))?,
            )?)
            .await?;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_json: serde_json::Value = serde_json::from_str(&read_body_string(ok_resp).await?)?;
        assert_eq!(ok_json["conversation_id"], "ext-conv");
        assert_eq!(ok_json["harness"], "fake");
        assert_eq!(ok_json["session_id"], "ext-sess");
        assert_eq!(ok_json["items"].as_array().map(Vec::len), Some(2));
        assert_eq!(ok_json["items"][0]["role"], "user");
        assert_eq!(ok_json["items"][0]["text"], "hello");
        assert_eq!(ok_json["items"][1]["role"], "assistant");
        assert_eq!(ok_json["items"][1]["text"], "hi there");

        // 200 OK with trailing /mcp/ also stripped cleanly.
        let ok_slash_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "ext-conv",
                    "mcp_url": format!("http://{}/mcp/", ok_server.addr),
                    "bearer_token": "expected-token"
                }))?,
            )?)
            .await?;
        assert_eq!(ok_slash_resp.status(), StatusCode::OK);

        // 401 Unauthorized with wrong bearer_token.
        let bad_token_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "ext-conv",
                    "mcp_url": format!("http://{}/mcp", ok_server.addr),
                    "bearer_token": "wrong-token"
                }))?,
            )?)
            .await?;
        assert_eq!(bad_token_resp.status(), StatusCode::UNAUTHORIZED);

        // 404 Not Found for unknown conversation.
        let missing_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "does-not-exist",
                    "mcp_url": format!("http://{}/mcp", ok_server.addr),
                    "bearer_token": "expected-token"
                }))?,
            )?)
            .await?;
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);

        // 501 Not Implemented when harness returns LoadUnsupported.
        let unsupported_server =
            spawn_mock_mcp_history_server("expected-token", "unsupported").await?;
        let unsupp_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "ext-conv",
                    "mcp_url": format!("http://{}/mcp", unsupported_server.addr),
                    "bearer_token": "expected-token"
                }))?,
            )?)
            .await?;
        assert_eq!(unsupp_resp.status(), StatusCode::NOT_IMPLEMENTED);
        let unsupp_json: serde_json::Value =
            serde_json::from_str(&read_body_string(unsupp_resp).await?)?;
        assert!(
            unsupp_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("session/load"))
        );

        // 400 Bad Request on invalid conversation_id.
        let invalid_id_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "../secret",
                    "mcp_url": format!("http://{}/mcp", ok_server.addr),
                    "bearer_token": "expected-token"
                }))?,
            )?)
            .await?;
        assert_eq!(invalid_id_resp.status(), StatusCode::BAD_REQUEST);

        // 400 Bad Request when external bearer_token is missing.
        let no_token_resp = app
            .clone()
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "external",
                    "conversation_id": "ext-conv",
                    "mcp_url": format!("http://{}/mcp", ok_server.addr)
                }))?,
            )?)
            .await?;
        assert_eq!(no_token_resp.status(), StatusCode::BAD_REQUEST);

        // 400 Bad Request when sandbox is not running.
        let stopped_sb_resp = app
            .oneshot(post_json_req(
                "/api/conversations/history",
                serde_json::to_vec(&serde_json::json!({
                    "target": "sandbox",
                    "conversation_id": "ext-conv"
                }))?,
            )?)
            .await?;
        assert_eq!(stopped_sb_resp.status(), StatusCode::BAD_REQUEST);
        let stopped_json: serde_json::Value =
            serde_json::from_str(&read_body_string(stopped_sb_resp).await?)?;
        assert!(
            stopped_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("sandbox is not running"))
        );

        Ok(())
    }
}
