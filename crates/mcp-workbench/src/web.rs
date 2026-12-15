//! Axum dev web server, REST API, and SSE progress stream.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use scomp_core::config;
use tokio::sync::{Mutex, broadcast};
use tokio_stream::StreamExt as _;
use tokio_util::sync::CancellationToken;

use crate::mcp_client;
use crate::model::{
    AskRequest, AskResponse, AuthProbeRequest, AuthProbeResponse, CancelRequest,
    CreateTokenRequest, InspectRequest, InspectResponse, RevokeTokenRequest, RevokeTokenResponse,
    RunScenarioRequest, SandboxOptions, SandboxStatus, ScenarioReport, StatusResponse, TargetMode,
    TokenActionResponse, ToolsListRequest, ToolsListResponse, TransportMode, WorkbenchConfig,
    WorkbenchError, WorkbenchEvent,
};
use crate::sandbox::{
    SandboxManager, inspect_admin_api, inspect_external_config, inspect_store, resolve_fake_agent,
    resolve_scomp_core,
};
use crate::scenarios::{self, ScenarioContext};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const STYLE_CSS: &str = include_str!("../static/style.css");

const DEFAULT_EXTERNAL_MCP_URL: &str = "http://127.0.0.1:8787/mcp";
const DEFAULT_EXTERNAL_ADMIN_URL: &str = "http://127.0.0.1:8788";
const DEFAULT_CONFIG_FILE: &str = "scomp.toml";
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
        .route("/app.js", get(serve_app_js))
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
        .with_state(state)
}

/// Starts the dev-only workbench HTTP server and blocks until `Ctrl+C`.
///
/// # Errors
///
/// Returns [`WorkbenchError`] if auto-starting the sandbox, binding the TCP listener, or serving
/// HTTP fails.
pub async fn serve(config: WorkbenchConfig) -> Result<(), WorkbenchError> {
    let state = AppState::new(config.clone());

    if config.auto_start_sandbox {
        let fake_bin = resolve_fake_agent(&config).ok_or_else(|| {
            WorkbenchError::Sandbox(
                "fake-acp-agent binary not found; build scomp-e2e or set SCOMP_WORKBENCH_FAKE_AGENT"
                    .to_owned(),
            )
        })?;
        let status = state
            .sandbox
            .start(&fake_bin, SandboxOptions::default())
            .await?;
        let _ = state.events_tx.send(WorkbenchEvent::SandboxChanged(status));
    }

    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    let local_addr = listener.local_addr()?;
    tracing::info!("MCP Client Simulator listening on http://{local_addr}/");

    let sandbox_for_shutdown = Arc::clone(&state.sandbox);
    let shutdown_token = state.shutdown.clone();
    let serve_result = axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal(shutdown_token))
        .await;

    let _ = sandbox_for_shutdown.stop().await;
    serve_result.map_err(WorkbenchError::from)
}

async fn shutdown_signal(shutdown: CancellationToken) {
    let _ = tokio::signal::ctrl_c().await;
    shutdown.cancel();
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
            WorkbenchError::Cancelled => StatusCode::CONFLICT,
            WorkbenchError::Mcp(_) | WorkbenchError::Http(_) => StatusCode::BAD_GATEWAY,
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

async fn serve_app_js() -> Response {
    static_asset_response("application/javascript; charset=utf-8", APP_JS)
}

async fn serve_style_css() -> Response {
    static_asset_response("text/css; charset=utf-8", STYLE_CSS)
}

async fn handle_status(State(state): State<AppState>) -> Json<StatusResponse> {
    let config_path = state
        .config
        .config_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
    let config_exists = config_path.is_file();

    let loaded_cfg = config::load(Some(&config_path), &|key| std::env::var(key).ok()).ok();

    let external_mcp_url = state
        .config
        .mcp_url
        .clone()
        .or_else(|| {
            loaded_cfg
                .as_ref()
                .map(|cfg| format!("http://{}/mcp", cfg.http.bind))
        })
        .unwrap_or_else(|| DEFAULT_EXTERNAL_MCP_URL.to_owned());

    let external_admin_url = state
        .config
        .admin_url
        .clone()
        .or_else(|| {
            loaded_cfg
                .as_ref()
                .map(|cfg| format!("http://{}", cfg.admin.bind))
        })
        .unwrap_or_else(|| DEFAULT_EXTERNAL_ADMIN_URL.to_owned());

    let sandbox = state.sandbox.status().await;

    Json(StatusResponse {
        workbench_bind: state.config.bind.to_string(),
        external_mcp_url,
        external_admin_url,
        config_path: config_path.display().to_string(),
        config_exists,
        fake_agent_available: resolve_fake_agent(&state.config).is_some(),
        scomp_core_available: resolve_scomp_core(&state.config).is_some(),
        sandbox,
    })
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
    let fake_bin = resolve_fake_agent(&state.config).ok_or_else(|| {
        WorkbenchError::Sandbox(
            "fake-acp-agent binary not found; build scomp-e2e or set SCOMP_WORKBENCH_FAKE_AGENT"
                .to_owned(),
        )
    })?;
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
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("workbench-dev");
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

async fn handle_mcp_tools(
    State(state): State<AppState>,
    Json(req): Json<ToolsListRequest>,
) -> Result<Json<ToolsListResponse>, ApiError> {
    let tools = match req.transport {
        TransportMode::Http => {
            let mcp_url = resolve_mcp_url(
                &state,
                req.target,
                req.mcp_url.as_deref(),
                req.config_path.as_deref(),
            )
            .await?;
            mcp_client::list_tools_http(&mcp_url, req.bearer_token.as_deref()).await?
        }
        TransportMode::Stdio => {
            let scomp_core_bin = resolve_scomp_core(&state.config).ok_or_else(|| {
                WorkbenchError::Config(
                    "scomp-core binary not found; build scomp-core or set SCOMP_WORKBENCH_SCOMP_CORE"
                        .to_owned(),
                )
            })?;
            let config_path =
                resolve_stdio_config_path(&state, req.target, req.config_path.as_deref()).await?;
            mcp_client::list_tools_stdio(&scomp_core_bin, &config_path).await?
        }
    };
    Ok(Json(ToolsListResponse { tools }))
}

async fn handle_mcp_ask(
    State(state): State<AppState>,
    Json(req): Json<AskRequest>,
) -> Result<Json<AskResponse>, ApiError> {
    if req.question.trim().is_empty() {
        return Err(WorkbenchError::InvalidInput("question must not be empty".to_owned()).into());
    }

    let request_id = req
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(next_request_id, ToOwned::to_owned);

    let cancel_token = CancellationToken::new();
    {
        let mut guard = state.in_flight.lock().await;
        guard.insert(request_id.clone(), cancel_token.clone());
    }

    let timeout = req.timeout_secs.map(Duration::from_secs);
    let outcome = match req.transport {
        TransportMode::Http => {
            match resolve_mcp_url(
                &state,
                req.target,
                req.mcp_url.as_deref(),
                req.config_path.as_deref(),
            )
            .await
            {
                Ok(mcp_url) => {
                    mcp_client::ask_http(
                        &mcp_url,
                        req.bearer_token.as_deref(),
                        &request_id,
                        &req.question,
                        req.conversation_id.as_deref(),
                        timeout,
                        Some(cancel_token),
                        Some(state.events_tx.clone()),
                    )
                    .await
                }
                Err(err) => Err(err),
            }
        }
        TransportMode::Stdio => {
            match (
                resolve_scomp_core(&state.config).ok_or_else(|| {
                    WorkbenchError::Config(
                        "scomp-core binary not found; build scomp-core or set SCOMP_WORKBENCH_SCOMP_CORE"
                            .to_owned(),
                    )
                }),
                resolve_stdio_config_path(&state, req.target, req.config_path.as_deref()).await,
            ) {
                (Ok(scomp_core_bin), Ok(config_path)) => {
                    mcp_client::ask_stdio(
                        &scomp_core_bin,
                        &config_path,
                        &request_id,
                        &req.question,
                        req.conversation_id.as_deref(),
                        timeout,
                        Some(cancel_token),
                        Some(state.events_tx.clone()),
                    )
                    .await
                }
                (Err(err), _) | (_, Err(err)) => Err(err),
            }
        }
    };

    {
        let mut guard = state.in_flight.lock().await;
        guard.remove(&request_id);
    }

    Ok(Json(outcome?))
}

async fn handle_mcp_cancel(
    State(state): State<AppState>,
    Json(req): Json<CancelRequest>,
) -> Json<serde_json::Value> {
    let mut guard = state.in_flight.lock().await;
    let cancelled_count = if let Some(id) = req
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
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
    Json(req): Json<AuthProbeRequest>,
) -> Result<Json<AuthProbeResponse>, ApiError> {
    let resp = mcp_client::probe_http_auth(&req).await?;
    Ok(Json(resp))
}

async fn handle_scenarios_run(
    State(state): State<AppState>,
    Json(req): Json<RunScenarioRequest>,
) -> Json<Vec<ScenarioReport>> {
    let config_path = req
        .config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| state.config.config_path.clone());

    let mcp_url = req
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| state.config.mcp_url.clone());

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
    Json(reports)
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
                );
                inspect_admin_api(&admin_url, password).await?
            } else {
                let config_path = req
                    .config_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| state.config.config_path.clone());
                inspect_external_config(config_path.as_deref())?
            }
        }
    };
    Ok(Json(resp))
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
            if let Some(url) = explicit_url.map(str::trim).filter(|s| !s.is_empty()) {
                return Ok(url.to_owned());
            }
            if let Some(url) = &state.config.mcp_url {
                return Ok(url.clone());
            }
            let cfg_path = explicit_config
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| state.config.config_path.clone());
            let cfg = config::load(cfg_path.as_deref(), &|key| std::env::var(key).ok())
                .map_err(|err| WorkbenchError::Config(err.to_string()))?;
            Ok(format!("http://{}/mcp", cfg.http.bind))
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
            let candidate = explicit_config
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| state.config.config_path.clone())
                .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
            if candidate.is_file() {
                Ok(candidate)
            } else {
                Err(WorkbenchError::Config(format!(
                    "config file not found: {}",
                    candidate.display()
                )))
            }
        }
    }
}

fn resolve_external_admin_url(
    state: &AppState,
    explicit_admin_url: Option<&str>,
    explicit_config: Option<&str>,
) -> String {
    if let Some(url) = explicit_admin_url.map(str::trim).filter(|s| !s.is_empty()) {
        return url.to_owned();
    }
    if let Some(url) = &state.config.admin_url {
        return url.clone();
    }
    let cfg_path = explicit_config
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .or(state.config.config_path.as_deref());
    if let Ok(cfg) = config::load(cfg_path, &|key| std::env::var(key).ok()) {
        return format!("http://{}", cfg.admin.bind);
    }
    DEFAULT_EXTERNAL_ADMIN_URL.to_owned()
}

fn next_request_id() -> String {
    let seq = NEXT_REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("req-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt as _;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    async fn read_body_string(response: Response) -> Result<String, Box<dyn std::error::Error>> {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok(String::from_utf8(bytes.to_vec())?)
    }

    #[tokio::test]
    async fn static_assets_serve_with_expected_headers() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        for (path, expected_ct, expected_snippet) in [
            ("/", "text/html", "Scomp Core"),
            ("/app.js", "javascript", "use strict"),
            ("/style.css", "text/css", ":root"),
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty())?)
                .await?;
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

        let index_resp = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty())?)
            .await?;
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
            index_body.contains(r#"<script src="/app.js"></script>"#),
            "GET / missing external /app.js script tag"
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

        let js_resp = app
            .oneshot(Request::builder().uri("/app.js").body(Body::empty())?)
            .await?;
        assert_eq!(js_resp.status(), StatusCode::OK);
        let js_body = read_body_string(js_resp).await?;
        assert!(
            !js_body.contains("innerHTML"),
            "GET /app.js must not use innerHTML"
        );

        Ok(())
    }

    #[tokio::test]
    async fn status_endpoint_reports_idle_sandbox_and_defaults() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));
        let resp = app
            .oneshot(Request::builder().uri("/api/status").body(Body::empty())?)
            .await?;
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

        let ask_req = Request::builder()
            .method("POST")
            .uri("/api/mcp/ask")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&serde_json::json!({
                "transport": "http",
                "target": "sandbox",
                "question": "   "
            }))?))?;
        let ask_resp = app.clone().oneshot(ask_req).await?;
        assert_eq!(ask_resp.status(), StatusCode::BAD_REQUEST);
        let ask_json: serde_json::Value = serde_json::from_str(&read_body_string(ask_resp).await?)?;
        assert!(
            ask_json["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("question must not be empty"))
        );

        let inspect_req = Request::builder()
            .method("POST")
            .uri("/api/inspect")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&serde_json::json!({
                "target": "sandbox"
            }))?))?;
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
            let mut guard = state.in_flight.lock().await;
            guard.insert("req-a".to_owned(), tok1.clone());
            guard.insert("req-b".to_owned(), tok2.clone());
        }

        let app = router(state.clone());
        let cancel_one = Request::builder()
            .method("POST")
            .uri("/api/mcp/cancel")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"request_id":"req-a"}"#))?;
        let resp1 = app.clone().oneshot(cancel_one).await?;
        assert_eq!(resp1.status(), StatusCode::OK);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());

        let cancel_all = Request::builder()
            .method("POST")
            .uri("/api/mcp/cancel")
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{}"#))?;
        let resp2 = app.oneshot(cancel_all).await?;
        assert_eq!(resp2.status(), StatusCode::OK);
        assert!(tok2.is_cancelled());
        assert!(state.in_flight.lock().await.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn scenarios_js_matches_requires_sandbox_and_gating_hooks() -> TestResult {
        let app = router(AppState::new(WorkbenchConfig::default()));

        let js_resp = app
            .clone()
            .oneshot(Request::builder().uri("/app.js").body(Body::empty())?)
            .await?;
        assert_eq!(js_resp.status(), StatusCode::OK);
        let js_body = read_body_string(js_resp).await?;

        for id in crate::model::ScenarioId::all() {
            let id_needle = format!(r#"id: "{}""#, id.as_str());
            let entry_line = js_body
                .lines()
                .find(|line| line.contains(&id_needle))
                .ok_or_else(|| {
                    format!("GET /app.js missing SCENARIOS entry for {}", id.as_str())
                })?;
            let expected_flag = format!("requiresSandbox: {}", id.requires_sandbox());
            assert!(
                entry_line.contains(&expected_flag),
                "GET /app.js entry for {} should contain `{expected_flag}`, got: {entry_line}",
                id.as_str()
            );
        }

        for hook in ["scenarioRunMode", "Running...", "Fake Agent only"] {
            assert!(
                js_body.contains(hook),
                "GET /app.js missing scenario run-gating hook: {hook}"
            );
        }
        assert!(
            !js_body.contains("innerHTML"),
            "GET /app.js must not use innerHTML"
        );

        let css_resp = app
            .oneshot(Request::builder().uri("/style.css").body(Body::empty())?)
            .await?;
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
}
