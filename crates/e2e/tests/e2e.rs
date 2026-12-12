//! End-to-end tests: the real `scomp-core` against the deterministic fake ACP agent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
        Self::with_admin_password(turn_timeout_secs, permission_default, fake_args, None)
    }

    fn with_admin_password(
        turn_timeout_secs: u64,
        permission_default: &str,
        fake_args: &[&str],
        password_hash: Option<&str>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("assistant")).unwrap();
        std::fs::write(dir.path().join("assistant/AGENTS.md"), "test assistant").unwrap();
        let args = fake_args
            .iter()
            .map(|arg| format!("{arg:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let admin_password_line = password_hash
            .map(|hash| format!("password_hash = {hash:?}\n"))
            .unwrap_or_default();
        let text = format!(
            r#"database = "scomp.db"
default_harness = "fake"

[assistant]
workdir = "assistant"
turn_timeout_secs = {turn_timeout_secs}
permission_default = "{permission_default}"

[http]
bind = "127.0.0.1:0"

[admin]
bind = "127.0.0.1:0"
{admin_password_line}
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

#[tokio::test(flavor = "multi_thread")]
async fn admin_api_drives_token_and_displays_memory_and_conversations() {
    within(async {
        use tokio::io::AsyncWriteExt;

        let mut cmd = tokio::process::Command::new(SCOMP_CORE);
        cmd.arg("hash-password")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"e2e-admin-password\n").await.unwrap();
        stdin.shutdown().await.unwrap();
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "hash-password failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let hash = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        assert!(hash.starts_with("$argon2"), "unexpected hash: {hash}");

        let env = TestEnv::with_admin_password(60, "reject", &[], Some(&hash));
        let running = start_serve(env.config()).await.unwrap();

        let base = format!("http://{}", running.admin_addr);
        let http = reqwest::Client::new();

        let wrong_login = http
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({ "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_login.status().as_u16(), 401);

        let login = http
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({ "password": "e2e-admin-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status().as_u16(), 204);
        let cookie = login
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        assert!(cookie.starts_with("scomp_admin="), "bad cookie: {cookie}");

        let session = http
            .get(format!("{base}/api/session"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(session.status().as_u16(), 204);

        let created = http
            .post(format!("{base}/api/tokens"))
            .header(reqwest::header::COOKIE, &cookie)
            .json(&serde_json::json!({ "name": "e2e-admin" }))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status().as_u16(), 201);
        let created_json: serde_json::Value = created.json().await.unwrap();
        let token_id = created_json["token"]["id"].as_i64().unwrap();
        let old_secret = created_json["secret"].as_str().unwrap().to_owned();

        let client = http_client(&running, &old_secret, &ProgressCounter::default()).await;
        let (answer, conversation_id) = answer_of(&ask(&client, "memory-roundtrip", None).await);
        assert_eq!(answer, "memory: fake-value");

        let memory_resp = http
            .get(format!("{base}/api/memory"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(memory_resp.status().as_u16(), 200);
        let memory_list: Vec<serde_json::Value> = memory_resp.json().await.unwrap();
        assert!(
            memory_list
                .iter()
                .any(|entry| entry["key"] == "fake-key" && entry["content"] == "fake-value"),
            "missing fake-key in memory: {memory_list:?}"
        );

        let conv_resp = http
            .get(format!("{base}/api/conversations"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(conv_resp.status().as_u16(), 200);
        let conv_list: Vec<serde_json::Value> = conv_resp.json().await.unwrap();
        assert!(
            conv_list
                .iter()
                .any(|entry| entry["conversation_id"] == conversation_id
                    && entry["harness"] == "fake"),
            "missing conversation {conversation_id} in {conv_list:?}"
        );

        let rotated = http
            .post(format!("{base}/api/tokens/{token_id}/rotate"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(rotated.status().as_u16(), 200);
        let rotated_json: serde_json::Value = rotated.json().await.unwrap();
        let new_secret = rotated_json["secret"].as_str().unwrap();
        assert_ne!(new_secret, old_secret);

        let revoked = http
            .post(format!("{base}/api/tokens/{token_id}/revoke"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(revoked.status().as_u16(), 204);

        let logout = http
            .post(format!("{base}/api/logout"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(logout.status().as_u16(), 204);

        let session_after = http
            .get(format!("{base}/api/session"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(session_after.status().as_u16(), 401);

        let _ = client.cancel().await;
        running.shutdown().await;
    })
    .await;
}
