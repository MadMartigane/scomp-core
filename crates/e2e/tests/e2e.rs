//! End-to-end tests: the real `scomp-core` against the deterministic fake ACP agent.
#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, NumberOrString, ProgressNotificationParam, ProgressToken,
};
use rmcp::service::{NotificationContext, RunningService};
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

#[derive(Clone, Default)]
struct ProgressCounter(Arc<AtomicUsize>);

impl ClientHandler for ProgressCounter {
    async fn on_progress(
        &self,
        _params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.0.fetch_add(1, Ordering::SeqCst);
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

async fn ask(
    client: &RunningService<RoleClient, impl ClientHandler>,
    question: &str,
    conversation_id: Option<&str>,
) -> CallToolResult {
    let mut arguments = serde_json::json!({ "question": question });
    if let Some(id) = conversation_id {
        arguments["conversation_id"] = id.into();
    }
    let mut params = CallToolRequestParams::new("ask_assistant")
        .with_arguments(arguments.as_object().cloned().unwrap());
    rmcp::model::RequestParamsMeta::set_progress_token(
        &mut params,
        ProgressToken(NumberOrString::Number(1)),
    );
    client.call_tool(params).await.unwrap()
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
async fn stdio_lists_only_ask_assistant_and_resumes() {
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
        let names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert_eq!(names, ["ask_assistant"]);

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
        let post = |authorization: Option<String>, origin: Option<&str>| {
            let mut request = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", "2025-11-25")
                .body(LIST_BODY);
            if let Some(value) = authorization {
                request = request.header("Authorization", value);
            }
            if let Some(value) = origin {
                request = request.header("Origin", value);
            }
            async move { request.send().await.unwrap().status().as_u16() }
        };
        let bearer = Some(format!("Bearer {secret}"));
        assert_eq!(post(None, None).await, 401);
        assert_eq!(post(bearer.clone(), Some("http://evil.example")).await, 403);
        assert!(env.store().token_revoke(token.id).unwrap());
        assert_eq!(post(bearer, None).await, 401);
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
        assert!(progress.0.load(Ordering::SeqCst) >= 1);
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
    secret: &str,
    host: Option<&str>,
    origin: Option<&str>,
) -> u16 {
    let mut request = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .header("Authorization", format!("Bearer {secret}"))
        .body(LIST_BODY);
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
                post_mcp_status(&http, &url, &secret, Some(&host), None).await,
                200,
                "expected 200 for Host: {host}"
            );
        }
        assert_eq!(
            post_mcp_status(&http, &url, &secret, Some("evil.example"), None).await,
            403
        );
        running.shutdown().await;

        let env = TestEnv::with_options(60, "reject", &[], &["http://allowed.example"], None);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let url = format!("http://{}/mcp", running.mcp_addr);
        assert_eq!(
            post_mcp_status(&http, &url, &secret, None, Some("http://allowed.example")).await,
            200
        );
        assert_eq!(
            post_mcp_status(&http, &url, &secret, None, Some("http://evil.example")).await,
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

#[tokio::test(flavor = "multi_thread")]
async fn empty_question_refusal_and_concurrent_busy_errors() {
    within(async {
        let env = TestEnv::new(60, "reject", &[]);
        let running = start_serve(env.config()).await.unwrap();
        let (_, secret) = env.store().token_create("e2e").unwrap();
        let client = http_client(&running, &secret, &ProgressCounter::default()).await;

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
        let slow_fut = ask(&client, "slow-busy", Some(&id));
        let busy_fut = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            ask(&client, "hello", Some(&id)).await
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

        let index = http.get(format!("{admin_base}/")).send().await.unwrap();
        assert!(
            matches!(index.status().as_u16(), 200 | 503),
            "unexpected status for GET /: {}",
            index.status()
        );
        let missing = http
            .get(format!("{admin_base}/missing.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status().as_u16(), 404);

        let login_res = http
            .post(format!("{admin_base}/api/login"))
            .json(&serde_json::json!({ "password": "admin-pass" }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_res.status().as_u16(), 204);
        let cookie = login_res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();

        let create_res = http
            .post(format!("{admin_base}/api/tokens"))
            .header("Cookie", &cookie)
            .json(&serde_json::json!({ "name": "e2e-admin" }))
            .send()
            .await
            .unwrap();
        assert_eq!(create_res.status().as_u16(), 201);
        let created: serde_json::Value = create_res.json().await.unwrap();
        let token_id = created["token"]["id"].as_i64().unwrap();
        let secret1 = created["secret"].as_str().unwrap().to_owned();

        let client = http_client(&running, &secret1, &ProgressCounter::default()).await;
        let (hello_ans, _) = answer_of(&ask(&client, "hello", None).await);
        assert_eq!(hello_ans, "echo: hello");
        let (mem_ans, _) = answer_of(&ask(&client, "memory-roundtrip", None).await);
        assert_eq!(mem_ans, "memory: fake-value");
        let _ = client.cancel().await;

        let convs_res = http
            .get(format!("{admin_base}/api/conversations"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(convs_res.status().as_u16(), 200);
        let convs: Vec<serde_json::Value> = convs_res.json().await.unwrap();
        assert!(
            convs.len() >= 2,
            "expected >= 2 conversations, got {}",
            convs.len()
        );

        let mem_res = http
            .get(format!("{admin_base}/api/memory"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(mem_res.status().as_u16(), 200);
        let mem_entries: Vec<serde_json::Value> = mem_res.json().await.unwrap();
        assert!(
            mem_entries.iter().any(|e| e["key"] == "fake-key"),
            "expected fake-key in {mem_entries:?}"
        );

        let rotate_res = http
            .post(format!("{admin_base}/api/tokens/{token_id}/rotate"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(rotate_res.status().as_u16(), 200);
        let rotated: serde_json::Value = rotate_res.json().await.unwrap();
        let secret2 = rotated["secret"].as_str().unwrap().to_owned();

        assert_eq!(
            post_mcp_status(&http, &mcp_url, &secret1, None, None).await,
            401
        );
        assert_eq!(
            post_mcp_status(&http, &mcp_url, &secret2, None, None).await,
            200
        );

        let revoke_res = http
            .post(format!("{admin_base}/api/tokens/{token_id}/revoke"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(revoke_res.status().as_u16(), 204);
        assert_eq!(
            post_mcp_status(&http, &mcp_url, &secret2, None, None).await,
            401
        );

        let logout_res = http
            .post(format!("{admin_base}/api/logout"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(logout_res.status().as_u16(), 204);

        let session_res = http
            .get(format!("{admin_base}/api/session"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(session_res.status().as_u16(), 401);

        running.shutdown().await;
    })
    .await;
}
