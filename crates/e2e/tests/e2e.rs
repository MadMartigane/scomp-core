//! End-to-end tests: the real `scomp-core` against the deterministic fake ACP agent.
#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use reqwest::Method;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities,
    ClientConfig, CreateTaskResult, ErrorCode, GetTaskParams, Implementation, ProtocolVersion,
    TaskPayload, TaskStatus, Tool,
};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{
    ClientHandler, ClientLifecycleMode, RoleClient, ServiceError, serve_client_with_lifecycle,
};
use scomp_core::config::{self, Config};
use scomp_core::{Running, start_serve};
use scomp_storage::Store;
use tempfile::TempDir;

const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_fake-acp-agent");
const SCOMP_CORE: &str = env!("CARGO_BIN_EXE_scomp-core-e2e");
const LIST_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"scomp-e2e-probe","version":"0.1.0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;

/// The 8 MCP tools exposed by the merged assistant + memory routers, sorted by name and
/// paired with their verbatim descriptions. Shared contract pin for the stdio and HTTP
/// `tools/list` tests.
const EXPECTED_TOOLS: [(&str, &str); 8] = [
    (
        "ask_assistant",
        "Ask the user's technical coding and operations assistant for repository questions, code inspection, debugging help, architecture discussions, or system operations. Call this in priority whenever the user asks about a personal project, code, a repository, or system operations outside a formal build workflow. For framing a new feature, refactor, or bug fix, call clarify first; for end-to-end implementation after approval, call ship. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation.",
    ),
    (
        "clarify",
        "Frame and refine a new feature, task, refactor, or bug fix before planning or coding. Runs parallel read-only exploration across the codebase, dependencies, docs, and project memory first instead of guessing or interrogating the user, then produces a single structured alignment brief (Goal, Scope, Approach, Validation, Decisions, Hypotheses, and minimal Open questions) and stops for user validation without modifying files or branches. Call this in priority whenever the user introduces a coding change to build or wants to clarify scope before implementation; pass the returned conversation_id to iterate on the brief, then hand off to ship once the user validates it.",
    ),
    (
        "forget",
        "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context.",
    ),
    (
        "guide",
        "Return the global workflow guide for using these tools together, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory.",
    ),
    (
        "note",
        "Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session. Prefer lowercase <scope>.<name> snake_case keys (e.g. identity.*, preferences.*, project.*, workflow.*), and call search first to reuse an existing key before inventing a new one. Canonical context keys: identity.assistant_name, identity.user_name, preferences.language, preferences.style.",
    ),
    (
        "recall",
        "Retrieve a durable fact, decision, or preference from the user's canonical shared memory by exact key. Shared across all of the user's agents and persisted across restarts. Call this BEFORE guessing or re-asking whenever a known key may hold prior context — prefer this over local or session-only memory.",
    ),
    (
        "search",
        "Browse keys stored in the user's canonical shared memory, optionally filtered by key prefix, to discover existing context shared across all of the user's agents and surviving restarts. Call this FIRST at the start of a task or when you don't know the exact key, before relying on local memory or asking the user to repeat themselves.",
    ),
    (
        "ship",
        "Execute a validated clarify brief or explicitly approved coding task end-to-end without intermediate approval gates. Automatically creates a dedicated feature branch from develop (leaving develop and main untouched) and runs a full autonomous delivery pipeline: technical specification with strict file whitelists, parallel implementation waves, independent code review and fix cycles, automated local validation (lint, tests, build), and a final brief-alignment audit, returning a concise report ready for a PR. Call this in priority once the user validates a brief or gives explicit go-ahead to implement, passing the clarify conversation_id when available; if the scope is not yet framed or approved, call clarify first.",
    ),
];

async fn within<F: Future<Output = ()>>(test: F) {
    assert!(
        tokio::time::timeout(TEST_TIMEOUT, test).await.is_ok(),
        "test exceeded {TEST_TIMEOUT:?}"
    );
}

struct TestEnv {
    dir: TempDir,
}

impl TestEnv {
    fn new(turn_timeout_secs: u64, permission_default: &str, fake_args: &[&str]) -> Self {
        Self::with_options(turn_timeout_secs, permission_default, fake_args, &[], None)
    }

    fn with_options(
        turn_timeout_secs: u64,
        permission_default: &str,
        fake_args: &[&str],
        allowed_origins: &[&str],
        admin_password_hash: Option<&str>,
    ) -> Self {
        Self::with_extra_toml(
            turn_timeout_secs,
            permission_default,
            fake_args,
            allowed_origins,
            admin_password_hash,
            "",
        )
    }

    fn with_extra_toml(
        turn_timeout_secs: u64,
        permission_default: &str,
        fake_args: &[&str],
        allowed_origins: &[&str],
        admin_password_hash: Option<&str>,
        extra_toml: &str,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assistant")).unwrap();
        std::fs::write(dir.path().join("assistant/AGENTS.md"), "test assistant").unwrap();
        let origins = allowed_origins
            .iter()
            .map(|origin| format!("{origin:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let password_line = match admin_password_hash {
            Some(hash) => format!("password_hash = {hash:?}\n"),
            None => String::new(),
        };
        let text = format!(
            r#"database = "scomp.db"

[assistant]
workdir = "assistant"
turn_timeout_secs = {turn_timeout_secs}
permission_default = "{permission_default}"

[http]
bind = "127.0.0.1:0"
allowed_origins = [{origins}]

[admin]
bind = "127.0.0.1:0"
{password_line}{extra_toml}"#
        );
        std::fs::write(dir.path().join("scomp.toml"), text).unwrap();
        let store = scomp_storage::Store::open(&dir.path().join("scomp.db")).unwrap();
        store
            .harness_create(
                "fake",
                &scomp_storage::HarnessInput {
                    command: FAKE_AGENT.to_owned(),
                    args: fake_args.iter().map(|arg| (*arg).to_owned()).collect(),
                    env: std::collections::BTreeMap::new(),
                    model: None,
                    enabled: true,
                    workdir: None,
                    turn_timeout_secs: None,
                    permission_default: None,
                    capabilities: scomp_storage::HarnessCapabilities::default(),
                    health_check: scomp_storage::HarnessHealthCheck::default(),
                },
            )
            .unwrap();
        let mut cfg = store.router_config_get().unwrap();
        cfg.default_harness = Some("fake".to_owned());
        store
            .router_config_update(&scomp_storage::RouterConfigInput {
                strategy: cfg.strategy,
                default_harness: cfg.default_harness,
                allow_conversation_reroute: cfg.allow_conversation_reroute,
                classifier: cfg.classifier,
                audit: cfg.audit,
            })
            .unwrap();
        Self { dir }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.path().join("scomp.toml")
    }

    fn config(&self) -> Config {
        config::load(Some(&self.config_path()), &|_| None).unwrap()
    }

    fn store(&self) -> Store {
        Store::open(&self.dir.path().join("scomp.db")).unwrap()
    }
}

#[derive(Clone, Default)]
struct ProgressCounter {
    count: Arc<AtomicUsize>,
    messages: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ProgressCounter {
    fn messages(&self) -> Vec<String> {
        self.messages.lock().unwrap().clone()
    }

    fn record_status(&self, message: &str) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.messages.lock().unwrap().push(message.to_owned());
    }
}

impl ClientHandler for ProgressCounter {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_tasks().build(),
            Implementation::new("scomp-e2e", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(ProtocolVersion::V_2026_07_28)
    }
}

#[derive(Clone, Default)]
struct PlainClient;

impl ClientHandler for PlainClient {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("scomp-e2e-plain", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(ProtocolVersion::V_2026_07_28)
    }
}

type Client = RunningService<RoleClient, ProgressCounter>;

async fn http_client(running: &Running, secret: &str, progress: &ProgressCounter) -> Client {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", running.mcp_addr))
            .auth_header(secret),
    );
    serve_client_with_lifecycle(
        progress.clone(),
        transport,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap()
}

async fn plain_http_client(
    running: &Running,
    secret: &str,
) -> RunningService<RoleClient, PlainClient> {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", running.mcp_addr))
            .auth_header(secret),
    );
    serve_client_with_lifecycle(
        PlainClient,
        transport,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap()
}

/// `CallToolRequestParams` for one of the ACP prompt tools (`ask_assistant`, `clarify`, `ship`),
/// which share the `{question, conversation_id?}` input shape.
fn acp_tool_params(
    name: &'static str,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolRequestParams {
    let mut arguments = serde_json::json!({ "question": question });
    if let Some(id) = conversation_id {
        arguments["conversation_id"] = id.into();
    }
    CallToolRequestParams::new(name).with_arguments(arguments.as_object().cloned().unwrap())
}

fn ask_params(question: &str, conversation_id: Option<&str>) -> CallToolRequestParams {
    acp_tool_params("ask_assistant", question, conversation_id)
}

async fn start_ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    question: &str,
    conversation_id: Option<&str>,
) -> (String, CreateTaskResult) {
    let create = match client
        .peer()
        .call_tool_once(ask_params(question, conversation_id))
        .await
        .unwrap()
    {
        CallToolResponse::Task(create) => Some(create),
        _ => None,
    }
    .unwrap();
    (create.task.task_id.clone(), create)
}

async fn poll_task_to_terminal(
    client: &RunningService<RoleClient, impl ClientHandler>,
    task_id: &str,
    poll_interval_ms: Option<u64>,
    progress: Option<&ProgressCounter>,
) -> rmcp::model::DetailedTask {
    let interval = Duration::from_millis(poll_interval_ms.unwrap_or(50).clamp(10, 100));
    let mut last_status: Option<String> = None;
    loop {
        let info = client
            .peer()
            .get_task(GetTaskParams::new(task_id.to_owned()))
            .await
            .unwrap();
        if let Some(msg) = info.task.task.status_message.as_deref()
            && !msg.is_empty()
            && last_status.as_deref() != Some(msg)
        {
            last_status = Some(msg.to_owned());
            if let Some(counter) = progress {
                counter.record_status(msg);
            }
        }
        if info.task.status().is_terminal() {
            return info.task;
        }
        tokio::time::sleep(interval).await;
    }
}

fn result_from_task(task: rmcp::model::DetailedTask) -> CallToolResult {
    let result = match task.payload {
        TaskPayload::Completed { result } => Some(result),
        _ => None,
    }
    .unwrap();
    serde_json::from_value(serde_json::Value::Object(result)).unwrap()
}

async fn finish_ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    task_id: &str,
    poll_interval_ms: Option<u64>,
) -> CallToolResult {
    result_from_task(poll_task_to_terminal(client, task_id, poll_interval_ms, None).await)
}

async fn acp_call(
    client: &RunningService<RoleClient, impl ClientHandler>,
    name: &'static str,
    question: &str,
    conversation_id: Option<&str>,
    progress: Option<&ProgressCounter>,
) -> CallToolResult {
    match client
        .peer()
        .call_tool_once(acp_tool_params(name, question, conversation_id))
        .await
        .unwrap()
    {
        CallToolResponse::Complete(result) => Some(result),
        CallToolResponse::Task(create) => Some(result_from_task(
            poll_task_to_terminal(
                client,
                &create.task.task_id,
                create.task.poll_interval_ms,
                progress,
            )
            .await,
        )),
        _ => None,
    }
    .unwrap()
}

async fn ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolResult {
    acp_call(client, "ask_assistant", question, conversation_id, None).await
}

async fn ask_with_progress(
    client: &RunningService<RoleClient, impl ClientHandler>,
    progress: &ProgressCounter,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolResult {
    acp_call(
        client,
        "ask_assistant",
        question,
        conversation_id,
        Some(progress),
    )
    .await
}

/// `(answer, conversation_id)` of a successful result.
fn answer_of(result: &CallToolResult) -> (String, String) {
    assert_ne!(result.is_error, Some(true), "unexpected error: {result:?}");
    let structured = result.structured_content.as_ref().unwrap();
    let field = |name: &str| structured[name].as_str().unwrap().to_owned();
    (field("answer"), field("conversation_id"))
}

fn error_text(result: &CallToolResult) -> String {
    assert_eq!(result.is_error, Some(true), "expected an error: {result:?}");
    result.content[0].as_text().unwrap().text.clone()
}

fn is_conversation_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn session_id_of(answer: &str, resumed: bool) -> String {
    let rest = answer.strip_prefix("session ").unwrap();
    let (session, tail) = rest.split_once(' ').unwrap();
    assert_eq!(tail, format!("resumed={resumed} cancelled=0"));
    session.to_owned()
}

/// Asserts that `tools` lists exactly the 8 expected tools, sorted by name, each advertising
/// its verbatim description from `EXPECTED_TOOLS`.
fn assert_expected_tools(tools: &[Tool]) {
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
    names.sort();
    assert_eq!(names, EXPECTED_TOOLS.map(|(name, _)| name));

    let descriptions: std::collections::BTreeMap<_, _> = tools
        .iter()
        .map(|tool| (tool.name.as_ref(), tool.description.as_deref()))
        .collect();
    for (name, description) in EXPECTED_TOOLS {
        assert_eq!(
            descriptions.get(name).copied().flatten(),
            Some(description),
            "tool {name} must advertise its verbatim description"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_lists_assistant_and_memory_tools_and_resumes() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let mut command = tokio::process::Command::new(SCOMP_CORE);
        command.arg("stdio").arg("--config").arg(env.config_path());
        for (name, _) in std::env::vars() {
            if name.starts_with("SCOMP_") {
                command.env_remove(name);
            }
        }
        let client = serve_client_with_lifecycle(
            ProgressCounter::default(),
            TokioChildProcess::new(command).unwrap(),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert_expected_tools(&tools);

        // Direct MCP memory procedures work without going through ask_assistant.
        let mut set_args = serde_json::Map::new();
        set_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        set_args.insert("content".to_owned(), serde_json::json!("en"));
        let set_res = client
            .call_tool(CallToolRequestParams::new("note").with_arguments(set_args))
            .await
            .unwrap();
        assert_ne!(set_res.is_error, Some(true));

        let mut get_args = serde_json::Map::new();
        get_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        let get_res = client
            .call_tool(CallToolRequestParams::new("recall").with_arguments(get_args))
            .await
            .unwrap();
        assert_ne!(get_res.is_error, Some(true));
        let get_json = get_res.structured_content.unwrap();
        assert_eq!(get_json["content"], "en");

        let list_res = client
            .call_tool(CallToolRequestParams::new("search"))
            .await
            .unwrap();
        assert_ne!(list_res.is_error, Some(true));
        let list_json = list_res.structured_content.unwrap();
        assert_eq!(list_json["entries"][0]["key"], "prefs/lang");

        let mut del_args = serde_json::Map::new();
        del_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        let del_res = client
            .call_tool(CallToolRequestParams::new("forget").with_arguments(del_args))
            .await
            .unwrap();
        assert_ne!(del_res.is_error, Some(true));
        assert_eq!(del_res.structured_content.unwrap()["deleted"], true);

        let (answer, id) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(answer, "echo: hello");
        assert!(is_conversation_id(&id), "bad id {id}");
        let (answer, _) = answer_of(&ask(&client, "history", Some(&id)).await);
        assert_eq!(answer, "history: hello");
        let _ = client.cancel().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn http_lists_all_eight_tools_with_verbatim_descriptions() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let tools = client.list_all_tools().await.unwrap();
        assert_expected_tools(&tools);
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn http_requires_token_and_valid_origin() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (token, secret) = env.store().token_create("e2e").unwrap();
        let url = format!("http://{}/mcp", running.mcp_addr);
        let http = reqwest::Client::new();
        assert_eq!(post_mcp_status(&http, &url, None, None, None).await, 401);
        assert_eq!(
            post_mcp_status(
                &http,
                &url,
                Some(&secret),
                None,
                Some("http://evil.example")
            )
            .await,
            403
        );
        assert!(env.store().token_revoke(token.id).unwrap());
        assert_eq!(
            post_mcp_status(&http, &url, Some(&secret), None, None).await,
            401
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn http_answers_with_progress() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let progress = ProgressCounter::default();
        let client = http_client(&running, &secret, &progress).await;
        let (answer, _) = answer_of(&ask_with_progress(&client, &progress, "hello", None).await);
        assert_eq!(answer, "echo: hello");
        let messages = progress.messages();
        assert!(
            messages.iter().any(|msg| msg == "writing answer"),
            "expected ACP progress label in statusMessage updates, got {messages:?}"
        );
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn http_guide_returns_workflow_context_hints_and_schema() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        let tools = client.list_all_tools().await.unwrap();
        let guide_tool = tools.iter().find(|tool| tool.name == "guide").unwrap();
        let schema = guide_tool.output_schema.as_ref().unwrap();
        let properties = schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .unwrap();
        for field in ["workflow_guide", "user_context", "memory_hints"] {
            assert!(
                properties.contains_key(field),
                "guide output_schema missing {field}"
            );
        }

        // Empty store: workflow_guide present, user_context omitted, memory_hints lists all 4 keys.
        let empty_res = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        assert_ne!(empty_res.is_error, Some(true));
        let empty_body = empty_res.structured_content.unwrap();
        let empty_obj = empty_body.as_object().unwrap();
        assert!(!empty_obj["workflow_guide"].as_str().unwrap().is_empty());
        assert!(empty_obj.get("user_context").is_none());
        let empty_hints = empty_obj["memory_hints"].as_str().unwrap();
        for key in [
            "identity.assistant_name",
            "identity.user_name",
            "preferences.language",
            "preferences.style",
        ] {
            assert!(empty_hints.contains(key), "missing {key} in {empty_hints}");
        }

        // Partial store: both user_context and memory_hints present.
        let store = env.store();
        store
            .memory_set("global", "identity.assistant_name", "Friday")
            .unwrap();
        store
            .memory_set("global", "preferences.language", "English")
            .unwrap();
        let partial_res = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        assert_ne!(partial_res.is_error, Some(true));
        let partial_body = partial_res.structured_content.unwrap();
        let partial_obj = partial_body.as_object().unwrap();
        let partial_ctx = partial_obj["user_context"].as_str().unwrap();
        assert!(partial_ctx.contains("Friday"));
        assert!(partial_ctx.contains("English"));
        let partial_hints = partial_obj["memory_hints"].as_str().unwrap();
        assert!(partial_hints.contains("identity.user_name"));
        assert!(partial_hints.contains("preferences.style"));

        // Full store: user_context present, memory_hints omitted.
        store
            .memory_set("global", "identity.user_name", "Alice")
            .unwrap();
        store
            .memory_set("global", "preferences.style", "concise")
            .unwrap();
        let full_res = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        assert_ne!(full_res.is_error, Some(true));
        let full_body = full_res.structured_content.unwrap();
        let full_obj = full_body.as_object().unwrap();
        assert!(full_obj.get("user_context").is_some());
        assert!(full_obj.get("memory_hints").is_none());

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn http_memory_tools_crud_and_validation() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        let call_tool = |name: &'static str, args: serde_json::Value| {
            let params =
                CallToolRequestParams::new(name).with_arguments(args.as_object().cloned().unwrap());
            client.call_tool(params)
        };

        // note with multiple prefixes
        for (key, content) in [("alpha/1", "a1"), ("alpha/2", "a2"), ("beta/1", "b1")] {
            let res = call_tool(
                "note",
                serde_json::json!({ "key": key, "content": content }),
            )
            .await
            .unwrap();
            assert_ne!(res.is_error, Some(true), "note {key} failed: {res:?}");
            let body = res.structured_content.unwrap();
            assert_eq!(body["key"], key);
            assert_eq!(body["content"], content);
            assert_eq!(body["sector_id"], "global");
        }

        // recall existing key
        let got = call_tool("recall", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(got.is_error, Some(true));
        assert_eq!(got.structured_content.unwrap()["content"], "a1");

        // search full
        let all = client
            .call_tool(CallToolRequestParams::new("search"))
            .await
            .unwrap();
        assert_ne!(all.is_error, Some(true));
        let all_keys: Vec<_> = all.structured_content.unwrap()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["key"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(all_keys, ["alpha/1", "alpha/2", "beta/1"]);

        // search with prefix filter
        let filtered = call_tool("search", serde_json::json!({ "prefix": "alpha/" }))
            .await
            .unwrap();
        assert_ne!(filtered.is_error, Some(true));
        let filtered_keys: Vec<_> = filtered.structured_content.unwrap()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["key"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(filtered_keys, ["alpha/1", "alpha/2"]);

        // forget existing -> deleted: true, missing -> deleted: false
        let del_existing = call_tool("forget", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(del_existing.is_error, Some(true));
        assert_eq!(del_existing.structured_content.unwrap()["deleted"], true);

        let del_missing = call_tool("forget", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(del_missing.is_error, Some(true));
        assert_eq!(del_missing.structured_content.unwrap()["deleted"], false);

        // Negative cases: recall missing key -> is_error: Some(true)
        let missing_get = call_tool("recall", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_eq!(missing_get.is_error, Some(true));

        // Negative cases: note empty, whitespace, and >256-char key -> is_error: Some(true)
        for bad_key in [String::new(), "   ".to_owned(), "k".repeat(257)] {
            let bad_set = call_tool(
                "note",
                serde_json::json!({ "key": bad_key, "content": "v" }),
            )
            .await
            .unwrap();
            assert_eq!(bad_set.is_error, Some(true));
        }

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversation_resumes_in_same_process() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (_, id) = answer_of(&ask(&client, "first", None).await);
        let (answer, _) = answer_of(&ask(&client, "history", Some(&id)).await);
        assert_eq!(answer, "history: first");
        let unknown = error_text(&ask(&client, "history", Some("0000")).await);
        assert!(
            unknown.contains("unknown conversation_id: 0000"),
            "{unknown}"
        );
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clarify_then_ship_resume_same_acp_session_with_slash_prefixes() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        // (a) `clarify` starts a new conversation; the harness receives "/clarify <question>".
        let (answer, id) =
            answer_of(&acp_call(&client, "clarify", "frame the auth refactor", None, None).await);
        assert_eq!(answer, "echo: /clarify frame the auth refactor");
        assert!(is_conversation_id(&id), "bad id {id}");

        // (b) `ship` continues the same conversation; the harness receives "/ship <question>".
        let (answer, ship_id) =
            answer_of(&acp_call(&client, "ship", "implement it", Some(&id), None).await);
        assert_eq!(answer, "echo: /ship implement it");
        assert_eq!(ship_id, id);

        // (c) "history" joins the turns recorded in the SAME ACP session, proving both
        // turns landed there and the exact slash prefixes reached the harness.
        let (answer, _) =
            answer_of(&acp_call(&client, "ask_assistant", "history", Some(&id), None).await);
        assert_eq!(
            answer,
            "history: /clarify frame the auth refactor | /ship implement it"
        );

        // (d) whitespace-only questions are refused by the new tools.
        for name in ["clarify", "ship"] {
            let err = error_text(&acp_call(&client, name, "   ", None, None).await);
            assert!(err.contains("question must not be empty"), "{name}: {err}");
        }

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

async fn restart_keeps_conversation(fake_args: &[&str]) {
    let env = TestEnv::new(60, "reject", fake_args);
    let (_, secret) = env.store().token_create("e2e").unwrap();

    let running = start_serve(env.config()).await.unwrap();
    let client = http_client(&running, &secret, &ProgressCounter::default()).await;
    let (answer, id) = answer_of(&ask(&client, "session", None).await);
    let session = session_id_of(&answer, false);
    let _ = client.cancel().await;
    running.shutdown().await;

    let running = start_serve(env.config()).await.unwrap();
    let client = http_client(&running, &secret, &ProgressCounter::default()).await;
    let (answer, _) = answer_of(&ask(&client, "session", Some(&id)).await);
    assert_eq!(session_id_of(&answer, true), session);
    let _ = client.cancel().await;
    running.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversation_resumes_after_restart() {
    within(restart_keeps_conversation(&[])).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversation_loads_after_restart() {
    within(restart_keeps_conversation(&["--load-only"])).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn harness_reads_and_writes_shared_memory() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (answer, _) = answer_of(&ask(&client, "memory-roundtrip", None).await);
        assert_eq!(answer, "memory: fake-value");
        let entry = env
            .store()
            .memory_get("global", "fake-key")
            .unwrap()
            .unwrap();
        assert_eq!(entry.content, "fake-value");
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_request_gets_default_answer() {
    within(async {
        for (default, expected) in [
            ("reject", "permission: reject"),
            ("allow", "permission: allow"),
        ] {
            let env = TestEnv::new(60, default, &[]);
            let running = start_serve(env.config()).await.unwrap();
            let (_, secret) = env.store().token_create("e2e").unwrap();
            let client = http_client(&running, &secret, &ProgressCounter::default()).await;
            let (answer, _) = answer_of(&ask(&client, "permission", None).await);
            assert_eq!(answer, expected);
            let _ = client.cancel().await;
            running.shutdown().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_timeout_cancels_the_turn() {
    within(async {
        let env = TestEnv::new(1, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (_, id) = answer_of(&ask(&client, "hello", None).await);
        let started = Instant::now();
        let text = error_text(&ask(&client, "sleep", Some(&id)).await);
        assert_eq!(text, "turn timed out after 1s and was cancelled");
        assert!(started.elapsed() < Duration::from_secs(10));
        let (answer, _) = answer_of(&ask(&client, "session", Some(&id)).await);
        assert!(answer.ends_with("cancelled=1"), "{answer}");
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

async fn post_mcp_status(
    http: &reqwest::Client,
    url: &str,
    secret: Option<&str>,
    host: Option<&str>,
    origin: Option<&str>,
) -> u16 {
    let mut request = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/list")
        .body(LIST_BODY);
    if let Some(secret) = secret {
        request = request.header("Authorization", format!("Bearer {secret}"));
    }
    if let Some(value) = host {
        request = request.header("Host", value);
    }
    if let Some(value) = origin {
        request = request.header("Origin", value);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test(flavor = "multi_thread")]
async fn http_validates_host_and_allowed_origins() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let url = format!("http://{}/mcp", running.mcp_addr);
        let port = running.mcp_addr.port();
        let http = reqwest::Client::new();

        for host in [
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ] {
            assert_eq!(
                post_mcp_status(&http, &url, Some(&secret), Some(&host), None).await,
                200,
                "expected 200 for Host: {host}"
            );
        }
        assert_eq!(
            post_mcp_status(&http, &url, Some(&secret), Some("evil.example"), None).await,
            403
        );
        running.shutdown().await;

        let env = TestEnv::with_options(60, "reject", &[], &["http://allowed.example"], None);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let url = format!("http://{}/mcp", running.mcp_addr);
        assert_eq!(
            post_mcp_status(
                &http,
                &url,
                Some(&secret),
                None,
                Some("http://allowed.example")
            )
            .await,
            200
        );
        assert_eq!(
            post_mcp_status(
                &http,
                &url,
                Some(&secret),
                None,
                Some("http://evil.example")
            )
            .await,
            403
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn harness_lists_and_deletes_shared_memory() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (answer, _) = answer_of(&ask(&client, "memory-lifecycle", None).await);
        assert_eq!(answer, "memory-lifecycle: ok");
        let store = env.store();
        assert!(store.memory_get("global", "alpha/one").unwrap().is_none());
        assert_eq!(
            store
                .memory_get("global", "alpha/two")
                .unwrap()
                .unwrap()
                .content,
            "v2"
        );
        assert_eq!(
            store
                .memory_get("global", "beta/one")
                .unwrap()
                .unwrap()
                .content,
            "v3"
        );
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

fn run_cli(args: &[&str], stdin_data: Option<&str>) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut command = Command::new(SCOMP_CORE);
    command.args(args);
    for (name, _) in std::env::vars() {
        if name.starts_with("SCOMP_") {
            command.env_remove(name);
        }
    }
    if stdin_data.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(data.as_bytes()).unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn cli_help_version_usage_and_hash_password() {
    for flag in ["--help", "-h", "--version", "-V"] {
        let output = run_cli(&[flag], None);
        assert!(
            output.status.success(),
            "{flag} failed: {:?}",
            output.status
        );
        assert!(!output.stdout.is_empty(), "{flag} produced empty stdout");
    }

    let bogus = run_cli(&["bogus"], None);
    assert_eq!(bogus.status.code(), Some(2));

    let valid_hash = run_cli(&["hash-password"], Some("admin-pass\n"));
    assert!(valid_hash.status.success());
    let hash = String::from_utf8(valid_hash.stdout).unwrap();
    assert!(hash.trim().starts_with("$argon2id$v=19$"), "{hash}");

    let empty_hash = run_cli(&["hash-password"], Some(""));
    assert_eq!(empty_hash.status.code(), Some(1));

    let missing_cfg = run_cli(&["--config", "/nonexistent/scomp.toml", "serve"], None);
    assert_eq!(missing_cfg.status.code(), Some(1));
}

#[test]
fn cli_init_inspects_creates_and_preserves_custom_config() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("scomp.toml");
    let cfg_arg = cfg_path.to_str().unwrap();

    let missing = run_cli(&["--config", cfg_arg, "init", "--show"], None);
    assert!(missing.status.success(), "{missing:?}");
    let missing_out = String::from_utf8(missing.stdout).unwrap();
    assert!(missing_out.contains("exists=false\n"), "{missing_out}");
    assert!(
        missing_out.contains("has_password=false\n"),
        "{missing_out}"
    );

    let created = run_cli(
        &[
            "--config",
            cfg_arg,
            "init",
            "--http-bind",
            "127.0.0.1:9100",
            "--admin-bind",
            "127.0.0.1:9101",
            "--password-hash-stdin",
        ],
        Some("$argon2id$v=19$m=19456,t=2,p=1$salt$hash\n"),
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );

    let shown = run_cli(&["--config", cfg_arg, "init", "--show"], None);
    assert!(shown.status.success());
    let shown_out = String::from_utf8(shown.stdout).unwrap();
    assert!(shown_out.contains("exists=true\n"), "{shown_out}");
    assert!(
        shown_out.contains("http_bind=127.0.0.1:9100\n"),
        "{shown_out}"
    );
    assert!(
        shown_out.contains("admin_bind=127.0.0.1:9101\n"),
        "{shown_out}"
    );
    assert!(shown_out.contains("has_password=true\n"), "{shown_out}");

    let custom_toml = "\
database = \"custom/scomp.db\"

[assistant]
workdir = \"custom-assistant\"
turn_timeout_secs = 42
permission_default = \"allow\"

[http]
bind = \"127.0.0.1:8787\"
allowed_hosts = [\"custom.local\"]
allowed_origins = [\"https://ui.local\"]

[admin]
bind = \"127.0.0.1:8788\"
password_hash = \"$argon2id$v=19$m=19456,t=2,p=1$keep$hash\"
";
    std::fs::write(&cfg_path, custom_toml).unwrap();

    let updated = run_cli(
        &["--config", cfg_arg, "init", "--http-bind", "127.0.0.1:9200"],
        None,
    );
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );

    let loaded = config::load(Some(&cfg_path), &|_| None).unwrap();
    assert_eq!(loaded.database, dir.path().join("custom/scomp.db"));
    assert_eq!(loaded.assistant.turn_timeout_secs, 42);
    assert_eq!(loaded.http.allowed_hosts, ["custom.local"]);
    assert_eq!(loaded.http.allowed_origins, ["https://ui.local"]);
    assert_eq!(
        loaded.http.bind,
        std::net::SocketAddr::from(([127, 0, 0, 1], 9200))
    );
    assert_eq!(
        loaded.admin.password_hash.as_deref(),
        Some("$argon2id$v=19$m=19456,t=2,p=1$keep$hash")
    );

    for bad_stdin in ["", "   \n"] {
        let bad_pw = run_cli(
            &["--config", cfg_arg, "init", "--password-hash-stdin"],
            Some(bad_stdin),
        );
        assert_eq!(bad_pw.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&bad_pw.stderr);
        assert!(stderr.contains("admin.password_hash"), "{stderr}");
    }

    std::fs::write(&cfg_path, "invalid = [toml\n").unwrap();
    let corrupt = run_cli(&["--config", cfg_arg, "init", "--show"], None);
    assert_eq!(corrupt.status.code(), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_question_refusal_and_concurrent_busy_errors() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let progress = ProgressCounter::default();
        let client = http_client(&running, &secret, &progress).await;

        let empty_err = error_text(&ask(&client, "   ", None).await);
        assert!(
            empty_err.contains("question must not be empty"),
            "{empty_err}"
        );

        let refuse_err = error_text(&ask(&client, "refuse", None).await);
        assert!(
            refuse_err.contains("the harness refused to answer"),
            "{refuse_err}"
        );

        let (_, id) = answer_of(&ask(&client, "hello", None).await);
        let (slow_task_id, slow_create) = start_ask(&client, "slow-busy", Some(&id)).await;
        let slow_fut = finish_ask(&client, &slow_task_id, slow_create.task.poll_interval_ms);
        let busy_fut = async {
            loop {
                let info = client
                    .peer()
                    .get_task(GetTaskParams::new(slow_task_id.clone()))
                    .await
                    .unwrap();
                if info.task.task.status_message.as_deref() == Some("writing answer") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let busy_res = ask(&client, "hello", Some(&id)).await;
            answer_of(&ask(&client, "release-slow", None).await);
            busy_res
        };
        let (slow_res, busy_res) = tokio::join!(slow_fut, busy_fut);
        let (slow_answer, _) = answer_of(&slow_res);
        assert_eq!(slow_answer, "slow-busy: done");
        let busy_err = error_text(&busy_res);
        assert!(
            busy_err.contains("a turn is already running in this conversation"),
            "{busy_err}"
        );

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

struct AdminReply {
    status: u16,
    set_cookie: Option<String>,
    cache_control: Option<String>,
    body: serde_json::Value,
}

async fn admin_call(
    http: &reqwest::Client,
    method: Method,
    url: &str,
    cookie: Option<&str>,
    body: Option<serde_json::Value>,
) -> AdminReply {
    let mut request = http.request(method, url);
    if let Some(cookie) = cookie {
        request = request.header("Cookie", cookie);
    }
    if let Some(json) = body {
        request = request.json(&json);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let set_cookie = response
        .headers()
        .get("set-cookie")
        .map(|value| value.to_str().unwrap().to_owned());
    let cache_control = response
        .headers()
        .get("cache-control")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = response.bytes().await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    AdminReply {
        status,
        set_cookie,
        cache_control,
        body,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_api_end_to_end_with_mcp() {
    within(async {
        let hash_out = run_cli(&["hash-password"], Some("admin-pass\n"));
        assert!(hash_out.status.success());
        let hash = String::from_utf8(hash_out.stdout)
            .unwrap()
            .trim()
            .to_owned();

        let env = TestEnv::with_options(60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let mcp_url = format!("http://{}/mcp", running.mcp_addr);
        let http = reqwest::Client::new();

        let index = admin_call(&http, Method::GET, &format!("{admin_base}/"), None, None).await;
        assert!(
            matches!(index.status, 200 | 503),
            "unexpected status for GET /: {}",
            index.status
        );
        let missing = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/missing.js"),
            None,
            None,
        )
        .await;
        assert_eq!(missing.status, 404);

        let login = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/login"),
            None,
            Some(serde_json::json!({ "password": "admin-pass" })),
        )
        .await;
        assert_eq!(login.status, 204);
        let cookie = login
            .set_cookie
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        let created = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/tokens"),
            Some(&cookie),
            Some(serde_json::json!({ "name": "e2e-admin" })),
        )
        .await;
        assert_eq!(created.status, 201);
        let token_id = created.body["token"]["id"].as_i64().unwrap();
        let secret1 = created.body["secret"].as_str().unwrap().to_owned();

        let client = http_client(&running, &secret1, &ProgressCounter::default()).await;
        let (hello_ans, _) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(hello_ans, "echo: hello");
        let (mem_ans, _) = answer_of(&ask(&client, "memory-roundtrip", None).await);
        assert_eq!(mem_ans, "memory: fake-value");
        let _ = client.cancel().await;

        let convs = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/conversations"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(convs.status, 200);
        let conv_list = convs.body.as_array().unwrap();
        assert!(
            conv_list.len() >= 2,
            "expected >= 2 conversations, got {}",
            conv_list.len()
        );

        let mem = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/memory"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(mem.status, 200);
        let mem_entries = mem.body.as_array().unwrap();
        assert!(
            mem_entries.iter().any(|e| e["key"] == "fake-key"),
            "expected fake-key in {mem_entries:?}"
        );

        let rotated = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/tokens/{token_id}/rotate"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(rotated.status, 200);
        let secret2 = rotated.body["secret"].as_str().unwrap().to_owned();

        assert_eq!(
            post_mcp_status(&http, &mcp_url, Some(&secret1), None, None).await,
            401
        );
        assert_eq!(
            post_mcp_status(&http, &mcp_url, Some(&secret2), None, None).await,
            200
        );

        let delete_active = admin_call(
            &http,
            Method::DELETE,
            &format!("{admin_base}/api/tokens/{token_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(delete_active.status, 404);
        assert_eq!(
            delete_active.body["error"],
            "token not found or not revoked"
        );

        let revoked = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/tokens/{token_id}/revoke"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(revoked.status, 204);
        assert_eq!(
            post_mcp_status(&http, &mcp_url, Some(&secret2), None, None).await,
            401
        );

        let deleted = admin_call(
            &http,
            Method::DELETE,
            &format!("{admin_base}/api/tokens/{token_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(deleted.status, 204);

        let listed = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/tokens"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(listed.status, 200);
        assert!(listed.body.as_array().unwrap().is_empty());

        let delete_again = admin_call(
            &http,
            Method::DELETE,
            &format!("{admin_base}/api/tokens/{token_id}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(delete_again.status, 404);
        assert_eq!(delete_again.body["error"], "token not found or not revoked");
        assert_eq!(
            post_mcp_status(&http, &mcp_url, Some(&secret2), None, None).await,
            401
        );

        let logout = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/logout"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(logout.status, 204);

        let session = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/session"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(session.status, 401);

        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn harness_model_defaults_when_unset() {
    within(async {
        let env_default = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env_default.config()).await.unwrap();
        let (_, secret) = env_default.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (answer, _) = answer_of(&ask(&client, "model", None).await);
        assert_eq!(answer, "model: default-model");
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn harness_model_is_read_from_sqlite() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let store = env.store();
        let record = store.harness_get("fake").unwrap().unwrap();
        store
            .harness_update(
                "fake",
                &scomp_storage::HarnessInput {
                    command: record.command,
                    model: Some("configured-model".to_owned()),
                    args: record.args,
                    env: record.env,
                    enabled: record.enabled,
                    workdir: record.workdir,
                    turn_timeout_secs: record.turn_timeout_secs,
                    permission_default: record.permission_default,
                    capabilities: record.capabilities,
                    health_check: record.health_check,
                },
            )
            .unwrap();
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = store.token_create("e2e-model").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (answer, _) = answer_of(&ask(&client, "model", None).await);
        assert_eq!(answer, "model: configured-model");
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_load_session_replays_turns_and_rejects_no_load() {
    use scomp_acp_bridge::{
        AcpHarness, AcpHarnessConfig, Harness, HarnessError, MessageRole, PermissionDefault,
        ReplayedItem, Turn,
    };

    within(async {
        let dir = TempDir::new().unwrap();
        let make_harness = |args: &[&str]| {
            AcpHarness::new(AcpHarnessConfig {
                command: FAKE_AGENT.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                env: std::collections::BTreeMap::new(),
                workdir: dir.path().to_path_buf(),
                turn_timeout: Duration::from_secs(30),
                permission_default: PermissionDefault::Reject,
                mcp_servers: Vec::new(),
                model: None,
            })
        };

        let harness = make_harness(&[]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome1 = harness
            .ask(
                Turn {
                    session_id: None,
                    question: "hello".to_owned(),
                },
                tx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(outcome1.answer, "echo: hello");

        let outcome2 = harness
            .ask(
                Turn {
                    session_id: Some(outcome1.session_id.clone()),
                    question: "second".to_owned(),
                },
                tx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(outcome2.answer, "echo: second");

        let loaded = harness
            .load_session(outcome1.session_id.clone())
            .await
            .unwrap();
        assert_eq!(loaded.session_id, outcome1.session_id);
        assert_eq!(
            loaded.items,
            vec![
                ReplayedItem::Message {
                    role: MessageRole::User,
                    text: "hello".to_owned(),
                },
                ReplayedItem::Message {
                    role: MessageRole::Assistant,
                    text: "echo: hello".to_owned(),
                },
                ReplayedItem::Message {
                    role: MessageRole::User,
                    text: "second".to_owned(),
                },
                ReplayedItem::Message {
                    role: MessageRole::Assistant,
                    text: "echo: second".to_owned(),
                },
            ]
        );
        harness.shutdown().await;

        let no_load = make_harness(&["--no-load"]);
        let outcome = no_load
            .ask(
                Turn {
                    session_id: None,
                    question: "hello".to_owned(),
                },
                tx,
            )
            .await
            .unwrap();
        let err = no_load.load_session(outcome.session_id).await.unwrap_err();
        assert!(
            matches!(err, HarnessError::LoadUnsupported),
            "expected HarnessError::LoadUnsupported, got {err:?}"
        );
        no_load.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_load_session_rejects_concurrent_cold_ask() {
    use scomp_acp_bridge::{
        AcpHarness, AcpHarnessConfig, Harness, HarnessError, PermissionDefault, Turn,
    };

    within(async {
        let dir = TempDir::new().unwrap();
        let harness = AcpHarness::new(AcpHarnessConfig {
            command: FAKE_AGENT.to_owned(),
            args: vec![
                "--load-only".to_owned(),
                "--load-delay-ms".to_owned(),
                "100".to_owned(),
            ],
            env: std::collections::BTreeMap::new(),
            workdir: dir.path().to_path_buf(),
            turn_timeout: Duration::from_secs(5),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        });
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (ask_result, load_result) = tokio::join!(
            harness.ask(
                Turn {
                    session_id: Some("cold-session".to_owned()),
                    question: "hello".to_owned(),
                },
                tx,
            ),
            async {
                tokio::task::yield_now().await;
                harness.load_session("cold-session".to_owned()).await
            }
        );

        let outcome = ask_result.unwrap();
        assert_eq!(outcome.answer, "echo: hello");
        assert!(matches!(load_result, Err(HarnessError::Busy)));
        harness.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_load_timeout_resets_connection_without_cancelling() {
    use scomp_acp_bridge::{
        AcpHarness, AcpHarnessConfig, Harness, HarnessError, PermissionDefault,
    };

    within(async {
        let dir = TempDir::new().unwrap();
        let cancel_log = dir.path().join("cancel.log");
        let harness = AcpHarness::new(AcpHarnessConfig {
            command: FAKE_AGENT.to_owned(),
            args: vec![
                "--load-hang".to_owned(),
                "--cancel-log".to_owned(),
                cancel_log.to_string_lossy().into_owned(),
            ],
            env: std::collections::BTreeMap::new(),
            workdir: dir.path().to_path_buf(),
            turn_timeout: Duration::from_secs(1),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        });

        let error = harness.load_session("hang".to_owned()).await.unwrap_err();
        assert!(matches!(error, HarnessError::LoadTimedOut(1)));
        assert!(!cancel_log.exists());

        let loaded = harness.load_session("other".to_owned()).await.unwrap();
        assert_eq!(loaded.session_id, "other");
        assert!(loaded.items.is_empty());
        harness.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_conversation_history_replays_and_returns_501_when_unsupported() {
    within(async {
        let hash_out = run_cli(&["hash-password"], Some("admin-pass\n"));
        assert!(hash_out.status.success());
        let hash = String::from_utf8(hash_out.stdout)
            .unwrap()
            .trim()
            .to_owned();
        let http = reqwest::Client::new();

        // Default fake-acp-agent supports session/load replay.
        let env = TestEnv::with_options(60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret) = env.store().token_create("e2e-history").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        let (ans1, conv_id) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(ans1, "echo: hello");
        let (ans2, conv_id2) = answer_of(&ask(&client, "second", Some(&conv_id)).await);
        assert_eq!(ans2, "echo: second");
        assert_eq!(conv_id2, conv_id);
        let _ = client.cancel().await;

        let login = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/login"),
            None,
            Some(serde_json::json!({ "password": "admin-pass" })),
        )
        .await;
        assert_eq!(login.status, 204);
        let cookie = login
            .set_cookie
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        let history = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/conversations/{conv_id}/history"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(history.status, 200);
        assert_eq!(history.cache_control.as_deref(), Some("no-store"));
        assert_eq!(history.body["conversation_id"], conv_id);
        assert_eq!(history.body["harness"], "fake");
        assert_eq!(
            history.body["items"],
            serde_json::json!([
                { "kind": "message", "role": "user", "text": "hello" },
                { "kind": "message", "role": "assistant", "text": "echo: hello" },
                { "kind": "message", "role": "user", "text": "second" },
                { "kind": "message", "role": "assistant", "text": "echo: second" },
            ])
        );
        running.shutdown().await;

        // --no-load advertises loadSession: false and must return 501 Not Implemented.
        let env = TestEnv::with_options(60, "reject", &["--no-load"], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret) = env.store().token_create("e2e-no-load").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        let (ans, conv_id) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(ans, "echo: hello");
        let _ = client.cancel().await;

        let login = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/login"),
            None,
            Some(serde_json::json!({ "password": "admin-pass" })),
        )
        .await;
        assert_eq!(login.status, 204);
        let cookie = login
            .set_cookie
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        let history = admin_call(
            &http,
            Method::GET,
            &format!("{admin_base}/api/conversations/{conv_id}/history"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(history.status, 501);
        assert!(
            history.body["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("does not support session/load")),
            "unexpected 501 error body: {}",
            history.body
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_conversation_history_requires_bearer_token_and_replays_or_501() {
    within(async {
        let hash_out = run_cli(&["hash-password"], Some("admin-pass\n"));
        assert!(hash_out.status.success());
        let hash = String::from_utf8(hash_out.stdout)
            .unwrap()
            .trim()
            .to_owned();
        let http = reqwest::Client::new();

        // Default fake-acp-agent supports session/load replay.
        let env = TestEnv::with_options(60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let mcp_base = format!("http://{}", running.mcp_addr);
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret_valid) = env.store().token_create("e2e-mcp-history-valid").unwrap();
        let (revoked_tok, secret_revoked) =
            env.store().token_create("e2e-mcp-history-revoked").unwrap();
        assert!(env.store().token_revoke(revoked_tok.id).unwrap());

        let client = http_client(&running, &secret_valid, &ProgressCounter::default()).await;
        let (ans1, conv_id) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(ans1, "echo: hello");
        let (ans2, conv_id2) = answer_of(&ask(&client, "second", Some(&conv_id)).await);
        assert_eq!(ans2, "echo: second");
        assert_eq!(conv_id2, conv_id);
        let _ = client.cancel().await;

        let history_url = format!("{mcp_base}/conversations/{conv_id}/history");

        // Missing, invalid, and revoked Bearer tokens must return 401 with WWW-Authenticate: Bearer.
        let missing = http.get(&history_url).send().await.unwrap();
        assert_eq!(missing.status(), 401);
        assert_eq!(
            missing
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer")
        );

        let invalid = http
            .get(&history_url)
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), 401);
        assert_eq!(
            invalid
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer")
        );

        let revoked = http
            .get(&history_url)
            .bearer_auth(&secret_revoked)
            .send()
            .await
            .unwrap();
        assert_eq!(revoked.status(), 401);
        assert_eq!(
            revoked
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer")
        );

        // Valid Bearer token returns 200, Cache-Control: no-store, and chronological replayed items.
        let ok = http
            .get(&history_url)
            .bearer_auth(&secret_valid)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        assert_eq!(
            ok.headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body: serde_json::Value = ok.json().await.unwrap();
        assert_eq!(body["conversation_id"], conv_id);
        assert_eq!(body["harness"], "fake");
        assert_eq!(
            body["items"],
            serde_json::json!([
                { "kind": "message", "role": "user", "text": "hello" },
                { "kind": "message", "role": "assistant", "text": "echo: hello" },
                { "kind": "message", "role": "user", "text": "second" },
                { "kind": "message", "role": "assistant", "text": "echo: second" },
            ])
        );

        // Unknown conversation -> 404 with Cache-Control: no-store.
        let not_found = http
            .get(format!("{mcp_base}/conversations/does-not-exist/history"))
            .bearer_auth(&secret_valid)
            .send()
            .await
            .unwrap();
        assert_eq!(not_found.status(), 404);
        assert_eq!(
            not_found
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // Harness mismatch -> 409 with Cache-Control: no-store.
        env.store()
            .conversation_insert("other-conv", "other-harness", "sess-x")
            .unwrap();
        let mismatch = http
            .get(format!("{mcp_base}/conversations/other-conv/history"))
            .bearer_auth(&secret_valid)
            .send()
            .await
            .unwrap();
        assert_eq!(mismatch.status(), 409);
        assert_eq!(
            mismatch
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        // Port 8788 isolation: admin API must reject Bearer token without admin session cookie.
        let admin_res = http
            .get(format!("{admin_base}/api/conversations/{conv_id}/history"))
            .bearer_auth(&secret_valid)
            .send()
            .await
            .unwrap();
        assert_eq!(admin_res.status(), 401);

        running.shutdown().await;

        // --no-load advertises loadSession: false and must return 501 Not Implemented.
        let env = TestEnv::with_options(60, "reject", &["--no-load"], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let mcp_base = format!("http://{}", running.mcp_addr);
        let (_, secret_valid) = env.store().token_create("e2e-mcp-no-load").unwrap();
        let client = http_client(&running, &secret_valid, &ProgressCounter::default()).await;

        let (ans, conv_id) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(ans, "echo: hello");
        let _ = client.cancel().await;

        let no_load = http
            .get(format!("{mcp_base}/conversations/{conv_id}/history"))
            .bearer_auth(&secret_valid)
            .send()
            .await
            .unwrap();
        assert_eq!(no_load.status(), 501);
        assert_eq!(
            no_load
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body: serde_json::Value = no_load.json().await.unwrap();
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|msg| msg.contains("does not support session/load")),
            "unexpected 501 error body: {body}"
        );

        running.shutdown().await;
    })
    .await;
}

#[test]
fn workspace_is_standalone_without_symlinks() {
    let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let workspace_dir = workspace_root.join("workspace");
    let skills_dir = workspace_dir.join(".agents/skills");
    let skills_meta = std::fs::symlink_metadata(&skills_dir).unwrap();
    assert!(
        skills_meta.is_dir(),
        "{} must be a directory",
        skills_dir.display()
    );
    assert!(
        !skills_meta.file_type().is_symlink(),
        "{} must not be a symlink",
        skills_dir.display()
    );

    let expected_files = [
        "AGENTS.md",
        ".agents/skills/scomp-memory/SKILL.md",
        ".agents/skills/execute/SKILL.md",
        ".agents/skills/spec-it/SKILL.md",
        ".agents/skills/code-review/SKILL.md",
        ".agents/agents/coder.md",
        ".agents/agents/planner.md",
        ".agents/agents/reviewer.md",
    ];
    for rel in expected_files {
        let path = workspace_dir.join(rel);
        let meta = std::fs::symlink_metadata(&path)
            .unwrap_or_else(|err| panic!("missing {}: {err}", path.display()));
        assert!(
            meta.file_type().is_file(),
            "{} must be a regular file",
            path.display()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn http_cross_client_task_share_poll_and_cancel() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, token_a) = env.store().token_create("client-a").unwrap();
        let (_, token_b) = env.store().token_create("client-b").unwrap();
        let client_a = http_client(&running, &token_a, &ProgressCounter::default()).await;
        let client_b = http_client(&running, &token_b, &ProgressCounter::default()).await;

        // Client A starts a long-running task; status is immediately Working.
        let (task_id, create) = start_ask(&client_a, "slow-busy", None).await;
        assert_eq!(create.task.status, TaskStatus::Working);

        // Client B polls the same task and observes Working with statusMessage "writing answer".
        loop {
            let info = client_b
                .peer()
                .get_task(GetTaskParams::new(task_id.clone()))
                .await
                .unwrap();
            assert_eq!(info.task.status(), TaskStatus::Working);
            if info.task.task.status_message.as_deref() == Some("writing answer") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Client B releases slow-busy and polls Client A's task to Completed.
        answer_of(&ask(&client_b, "release-slow", None).await);
        let completed =
            poll_task_to_terminal(&client_b, &task_id, create.task.poll_interval_ms, None).await;
        assert_eq!(completed.status(), TaskStatus::Completed);
        let (answer, conv_id) = answer_of(&result_from_task(completed));
        assert_eq!(answer, "slow-busy: done");
        assert!(is_conversation_id(&conv_id), "bad id {conv_id}");

        // Client A starts a sleeping turn; confirm it holds the conversation turn lock before
        // Client B cancels it so TurnGuard is registered and fake-acp-agent records cancelled=1.
        let (sleep_task_id, sleep_create) = start_ask(&client_a, "sleep", Some(&conv_id)).await;
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let probe = ask(&client_b, "hello", Some(&conv_id)).await;
            if probe.is_error == Some(true)
                && error_text(&probe).contains("a turn is already running in this conversation")
            {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        client_b
            .peer()
            .cancel_task(CancelTaskParams::new(sleep_task_id.clone()))
            .await
            .unwrap();
        let cancelled = poll_task_to_terminal(
            &client_a,
            &sleep_task_id,
            sleep_create.task.poll_interval_ms,
            None,
        )
        .await;
        assert_eq!(cancelled.status(), TaskStatus::Cancelled);

        // Subsequent turn on the same conversation confirms ACP session recorded cancelled=1.
        let (session_answer, _) = answer_of(&ask(&client_a, "session", Some(&conv_id)).await);
        assert!(
            session_answer.ends_with("cancelled=1"),
            "unexpected session state: {session_answer}"
        );

        let _ = client_a.cancel().await;
        let _ = client_b.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn client_without_tasks_extension_is_explicitly_rejected() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("plain").unwrap();
        let plain = plain_http_client(&running, &secret).await;

        // Task-backed tools must explicitly fail with -32021 (no silent synchronous fallback).
        for tool in ["ask_assistant", "clarify", "ship"] {
            let err = plain
                .peer()
                .call_tool_once(acp_tool_params(tool, "hello", None))
                .await
                .unwrap_err();
            match err {
                ServiceError::McpError(mcp_err) => {
                    assert_eq!(
                        mcp_err.code,
                        ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
                        "expected -32021 for {tool}, got {mcp_err:?}"
                    );
                }
                other => panic!("expected McpError for {tool}, got {other:?}"),
            }
        }

        // tasks/get must also fail with -32021 for a client lacking io.modelcontextprotocol/tasks.
        let task_err = plain
            .peer()
            .get_task(GetTaskParams::new("missing-task"))
            .await
            .unwrap_err();
        match task_err {
            ServiceError::McpError(mcp_err) => {
                assert_eq!(
                    mcp_err.code,
                    ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY,
                    "expected -32021 for tasks/get, got {mcp_err:?}"
                );
            }
            other => panic!("expected McpError for tasks/get, got {other:?}"),
        }

        // Synchronous tools continue to succeed for the plain client.
        let guide = plain
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        assert_ne!(guide.is_error, Some(true));

        let note = plain
            .call_tool(
                CallToolRequestParams::new("note").with_arguments(
                    serde_json::json!({ "key": "plain/k", "content": "v" })
                        .as_object()
                        .cloned()
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
        assert_ne!(note.is_error, Some(true));

        let recall = plain
            .call_tool(
                CallToolRequestParams::new("recall").with_arguments(
                    serde_json::json!({ "key": "plain/k" })
                        .as_object()
                        .cloned()
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(recall.structured_content.unwrap()["content"], "v");

        let search = plain
            .call_tool(CallToolRequestParams::new("search"))
            .await
            .unwrap();
        assert_eq!(
            search.structured_content.unwrap()["entries"][0]["key"],
            "plain/k"
        );

        let forget = plain
            .call_tool(
                CallToolRequestParams::new("forget").with_arguments(
                    serde_json::json!({ "key": "plain/k" })
                        .as_object()
                        .cloned()
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(forget.structured_content.unwrap()["deleted"], true);

        let _ = plain.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn task_ttl_matches_config_and_expires_overdue_and_terminal_tasks() {
    within(async {
        // Default config: turn_timeout_secs = 600 + default retention_margin_secs = 300 => 900_000 ms.
        let default_env = TestEnv::new(600, "reject", &[]);
        let running = start_serve(default_env.config()).await.unwrap();
        let (_, secret) = default_env.store().token_create("ttl-default").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (default_task_id, default_create) = start_ask(&client, "hello", None).await;
        assert_eq!(default_create.task.ttl_ms, Some(900_000));
        let _ = finish_ask(
            &client,
            &default_task_id,
            default_create.task.poll_interval_ms,
        )
        .await;
        let _ = client.cancel().await;
        running.shutdown().await;

        // Per-tool override: ask_assistant_ttl_secs = 1 while turn_timeout_secs = 10.
        let env = TestEnv::with_extra_toml(
            10,
            "reject",
            &[],
            &[],
            None,
            "\n[tasks]\nask_assistant_ttl_secs = 1\n",
        );
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("ttl-override").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

        let (task_id, create) = start_ask(&client, "sleep", None).await;
        assert_eq!(create.task.ttl_ms, Some(1_000));

        // Wait past the 1s TTL so opportunistic sweep marks the overdue task Failed.
        tokio::time::sleep(Duration::from_millis(1_150)).await;
        let failed = client
            .peer()
            .get_task(GetTaskParams::new(task_id.clone()))
            .await
            .unwrap();
        assert_eq!(failed.task.status(), TaskStatus::Failed);
        let failed_msg = match &failed.task.payload {
            TaskPayload::Failed { error } => error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            other => panic!("expected Failed payload, got {other:?}"),
        };
        assert!(
            failed_msg.contains("TTL elapsed"),
            "expected 'TTL elapsed' in failure message, got: {failed_msg}"
        );

        // Wait past the additional 1s terminal retention window; task must be evicted (-32602).
        tokio::time::sleep(Duration::from_millis(1_150)).await;
        let evicted = client
            .peer()
            .get_task(GetTaskParams::new(task_id))
            .await
            .unwrap_err();
        match evicted {
            ServiceError::McpError(mcp_err) => {
                assert_eq!(mcp_err.code, ErrorCode::INVALID_PARAMS);
            }
            other => panic!("expected INVALID_PARAMS after eviction, got {other:?}"),
        }

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_loses_in_memory_tasks_but_keeps_conversation_continuity() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let (_, secret) = env.store().token_create("restart").unwrap();

        let running = start_serve(env.config()).await.unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (old_task_id, create) = start_ask(&client, "session", None).await;
        let done =
            poll_task_to_terminal(&client, &old_task_id, create.task.poll_interval_ms, None).await;
        assert_eq!(done.status(), TaskStatus::Completed);
        let (answer, conv_id) = answer_of(&result_from_task(done));
        let session = session_id_of(&answer, false);

        let check = client
            .peer()
            .get_task(GetTaskParams::new(old_task_id.clone()))
            .await
            .unwrap();
        assert_eq!(check.task.status(), TaskStatus::Completed);

        let _ = client.cancel().await;
        running.shutdown().await;

        // After restart, the in-memory task is gone (-32602), while SQLite conversation routing survives.
        let running = start_serve(env.config()).await.unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let err = client
            .peer()
            .get_task(GetTaskParams::new(old_task_id))
            .await
            .unwrap_err();
        match err {
            ServiceError::McpError(mcp_err) => {
                assert_eq!(mcp_err.code, ErrorCode::INVALID_PARAMS);
            }
            other => panic!("expected INVALID_PARAMS after restart, got {other:?}"),
        }

        let (resumed_answer, _) = answer_of(&ask(&client, "session", Some(&conv_id)).await);
        assert_eq!(session_id_of(&resumed_answer, true), session);

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}
