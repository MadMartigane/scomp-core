//! End-to-end integration tests for `scomp-mcp-workbench` and production isolation checks.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use axum::http::StatusCode;
use scomp_mcp_workbench::mcp_client::{self, AskParams, McpEndpoint};
use scomp_mcp_workbench::model::{
    AskRequest, AskResponse, AuthProbeRequest, AuthProbeResponse, CancelRequest,
    CreateTokenRequest, InspectRequest, RevokeTokenRequest, RevokeTokenResponse,
    RunScenarioRequest, SandboxOptions, SandboxStatus, ScenarioId, ScenarioReport, StatusResponse,
    TargetMode, ToolsListRequest, ToolsListResponse, TransportMode, WorkbenchConfig,
    WorkbenchError,
};
use scomp_mcp_workbench::sandbox::{SandboxManager, render_sandbox_toml};
use scomp_mcp_workbench::scenarios::{EXPECTED_MCP_TOOLS, sorted_tool_names};
use scomp_mcp_workbench::web::{AppState, router, serve_with_shutdown};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TEST_TIMEOUT: Duration = Duration::from_secs(90);

static TEST_BINARIES: OnceLock<Result<(PathBuf, PathBuf), String>> = OnceLock::new();

fn workspace_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "failed to resolve workspace root from CARGO_MANIFEST_DIR".into())
}

fn env_override_binary(env_var: &str) -> Result<Option<PathBuf>, String> {
    let Some(raw) = std::env::var_os(env_var) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }

    let path = PathBuf::from(raw);
    if path.is_file() {
        Ok(Some(path))
    } else {
        Err(format!(
            "{env_var} is set to '{}' which does not exist or is not a file",
            path.display()
        ))
    }
}

fn target_debug_dir(root: &Path) -> PathBuf {
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        }
        _ => root.join("target"),
    };
    target_dir.join("debug")
}

fn debug_binary_path(debug_dir: &Path, bin_name: &str) -> Result<PathBuf, String> {
    let path = debug_dir.join(format!("{bin_name}{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "test binary {bin_name} missing after build at '{}'",
            path.display()
        ))
    }
}

fn ensure_test_binaries() -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let result = TEST_BINARIES.get_or_init(|| {
        let fake_override = env_override_binary("SCOMP_WORKBENCH_FAKE_AGENT")?;
        let core_override = env_override_binary("SCOMP_WORKBENCH_SCOMP_CORE")?;

        if let (Some(fake), Some(core)) = (&fake_override, &core_override) {
            return Ok((fake.clone(), core.clone()));
        }

        let root = workspace_root().map_err(|err| err.to_string())?;
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut build_cmd = Command::new(cargo);
        build_cmd.current_dir(&root).args(["build", "--locked"]);
        if fake_override.is_none() {
            build_cmd.args(["-p", "scomp-e2e", "--bin", "fake-acp-agent"]);
        }
        if core_override.is_none() {
            build_cmd.args(["-p", "scomp-core", "--bin", "scomp-core"]);
        }

        let output = build_cmd
            .output()
            .map_err(|err| format!("failed to invoke cargo build for test binaries: {err}"))?;

        if !output.status.success() {
            return Err(format!(
                "cargo build for test binaries exited with {}: stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }

        let debug_dir = target_debug_dir(&root);
        let fake = match fake_override {
            Some(path) => path,
            None => debug_binary_path(&debug_dir, "fake-acp-agent")?,
        };
        let core = match core_override {
            Some(path) => path,
            None => debug_binary_path(&debug_dir, "scomp-core")?,
        };
        Ok((fake, core))
    });

    match result {
        Ok((fake, core)) => Ok((fake.clone(), core.clone())),
        Err(msg) => Err(msg.clone().into()),
    }
}

#[tokio::test]
async fn web_playground_sandbox_lifecycle_ask_progress_and_inspect() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");

        let config = WorkbenchConfig {
            bind: addr,
            fake_agent_bin: Some(fake_agent_bin),
            scomp_core_bin: Some(scomp_core_bin),
            ..WorkbenchConfig::default()
        };
        let state = AppState::new(config);
        let server_handle = tokio::spawn(async move { axum::serve(listener, router(state)).await });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;

        // Static assets return 200 OK.
        for path in [
            "/",
            "/app.js",
            "/transport.js",
            "/simulator.js",
            "/scenarios.js",
            "/inspector.js",
            "/style.css",
        ] {
            let resp = client.get(format!("{base}{path}")).send().await?;
            assert_eq!(resp.status(), StatusCode::OK, "GET {path} failed");
            if path == "/" {
                let body = resp.text().await?;
                assert!(
                    body.contains("MCP Client Simulator"),
                    "GET / missing 'MCP Client Simulator'"
                );
                for forbidden in ["scomp-core State", "tab-memory", "tab-tokens"] {
                    assert!(
                        !body.contains(forbidden),
                        "GET / must not contain legacy marker '{forbidden}'"
                    );
                }
                for required in ["chat-thread", "Conversations"] {
                    assert!(
                        body.contains(required),
                        "GET / missing required marker '{required}'"
                    );
                }
            }
        }

        // Initial status reports sandbox.running == false.
        let status: StatusResponse = client
            .get(format!("{base}/api/status"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(!status.sandbox.running);

        // Start sandbox.
        let started: SandboxStatus = client
            .post(format!("{base}/api/sandbox/start"))
            .json(&SandboxOptions::default())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(started.running);
        let default_token = started
            .default_token
            .clone()
            .ok_or("sandbox start did not return default_token")?;
        let mcp_url = started
            .mcp_url
            .clone()
            .ok_or("sandbox start did not return mcp_url")?;

        // List MCP tools.
        let tools_resp: ToolsListResponse = client
            .post(format!("{base}/api/mcp/tools"))
            .json(&ToolsListRequest {
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                mcp_url: None,
                bearer_token: Some(default_token.clone()),
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let tool_names = sorted_tool_names(tools_resp.tools.iter().map(|t| t.name.as_str()));
        assert_eq!(tool_names, EXPECTED_MCP_TOOLS);

        // Subscribe to SSE /api/events before calling /api/mcp/ask.
        let mut sse_resp = client.get(format!("{base}/api/events")).send().await?;
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let sse_task = tokio::spawn(async move {
            let mut buffer = String::new();
            while let Ok(Some(chunk)) = sse_resp.chunk().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                if buffer.contains("event: progress") || buffer.contains("\"type\":\"progress\"") {
                    return true;
                }
            }
            false
        });

        // Call /api/mcp/ask with "memory-roundtrip".
        let ask_resp: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "memory-roundtrip".to_owned(),
                conversation_id: None,
                mcp_url: None,
                bearer_token: Some(default_token.clone()),
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(ask_resp.ok, "ask failed: {:?}", ask_resp.error);
        assert_eq!(ask_resp.answer.as_deref(), Some("memory: fake-value"));
        assert!(!ask_resp.progress.is_empty());
        let conversation_id = ask_resp
            .conversation_id
            .clone()
            .ok_or("ask response missing conversation_id")?;

        let saw_sse_progress = tokio::time::timeout(Duration::from_secs(5), sse_task).await??;
        assert!(
            saw_sse_progress,
            "expected SSE progress event on /api/events"
        );

        // Inspect sandbox state.
        let inspect_json: serde_json::Value = client
            .post(format!("{base}/api/inspect"))
            .json(&InspectRequest {
                target: TargetMode::Sandbox,
                config_path: None,
                admin_url: None,
                admin_password: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let has_fake_key = inspect_json["memory"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["key"] == "fake-key"));
        assert!(has_fake_key, "expected fake-key in memory: {inspect_json}");
        let has_conversation = inspect_json["conversations"]
            .as_array()
            .is_some_and(|convs| {
                convs
                    .iter()
                    .any(|conv| conv["conversation_id"] == conversation_id)
            });
        assert!(
            has_conversation,
            "expected {conversation_id} in conversations: {inspect_json}"
        );

        // Load conversation history via ACP session/load replay before restart.
        let expected_items = [
            serde_json::json!({
                "kind": "message",
                "role": "user",
                "text": "memory-roundtrip",
            }),
            serde_json::json!({
                "kind": "message",
                "role": "assistant",
                "text": "memory: fake-value",
            }),
        ];
        let history_resp: serde_json::Value = client
            .post(format!("{base}/api/conversations/history"))
            .json(&scomp_mcp_workbench::model::ConversationHistoryRequest {
                target: TargetMode::Sandbox,
                conversation_id: conversation_id.clone(),
                mcp_url: None,
                bearer_token: None,
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(history_resp["conversation_id"], conversation_id);
        let items = history_resp["items"]
            .as_array()
            .ok_or("history response missing items array")?;
        assert_eq!(
            items.as_slice(),
            &expected_items,
            "unexpected replayed items: {history_resp}"
        );

        // Verify External ("Real Server") mode loads history via Bearer token with no admin password.
        let ext_history_resp: serde_json::Value = client
            .post(format!("{base}/api/conversations/history"))
            .json(&scomp_mcp_workbench::model::ConversationHistoryRequest {
                target: TargetMode::External,
                conversation_id: conversation_id.clone(),
                mcp_url: Some(mcp_url.clone()),
                bearer_token: Some(default_token.clone()),
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(ext_history_resp["conversation_id"], conversation_id);
        let ext_items = ext_history_resp["items"]
            .as_array()
            .ok_or("external history response missing items array")?;
        assert_eq!(
            ext_items.as_slice(),
            &expected_items,
            "unexpected external replayed items: {ext_history_resp}"
        );

        let ext_unauth_resp = client
            .post(format!("{base}/api/conversations/history"))
            .json(&scomp_mcp_workbench::model::ConversationHistoryRequest {
                target: TargetMode::External,
                conversation_id: conversation_id.clone(),
                mcp_url: Some(mcp_url.clone()),
                bearer_token: Some("invalid-token".to_owned()),
                config_path: None,
            })
            .send()
            .await?;
        assert_eq!(
            ext_unauth_resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 for invalid bearer token on external history request"
        );

        // Probe auth / Origin / Host enforcement.
        let probe_resp: AuthProbeResponse = client
            .post(format!("{base}/api/mcp/probe-auth"))
            .json(&AuthProbeRequest {
                mcp_url,
                valid_token: Some(default_token.clone()),
                revoked_token: None,
                custom_origin: None,
                custom_host: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            probe_resp.all_passed,
            "auth probe failed: {:?}",
            probe_resp.cases
        );

        // Restart sandbox and resume the previous conversation.
        let restarted: SandboxStatus = client
            .post(format!("{base}/api/sandbox/restart"))
            .json(&Option::<SandboxOptions>::None)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(restarted.running);
        assert_eq!(restarted.restart_count, 1);

        let resume_token = restarted.default_token.unwrap_or(default_token);
        let resumed_resp: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "session".to_owned(),
                conversation_id: Some(conversation_id),
                mcp_url: None,
                bearer_token: Some(resume_token),
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            resumed_resp.ok,
            "resume ask failed: {:?}",
            resumed_resp.error
        );
        assert!(
            resumed_resp
                .answer
                .as_deref()
                .is_some_and(|ans| ans.contains("resumed=true")),
            "expected resumed=true in answer, got {:?}",
            resumed_resp.answer
        );

        // Stop sandbox cleanly.
        let stopped: SandboxStatus = client
            .post(format!("{base}/api/sandbox/stop"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(!stopped.running);

        server_handle.abort();
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?
}

async fn run_workbench_cli(
    args: &[&str],
    envs: &[(&str, &Path)],
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let bin = env!("CARGO_BIN_EXE_scomp-mcp-workbench");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args).kill_on_drop(true);
    for (key, value) in envs {
        cmd.env(key, value);
    }

    let output = tokio::time::timeout(TEST_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "scomp-mcp-workbench {:?} timed out after {}s",
                args,
                TEST_TIMEOUT.as_secs()
            )
        })??;
    Ok(output)
}

async fn with_test_sandbox<F>(fake_agent_bin: &Path, f: F) -> TestResult
where
    F: AsyncFnOnce(String, String) -> TestResult,
{
    let sandbox = SandboxManager::new();
    let result = async {
        let status = sandbox
            .start(fake_agent_bin, SandboxOptions::default())
            .await?;
        let mcp_url = status
            .mcp_url
            .ok_or("sandbox start did not return mcp_url")?;
        let token = status
            .default_token
            .ok_or("sandbox start did not return default_token")?;
        f(mcp_url, token).await
    }
    .await;
    sandbox.stop().await;
    result
}

#[tokio::test]
async fn cli_verify_all_sandbox_passes() -> TestResult {
    let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;
    let output = run_workbench_cli(
        &["verify", "all", "--target", "sandbox", "--json"],
        &[
            ("SCOMP_WORKBENCH_FAKE_AGENT", &fake_agent_bin),
            ("SCOMP_WORKBENCH_SCOMP_CORE", &scomp_core_bin),
        ],
    )
    .await?;

    assert!(
        output.status.success(),
        "cli verify failed with status {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let reports: Vec<ScenarioReport> = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reports.len(), ScenarioId::all().len());
    for report in &reports {
        assert!(
            report.passed,
            "scenario {} failed: {} ({:?})",
            report.id, report.summary, report.steps
        );
    }
    Ok(())
}

#[tokio::test]
async fn cli_ask_http_stdio_and_error_exit() -> TestResult {
    let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;

    with_test_sandbox(&fake_agent_bin, async |mcp_url, token| {
        let ok_output = run_workbench_cli(
            &[
                "ask",
                "--transport",
                "http",
                "--mcp-url",
                &mcp_url,
                "--token",
                &token,
                "hello",
            ],
            &[],
        )
        .await?;
        assert_eq!(
            ok_output.status.code(),
            Some(0),
            "cli ask http failed: stderr={}",
            String::from_utf8_lossy(&ok_output.stderr)
        );
        let ok_json: serde_json::Value = serde_json::from_slice(&ok_output.stdout)?;
        assert_eq!(ok_json["answer"].as_str(), Some("echo: hello"));
        assert!(
            ok_json["conversation_id"]
                .as_str()
                .is_some_and(|id| id.len() == 32),
            "expected 32-hex conversation_id in {ok_json}"
        );
        assert!(
            ok_json["progress_count"].as_u64().is_some_and(|n| n > 0),
            "expected positive progress_count in {ok_json}"
        );

        let err_output = run_workbench_cli(
            &[
                "ask",
                "--transport",
                "http",
                "--mcp-url",
                &mcp_url,
                "--token",
                &token,
                "--conversation-id",
                "0000",
                "history",
            ],
            &[],
        )
        .await?;
        assert_eq!(
            err_output.status.code(),
            Some(1),
            "expected exit code 1 for unknown conversation_id, got {:?}, stdout={}",
            err_output.status.code(),
            String::from_utf8_lossy(&err_output.stdout)
        );
        let stderr = String::from_utf8_lossy(&err_output.stderr);
        assert!(
            stderr.contains("unknown conversation_id: 0000"),
            "expected unknown conversation_id error on stderr, got: {stderr}"
        );
        Ok(())
    })
    .await?;

    let dir = tempfile::tempdir()?;
    let workdir = dir.path().join("assistant");
    std::fs::create_dir_all(&workdir)?;
    std::fs::write(workdir.join("AGENTS.md"), "# Test Assistant\n")?;
    let config_path = dir.path().join("scomp.toml");
    let toml_text = render_sandbox_toml(&SandboxOptions::default())?;
    std::fs::write(&config_path, toml_text)?;
    scomp_mcp_workbench::sandbox::seed_sandbox_harness(
        &dir.path().join("scomp.db"),
        &fake_agent_bin,
        &SandboxOptions::default(),
    )?;
    let config_arg = config_path.to_string_lossy().into_owned();

    let stdio_output = run_workbench_cli(
        &[
            "ask",
            "--transport",
            "stdio",
            "--config",
            &config_arg,
            "hello",
        ],
        &[("SCOMP_WORKBENCH_SCOMP_CORE", &scomp_core_bin)],
    )
    .await?;
    assert_eq!(
        stdio_output.status.code(),
        Some(0),
        "cli ask stdio failed: stderr={}",
        String::from_utf8_lossy(&stdio_output.stderr)
    );
    let stdio_json: serde_json::Value = serde_json::from_slice(&stdio_output.stdout)?;
    assert_eq!(stdio_json["answer"].as_str(), Some("echo: hello"));
    assert!(
        stdio_json["conversation_id"]
            .as_str()
            .is_some_and(|id| id.len() == 32),
        "expected 32-hex conversation_id in {stdio_json}"
    );
    Ok(())
}

#[tokio::test]
async fn sandbox_restart_persists_load_only_options() -> TestResult {
    let (fake_agent_bin, _) = ensure_test_binaries()?;
    let manager = SandboxManager::new();
    manager
        .start(&fake_agent_bin, SandboxOptions::default())
        .await?;
    let options = SandboxOptions {
        load_only: true,
        ..SandboxOptions::default()
    };
    let status = manager.restart(Some(options.clone())).await?;
    assert_eq!(status.options, Some(options));

    let db_path = manager.db_path().await.ok_or("missing sandbox database")?;
    let store = scomp_storage::Store::open(&db_path)?;
    let harness = store.harness_get("fake")?.ok_or("missing fake harness")?;
    assert_eq!(harness.args, vec!["--load-only"]);
    manager.stop().await;
    Ok(())
}

#[tokio::test]
async fn cli_probe_auth_passes_and_fails_exit_codes() -> TestResult {
    let (fake_agent_bin, _) = ensure_test_binaries()?;

    with_test_sandbox(&fake_agent_bin, async |mcp_url, valid_token| {
        let pass_output = run_workbench_cli(
            &["probe-auth", "--mcp-url", &mcp_url, "--token", &valid_token],
            &[],
        )
        .await?;
        assert_eq!(
            pass_output.status.code(),
            Some(0),
            "cli probe-auth pass case failed: stderr={}",
            String::from_utf8_lossy(&pass_output.stderr)
        );
        let pass_stdout = String::from_utf8_lossy(&pass_output.stdout);
        assert!(
            pass_stdout.contains("[PASS] Valid Bearer token"),
            "expected [PASS] Valid Bearer token in stdout, got: {pass_stdout}"
        );
        assert!(
            !pass_stdout.contains("[FAIL]"),
            "unexpected [FAIL] in passing probe-auth output: {pass_stdout}"
        );

        let fail_output = run_workbench_cli(
            &[
                "probe-auth",
                "--mcp-url",
                &mcp_url,
                "--token",
                "invalid-token",
            ],
            &[],
        )
        .await?;
        assert_eq!(
            fail_output.status.code(),
            Some(1),
            "expected exit code 1 for probe-auth with invalid token, got {:?}",
            fail_output.status.code()
        );
        let fail_stdout = String::from_utf8_lossy(&fail_output.stdout);
        assert!(
            fail_stdout.contains("[FAIL] Valid Bearer token"),
            "expected [FAIL] Valid Bearer token in stdout, got: {fail_stdout}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cli_verify_table_and_external_rejection() -> TestResult {
    let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;

    let table_output = run_workbench_cli(
        &["verify", "tools-contract", "--target", "sandbox"],
        &[
            ("SCOMP_WORKBENCH_FAKE_AGENT", &fake_agent_bin),
            ("SCOMP_WORKBENCH_SCOMP_CORE", &scomp_core_bin),
        ],
    )
    .await?;
    assert_eq!(
        table_output.status.code(),
        Some(0),
        "cli verify table failed: stderr={}",
        String::from_utf8_lossy(&table_output.stderr)
    );
    let table_stdout = String::from_utf8_lossy(&table_output.stdout);
    assert!(
        table_stdout.contains("[PASS] tools-contract"),
        "expected [PASS] tools-contract in stdout, got: {table_stdout}"
    );
    assert!(
        table_stdout.contains("Summary: 1/1 scenarios passed"),
        "expected summary table line in stdout, got: {table_stdout}"
    );

    let external_output =
        run_workbench_cli(&["verify", "restart-resume", "--target", "external"], &[]).await?;
    assert_eq!(
        external_output.status.code(),
        Some(1),
        "expected exit code 1 for sandbox-only scenario in external mode, got {:?}",
        external_output.status.code()
    );
    let external_stdout = String::from_utf8_lossy(&external_output.stdout);
    assert!(
        external_stdout.contains("[FAIL] restart-resume"),
        "expected [FAIL] restart-resume in stdout, got: {external_stdout}"
    );
    assert!(
        external_stdout.contains("--target sandbox"),
        "expected sandbox requirement detail in stdout, got: {external_stdout}"
    );
    assert!(
        external_stdout.contains("Summary: 0/1 scenarios passed"),
        "expected 0/1 summary in stdout, got: {external_stdout}"
    );
    Ok(())
}

#[test]
fn production_crates_do_not_depend_on_workbench() -> TestResult {
    let root = workspace_root()?;
    let production_manifests = [
        "crates/server-core/Cargo.toml",
        "crates/admin-api/Cargo.toml",
        "crates/admin-ui/Cargo.toml",
        "crates/xtask/Cargo.toml",
    ];

    for rel_path in production_manifests {
        let full_path = root.join(rel_path);
        let contents = std::fs::read_to_string(&full_path)?;
        assert!(
            !contents.contains("scomp-mcp-workbench"),
            "{rel_path} must not reference scomp-mcp-workbench"
        );
        assert!(
            !contents.contains("mcp-workbench"),
            "{rel_path} must not reference mcp-workbench"
        );
    }

    Ok(())
}

#[tokio::test]
async fn web_live_cancel_and_client_timeout_e2e() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");

        let state = AppState::new(WorkbenchConfig {
            bind: addr,
            fake_agent_bin: Some(fake_agent_bin),
            scomp_core_bin: Some(scomp_core_bin),
            ..WorkbenchConfig::default()
        });
        let server_state = state.clone();
        let server_handle =
            tokio::spawn(async move { axum::serve(listener, router(server_state)).await });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;

        let started: SandboxStatus = client
            .post(format!("{base}/api/sandbox/start"))
            .json(&SandboxOptions::default())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let token = started
            .default_token
            .ok_or("sandbox start did not return default_token")?;
        let mcp_url = started
            .mcp_url
            .ok_or("sandbox start did not return mcp_url")?;

        // Seed a conversation so we can verify session usability after cancellation and timeout.
        let seed_resp: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "hello".to_owned(),
                conversation_id: None,
                mcp_url: None,
                bearer_token: Some(token.clone()),
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(seed_resp.ok);
        let conv_id = seed_resp
            .conversation_id
            .ok_or("seed ask missing conversation_id")?;

        // Subscribe to SSE to observe progress for the active slow-busy request.
        let mut sse_resp = client.get(format!("{base}/api/events")).send().await?;
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let sse_task = tokio::spawn(async move {
            let mut buffer = String::new();
            while let Ok(Some(chunk)) = sse_resp.chunk().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                if buffer.contains("\"request_id\":\"e2e-cancel-req\"")
                    && buffer.contains("\"type\":\"progress\"")
                {
                    return true;
                }
            }
            false
        });

        let cancel_base = base.clone();
        let cancel_client = client.clone();
        let cancel_token = token.clone();
        let cancel_conv_id = conv_id.clone();
        let ask_handle = tokio::spawn(async move {
            cancel_client
                .post(format!("{cancel_base}/api/mcp/ask"))
                .json(&AskRequest {
                    request_id: Some("e2e-cancel-req".to_owned()),
                    transport: TransportMode::Http,
                    target: TargetMode::Sandbox,
                    question: "slow-busy".to_owned(),
                    conversation_id: Some(cancel_conv_id),
                    mcp_url: None,
                    bearer_token: Some(cancel_token),
                    config_path: None,
                    timeout_secs: Some(30),
                })
                .send()
                .await
        });

        let saw_running = tokio::time::timeout(Duration::from_secs(10), sse_task).await??;
        assert!(saw_running, "expected SSE progress event for slow-busy");

        let cancel_resp: serde_json::Value = client
            .post(format!("{base}/api/mcp/cancel"))
            .json(&CancelRequest {
                request_id: Some("e2e-cancel-req".to_owned()),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(cancel_resp["cancelled"], 1);

        let cancelled_http = ask_handle.await??;
        assert_eq!(cancelled_http.status(), StatusCode::CONFLICT);
        assert!(
            state
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "state.in_flight must be empty after live cancellation"
        );

        // Release parked slow-busy worker and verify conversation remains usable.
        let release_resp: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "release-slow".to_owned(),
                conversation_id: None,
                mcp_url: None,
                bearer_token: Some(token.clone()),
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(release_resp.ok);

        let post_cancel_resp: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "hello".to_owned(),
                conversation_id: Some(conv_id.clone()),
                mcp_url: None,
                bearer_token: Some(token.clone()),
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(post_cancel_resp.ok);
        assert_eq!(post_cancel_resp.answer.as_deref(), Some("echo: hello"));

        // Client-side timeout over HTTP fires at 1s while sandbox turn_timeout_secs is 30s.
        let endpoint = McpEndpoint::http(&mcp_url, Some(&token));
        let http_timeout_started = std::time::Instant::now();
        let timeout_err = mcp_client::ask(
            &endpoint,
            AskParams {
                request_id: "e2e-client-timeout-http",
                question: "sleep",
                conversation_id: None,
                timeout: Some(Duration::from_secs(1)),
                cancel_token: None,
                broadcaster: None,
            },
        )
        .await;
        match timeout_err {
            Err(WorkbenchError::Mcp(msg)) => {
                assert!(
                    msg.contains("ask_assistant timed out after 1s"),
                    "unexpected client timeout message: {msg}"
                );
            }
            other => {
                return Err(format!("expected WorkbenchError::Mcp timeout, got {other:?}").into());
            }
        }
        assert!(
            http_timeout_started.elapsed() < Duration::from_secs(10),
            "HTTP client timeout teardown took too long: {:?}",
            http_timeout_started.elapsed()
        );

        // Sandbox server remains responsive on fresh turns after HTTP client timeout teardown.
        let post_http_timeout = mcp_client::ask(
            &endpoint,
            AskParams {
                request_id: "e2e-post-http-timeout",
                question: "hello",
                conversation_id: None,
                timeout: Some(Duration::from_secs(10)),
                cancel_token: None,
                broadcaster: None,
            },
        )
        .await?;
        assert!(post_http_timeout.ok);
        assert_eq!(post_http_timeout.answer.as_deref(), Some("echo: hello"));

        // Direct `ask_with_client` client-side timeout also triggers cleanly without hanging.
        let stdio_config_path = state
            .sandbox
            .config_path()
            .await
            .ok_or("sandbox missing config_path")?;
        let scomp_core_bin =
            scomp_mcp_workbench::sandbox::require_scomp_core(None, Some(&state.config))?;
        let stdio_endpoint = McpEndpoint::stdio(scomp_core_bin, stdio_config_path);
        let stdio_relay = mcp_client::ProgressRelay::new("e2e-stdio-timeout", None);
        let stdio_client = mcp_client::connect(&stdio_endpoint, stdio_relay.clone()).await?;

        let stdio_timeout_started = std::time::Instant::now();
        let stdio_timeout_err = mcp_client::ask_with_client(
            &stdio_client,
            &stdio_relay,
            "e2e-stdio-timeout",
            "sleep",
            None,
            Some(Duration::from_secs(1)),
            None,
        )
        .await;
        match stdio_timeout_err {
            Err(WorkbenchError::Mcp(msg)) => {
                assert!(
                    msg.contains("ask_assistant timed out after 1s"),
                    "unexpected stdio client timeout message: {msg}"
                );
            }
            other => {
                return Err(format!("expected WorkbenchError::Mcp timeout, got {other:?}").into());
            }
        }
        tokio::time::timeout(Duration::from_secs(5), stdio_client.cancel()).await??;
        assert!(
            stdio_timeout_started.elapsed() < Duration::from_secs(10),
            "stdio client timeout teardown took too long: {:?}",
            stdio_timeout_started.elapsed()
        );

        let _ = client
            .post(format!("{base}/api/sandbox/stop"))
            .send()
            .await?;
        server_handle.abort();
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?
}

#[tokio::test]
async fn web_tokens_stdio_scenarios_and_auto_start_serve() -> TestResult {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");

        let shutdown = CancellationToken::new();
        let config = WorkbenchConfig {
            bind: addr,
            fake_agent_bin: Some(fake_agent_bin),
            scomp_core_bin: Some(scomp_core_bin),
            auto_start_sandbox: true,
            ..WorkbenchConfig::default()
        };
        let serve_handle = tokio::spawn(serve_with_shutdown(listener, config, shutdown.clone()));

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;

        // Auto-started sandbox is already running on startup.
        let status: StatusResponse = client
            .get(format!("{base}/api/status"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            status.sandbox.running,
            "expected auto_start_sandbox=true to start sandbox on boot"
        );
        let default_token = status
            .sandbox
            .default_token
            .ok_or("auto-started sandbox missing default_token")?;
        let mcp_url = status
            .sandbox
            .mcp_url
            .ok_or("auto-started sandbox missing mcp_url")?;

        // Create and use a secondary token, then revoke it and verify rejection.
        let created: serde_json::Value = client
            .post(format!("{base}/api/sandbox/token"))
            .json(&CreateTokenRequest {
                name: Some("e2e-secondary".to_owned()),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let custom_id = created["token"]["id"]
            .as_i64()
            .ok_or("missing token id in /api/sandbox/token response")?;
        let custom_secret = created["secret"]
            .as_str()
            .ok_or("missing secret in /api/sandbox/token response")?
            .to_owned();

        let tools_with_custom: ToolsListResponse = client
            .post(format!("{base}/api/mcp/tools"))
            .json(&ToolsListRequest {
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                mcp_url: None,
                bearer_token: Some(custom_secret.clone()),
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(tools_with_custom.tools[0].name, "ask_assistant");

        let revoked: RevokeTokenResponse = client
            .post(format!("{base}/api/sandbox/token/revoke"))
            .json(&RevokeTokenRequest { id: custom_id })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(revoked.revoked);

        let rejected_ask = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Http,
                target: TargetMode::Sandbox,
                question: "hello".to_owned(),
                conversation_id: None,
                mcp_url: None,
                bearer_token: Some(custom_secret.clone()),
                config_path: None,
                timeout_secs: Some(10),
            })
            .send()
            .await?;
        assert_eq!(rejected_ask.status(), StatusCode::BAD_GATEWAY);

        let probe_resp: AuthProbeResponse = client
            .post(format!("{base}/api/mcp/probe-auth"))
            .json(&AuthProbeRequest {
                mcp_url,
                valid_token: Some(default_token),
                revoked_token: Some(custom_secret),
                custom_origin: None,
                custom_host: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            probe_resp.all_passed,
            "probe failed: {:?}",
            probe_resp.cases
        );

        // Stdio transport via HTTP API (/api/mcp/tools and /api/mcp/ask).
        let stdio_tools: ToolsListResponse = client
            .post(format!("{base}/api/mcp/tools"))
            .json(&ToolsListRequest {
                transport: TransportMode::Stdio,
                target: TargetMode::Sandbox,
                mcp_url: None,
                bearer_token: None,
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut stdio_names: Vec<&str> =
            stdio_tools.tools.iter().map(|t| t.name.as_str()).collect();
        stdio_names.sort_unstable();
        assert_eq!(
            stdio_names,
            vec![
                "ask_assistant",
                "memory_delete",
                "memory_get",
                "memory_list",
                "memory_set",
            ]
        );

        let stdio_ask: AskResponse = client
            .post(format!("{base}/api/mcp/ask"))
            .json(&AskRequest {
                request_id: None,
                transport: TransportMode::Stdio,
                target: TargetMode::Sandbox,
                question: "hello".to_owned(),
                conversation_id: None,
                mcp_url: None,
                bearer_token: None,
                config_path: None,
                timeout_secs: Some(20),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(stdio_ask.ok, "stdio ask failed: {:?}", stdio_ask.error);
        assert_eq!(stdio_ask.answer.as_deref(), Some("echo: hello"));

        // Run scenario via POST /api/scenarios/run and verify ScenarioFinished SSE delivery.
        let mut sse_resp = client.get(format!("{base}/api/events")).send().await?;
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let sse_task = tokio::spawn(async move {
            let mut buffer = String::new();
            while let Ok(Some(chunk)) = sse_resp.chunk().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                if (buffer.contains("event: scenario_finished")
                    || buffer.contains("\"type\":\"scenario_finished\""))
                    && buffer.contains("\"tools-contract\"")
                {
                    return true;
                }
            }
            false
        });

        let reports: Vec<ScenarioReport> = client
            .post(format!("{base}/api/scenarios/run"))
            .json(&RunScenarioRequest {
                scenario: Some(ScenarioId::ToolsContract),
                target: TargetMode::Sandbox,
                mcp_url: None,
                bearer_token: None,
                config_path: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].id, ScenarioId::ToolsContract);
        assert!(reports[0].passed);

        let saw_scenario_sse = tokio::time::timeout(Duration::from_secs(5), sse_task).await??;
        assert!(
            saw_scenario_sse,
            "expected SSE scenario_finished event on /api/events"
        );

        shutdown.cancel();
        serve_handle.await??;
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?
}
