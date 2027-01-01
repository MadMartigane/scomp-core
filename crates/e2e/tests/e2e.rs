//! End-to-end tests: the real `scomp-core` against the deterministic fake ACP agent.
#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use reqwest::Method;

use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use scomp_core::config::{self, Config};
use scomp_core::{Running, start_serve};
use scomp_storage::Store;
use tempfile::TempDir;

const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_fake-acp-agent");
const SCOMP_CORE: &str = env!("CARGO_BIN_EXE_scomp-core-e2e");
const LIST_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;

/// The 9 MCP tools exposed by the merged assistant + memory routers, sorted by name and
/// paired with their verbatim descriptions. Shared contract pin for the stdio and HTTP
/// `tools/list` tests.
const EXPECTED_TOOLS: [(&str, &str); 9] = [
    (
        "forget",
        "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context.",
    ),
    (
        "guide",
        "Return the global workflow guide for using these tools together, the live list of enabled task types for task_create, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory.",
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
        "task_cancel",
        "Cancel an active async task created by task_create. Idempotent when the task is already completed, failed, or cancelled.",
    ),
    (
        "task_create",
        "Start an asynchronous assistant task for an enabled task kind from guide (such as ask, clarify, ship, or an operator-defined kind). Returns immediately with a task_id, initial status, and suggested poll_interval_ms; poll task_get until status is completed, failed, or cancelled. Pass the returned conversation_id to continue the same conversation.",
    ),
    (
        "task_get",
        "Retrieve the current status, progress message, timestamps, conversation_id, and final answer or error for an async task created by task_create.",
    ),
    (
        "task_list",
        "List active and recently retained terminal async tasks ordered newest first.",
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
        // Derive the idle timeout from the cap: both deadlines stay equal, which
        // preserves the previous fixed-deadline behavior for every existing test
        // and satisfies the `idle <= cap` config validation.
        Self::with_options(
            turn_timeout_secs,
            turn_timeout_secs,
            permission_default,
            fake_args,
            &[],
            None,
        )
    }

    fn with_options(
        turn_timeout_secs: u64,
        turn_idle_timeout_secs: u64,
        permission_default: &str,
        fake_args: &[&str],
        allowed_origins: &[&str],
        admin_password_hash: Option<&str>,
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
turn_idle_timeout_secs = {turn_idle_timeout_secs}
permission_default = "{permission_default}"

[http]
bind = "127.0.0.1:0"
allowed_origins = [{origins}]

[admin]
bind = "127.0.0.1:0"
{password_line}
"#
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
                    turn_idle_timeout_secs: None,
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

    /// TestEnv with OAuth enabled (`[oauth] enabled = true`, issuer left
    /// unset so D17 derives it from the bound loopback address).
    fn with_oauth(
        turn_timeout_secs: u64,
        permission_default: &str,
        fake_args: &[&str],
        admin_password_hash: Option<&str>,
    ) -> Self {
        let env = Self::with_options(
            turn_timeout_secs,
            turn_timeout_secs,
            permission_default,
            fake_args,
            &[],
            admin_password_hash,
        );
        let path = env.dir.path().join("scomp.toml");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("\n[oauth]\nenabled = true\n");
        std::fs::write(path, text).unwrap();
        env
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

type Client = RunningService<RoleClient, ()>;

async fn http_client(running: &Running, secret: &str) -> Client {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", running.mcp_addr))
            .auth_header(secret),
    );
    ().serve(transport).await.unwrap()
}

#[tokio::test]
async fn http_oauth_full_flow() {
    let flow = async {
        let hash_out = run_cli(&["hash-password"], Some("admin-pass\n"));
        assert!(hash_out.status.success());
        let password_hash = String::from_utf8(hash_out.stdout)
            .unwrap()
            .trim()
            .to_owned();
        let env = TestEnv::with_oauth(60, "reject", &[], Some(&password_hash));
        let running = start_serve(env.config()).await.unwrap();
        // D17: issuer derived from the bound loopback address.
        let issuer = format!("http://{}", running.mcp_addr);
        let verifier = scomp_storage::random_hex(32).unwrap();
        let challenge = scomp_storage::s256_challenge(&verifier);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        // (a0) real listener: unauthenticated POST /mcp → 401 +
        // exact resource_metadata header (against the running server).
        let response = client.post(format!("{issuer}/mcp")).send().await.unwrap();
        assert_eq!(response.status(), 401);
        let expected =
            format!("Bearer resource_metadata=\"{issuer}/.well-known/oauth-protected-resource\"");
        assert_eq!(
            response.headers()[reqwest::header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap(),
            expected
        );

        // (a0) real listener: invalid Bearer token → 401 + exact error header.
        let response = client
            .post(format!("{issuer}/mcp"))
            .header(reqwest::header::AUTHORIZATION, "Bearer invalid")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        let expected = format!(
            "Bearer resource_metadata=\"{issuer}/.well-known/oauth-protected-resource\", error=\"invalid_token\""
        );
        assert_eq!(
            response.headers()[reqwest::header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap(),
            expected
        );

        // (a) discovery documents
        let response = client
            .get(format!("{issuer}/.well-known/oauth-protected-resource"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["resource"], format!("{issuer}/mcp"));
        assert_eq!(body["authorization_servers"][0], issuer);

        let response = client
            .get(format!("{issuer}/.well-known/oauth-authorization-server"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["issuer"], issuer);

        // (b) dynamic client registration
        let response = client
            .post(format!("{issuer}/oauth/register"))
            .json(&serde_json::json!({
                "client_name": "test",
                "redirect_uris": ["http://127.0.0.1:9/callback"]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
        let body: serde_json::Value = response.json().await.unwrap();
        let client_id = body["client_id"].as_str().unwrap().to_owned();

        // (c) authorize without a session → 200 login form
        let resource = format!("{issuer}/mcp")
            .replace(':', "%3A")
            .replace('/', "%2F");
        let query = format!(
            "response_type=code&client_id={client_id}&redirect_uri=http%3A%2F%2F127.0.0.1%3A9%2Fcallback&code_challenge={challenge}&code_challenge_method=S256&state=xyz&resource={resource}"
        );
        let response = client
            .get(format!("{issuer}/oauth/authorize?{query}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        assert!(body.contains("/oauth/authorize/login"));

        // (d) admin login → 303 + scomp_admin cookie
        let return_to = query
            .replace('%', "%25")
            .replace('&', "%26")
            .replace('=', "%3D");
        let response = client
            .post(format!("{issuer}/oauth/authorize/login"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(format!("return_to={return_to}&password=admin-pass"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303);
        let cookie = response.headers()[reqwest::header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        assert!(cookie.starts_with("scomp_admin="));

        // (e) authorize with the session cookie → consent form + txn id
        let response = client
            .get(format!("{issuer}/oauth/authorize?{query}"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        let txn_id = body
            .split("name=\"txn_id\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();

        // (f) approve → 302 with code, state and iss
        let response = client
            .post(format!("{issuer}/oauth/authorize/decision"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::COOKIE, &cookie)
            .body(format!("txn_id={txn_id}&decision=approve"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        let location = response.headers()[reqwest::header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(location.contains("code="));
        assert!(location.contains("state=xyz"));
        assert!(location.contains("iss="));
        let code = location
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned();

        // (g) PKCE S256 code exchange → token pair
        let exchange_body = format!(
            "grant_type=authorization_code&client_id={client_id}&code={code}&redirect_uri=http%3A%2F%2F127.0.0.1%3A9%2Fcallback&code_verifier={verifier}&resource={resource}"
        );
        let response = client
            .post(format!("{issuer}/oauth/token"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(exchange_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["token_type"], "Bearer");
        let access_token = body["access_token"].as_str().unwrap().to_owned();
        let refresh_token = body["refresh_token"].as_str().unwrap().to_owned();

        // (h) the access token is accepted by the real MCP endpoint
        let mcp = http_client(&running, &access_token).await;
        let tools = mcp.list_tools(None).await.unwrap();
        assert!(!tools.tools.is_empty());

        // (i) refresh rotation + replay rejections
        let refresh_body = format!(
            "grant_type=refresh_token&client_id={client_id}&refresh_token={refresh_token}&resource={resource}"
        );
        let response = client
            .post(format!("{issuer}/oauth/token"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(refresh_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let rotated: serde_json::Value = response.json().await.unwrap();
        let rotated_access = rotated["access_token"].as_str().unwrap().to_owned();
        let rotated_refresh = rotated["refresh_token"].as_str().unwrap().to_owned();
        assert_ne!(rotated_access, access_token);
        assert_ne!(rotated_refresh, refresh_token);

        let response = client
            .post(format!("{issuer}/oauth/token"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(refresh_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let replay_err: serde_json::Value = response.json().await.unwrap();
        assert_eq!(replay_err["error"], "invalid_grant");

        // Reuse detection revoked the entire token family, including the rotated access token.
        let revoked_mcp = client
            .post(format!("{issuer}/mcp"))
            .bearer_auth(&rotated_access)
            .send()
            .await
            .unwrap();
        assert_eq!(revoked_mcp.status(), 401);

        let response = client
            .post(format!("{issuer}/oauth/token"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(exchange_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        let code_replay_err: serde_json::Value = response.json().await.unwrap();
        assert_eq!(code_replay_err["error"], "invalid_grant");
    };
    within(flow).await;
}

fn task_create_params(
    kind: &str,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolRequestParams {
    let mut arguments = serde_json::json!({
        "kind": kind,
        "question": question,
    });
    if let Some(id) = conversation_id {
        arguments["conversation_id"] = id.into();
    }
    CallToolRequestParams::new("task_create")
        .with_arguments(arguments.as_object().cloned().unwrap())
}

fn task_id_params(name: &'static str, task_id: &str) -> CallToolRequestParams {
    let arguments = serde_json::json!({ "task_id": task_id });
    CallToolRequestParams::new(name).with_arguments(arguments.as_object().cloned().unwrap())
}

async fn create_task(
    client: &Client,
    kind: &str,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolResult {
    client
        .call_tool(task_create_params(kind, question, conversation_id))
        .await
        .unwrap()
}

async fn get_task(client: &Client, task_id: &str) -> CallToolResult {
    client
        .call_tool(task_id_params("task_get", task_id))
        .await
        .unwrap()
}

async fn cancel_task(client: &Client, task_id: &str) -> CallToolResult {
    client
        .call_tool(task_id_params("task_cancel", task_id))
        .await
        .unwrap()
}

async fn list_tasks(client: &Client) -> serde_json::Value {
    let result = client
        .call_tool(CallToolRequestParams::new("task_list"))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "unexpected error: {result:?}");
    result.structured_content.unwrap()
}

fn structured_ok(result: &CallToolResult) -> &serde_json::Value {
    assert_ne!(result.is_error, Some(true), "unexpected error: {result:?}");
    result.structured_content.as_ref().unwrap()
}

fn is_terminal_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// Polls `task_get` until the task reaches a terminal status, collecting distinct
/// `status_message` values observed along the way.
async fn poll_task_to_terminal(
    client: &Client,
    task_id: &str,
    poll_interval_ms: u64,
) -> (serde_json::Value, Vec<String>) {
    let step = Duration::from_millis(poll_interval_ms.clamp(15, 100));
    let mut seen = Vec::new();
    loop {
        let res = get_task(client, task_id).await;
        let body = structured_ok(&res).clone();
        if let Some(msg) = body["status_message"].as_str()
            && seen.last().map(String::as_str) != Some(msg)
        {
            seen.push(msg.to_owned());
        }
        let status = body["status"].as_str().unwrap_or("");
        if is_terminal_status(status) {
            return (body, seen);
        }
        tokio::time::sleep(step).await;
    }
}

async fn run_task_to_completion(
    client: &Client,
    kind: &str,
    question: &str,
    conversation_id: Option<&str>,
) -> (serde_json::Value, Vec<String>) {
    let created = create_task(client, kind, question, conversation_id).await;
    let body = structured_ok(&created);
    let task_id = body["task_id"].as_str().unwrap().to_owned();
    let poll_ms = body["poll_interval_ms"].as_u64().unwrap_or(50);
    poll_task_to_terminal(client, &task_id, poll_ms).await
}

async fn wait_for_status_message(client: &Client, task_id: &str, target: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let res = get_task(client, task_id).await;
        let body = structured_ok(&res);
        if body["status_message"].as_str() == Some(target) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for status_message={target:?}, last={body}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn ask(client: &Client, question: &str, conversation_id: Option<&str>) -> serde_json::Value {
    run_task_to_completion(client, "ask", question, conversation_id)
        .await
        .0
}

/// `(answer, conversation_id)` of a completed task snapshot.
fn answer_of(snapshot: &serde_json::Value) -> (String, String) {
    assert_eq!(
        snapshot["status"].as_str(),
        Some("completed"),
        "expected completed task, got: {snapshot}"
    );
    let field = |name: &str| snapshot[name].as_str().unwrap().to_owned();
    (field("answer"), field("conversation_id"))
}

fn task_error_of(snapshot: &serde_json::Value) -> String {
    assert_eq!(
        snapshot["status"].as_str(),
        Some("failed"),
        "expected failed task, got: {snapshot}"
    );
    snapshot["error"].as_str().unwrap().to_owned()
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

/// Asserts that `tools` lists exactly the 9 expected tools, sorted by name, each advertising
/// its verbatim description from `EXPECTED_TOOLS`, and that `task_create.inputSchema.properties.kind`
/// has no static `enum` and lists the given enabled task type names in its description.
fn assert_expected_tools(tools: &[Tool], enabled_kinds: &[&str]) {
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
    names.sort();
    assert_eq!(names, EXPECTED_TOOLS.map(|(name, _)| name));

    for legacy in ["ask_assistant", "clarify", "ship"] {
        assert!(
            !names.iter().any(|n| n == legacy),
            "legacy tool {legacy} must not be exposed"
        );
    }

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

    let task_create = tools.iter().find(|t| t.name == "task_create").unwrap();
    let kind_schema = task_create
        .input_schema
        .get("properties")
        .and_then(|p| p.get("kind"))
        .and_then(serde_json::Value::as_object)
        .unwrap();
    assert!(
        !kind_schema.contains_key("enum"),
        "task_create.kind must not define a static JSON Schema enum: {kind_schema:?}"
    );
    let kind_desc = kind_schema
        .get("description")
        .and_then(serde_json::Value::as_str)
        .unwrap();
    for kind in enabled_kinds {
        assert!(
            kind_desc.contains(kind),
            "expected enabled kind {kind:?} in task_create.kind description: {kind_desc:?}"
        );
    }
}

fn assert_tools_only_capabilities(client: &Client) {
    let info = client.peer_info().unwrap();
    assert!(
        info.capabilities.tools.is_some(),
        "server must advertise tools capability"
    );
    assert!(
        info.capabilities.extensions.is_none(),
        "server must NOT advertise extensions such as SEP-2663 tasks"
    );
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
        let client = ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap();
        assert_tools_only_capabilities(&client);
        let tools = client.list_all_tools().await.unwrap();
        assert_expected_tools(&tools, &["ask", "clarify", "ship"]);

        // Direct MCP memory procedures work synchronously without creating a task.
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
async fn http_lists_all_nine_tools_with_verbatim_descriptions() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret).await;
        assert_tools_only_capabilities(&client);
        let tools = client.list_all_tools().await.unwrap();
        assert_expected_tools(&tools, &["ask", "clarify", "ship"]);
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
        let client = http_client(&running, &secret).await;

        let created = create_task(&client, "ask", "slow-busy", None).await;
        let created_body = structured_ok(&created);
        let task_id = created_body["task_id"].as_str().unwrap().to_owned();
        assert_eq!(created_body["kind"], "ask");
        assert_eq!(created_body["status"], "working");
        assert!(created_body["poll_interval_ms"].as_u64().unwrap() >= 1);

        wait_for_status_message(&client, &task_id, "writing answer").await;
        let (release_ans, _) = answer_of(&ask(&client, "release-slow", None).await);
        assert_eq!(release_ans, "released");

        let (snapshot, _) = poll_task_to_terminal(&client, &task_id, 25).await;
        let (answer, conv_id) = answer_of(&snapshot);
        assert_eq!(answer, "slow-busy: done");
        assert!(is_conversation_id(&conv_id));
        assert_eq!(snapshot["status_message"], "completed");
        assert!(snapshot["created_at"].as_str().is_some());
        assert!(snapshot["updated_at"].as_str().is_some());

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
        let client = http_client(&running, &secret).await;

        let tools = client.list_all_tools().await.unwrap();
        let guide_tool = tools.iter().find(|tool| tool.name == "guide").unwrap();
        let schema = guide_tool.output_schema.as_ref().unwrap();
        let properties = schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .unwrap();
        for field in [
            "workflow_guide",
            "task_types",
            "user_context",
            "memory_hints",
        ] {
            assert!(
                properties.contains_key(field),
                "guide output_schema missing {field}"
            );
        }

        // Empty store: workflow_guide + task_types present, user_context omitted, memory_hints lists all 4 keys.
        let empty_res = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        assert_ne!(empty_res.is_error, Some(true));
        let empty_body = empty_res.structured_content.unwrap();
        let empty_obj = empty_body.as_object().unwrap();
        assert!(!empty_obj["workflow_guide"].as_str().unwrap().is_empty());
        assert!(empty_obj.get("task_id").is_none());
        let task_type_names: Vec<_> = empty_obj["task_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tt| tt["name"].as_str().unwrap())
            .collect();
        assert_eq!(task_type_names, ["ask", "clarify", "ship"]);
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
        let client = http_client(&running, &secret).await;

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
        let client = http_client(&running, &secret).await;
        let (_, id) = answer_of(&ask(&client, "first", None).await);
        let (answer, _) = answer_of(&ask(&client, "history", Some(&id)).await);
        assert_eq!(answer, "history: first");
        let unknown = error_text(&create_task(&client, "ask", "history", Some("0000")).await);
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
        let client = http_client(&running, &secret).await;

        // (a) `clarify` starts a new conversation; the harness receives "/clarify <question>".
        let (answer, id) = answer_of(
            &run_task_to_completion(&client, "clarify", "frame the auth refactor", None)
                .await
                .0,
        );
        assert_eq!(answer, "echo: /clarify frame the auth refactor");
        assert!(is_conversation_id(&id), "bad id {id}");

        // (b) `ship` continues the same conversation; the harness receives "/ship <question>".
        let (answer, ship_id) = answer_of(
            &run_task_to_completion(&client, "ship", "implement it", Some(&id))
                .await
                .0,
        );
        assert_eq!(answer, "echo: /ship implement it");
        assert_eq!(ship_id, id);

        // (c) "history" joins the turns recorded in the SAME ACP session, proving both
        // turns landed there and the exact slash prefixes reached the harness.
        let (answer, _) = answer_of(&ask(&client, "history", Some(&id)).await);
        assert_eq!(
            answer,
            "history: /clarify frame the auth refactor | /ship implement it"
        );

        // (d) whitespace-only questions are refused synchronously by task_create.
        for kind in ["ask", "clarify", "ship"] {
            let err = error_text(&create_task(&client, kind, "   ", None).await);
            assert!(err.contains("question must not be empty"), "{kind}: {err}");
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
    let client = http_client(&running, &secret).await;
    let (answer, id) = answer_of(&ask(&client, "session", None).await);
    let session = session_id_of(&answer, false);
    let _ = client.cancel().await;
    running.shutdown().await;

    let running = start_serve(env.config()).await.unwrap();
    let client = http_client(&running, &secret).await;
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
        let client = http_client(&running, &secret).await;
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
            let client = http_client(&running, &secret).await;
            let (answer, _) = answer_of(&ask(&client, "permission", None).await);
            assert_eq!(answer, expected);
            let _ = client.cancel().await;
            running.shutdown().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_idle_timeout_cancels_the_turn() {
    within(async {
        // Idle 1s < cap 60s: the silent "sleep" turn (no session updates) must
        // be cut by the idle deadline with the pinned idle message.
        let env = TestEnv::with_options(60, 1, "reject", &[], &[], None);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret).await;
        let (_, id) = answer_of(&ask(&client, "hello", None).await);
        let started = Instant::now();
        let snapshot = ask(&client, "sleep", Some(&id)).await;
        let text = task_error_of(&snapshot);
        assert_eq!(
            text,
            "turn timed out after 1s of inactivity and was cancelled"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let (answer, _) = answer_of(&ask(&client, "session", Some(&id)).await);
        assert!(answer.ends_with("cancelled=1"), "{answer}");
        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_cap_timeout_cancels_active_turn() {
    within(async {
        // Idle 1s < cap 2s: the "progress-loop" turn emits a sign-of-life chunk
        // every ~200 ms, rearming the idle deadline, so the turn survives past
        // 1s and is cut only by the absolute 2s cap with the pinned cap message.
        let env = TestEnv::with_options(2, 1, "reject", &[], &[], None);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret).await;
        let (_, id) = answer_of(&ask(&client, "hello", None).await);
        let started = Instant::now();
        let snapshot = ask(&client, "progress-loop", Some(&id)).await;
        let text = task_error_of(&snapshot);
        assert_eq!(text, "turn exceeded its total cap of 2s and was cancelled");
        assert!(
            started.elapsed() >= Duration::from_millis(1500),
            "turn was cut before the progress chunks could rearm the idle deadline: {:?}",
            started.elapsed()
        );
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
        .header("MCP-Protocol-Version", "2025-11-25")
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

        let env = TestEnv::with_options(60, 60, "reject", &[], &["http://allowed.example"], None);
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
        let client = http_client(&running, &secret).await;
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
turn_idle_timeout_secs = 30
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
    assert_eq!(loaded.assistant.turn_idle_timeout_secs, 30);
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
        let client = http_client(&running, &secret).await;

        let empty_err = error_text(&create_task(&client, "ask", "   ", None).await);
        assert!(
            empty_err.contains("question must not be empty"),
            "{empty_err}"
        );

        let empty_conv_err = error_text(&create_task(&client, "ask", "hello", Some("   ")).await);
        assert!(
            empty_conv_err.contains("conversation_id must not be empty"),
            "{empty_conv_err}"
        );

        let refuse_err = task_error_of(&ask(&client, "refuse", None).await);
        assert!(
            refuse_err.contains("the harness refused to answer"),
            "{refuse_err}"
        );

        let (_, id) = answer_of(&ask(&client, "hello", None).await);
        let slow_created = create_task(&client, "ask", "slow-busy", Some(&id)).await;
        let slow_id = structured_ok(&slow_created)["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        wait_for_status_message(&client, &slow_id, "writing answer").await;

        let busy_snapshot = ask(&client, "hello", Some(&id)).await;
        let busy_err = task_error_of(&busy_snapshot);
        assert!(
            busy_err.contains("a turn is already running in this conversation"),
            "{busy_err}"
        );

        let (release_ans, _) = answer_of(&ask(&client, "release-slow", None).await);
        assert_eq!(release_ans, "released");

        let (slow_snapshot, _) = poll_task_to_terminal(&client, &slow_id, 25).await;
        let (slow_answer, _) = answer_of(&slow_snapshot);
        assert_eq!(slow_answer, "slow-busy: done");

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

        let env = TestEnv::with_options(60, 60, "reject", &[], &[], Some(&hash));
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

        let client = http_client(&running, &secret1).await;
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
        let client = http_client(&running, &secret).await;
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
                    turn_idle_timeout_secs: record.turn_idle_timeout_secs,
                    permission_default: record.permission_default,
                    capabilities: record.capabilities,
                    health_check: record.health_check,
                },
            )
            .unwrap();
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = store.token_create("e2e-model").unwrap();
        let client = http_client(&running, &secret).await;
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
                turn_idle_timeout: Duration::from_secs(30),
                turn_cap_timeout: Duration::from_secs(30),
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
            turn_idle_timeout: Duration::from_secs(5),
            turn_cap_timeout: Duration::from_secs(5),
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
        AcpHarness, AcpHarnessConfig, Harness, HarnessError, PermissionDefault, TimeoutCause,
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
            turn_idle_timeout: Duration::from_secs(1),
            turn_cap_timeout: Duration::from_secs(30),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        });

        let error = harness.load_session("hang".to_owned()).await.unwrap_err();
        assert!(
            matches!(
                error,
                HarnessError::LoadTimedOut {
                    cause: TimeoutCause::Idle,
                    secs: 1
                }
            ),
            "expected idle load timeout, got {error:?}"
        );
        assert!(!cancel_log.exists());

        let loaded = harness.load_session("other".to_owned()).await.unwrap();
        assert_eq!(loaded.session_id, "other");
        assert!(loaded.items.is_empty());
        harness.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_load_cap_timeout_resets_connection_while_replaying() {
    use scomp_acp_bridge::{
        AcpHarness, AcpHarnessConfig, Harness, HarnessError, PermissionDefault, TimeoutCause,
    };

    within(async {
        let dir = TempDir::new().unwrap();
        let cancel_log = dir.path().join("cancel.log");
        let harness = AcpHarness::new(AcpHarnessConfig {
            command: FAKE_AGENT.to_owned(),
            args: vec![
                "--load-stream-hang".to_owned(),
                "--cancel-log".to_owned(),
                cancel_log.to_string_lossy().into_owned(),
            ],
            env: std::collections::BTreeMap::new(),
            workdir: dir.path().to_path_buf(),
            turn_idle_timeout: Duration::from_secs(1),
            turn_cap_timeout: Duration::from_secs(2),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        });

        let started = std::time::Instant::now();
        let error = harness.load_session("hang".to_owned()).await.unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(1500),
            "replay chunks must rearm the 1s idle deadline until the 2s cap, elapsed={elapsed:?}"
        );
        assert!(
            matches!(
                error,
                HarnessError::LoadTimedOut {
                    cause: TimeoutCause::Cap,
                    secs: 2
                }
            ),
            "expected cap load timeout, got {error:?}"
        );
        assert!(!cancel_log.exists());

        let loaded = harness.load_session("other".to_owned()).await.unwrap();
        assert_eq!(loaded.session_id, "other");
        assert!(loaded.items.is_empty());
        harness.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_harness_exposes_wait_free_runtime_status() {
    use std::sync::Arc;

    use scomp_acp_bridge::{
        AcpHarness, AcpHarnessConfig, Harness, HarnessStatus, PermissionDefault, Turn,
    };

    within(async {
        let dir = TempDir::new().unwrap();
        let harness = Arc::new(AcpHarness::new(AcpHarnessConfig {
            command: FAKE_AGENT.to_owned(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
            workdir: dir.path().to_path_buf(),
            turn_idle_timeout: Duration::from_secs(30),
            turn_cap_timeout: Duration::from_secs(30),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        }));

        // Before any turn the harness is not spawned and has no active turns.
        assert_eq!(
            harness.status(),
            HarnessStatus {
                spawned: false,
                active_turns: 0
            }
        );

        // A normal turn spawns the harness and leaves no active turn behind.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = harness
            .ask(
                Turn {
                    session_id: None,
                    question: "hello".to_owned(),
                },
                tx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(outcome.answer, "echo: hello");
        assert_eq!(
            harness.status(),
            HarnessStatus {
                spawned: true,
                active_turns: 0
            }
        );

        // The "sleep" prompt parks in the fake agent until cancelled; while
        // that turn is in flight the status reports exactly one active turn.
        let sleep_harness = Arc::clone(&harness);
        let sleep_task = tokio::spawn(async move {
            sleep_harness
                .ask(
                    Turn {
                        session_id: None,
                        question: "sleep".to_owned(),
                    },
                    tx,
                )
                .await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status = harness.status();
            if status.active_turns == 1 {
                assert!(status.spawned, "sleep turn must run spawned");
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for active_turns == 1, last status: {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Aborting the in-flight turn drops it: the active turn count returns
        // to 0 while the harness stays spawned.
        sleep_task.abort();
        let _ = sleep_task.await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status = harness.status();
            if status.active_turns == 0 {
                assert!(
                    status.spawned,
                    "aborting a turn must not unspawn the harness"
                );
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for active_turns == 0 after abort, last status: {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Shutdown unspawns the harness.
        harness.shutdown().await;
        assert_eq!(
            harness.status(),
            HarnessStatus {
                spawned: false,
                active_turns: 0
            }
        );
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
        let env = TestEnv::with_options(60, 60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret) = env.store().token_create("e2e-history").unwrap();
        let client = http_client(&running, &secret).await;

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
        let env = TestEnv::with_options(60, 60, "reject", &["--no-load"], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret) = env.store().token_create("e2e-no-load").unwrap();
        let client = http_client(&running, &secret).await;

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
        let env = TestEnv::with_options(60, 60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let mcp_base = format!("http://{}", running.mcp_addr);
        let admin_base = format!("http://{}", running.admin_addr);
        let (_, secret_valid) = env.store().token_create("e2e-mcp-history-valid").unwrap();
        let (revoked_tok, secret_revoked) =
            env.store().token_create("e2e-mcp-history-revoked").unwrap();
        assert!(env.store().token_revoke(revoked_tok.id).unwrap());

        let client = http_client(&running, &secret_valid).await;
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
        let env = TestEnv::with_options(60, 60, "reject", &["--no-load"], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let mcp_base = format!("http://{}", running.mcp_addr);
        let (_, secret_valid) = env.store().token_create("e2e-mcp-no-load").unwrap();
        let client = http_client(&running, &secret_valid).await;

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

#[tokio::test(flavor = "multi_thread")]
async fn hot_task_type_lifecycle_updates_guide_and_tools_list() {
    within(async {
        let hash_out = run_cli(&["hash-password"], Some("admin-pass\n"));
        assert!(hash_out.status.success());
        let hash = String::from_utf8(hash_out.stdout)
            .unwrap()
            .trim()
            .to_owned();

        let env = TestEnv::with_options(60, 60, "reject", &[], &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();
        let admin_base = format!("http://{}", running.admin_addr);
        let http = reqwest::Client::new();
        let (_, secret) = env.store().token_create("e2e-hot-catalog").unwrap();
        let client = http_client(&running, &secret).await;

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

        // Unknown kind rejected explicitly.
        let unknown_err = error_text(&create_task(&client, "nonexistent", "hello", None).await);
        assert!(
            unknown_err.contains("unknown task kind: nonexistent"),
            "{unknown_err}"
        );

        // Hot-create custom task type `review` -> `/review` via Admin API.
        let created = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/task-types"),
            Some(&cookie),
            Some(serde_json::json!({
                "name": "review",
                "acp_command": "/review",
                "description": "Review a patch thoroughly.",
                "enabled": true
            })),
        )
        .await;
        assert_eq!(created.status, 201);

        // Immediately visible in `guide` and `tools/list` without restart.
        let guide_res = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        let guide_names: Vec<_> = structured_ok(&guide_res)["task_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tt| tt["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(guide_names, ["ask", "clarify", "review", "ship"]);

        let tools = client.list_all_tools().await.unwrap();
        assert_expected_tools(&tools, &["ask", "clarify", "review", "ship"]);

        // Executing `review` prepends `/review `.
        let (answer, _) = answer_of(
            &run_task_to_completion(&client, "review", "diff head", None)
                .await
                .0,
        );
        assert_eq!(answer, "echo: /review diff head");

        // Disable `review` via Admin API; `task_create` rejects and `guide` omits it immediately.
        let disabled = admin_call(
            &http,
            Method::POST,
            &format!("{admin_base}/api/task-types/review/disable"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(disabled.status, 200);

        let disabled_err = error_text(&create_task(&client, "review", "diff head", None).await);
        assert!(
            disabled_err.contains("task kind is disabled: review"),
            "{disabled_err}"
        );

        let guide_after = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        let guide_names_after: Vec<_> = structured_ok(&guide_after)["task_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tt| tt["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(guide_names_after, ["ask", "clarify", "ship"]);

        let tools_after = client.list_all_tools().await.unwrap();
        let task_create_after = tools_after.iter().find(|t| t.name == "task_create").unwrap();
        let kind_desc_after = task_create_after.input_schema["properties"]["kind"]["description"]
            .as_str()
            .unwrap();
        assert!(
            !kind_desc_after.contains("review"),
            "disabled kind review should not appear in task_create.kind description: {kind_desc_after}"
        );

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn task_create_rejects_mismatched_harness() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        env.store()
            .conversation_insert("other-conv", "other-harness", "sess-x")
            .unwrap();
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e-mismatch").unwrap();
        let client = http_client(&running, &secret).await;

        let err = error_text(&create_task(&client, "ask", "hello", Some("other-conv")).await);
        assert!(
            err.contains("belongs to harness other-harness"),
            "unexpected mismatch error: {err}"
        );

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

async fn wait_for_turn_lock(client: &Client, conv_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let probe = ask(client, "hello", Some(conv_id)).await;
        if probe["status"] == "failed"
            && probe["error"]
                .as_str()
                .is_some_and(|e| e.contains("a turn is already running in this conversation"))
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for turn lock on conversation {conv_id}: {probe:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_session_cancelled(client: &Client, conv_id: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let probe = ask(client, "session", Some(conv_id)).await;
        if probe["status"] == "failed"
            && probe["error"]
                .as_str()
                .is_some_and(|e| e.contains("a turn is already running in this conversation"))
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for cancelled turn to release lock on {conv_id}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
            continue;
        }
        let (session_ans, _) = answer_of(&probe);
        if session_ans.ends_with("cancelled=1") {
            return session_ans;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for cancelled=1 on {conv_id}, last={session_ans}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn task_cancel_stops_active_sleep_and_is_idempotent() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e-cancel").unwrap();
        let client = http_client(&running, &secret).await;

        let (_, conv_id) = answer_of(&ask(&client, "hello", None).await);

        let created = create_task(&client, "ask", "sleep", Some(&conv_id)).await;
        let task_id = structured_ok(&created)["task_id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Wait deterministically until TurnGuard is registered for the active turn.
        wait_for_turn_lock(&client, &conv_id).await;

        let cancelled = cancel_task(&client, &task_id).await;
        let cancel_body = structured_ok(&cancelled);
        assert_eq!(cancel_body["task_id"], task_id);
        assert_eq!(cancel_body["status"], "cancelled");

        // Idempotent repeat cancel returns cancelled.
        let repeat = cancel_task(&client, &task_id).await;
        let repeat_body = structured_ok(&repeat);
        assert_eq!(repeat_body["task_id"], task_id);
        assert_eq!(repeat_body["status"], "cancelled");

        let snapshot = get_task(&client, &task_id).await;
        assert_eq!(structured_ok(&snapshot)["status"], "cancelled");

        // Poll deterministically until the cancelled turn finishes tearing down and ACP reports cancelled=1.
        let session_ans = wait_for_session_cancelled(&client, &conv_id).await;
        assert!(session_ans.ends_with("cancelled=1"), "{session_ans}");

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_client_http_sharing_list_get_and_cancel() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret_a) = env.store().token_create("client-a").unwrap();
        let (_, secret_b) = env.store().token_create("client-b").unwrap();
        let client_a = http_client(&running, &secret_a).await;
        let client_b = http_client(&running, &secret_b).await;

        // Client A starts a long-running task; Client B observes Working + "writing answer".
        let created = create_task(&client_a, "ask", "slow-busy", None).await;
        let task_id = structured_ok(&created)["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(structured_ok(&created)["status"], "working");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let info_b = get_task(&client_b, &task_id).await;
            let body_b = structured_ok(&info_b);
            assert_eq!(body_b["status"], "working");
            if body_b["status_message"].as_str() == Some("writing answer") {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for Client B to observe writing answer: {body_b}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Client B discovers the task in task_list, releases slow-busy, and reads completion.
        let listed_b = list_tasks(&client_b).await;
        assert!(
            listed_b["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["task_id"] == task_id),
            "expected client B to see client A's task in task_list: {listed_b}"
        );

        answer_of(&ask(&client_b, "release-slow", None).await);
        let (snapshot_b, _) = poll_task_to_terminal(&client_b, &task_id, 25).await;
        let (answer_b, conv_id) = answer_of(&snapshot_b);
        assert_eq!(answer_b, "slow-busy: done");
        assert!(is_conversation_id(&conv_id), "bad id {conv_id}");

        // Client A starts a sleep task on the conversation; wait for turn lock before Client B cancels.
        let active_created = create_task(&client_a, "ask", "sleep", Some(&conv_id)).await;
        let active_id = structured_ok(&active_created)["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        wait_for_turn_lock(&client_b, &conv_id).await;

        let cancel_b = cancel_task(&client_b, &active_id).await;
        assert_eq!(structured_ok(&cancel_b)["status"], "cancelled");

        let (snapshot_a, _) = poll_task_to_terminal(&client_a, &active_id, 25).await;
        assert_eq!(snapshot_a["status"], "cancelled");

        let session_ans = wait_for_session_cancelled(&client_a, &conv_id).await;
        assert!(session_ans.ends_with("cancelled=1"), "{session_ans}");

        let _ = client_a.cancel().await;
        let _ = client_b.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_task_expires_after_custom_ttl() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        env.store()
            .task_type_create(
                "short",
                &scomp_storage::TaskTypeInput {
                    acp_command: None,
                    description: "Short TTL task.".to_owned(),
                    ttl_secs: Some(1),
                    enabled: true,
                },
            )
            .unwrap();
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e-ttl").unwrap();
        let client = http_client(&running, &secret).await;

        let (snapshot, _) = run_task_to_completion(&client, "short", "quick", None).await;
        let task_id = snapshot["task_id"].as_str().unwrap().to_owned();
        let (answer, _) = answer_of(&snapshot);
        assert_eq!(answer, "echo: quick");

        // Immediately visible in both task_get and task_list.
        assert_eq!(
            structured_ok(&get_task(&client, &task_id).await)["status"],
            "completed"
        );
        let list_before = list_tasks(&client).await;
        assert!(
            list_before["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["task_id"] == task_id)
        );

        // After TTL expires, lazy GC removes it from both task_get and task_list.
        tokio::time::sleep(Duration::from_millis(1250)).await;
        let expired_err = error_text(&get_task(&client, &task_id).await);
        assert!(
            expired_err.contains("unknown task_id"),
            "expected unknown task_id after TTL expiry, got: {expired_err}"
        );
        let list_after = list_tasks(&client).await;
        assert!(
            !list_after["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["task_id"] == task_id)
        );

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_drops_in_memory_tasks_but_keeps_task_types_and_conversations() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        env.store()
            .task_type_create(
                "review",
                &scomp_storage::TaskTypeInput {
                    acp_command: Some("/review".to_owned()),
                    description: "Review code changes.".to_owned(),
                    ttl_secs: None,
                    enabled: true,
                },
            )
            .unwrap();
        let (_, secret) = env.store().token_create("e2e-restart").unwrap();

        let running = start_serve(env.config()).await.unwrap();
        let client = http_client(&running, &secret).await;
        let (snapshot, _) = run_task_to_completion(&client, "review", "initial", None).await;
        let pre_restart_task_id = snapshot["task_id"].as_str().unwrap().to_owned();
        let (ans, conv_id) = answer_of(&snapshot);
        assert_eq!(ans, "echo: /review initial");
        let (session_ans, _) = answer_of(&ask(&client, "session", Some(&conv_id)).await);
        let session = session_id_of(&session_ans, false);
        let _ = client.cancel().await;
        running.shutdown().await;

        let running = start_serve(env.config()).await.unwrap();
        let client = http_client(&running, &secret).await;

        // Pre-restart in-memory task instance is gone.
        let missing_err = error_text(&get_task(&client, &pre_restart_task_id).await);
        assert!(
            missing_err.contains("unknown task_id"),
            "expected unknown task_id after restart, got: {missing_err}"
        );
        let listed = list_tasks(&client).await;
        assert!(
            listed["tasks"].as_array().unwrap().is_empty(),
            "expected empty task_list after restart, got: {listed}"
        );

        // SQLite custom task type `review` survives restart and is live in `guide`.
        let guide = client
            .call_tool(CallToolRequestParams::new("guide"))
            .await
            .unwrap();
        let names: Vec<_> = structured_ok(&guide)["task_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tt| tt["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["ask", "clarify", "review", "ship"]);

        // Conversation resumes the ACP session across restart.
        let (resumed_ans, _) = answer_of(&ask(&client, "session", Some(&conv_id)).await);
        assert_eq!(session_id_of(&resumed_ans, true), session);

        let _ = client.cancel().await;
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

    let expected_files = ["AGENTS.md", ".agents/skills/scomp-memory/SKILL.md"];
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
