//! Argument parsing and flag slot mapping for `scomp-mcp-workbench`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use crate::model::{DEFAULT_WORKBENCH_BIND, ScenarioId, TargetMode, TransportMode};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ServeArgs {
    pub(super) bind: SocketAddr,
    pub(super) config: Option<PathBuf>,
    pub(super) mcp_url: Option<String>,
    pub(super) admin_url: Option<String>,
    pub(super) sandbox_fake: bool,
    pub(super) fake_agent: Option<PathBuf>,
    pub(super) scomp_core: Option<PathBuf>,
}

impl Default for ServeArgs {
    fn default() -> Self {
        Self {
            bind: DEFAULT_WORKBENCH_BIND,
            config: None,
            mcp_url: None,
            admin_url: None,
            sandbox_fake: false,
            fake_agent: None,
            scomp_core: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Default)]
pub(super) struct AskArgs {
    pub(super) transport: TransportMode,
    pub(super) mcp_url: Option<String>,
    pub(super) token: Option<String>,
    pub(super) config: Option<PathBuf>,
    pub(super) conversation_id: Option<String>,
    pub(super) timeout_secs: Option<u64>,
    pub(super) question: String,
}

#[derive(Debug, PartialEq, Eq, Default)]
pub(super) struct VerifyArgs {
    pub(super) scenario: Option<ScenarioId>,
    pub(super) target: TargetMode,
    pub(super) config: Option<PathBuf>,
    pub(super) mcp_url: Option<String>,
    pub(super) token: Option<String>,
    pub(super) fake_agent: Option<PathBuf>,
    pub(super) scomp_core: Option<PathBuf>,
    pub(super) json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ProbeAuthArgs {
    pub(super) mcp_url: String,
    pub(super) token: Option<String>,
    pub(super) revoked_token: Option<String>,
    pub(super) origin: Option<String>,
    pub(super) host: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    Serve(ServeArgs),
    Ask(AskArgs),
    Verify(VerifyArgs),
    ProbeAuth(ProbeAuthArgs),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Invocation {
    Help,
    Version,
    Run(Command),
}

#[derive(Clone, Copy)]
enum Subcommand {
    Serve,
    Ask,
    Verify,
    ProbeAuth,
}

#[derive(Default)]
struct SharedOptions {
    config: Option<PathBuf>,
    mcp_url: Option<String>,
    token: Option<String>,
    fake_agent: Option<PathBuf>,
    scomp_core: Option<PathBuf>,
}

enum ValueSlot<'a> {
    Str(&'a mut Option<String>),
    Path(&'a mut Option<PathBuf>),
}

enum LoopAction {
    Continue,
    Break,
}

fn set_unique<T>(slot: &mut Option<T>, value: T) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value);
    Some(())
}

fn set_flag(slot: &mut bool) -> Option<()> {
    if *slot {
        return None;
    }
    *slot = true;
    Some(())
}

fn next_non_empty(args: &mut impl Iterator<Item = String>) -> Option<String> {
    let val = args.next()?;
    if val.is_empty() { None } else { Some(val) }
}

fn set_unique_str(
    slot: &mut Option<String>,
    args: &mut impl Iterator<Item = String>,
) -> Option<()> {
    let raw = next_non_empty(args)?;
    set_unique(slot, raw)
}

fn set_unique_parsed<T>(
    slot: &mut Option<T>,
    args: &mut impl Iterator<Item = String>,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Option<()> {
    let raw = next_non_empty(args)?;
    let value = parse(&raw)?;
    set_unique(slot, value)
}

fn shared_flag_slot<'a>(
    shared: &'a mut SharedOptions,
    cmd: Subcommand,
    flag: &str,
) -> Option<ValueSlot<'a>> {
    match (cmd, flag) {
        (Subcommand::Serve | Subcommand::Ask | Subcommand::Verify, "--config") => {
            Some(ValueSlot::Path(&mut shared.config))
        }
        (_, "--mcp-url") => Some(ValueSlot::Str(&mut shared.mcp_url)),
        (Subcommand::Ask | Subcommand::Verify | Subcommand::ProbeAuth, "--token") => {
            Some(ValueSlot::Str(&mut shared.token))
        }
        (Subcommand::Serve | Subcommand::Verify, "--fake-agent") => {
            Some(ValueSlot::Path(&mut shared.fake_agent))
        }
        (Subcommand::Serve | Subcommand::Verify, "--scomp-core") => {
            Some(ValueSlot::Path(&mut shared.scomp_core))
        }
        _ => None,
    }
}

fn assign_shared_flag(
    shared: &mut SharedOptions,
    cmd: Subcommand,
    flag: &str,
    args: &mut impl Iterator<Item = String>,
) -> Option<()> {
    let slot = shared_flag_slot(shared, cmd, flag)?;
    let raw = next_non_empty(args)?;
    match slot {
        ValueSlot::Str(target) => set_unique(target, raw),
        ValueSlot::Path(target) => set_unique(target, PathBuf::from(raw)),
    }
}

fn parse_flag_loop<I, F>(mut args: I, mut handle_arg: F) -> Option<Option<Invocation>>
where
    I: Iterator<Item = String>,
    F: FnMut(&str, &mut I) -> Option<LoopAction>,
{
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(Some(Invocation::Help)),
            "-V" | "--version" => return Some(Some(Invocation::Version)),
            other => match handle_arg(other, &mut args)? {
                LoopAction::Continue => {}
                LoopAction::Break => break,
            },
        }
    }
    Some(None)
}

fn parse_transport(raw: &str) -> Option<TransportMode> {
    match raw {
        "http" => Some(TransportMode::Http),
        "stdio" => Some(TransportMode::Stdio),
        _ => None,
    }
}

fn parse_target(raw: &str) -> Option<TargetMode> {
    match raw {
        "sandbox" => Some(TargetMode::Sandbox),
        "external" => Some(TargetMode::External),
        _ => None,
    }
}

fn parse_serve_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut shared = SharedOptions::default();
    let mut bind = None;
    let mut admin_url = None;
    let mut sandbox_fake = false;

    if let Some(early) = parse_flag_loop(args, |arg, rest| match arg {
        "--bind" => {
            set_unique_parsed(&mut bind, rest, |raw| {
                raw.parse::<SocketAddr>()
                    .ok()
                    .filter(|addr| addr.ip().is_loopback())
            })?;
            Some(LoopAction::Continue)
        }
        "--admin-url" => {
            set_unique_str(&mut admin_url, rest)?;
            Some(LoopAction::Continue)
        }
        "--sandbox-fake" => {
            set_flag(&mut sandbox_fake)?;
            Some(LoopAction::Continue)
        }
        flag => assign_shared_flag(&mut shared, Subcommand::Serve, flag, rest)
            .map(|()| LoopAction::Continue),
    })? {
        return Some(early);
    }

    Some(Invocation::Run(Command::Serve(ServeArgs {
        bind: bind.unwrap_or(DEFAULT_WORKBENCH_BIND),
        config: shared.config,
        mcp_url: shared.mcp_url,
        admin_url,
        sandbox_fake,
        fake_agent: shared.fake_agent,
        scomp_core: shared.scomp_core,
    })))
}

fn parse_ask_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut shared = SharedOptions::default();
    let mut transport = None;
    let mut conversation_id = None;
    let mut timeout_secs = None;
    let mut question = None;

    if let Some(early) = parse_flag_loop(args, |arg, rest| match arg {
        "--transport" => {
            set_unique_parsed(&mut transport, rest, parse_transport)?;
            Some(LoopAction::Continue)
        }
        "--conversation-id" => {
            set_unique_str(&mut conversation_id, rest)?;
            Some(LoopAction::Continue)
        }
        "--timeout" => {
            set_unique_parsed(&mut timeout_secs, rest, |raw| {
                raw.parse::<u64>().ok().filter(|&secs| secs > 0)
            })?;
            Some(LoopAction::Continue)
        }
        "--" => {
            let raw = rest.next()?;
            if raw.trim().is_empty() || rest.next().is_some() {
                return None;
            }
            set_unique(&mut question, raw)?;
            Some(LoopAction::Break)
        }
        flag if flag.starts_with('-') => {
            assign_shared_flag(&mut shared, Subcommand::Ask, flag, rest)
                .map(|()| LoopAction::Continue)
        }
        positional => {
            if positional.trim().is_empty() {
                return None;
            }
            set_unique(&mut question, positional.to_owned())?;
            Some(LoopAction::Continue)
        }
    })? {
        return Some(early);
    }

    let question = question?;
    Some(Invocation::Run(Command::Ask(AskArgs {
        transport: transport.unwrap_or(TransportMode::Http),
        mcp_url: shared.mcp_url,
        token: shared.token,
        config: shared.config,
        conversation_id,
        timeout_secs,
        question,
    })))
}

fn parse_verify_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut shared = SharedOptions::default();
    let mut scenario_slot: Option<Option<ScenarioId>> = None;
    let mut target = None;
    let mut json = false;

    if let Some(early) = parse_flag_loop(args, |arg, rest| match arg {
        "--target" => {
            set_unique_parsed(&mut target, rest, parse_target)?;
            Some(LoopAction::Continue)
        }
        "--json" => {
            set_flag(&mut json)?;
            Some(LoopAction::Continue)
        }
        flag if flag.starts_with('-') => {
            assign_shared_flag(&mut shared, Subcommand::Verify, flag, rest)
                .map(|()| LoopAction::Continue)
        }
        "all" => {
            set_unique(&mut scenario_slot, None)?;
            Some(LoopAction::Continue)
        }
        raw => {
            let id = ScenarioId::from_str(raw).ok()?;
            set_unique(&mut scenario_slot, Some(id))?;
            Some(LoopAction::Continue)
        }
    })? {
        return Some(early);
    }

    Some(Invocation::Run(Command::Verify(VerifyArgs {
        scenario: scenario_slot.flatten(),
        target: target.unwrap_or(TargetMode::Sandbox),
        config: shared.config,
        mcp_url: shared.mcp_url,
        token: shared.token,
        fake_agent: shared.fake_agent,
        scomp_core: shared.scomp_core,
        json,
    })))
}

fn parse_probe_auth_args(args: impl Iterator<Item = String>) -> Option<Invocation> {
    let mut shared = SharedOptions::default();
    let mut revoked_token = None;
    let mut origin = None;
    let mut host = None;

    if let Some(early) = parse_flag_loop(args, |arg, rest| match arg {
        "--revoked-token" => {
            set_unique_str(&mut revoked_token, rest)?;
            Some(LoopAction::Continue)
        }
        "--origin" => {
            set_unique_str(&mut origin, rest)?;
            Some(LoopAction::Continue)
        }
        "--host" => {
            set_unique_str(&mut host, rest)?;
            Some(LoopAction::Continue)
        }
        flag => assign_shared_flag(&mut shared, Subcommand::ProbeAuth, flag, rest)
            .map(|()| LoopAction::Continue),
    })? {
        return Some(early);
    }

    let mcp_url = shared.mcp_url?;
    if mcp_url.trim().is_empty() {
        return None;
    }

    Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
        mcp_url,
        token: shared.token,
        revoked_token,
        origin,
        host,
    })))
}

pub(super) fn parse_args(args: impl IntoIterator<Item = String>) -> Option<Invocation> {
    let mut args = args.into_iter();
    let first = args.next()?;
    match first.as_str() {
        "-h" | "--help" => Some(Invocation::Help),
        "-V" | "--version" => Some(Invocation::Version),
        "serve" => parse_serve_args(args),
        "ask" => parse_ask_args(args),
        "verify" => parse_verify_args(args),
        "probe-auth" => parse_probe_auth_args(args),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv6Addr};

    use super::*;

    fn parse(args: &[&str]) -> Option<Invocation> {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parse_help_and_version() {
        assert_eq!(parse(&["-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["serve", "--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["ask", "-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["verify", "--help"]), Some(Invocation::Help));
        assert_eq!(parse(&["probe-auth", "-h"]), Some(Invocation::Help));
        assert_eq!(parse(&["-V"]), Some(Invocation::Version));
        assert_eq!(parse(&["--version"]), Some(Invocation::Version));
    }

    #[test]
    fn parse_serve_defaults_and_flags() {
        assert_eq!(
            parse(&["serve"]),
            Some(Invocation::Run(Command::Serve(ServeArgs::default())))
        );

        assert_eq!(
            parse(&[
                "serve",
                "--bind",
                "127.0.0.1:9900",
                "--config",
                "/tmp/scomp.toml",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--admin-url",
                "http://127.0.0.1:8081",
                "--sandbox-fake",
                "--fake-agent",
                "/tmp/fake-acp-agent",
                "--scomp-core",
                "/tmp/scomp-core",
            ]),
            Some(Invocation::Run(Command::Serve(ServeArgs {
                bind: SocketAddr::from(([127, 0, 0, 1], 9900)),
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                admin_url: Some("http://127.0.0.1:8081".to_owned()),
                sandbox_fake: true,
                fake_agent: Some(PathBuf::from("/tmp/fake-acp-agent")),
                scomp_core: Some(PathBuf::from("/tmp/scomp-core")),
            })))
        );

        assert_eq!(
            parse(&["serve", "--bind", "[::1]:9900"]),
            Some(Invocation::Run(Command::Serve(ServeArgs {
                bind: SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 9900),
                ..ServeArgs::default()
            })))
        );
    }

    #[test]
    fn parse_ask_defaults_and_flags() {
        assert_eq!(
            parse(&["ask", "hello world"]),
            Some(Invocation::Run(Command::Ask(AskArgs {
                transport: TransportMode::Http,
                question: "hello world".to_owned(),
                ..AskArgs::default()
            })))
        );

        assert_eq!(
            parse(&[
                "ask",
                "--transport",
                "stdio",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "secret-token",
                "--config",
                "/tmp/scomp.toml",
                "--conversation-id",
                "conv-123",
                "--timeout",
                "45",
                "--",
                "-leading-dash-question",
            ]),
            Some(Invocation::Run(Command::Ask(AskArgs {
                transport: TransportMode::Stdio,
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                token: Some("secret-token".to_owned()),
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                conversation_id: Some("conv-123".to_owned()),
                timeout_secs: Some(45),
                question: "-leading-dash-question".to_owned(),
            })))
        );
    }

    #[test]
    fn parse_verify_defaults_and_flags() {
        assert_eq!(
            parse(&["verify"]),
            Some(Invocation::Run(Command::Verify(VerifyArgs::default())))
        );

        assert_eq!(
            parse(&["verify", "all", "--target", "external", "--json"]),
            Some(Invocation::Run(Command::Verify(VerifyArgs {
                scenario: None,
                target: TargetMode::External,
                json: true,
                ..VerifyArgs::default()
            })))
        );

        assert_eq!(
            parse(&[
                "verify",
                "tools-contract",
                "--target",
                "sandbox",
                "--config",
                "/tmp/scomp.toml",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "tok",
                "--fake-agent",
                "/tmp/fake",
                "--scomp-core",
                "/tmp/core",
            ]),
            Some(Invocation::Run(Command::Verify(VerifyArgs {
                scenario: Some(ScenarioId::ToolsContract),
                target: TargetMode::Sandbox,
                config: Some(PathBuf::from("/tmp/scomp.toml")),
                mcp_url: Some("http://127.0.0.1:8080/mcp".to_owned()),
                token: Some("tok".to_owned()),
                fake_agent: Some(PathBuf::from("/tmp/fake")),
                scomp_core: Some(PathBuf::from("/tmp/core")),
                json: false,
            })))
        );
    }

    #[test]
    fn parse_probe_auth_flags() {
        assert_eq!(
            parse(&["probe-auth", "--mcp-url", "http://127.0.0.1:8080/mcp"]),
            Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
                mcp_url: "http://127.0.0.1:8080/mcp".to_owned(),
                token: None,
                revoked_token: None,
                origin: None,
                host: None,
            })))
        );

        assert_eq!(
            parse(&[
                "probe-auth",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--token",
                "valid",
                "--revoked-token",
                "revoked",
                "--origin",
                "http://evil.example",
                "--host",
                "evil.example",
            ]),
            Some(Invocation::Run(Command::ProbeAuth(ProbeAuthArgs {
                mcp_url: "http://127.0.0.1:8080/mcp".to_owned(),
                token: Some("valid".to_owned()),
                revoked_token: Some("revoked".to_owned()),
                origin: Some("http://evil.example".to_owned()),
                host: Some("evil.example".to_owned()),
            })))
        );
    }

    #[test]
    fn parse_rejects_invalid_invocations() {
        // Missing or unknown subcommand
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["unknown"]), None);

        // Serve invalid args
        assert_eq!(parse(&["serve", "--bind", "not-an-addr"]), None);
        assert_eq!(parse(&["serve", "--bind", "0.0.0.0:8790"]), None);
        assert_eq!(parse(&["serve", "--bind", "[::]:8790"]), None);
        assert_eq!(parse(&["serve", "--bind", "192.168.1.10:8790"]), None);
        assert_eq!(parse(&["serve", "--bind"]), None);
        assert_eq!(parse(&["serve", "--sandbox-fake", "--sandbox-fake"]), None);
        assert_eq!(parse(&["serve", "--token", "tok"]), None);
        assert_eq!(parse(&["serve", "extra"]), None);

        // Ask invalid args
        assert_eq!(parse(&["ask"]), None);
        assert_eq!(parse(&["ask", "   "]), None);
        assert_eq!(parse(&["ask", "q1", "q2"]), None);
        assert_eq!(parse(&["ask", "--transport", "grpc", "hello"]), None);
        assert_eq!(parse(&["ask", "--timeout", "0", "hello"]), None);
        assert_eq!(parse(&["ask", "--timeout", "abc", "hello"]), None);
        assert_eq!(parse(&["ask", "--fake-agent", "/tmp/fake", "hello"]), None);
        assert_eq!(parse(&["ask", "--unknown", "hello"]), None);

        // Verify invalid args
        assert_eq!(parse(&["verify", "nonexistent-scenario"]), None);
        assert_eq!(parse(&["verify", "all", "tools-contract"]), None);
        assert_eq!(parse(&["verify", "--target", "remote"]), None);
        assert_eq!(parse(&["verify", "--json", "--json"]), None);
        assert_eq!(parse(&["verify", "--unknown"]), None);

        // Probe-auth invalid args
        assert_eq!(parse(&["probe-auth"]), None);
        assert_eq!(parse(&["probe-auth", "--mcp-url", ""]), None);
        assert_eq!(parse(&["probe-auth", "--mcp-url", "   "]), None);
        assert_eq!(
            parse(&[
                "probe-auth",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "--config",
                "scomp.toml"
            ]),
            None
        );
        assert_eq!(
            parse(&[
                "probe-auth",
                "--mcp-url",
                "http://127.0.0.1:8080/mcp",
                "extra"
            ]),
            None
        );
    }
}
