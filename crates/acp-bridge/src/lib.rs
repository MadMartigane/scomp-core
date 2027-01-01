//! Bridge between Scomp Core and an agent harness driven over ACP.

#![forbid(unsafe_code)]

mod acp;
mod workdir;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

pub use acp::{AcpHarness, AcpHarnessConfig, HttpMcpServer};
pub use workdir::{
    DEFAULT_HARNESS_WORKDIR, SUPPORTED_HARNESS_COMMANDS, WorkdirError, resolve_jailed_workdir,
};

/// A boxed, sendable future, so that [`Harness`] stays object-safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One question put to the harness.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The harness session to continue; `None` opens a new session.
    pub session_id: Option<String>,
    /// The question, sent unchanged as one text block.
    pub question: String,
}

/// Role of a replayed message item returned by [`Harness::load_session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    Thought,
}

/// One chronological item replayed during ACP `session/load`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplayedItem {
    Message {
        role: MessageRole,
        text: String,
    },
    ToolCall {
        id: String,
        title: String,
        status: Option<String>,
    },
}

/// Replayed session history returned by [`Harness::load_session`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedSession {
    pub session_id: String,
    pub items: Vec<ReplayedItem>,
}

/// The harness answer to a [`Turn`].
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub session_id: String,
    pub answer: String,
}

/// What the harness is doing while a turn runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Message,
    Thought,
    ToolCall,
    Other,
}

impl Progress {
    /// A short human-readable description of the activity.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Message => "writing answer",
            Self::Thought => "thinking",
            Self::ToolCall => "using tools",
            Self::Other => "working",
        }
    }
}

/// Default answer to the harness `session/request_permission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionDefault {
    #[default]
    Reject,
    Allow,
}

impl PermissionDefault {
    /// Lowercase configuration representation.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Allow => "allow",
        }
    }
}

impl fmt::Display for PermissionDefault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PermissionDefault {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "reject" => Ok(Self::Reject),
            "allow" => Ok(Self::Allow),
            other => Err(format!(
                "invalid permission default \"{other}\", expected \"reject\" or \"allow\""
            )),
        }
    }
}

/// Why a turn or session load hit its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutCause {
    /// No sign of life (routed session update or replayed item) for the whole
    /// idle window.
    Idle,
    /// The absolute total-duration cap was reached, regardless of activity.
    Cap,
}

impl TimeoutCause {
    /// Message for a timed-out `ask` turn.
    fn turn_message(self, secs: u64) -> String {
        match self {
            Self::Idle => {
                format!("turn timed out after {secs}s of inactivity and was cancelled")
            }
            Self::Cap => format!("turn exceeded its total cap of {secs}s and was cancelled"),
        }
    }

    /// Message for a timed-out `session/load`.
    fn load_message(self, secs: u64) -> String {
        match self {
            Self::Idle => format!(
                "session load timed out after {secs}s of inactivity and the harness connection was reset"
            ),
            Self::Cap => format!(
                "session load exceeded its total cap of {secs}s and the harness connection was reset"
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("failed to start harness \"{command}\": {reason}")]
    Spawn { command: String, reason: String },
    #[error("harness protocol error: {0}")]
    Protocol(String),
    #[error("a turn is already running in this conversation")]
    Busy,
    #[error("the harness can neither resume nor load a session")]
    ResumeUnsupported,
    #[error("the harness does not support session/load")]
    LoadUnsupported,
    #[error("{message}", message = cause.turn_message(*secs))]
    TimedOut { secs: u64, cause: TimeoutCause },
    #[error("{message}", message = cause.load_message(*secs))]
    LoadTimedOut { secs: u64, cause: TimeoutCause },
    #[error("session history exceeds the replay item or byte limit")]
    ReplayTooLarge,
    #[error("the turn was cancelled by the harness")]
    Cancelled,
    #[error("the harness refused to answer")]
    Refused,
}

/// Wait-free snapshot of a harness's runtime state.
///
/// Returned by [`Harness::status`], which never waits: it reads atomics and, when
/// the live-connection mutex is free, probes that connection without blocking, so
/// polling never blocks behind a process spawn or an in-flight turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessStatus {
    /// Whether the harness process is currently spawned (a live connection that
    /// has not terminated exists). A connection that terminated while the harness
    /// was idle is reported as not spawned.
    pub spawned: bool,
    /// Number of turns (`ask`/`load_session`) currently in flight.
    pub active_turns: u64,
}

/// An agent harness able to answer questions; the seam that keeps other
/// harness kinds possible without touching routing.
pub trait Harness: Send + Sync {
    fn ask<'a>(
        &'a self,
        turn: Turn,
        progress: UnboundedSender<Progress>,
    ) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>>;

    fn load_session<'a>(
        &'a self,
        session_id: String,
    ) -> BoxFuture<'a, Result<LoadedSession, HarnessError>>;

    fn shutdown(&self) -> BoxFuture<'_, ()>;

    /// Synchronous, wait-free runtime status: atomic loads only, no lock and
    /// no await. Required (no default) so an implementation cannot fabricate
    /// state it does not actually track.
    fn status(&self) -> HarnessStatus;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_default_parses_exact_values() {
        assert_eq!(
            "allow".parse::<PermissionDefault>(),
            Ok(PermissionDefault::Allow)
        );
        assert_eq!(
            "reject".parse::<PermissionDefault>(),
            Ok(PermissionDefault::Reject)
        );
        assert_eq!(PermissionDefault::Reject.as_str(), "reject");
        assert_eq!(PermissionDefault::Allow.as_str(), "allow");
        assert_eq!(PermissionDefault::Reject.to_string(), "reject");
        assert_eq!(PermissionDefault::Allow.to_string(), "allow");
        assert!("yes".parse::<PermissionDefault>().is_err());
    }

    #[test]
    fn harness_is_object_safe() {
        fn _accepts(_: std::sync::Arc<dyn Harness>) {}
    }

    #[test]
    fn timeout_messages_are_distinct_and_pinned() {
        let idle_turn = HarnessError::TimedOut {
            secs: 5,
            cause: TimeoutCause::Idle,
        }
        .to_string();
        let cap_turn = HarnessError::TimedOut {
            secs: 5,
            cause: TimeoutCause::Cap,
        }
        .to_string();
        let idle_load = HarnessError::LoadTimedOut {
            secs: 5,
            cause: TimeoutCause::Idle,
        }
        .to_string();
        let cap_load = HarnessError::LoadTimedOut {
            secs: 5,
            cause: TimeoutCause::Cap,
        }
        .to_string();

        assert_eq!(
            idle_turn,
            "turn timed out after 5s of inactivity and was cancelled"
        );
        assert_eq!(
            cap_turn,
            "turn exceeded its total cap of 5s and was cancelled"
        );
        assert_eq!(
            idle_load,
            "session load timed out after 5s of inactivity and the harness connection was reset"
        );
        assert_eq!(
            cap_load,
            "session load exceeded its total cap of 5s and the harness connection was reset"
        );

        let messages = [idle_turn, cap_turn, idle_load, cap_load];
        for (index, message) in messages.iter().enumerate() {
            for other in messages.iter().skip(index + 1) {
                assert_ne!(message, other, "timeout messages must be pairwise distinct");
            }
        }
    }
}
