//! End-to-end tests: the real `scomp-core` against the deterministic fake ACP agent.
#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use reqwest::Method;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientRequest,
    ProgressNotificationParam, ProgressToken, ServerResult,
};
use rmcp::service::{NotificationContext, PeerRequestOptions, RequestHandle, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use scomp_core::config::{self, Config};
use scomp_core::{Running, start_serve};
use scomp_storage::Store;
use tempfile::TempDir;

const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_fake-acp-agent");
const SCOMP_CORE: &str = env!("CARGO_BIN_EXE_scomp-core-e2e");
const LIST_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;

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
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assistant")).unwrap();
        std::fs::write(dir.path().join("assistant/AGENTS.md"), "test assistant").unwrap();
        let args = fake_args
            .iter()
            .map(|arg| format!("{arg:?}"))
            .collect::<Vec<_>>()
            .join(", ");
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
default_harness = "fake"

[assistant]
workdir = "assistant"
turn_timeout_secs = {turn_timeout_secs}
permission_default = "{permission_default}"

[http]
bind = "127.0.0.1:0"
allowed_origins = [{origins}]

[admin]
bind = "127.0.0.1:0"
{password_line}
[harnesses.fake]
command = {FAKE_AGENT:?}
args = [{args}]
"#
        );
        std::fs::write(dir.path().join("scomp.toml"), text).unwrap();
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

#[derive(Clone)]
struct ProgressCounter {
    count: Arc<AtomicUsize>,
    tokens: tokio::sync::watch::Sender<Vec<ProgressToken>>,
}

impl Default for ProgressCounter {
    fn default() -> Self {
        let (tokens, _) = tokio::sync::watch::channel(Vec::new());
        Self {
            count: Arc::default(),
            tokens,
        }
    }
}

impl ProgressCounter {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    async fn wait_for_token(&self, token: &ProgressToken) {
        let mut rx = self.tokens.subscribe();
        rx.wait_for(|tokens| tokens.iter().any(|seen| seen == token))
            .await
            .unwrap();
    }
}

impl ClientHandler for ProgressCounter {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.tokens
            .send_modify(|tokens| tokens.push(params.progress_token));
    }
}

type Client = RunningService<RoleClient, ProgressCounter>;

async fn http_client(running: &Running, secret: &str, progress: &ProgressCounter) -> Client {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", running.mcp_addr))
            .auth_header(secret),
    );
    progress.clone().serve(transport).await.unwrap()
}

fn ask_params(question: &str, conversation_id: Option<&str>) -> CallToolRequestParams {
    let mut arguments = serde_json::json!({ "question": question });
    if let Some(id) = conversation_id {
        arguments["conversation_id"] = id.into();
    }
    CallToolRequestParams::new("ask_assistant")
        .with_arguments(arguments.as_object().cloned().unwrap())
}

async fn start_ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    question: &str,
    conversation_id: Option<&str>,
) -> (ProgressToken, RequestHandle<RoleClient>) {
    let request =
        ClientRequest::CallToolRequest(CallToolRequest::new(ask_params(question, conversation_id)));
    let handle = client
        .peer()
        .send_cancellable_request(request, PeerRequestOptions::no_options())
        .await
        .unwrap();
    (handle.progress_token.clone(), handle)
}

async fn finish_ask(handle: RequestHandle<RoleClient>) -> CallToolResult {
    match handle.await_response().await.unwrap() {
        ServerResult::CallToolResult(result) => Some(result),
        _ => None,
    }
    .unwrap()
}

async fn ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolResult {
    client
        .call_tool(ask_params(question, conversation_id))
        .await
        .unwrap()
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
        let tools = client.list_all_tools().await.unwrap();
        let mut names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "ask_assistant",
                "memory_delete",
                "memory_get",
                "memory_list",
                "memory_set",
            ]
        );

        // Direct MCP memory procedures work without going through ask_assistant.
        let mut set_args = serde_json::Map::new();
        set_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        set_args.insert("content".to_owned(), serde_json::json!("en"));
        let set_res = client
            .call_tool(CallToolRequestParams::new("memory_set").with_arguments(set_args))
            .await
            .unwrap();
        assert_ne!(set_res.is_error, Some(true));

        let mut get_args = serde_json::Map::new();
        get_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        let get_res = client
            .call_tool(CallToolRequestParams::new("memory_get").with_arguments(get_args))
            .await
            .unwrap();
        assert_ne!(get_res.is_error, Some(true));
        let get_json = get_res.structured_content.unwrap();
        assert_eq!(get_json["content"], "en");

        let list_res = client
            .call_tool(CallToolRequestParams::new("memory_list"))
            .await
            .unwrap();
        assert_ne!(list_res.is_error, Some(true));
        let list_json = list_res.structured_content.unwrap();
        assert_eq!(list_json["entries"][0]["key"], "prefs/lang");

        let mut del_args = serde_json::Map::new();
        del_args.insert("key".to_owned(), serde_json::json!("prefs/lang"));
        let del_res = client
            .call_tool(CallToolRequestParams::new("memory_delete").with_arguments(del_args))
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
        let (answer, _) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(answer, "echo: hello");
        assert!(progress.count() >= 1);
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

        // memory_set with multiple prefixes
        for (key, content) in [("alpha/1", "a1"), ("alpha/2", "a2"), ("beta/1", "b1")] {
            let res = call_tool(
                "memory_set",
                serde_json::json!({ "key": key, "content": content }),
            )
            .await
            .unwrap();
            assert_ne!(res.is_error, Some(true), "memory_set {key} failed: {res:?}");
            let body = res.structured_content.unwrap();
            assert_eq!(body["key"], key);
            assert_eq!(body["content"], content);
            assert_eq!(body["sector_id"], "global");
        }

        // memory_get existing key
        let got = call_tool("memory_get", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(got.is_error, Some(true));
        assert_eq!(got.structured_content.unwrap()["content"], "a1");

        // memory_list full
        let all = client
            .call_tool(CallToolRequestParams::new("memory_list"))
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

        // memory_list with prefix filter
        let filtered = call_tool("memory_list", serde_json::json!({ "prefix": "alpha/" }))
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

        // memory_delete existing -> deleted: true, missing -> deleted: false
        let del_existing = call_tool("memory_delete", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(del_existing.is_error, Some(true));
        assert_eq!(del_existing.structured_content.unwrap()["deleted"], true);

        let del_missing = call_tool("memory_delete", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_ne!(del_missing.is_error, Some(true));
        assert_eq!(del_missing.structured_content.unwrap()["deleted"], false);

        // Negative cases: memory_get missing key -> is_error: Some(true)
        let missing_get = call_tool("memory_get", serde_json::json!({ "key": "alpha/1" }))
            .await
            .unwrap();
        assert_eq!(missing_get.is_error, Some(true));

        // Negative cases: memory_set empty, whitespace, and >256-char key -> is_error: Some(true)
        for bad_key in [String::new(), "   ".to_owned(), "k".repeat(257)] {
            let bad_set = call_tool(
                "memory_set",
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
        missing_out.contains("default_harness=agy\n"),
        "{missing_out}"
    );
    assert!(
        missing_out.contains("has_password=false\n"),
        "{missing_out}"
    );

    let created = run_cli(
        &[
            "--config",
            cfg_arg,
            "init",
            "--default-harness",
            "omp",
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
    assert!(shown_out.contains("default_harness=omp\n"), "{shown_out}");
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
default_harness = \"custom\"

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

[harnesses.custom]
command = \"my-acp-bin\"
args = [\"--acp\"]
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
    assert_eq!(loaded.default_harness, "custom");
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
    assert_eq!(loaded.harnesses["custom"].command, "my-acp-bin");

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
        let (slow_token, slow_handle) = start_ask(&client, "slow-busy", Some(&id)).await;
        let slow_fut = finish_ask(slow_handle);
        let busy_fut = async {
            progress.wait_for_token(&slow_token).await;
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
    let bytes = response.bytes().await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    AdminReply {
        status,
        set_cookie,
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
async fn harness_model_is_applied_via_acp_config_option() {
    within(async {
        let env_with_model = TestEnv::new(60, "reject", &[]);
        let mut toml = std::fs::read_to_string(env_with_model.config_path()).unwrap();
        toml.push_str("model = \"gemini-4-hydrogen-medium\"\n");
        std::fs::write(env_with_model.config_path(), toml).unwrap();

        let running = start_serve(env_with_model.config()).await.unwrap();
        let (_, secret) = env_with_model.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;
        let (answer, _) = answer_of(&ask(&client, "model", None).await);
        assert_eq!(answer, "model: gemini-4-hydrogen-medium");
        let _ = client.cancel().await;
        running.shutdown().await;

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

#[test]
fn assistant_workspace_is_standalone_without_symlinks() {
    let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let assistant_dir = workspace_root.join("assistant");
    let skills_dir = assistant_dir.join(".agents/skills");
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
        let path = assistant_dir.join(rel);
        let meta = std::fs::symlink_metadata(&path)
            .unwrap_or_else(|err| panic!("missing {}: {err}", path.display()));
        assert!(
            meta.file_type().is_file(),
            "{} must be a regular file",
            path.display()
        );
    }
}
