//! End-to-end integration tests for `scomp-mcp-workbench` and production isolation checks.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use axum::http::StatusCode;
use scomp_mcp_workbench::model::{
    AskRequest, AskResponse, AuthProbeRequest, AuthProbeResponse, InspectRequest, SandboxOptions,
    SandboxStatus, ScenarioId, ScenarioReport, StatusResponse, TargetMode, ToolsListRequest,
    ToolsListResponse, TransportMode, WorkbenchConfig,
};
use scomp_mcp_workbench::sandbox::resolve_binary;
use scomp_mcp_workbench::web::{AppState, router};
use tokio::net::TcpListener;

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

fn find_workspace_binary(root: &Path, env_var: &str, bin_name: &str) -> Option<PathBuf> {
    if let Some(found) = resolve_binary(None, env_var, bin_name) {
        return Some(found);
    }

    let file_name = format!("{bin_name}{}", std::env::consts::EXE_SUFFIX);
    for profile in ["debug", "release"] {
        let candidate = root.join("target").join(profile).join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn ensure_test_binaries() -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let result = TEST_BINARIES.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| "failed to resolve workspace root".to_owned())?;

        let find_bins = || {
            (
                find_workspace_binary(root, "SCOMP_WORKBENCH_FAKE_AGENT", "fake-acp-agent"),
                find_workspace_binary(root, "SCOMP_WORKBENCH_SCOMP_CORE", "scomp-core"),
            )
        };

        if let (Some(fake), Some(core)) = find_bins() {
            return Ok((fake, core));
        }

        let status = Command::new("cargo")
            .current_dir(root)
            .args([
                "build",
                "--locked",
                "-p",
                "scomp-e2e",
                "--bin",
                "fake-acp-agent",
                "-p",
                "scomp-core",
                "--bin",
                "scomp-core",
            ])
            .status()
            .map_err(|err| format!("failed to invoke cargo build for test binaries: {err}"))?;

        if !status.success() {
            return Err(format!("cargo build for test binaries exited with {status}"));
        }

        match find_bins() {
            (Some(fake), Some(core)) => Ok((fake, core)),
            (fake, core) => Err(format!(
                "test binaries still missing after build (fake-acp-agent={fake:?}, scomp-core={core:?})"
            )),
        }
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
        for path in ["/", "/app.js", "/style.css"] {
            let resp = client.get(format!("{base}{path}")).send().await?;
            assert_eq!(resp.status(), StatusCode::OK, "GET {path} failed");
            if path == "/" {
                let body = resp.text().await?;
                assert!(
                    body.contains("MCP Client Simulator"),
                    "GET / missing 'MCP Client Simulator'"
                );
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
        let tool_names: Vec<&str> = tools_resp.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tool_names, vec!["ask_assistant"]);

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

#[test]
fn cli_verify_all_sandbox_passes() -> TestResult {
    let (fake_agent_bin, scomp_core_bin) = ensure_test_binaries()?;
    let bin = env!("CARGO_BIN_EXE_scomp-mcp-workbench");

    let output = Command::new(bin)
        .args(["verify", "all", "--target", "sandbox", "--json"])
        .env("SCOMP_WORKBENCH_FAKE_AGENT", &fake_agent_bin)
        .env("SCOMP_WORKBENCH_SCOMP_CORE", &scomp_core_bin)
        .output()?;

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
