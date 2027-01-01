//! Isolated ACP harness connectivity check (`scomp-core check-harness`).

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use scomp_acp_bridge::{
    AcpHarness, AcpHarnessConfig, Harness, HarnessError, PermissionDefault, Turn, TurnOutcome,
};
use scomp_storage::Store;
use tokio::sync::mpsc;

use crate::RunError;
use crate::config::{Config, ConfigError};
use crate::resolve_harness_workdir;

const PING_PROMPT: &str = "ping";
const PING_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoginSpec {
    pub(crate) program: PathBuf,
    pub(crate) args: &'static [&'static str],
    pub(crate) remove_env: &'static [&'static str],
    pub(crate) hint_env_key: &'static str,
}

pub(crate) fn login_spec_for(harness_command: &str) -> Option<LoginSpec> {
    let path = Path::new(harness_command);
    let file_name = path.file_name().and_then(|name| name.to_str());
    match file_name {
        Some("agy") => Some(LoginSpec {
            program: PathBuf::from(harness_command),
            args: &["login"],
            remove_env: &["DBUS_SESSION_BUS_ADDRESS"],
            hint_env_key: "HOME",
        }),
        Some("vibe-acp") => {
            let sibling_vibe = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(|parent| parent.join("vibe"))
                .filter(|candidate| candidate.is_file());
            let program = sibling_vibe.unwrap_or_else(|| PathBuf::from("vibe"));
            Some(LoginSpec {
                program,
                args: &["--setup"],
                remove_env: &[],
                hint_env_key: "VIBE_HOME",
            })
        }
        _ => None,
    }
}

pub(crate) fn build_login_command(spec: &LoginSpec, env: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(&spec.program);
    command.args(spec.args);
    command.envs(env);
    for key in spec.remove_env {
        command.env_remove(key);
    }
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
}

fn format_shell_token(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '=' | '+')
        });
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

pub(crate) fn format_manual_login_hint(
    harness_command: &str,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let spec = login_spec_for(harness_command)?;
    let mut parts = Vec::new();
    if let Some(value) = env.get(spec.hint_env_key) {
        parts.push(format!(
            "{}={}",
            spec.hint_env_key,
            format_shell_token(value)
        ));
    }
    for key in spec.remove_env {
        parts.push("env".to_owned());
        parts.push("-u".to_owned());
        parts.push((*key).to_owned());
    }
    parts.push(format_shell_token(&spec.program.to_string_lossy()));
    for arg in spec.args {
        parts.push((*arg).to_owned());
    }
    Some(parts.join(" "))
}

async fn ping_harness(harness: &dyn Harness) -> Result<TurnOutcome, HarnessError> {
    let (progress_tx, _progress_rx) = mpsc::unbounded_channel();
    let result = harness
        .ask(
            Turn {
                session_id: None,
                question: PING_PROMPT.to_owned(),
            },
            progress_tx,
        )
        .await;
    harness.shutdown().await;
    result
}

async fn check_with_login<M, L, LFut>(
    make_harness: M,
    name: &str,
    command: &str,
    env: &BTreeMap<String, String>,
    interactive_login_allowed: bool,
    run_login: L,
) -> Result<(), String>
where
    M: Fn() -> Arc<dyn Harness>,
    L: FnOnce(LoginSpec) -> LFut,
    LFut: Future<Output = Result<(), String>>,
{
    let first = ping_harness(make_harness().as_ref()).await;
    match first {
        Ok(_) => Ok(()),
        Err(HarnessError::AuthRequired(reason)) => {
            let Some(spec) = login_spec_for(command) else {
                return Err(format!(
                    "harness \"{name}\" requires authentication ({reason}), and interactive login is not supported for command \"{command}\""
                ));
            };
            let hint = format_manual_login_hint(command, env)
                .unwrap_or_else(|| spec.program.to_string_lossy().into_owned());
            if !interactive_login_allowed {
                return Err(format!(
                    "harness \"{name}\" requires authentication ({reason}). Run manually:\n  {hint}"
                ));
            }
            if let Err(login_error) = run_login(spec).await {
                return Err(format!(
                    "interactive login failed for harness \"{name}\": {login_error}. Run manually:\n  {hint}"
                ));
            }
            ping_harness(make_harness().as_ref())
                .await
                .map(|_| ())
                .map_err(|retry_error| {
                    format!(
                        "harness \"{name}\" still failed after login: {retry_error}. Run manually:\n  {hint}"
                    )
                })
        }
        Err(error) => Err(format!("harness \"{name}\" ping failed: {error}")),
    }
}

fn run_interactive_login(spec: &LoginSpec, env: &BTreeMap<String, String>) -> Result<(), String> {
    let status = build_login_command(spec, env)
        .status()
        .map_err(|error| format!("failed to launch {}: {error}", spec.program.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} exited with status {status}",
            spec.program.display()
        ))
    }
}

pub(crate) fn run(config: &Config, name: &str, no_login: bool) -> Result<(), RunError> {
    if name.trim().is_empty() {
        return Err(RunError::HarnessCheck(
            "harness name must not be empty".to_owned(),
        ));
    }

    let store = Store::open(&config.database)?;
    let harness_record = store
        .harness_get(name)?
        .ok_or_else(|| RunError::HarnessCheck(format!("harness \"{name}\" not found in SQLite")))?;
    if !harness_record.enabled {
        let _ = writeln!(
            std::io::stderr(),
            "warning: harness \"{name}\" is currently disabled in SQLite"
        );
    }

    let base_workdir =
        config
            .assistant
            .workdir
            .canonicalize()
            .map_err(|_| ConfigError::Invalid {
                name: "assistant.workdir".to_owned(),
                message: format!("{} does not exist", config.assistant.workdir.display()),
            })?;
    let harness_workdir =
        resolve_harness_workdir(&base_workdir, harness_record.workdir.as_deref())?;
    let turn_timeout = Duration::from_secs(
        harness_record
            .turn_timeout_secs
            .unwrap_or(config.assistant.turn_timeout_secs)
            .min(PING_TIMEOUT_SECS),
    );

    let harness_command = harness_record.command.clone();
    let harness_env = harness_record.env.clone();
    let acp_config = AcpHarnessConfig {
        command: harness_record.command,
        args: harness_record.args,
        env: harness_record.env,
        model: harness_record.model,
        workdir: harness_workdir,
        turn_timeout,
        permission_default: PermissionDefault::Reject,
        mcp_servers: Vec::new(),
    };

    let interactive_login_allowed = !no_login && std::io::stdin().is_terminal();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(check_with_login(
        || Arc::new(AcpHarness::new(acp_config.clone())),
        name,
        &harness_command,
        &harness_env,
        interactive_login_allowed,
        |spec| {
            let env = harness_env.clone();
            async move {
                let _ = writeln!(
                    std::io::stderr(),
                    "scomp-core: authentication required for harness \"{name}\"; launching interactive login"
                );
                run_interactive_login(&spec, &env)
            }
        },
    ));

    match result {
        Ok(()) => {
            let _ = writeln!(std::io::stdout(), "harness \"{name}\": ok");
            Ok(())
        }
        Err(message) => Err(RunError::HarnessCheck(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use scomp_acp_bridge::{BoxFuture, LoadedSession, Progress};

    struct SequenceHarness {
        outcomes: Arc<Mutex<VecDeque<Result<TurnOutcome, HarnessError>>>>,
        shutdown_calls: Arc<AtomicUsize>,
    }

    impl Harness for SequenceHarness {
        fn ask<'a>(
            &'a self,
            turn: Turn,
            _progress: mpsc::UnboundedSender<Progress>,
        ) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>> {
            assert_eq!(turn.session_id, None);
            assert_eq!(turn.question, PING_PROMPT);
            let next = self
                .outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(HarnessError::Refused));
            Box::pin(async move { next })
        }

        fn load_session<'a>(
            &'a self,
            _session_id: String,
        ) -> BoxFuture<'a, Result<LoadedSession, HarnessError>> {
            Box::pin(async { Err(HarnessError::LoadUnsupported) })
        }

        fn shutdown(&self) -> BoxFuture<'_, ()> {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }
    }

    fn ok_outcome() -> Result<TurnOutcome, HarnessError> {
        Ok(TurnOutcome {
            session_id: "sess-1".to_owned(),
            answer: "pong".to_owned(),
        })
    }

    #[test]
    fn login_spec_for_maps_supported_commands_and_rejects_others() {
        let agy = login_spec_for("agy").unwrap();
        assert_eq!(agy.program, PathBuf::from("agy"));
        assert_eq!(agy.args, &["login"]);
        assert_eq!(agy.remove_env, &["DBUS_SESSION_BUS_ADDRESS"]);
        assert_eq!(agy.hint_env_key, "HOME");

        let abs_agy = login_spec_for("/usr/local/bin/agy").unwrap();
        assert_eq!(abs_agy.program, PathBuf::from("/usr/local/bin/agy"));
        assert_eq!(abs_agy.args, &["login"]);
        assert_eq!(abs_agy.remove_env, &["DBUS_SESSION_BUS_ADDRESS"]);
        assert_eq!(abs_agy.hint_env_key, "HOME");

        let vibe = login_spec_for("vibe-acp").unwrap();
        assert_eq!(vibe.program, PathBuf::from("vibe"));
        assert_eq!(vibe.args, &["--setup"]);
        assert!(vibe.remove_env.is_empty());
        assert_eq!(vibe.hint_env_key, "VIBE_HOME");

        let temp = tempfile::tempdir().unwrap();
        let sibling_vibe = temp.path().join("vibe");
        let sibling_acp = temp.path().join("vibe-acp");
        std::fs::write(&sibling_vibe, "#!/bin/sh\n").unwrap();
        let resolved_vibe = login_spec_for(&sibling_acp.to_string_lossy()).unwrap();
        assert_eq!(resolved_vibe.program, sibling_vibe);
        assert_eq!(resolved_vibe.args, &["--setup"]);

        assert!(login_spec_for("omp").is_none());
        assert!(login_spec_for("/usr/bin/omp").is_none());
        assert!(login_spec_for("unknown-harness").is_none());
    }

    #[test]
    fn build_login_command_preserves_env_and_removes_dbus_for_agy() {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/tmp/agy-home".to_owned());
        env.insert(
            "DBUS_SESSION_BUS_ADDRESS".to_owned(),
            "unix:path=/tmp/bus".to_owned(),
        );
        env.insert("API_KEY".to_owned(), "super-secret".to_owned());

        let agy_spec = login_spec_for("agy").unwrap();
        let agy_cmd = build_login_command(&agy_spec, &env);
        let agy_envs: BTreeMap<_, _> = agy_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            agy_envs.get("HOME").and_then(Option::as_deref),
            Some("/tmp/agy-home")
        );
        assert_eq!(agy_envs.get("DBUS_SESSION_BUS_ADDRESS"), Some(&None));
        assert_eq!(
            agy_envs.get("API_KEY").and_then(Option::as_deref),
            Some("super-secret")
        );
        assert_eq!(
            agy_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["login"]
        );

        let mut vibe_env = BTreeMap::new();
        vibe_env.insert("VIBE_HOME".to_owned(), "/tmp/vibe-home".to_owned());
        let vibe_spec = login_spec_for("vibe-acp").unwrap();
        let vibe_cmd = build_login_command(&vibe_spec, &vibe_env);
        let vibe_envs: BTreeMap<_, _> = vibe_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            vibe_envs.get("VIBE_HOME").and_then(Option::as_deref),
            Some("/tmp/vibe-home")
        );
        assert_eq!(
            vibe_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["--setup"]
        );
    }

    #[test]
    fn format_manual_login_hint_excludes_unrelated_secrets() {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/tmp/agy-home".to_owned());
        env.insert("API_KEY".to_owned(), "super-secret-value".to_owned());
        env.insert("MISTRAL_API_KEY".to_owned(), "another-secret".to_owned());

        let agy_hint = format_manual_login_hint("agy", &env).unwrap();
        assert_eq!(
            agy_hint,
            "HOME=/tmp/agy-home env -u DBUS_SESSION_BUS_ADDRESS agy login"
        );
        assert!(!agy_hint.contains("API_KEY"));
        assert!(!agy_hint.contains("super-secret-value"));

        let mut vibe_env = BTreeMap::new();
        vibe_env.insert("VIBE_HOME".to_owned(), "/tmp/vibe home".to_owned());
        vibe_env.insert("API_KEY".to_owned(), "secret".to_owned());
        let vibe_hint = format_manual_login_hint("vibe-acp", &vibe_env).unwrap();
        assert_eq!(vibe_hint, "VIBE_HOME='/tmp/vibe home' vibe --setup");
        assert!(!vibe_hint.contains("API_KEY"));
        assert!(!vibe_hint.contains("secret"));

        assert!(format_manual_login_hint("omp", &env).is_none());
    }

    #[tokio::test]
    async fn check_with_login_handles_immediate_ok_without_login() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([ok_outcome()])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let login_calls = Arc::new(AtomicUsize::new(0));

        let res = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "agy",
            "agy",
            &BTreeMap::new(),
            true,
            |_| {
                let login_calls = Arc::clone(&login_calls);
                async move {
                    login_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await;

        assert!(res.is_ok());
        assert_eq!(login_calls.load(Ordering::SeqCst), 0);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_with_login_runs_login_once_and_retries_ping_once() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([
            Err(HarnessError::AuthRequired("sign in required".to_owned())),
            ok_outcome(),
        ])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let login_calls = Arc::new(AtomicUsize::new(0));

        let res = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "agy",
            "agy",
            &BTreeMap::new(),
            true,
            |spec| {
                let login_calls = Arc::clone(&login_calls);
                async move {
                    assert_eq!(spec.args, &["login"]);
                    login_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await;

        assert!(res.is_ok());
        assert_eq!(login_calls.load(Ordering::SeqCst), 1);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn check_with_login_does_not_loop_when_second_ping_requires_auth() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([
            Err(HarnessError::AuthRequired("missing token".to_owned())),
            Err(HarnessError::AuthRequired("still missing".to_owned())),
            ok_outcome(),
        ])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let login_calls = Arc::new(AtomicUsize::new(0));

        let err = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "agy",
            "agy",
            &BTreeMap::new(),
            true,
            |_| {
                let login_calls = Arc::clone(&login_calls);
                async move {
                    login_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .unwrap_err();

        assert!(err.contains("still failed after login"));
        assert_eq!(login_calls.load(Ordering::SeqCst), 1);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 2);
        assert_eq!(outcomes.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn check_with_login_stops_without_repinging_when_login_fails() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([Err(
            HarnessError::AuthRequired("unauthorized".to_owned()),
        )])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/tmp/agy-home".to_owned());

        let err = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "agy",
            "agy",
            &env,
            true,
            |_| async { Err("exited with status 1".to_owned()) },
        )
        .await
        .unwrap_err();

        assert!(err.contains("interactive login failed"));
        assert!(err.contains("HOME=/tmp/agy-home env -u DBUS_SESSION_BUS_ADDRESS agy login"));
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_with_login_skips_login_when_not_allowed_and_returns_hint() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([Err(
            HarnessError::AuthRequired("login required".to_owned()),
        )])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let login_calls = Arc::new(AtomicUsize::new(0));
        let mut env = BTreeMap::new();
        env.insert("VIBE_HOME".to_owned(), "/tmp/vibe".to_owned());
        env.insert("API_KEY".to_owned(), "do-not-print".to_owned());

        let err = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "vibe",
            "vibe-acp",
            &env,
            false,
            |_| {
                let login_calls = Arc::clone(&login_calls);
                async move {
                    login_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .unwrap_err();

        assert!(err.contains("VIBE_HOME=/tmp/vibe vibe --setup"));
        assert!(!err.contains("API_KEY"));
        assert!(!err.contains("do-not-print"));
        assert_eq!(login_calls.load(Ordering::SeqCst), 0);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_with_login_rejects_unsupported_command_for_auth() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([Err(
            HarnessError::AuthRequired("missing key".to_owned()),
        )])));
        let shutdowns = Arc::new(AtomicUsize::new(0));

        let err = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "omp",
            "omp",
            &BTreeMap::new(),
            true,
            |_| async { Ok(()) },
        )
        .await
        .unwrap_err();

        assert!(err.contains("interactive login is not supported for command \"omp\""));
        assert!(err.contains("missing key"));
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_with_login_propagates_non_auth_error_without_login() {
        let outcomes = Arc::new(Mutex::new(VecDeque::from([Err(HarnessError::Protocol(
            "bad handshake".to_owned(),
        ))])));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let login_calls = Arc::new(AtomicUsize::new(0));

        let err = check_with_login(
            || {
                Arc::new(SequenceHarness {
                    outcomes: Arc::clone(&outcomes),
                    shutdown_calls: Arc::clone(&shutdowns),
                })
            },
            "agy",
            "agy",
            &BTreeMap::new(),
            true,
            |_| {
                let login_calls = Arc::clone(&login_calls);
                async move {
                    login_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .unwrap_err();

        assert!(err.contains("ping failed"));
        assert!(err.contains("bad handshake"));
        assert_eq!(login_calls.load(Ordering::SeqCst), 0);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    }
}
