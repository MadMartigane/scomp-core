//! ACP client harness: one lazily started agent process serving many turns.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ClientCapabilities, ContentBlock, HttpHeader,
    Implementation, InitializeRequest, LoadSessionRequest, McpServer, McpServerHttp,
    NewSessionRequest, PermissionOption, PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionRequest, SelectedPermissionOutcome, SessionConfigId, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigValueId, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent,
    ToolCallStatus,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedSender};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Sleep;

use crate::{
    BoxFuture, Harness, HarnessError, HarnessStatus, LoadedSession, MessageRole, PermissionDefault,
    Progress, ReplayedItem, TimeoutCause, Turn, TurnOutcome,
};

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_GRACE: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const UPDATE_CHANNEL_CAPACITY: usize = 256;
const MAX_REPLAYED_ITEMS: usize = 10_000;
const MAX_REPLAYED_BYTES: usize = 10 * 1024 * 1024;
/// Upper bound on any single sleep delay added to a `tokio::time::Instant`,
/// matching Tokio's internal `safe_delay` limit so extreme durations cannot
/// overflow or panic timer registration.
const MAX_SAFE_DELAY: Duration = Duration::from_secs(86_400 * 365 * 30);

fn add_deadline(base: tokio::time::Instant, duration: Duration) -> tokio::time::Instant {
    let capped = duration.min(MAX_SAFE_DELAY);
    base.checked_add(capped).unwrap_or(base)
}

/// Lock-free timestamp tracker for signs of life during a turn or session load.
///
/// Stores `elapsed_nanos + 1` relative to `start`, where `0` means no activity
/// has been observed yet and `1` means activity occurred at `t = 0ns` (so
/// events emitted at the start instant under paused time are not missed).
struct ActivityMark {
    start: tokio::time::Instant,
    last_elapsed_nanos: AtomicU64,
}

impl ActivityMark {
    fn new(start: tokio::time::Instant) -> Self {
        Self {
            start,
            last_elapsed_nanos: AtomicU64::new(0),
        }
    }

    fn mark(&self) {
        let elapsed = tokio::time::Instant::now().duration_since(self.start);
        let nanos = u64::try_from(elapsed.as_nanos())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        self.last_elapsed_nanos.fetch_max(nanos, Ordering::Relaxed);
    }
}

#[derive(Clone)]
enum SessionSink {
    Turn {
        sender: Sender<SessionUpdate>,
        /// Sign-of-life marker for the turn's idle deadline. `route_update`
        /// marks it before every `try_send`, so updates dropped on
        /// channel saturation still count as activity.
        activity: Arc<ActivityMark>,
    },
    Replay(Arc<ReplaySink>),
}

struct ReplaySink {
    buffer: Mutex<Result<ReplayBuffer, HarnessError>>,
    failed: Notify,
    /// Sign-of-life marker for the `session/load` idle deadline: every
    /// replayed update advances it.
    activity: ActivityMark,
}

impl ReplaySink {
    fn new(start: tokio::time::Instant) -> Self {
        Self {
            buffer: Mutex::new(Ok(ReplayBuffer::default())),
            failed: Notify::new(),
            activity: ActivityMark::new(start),
        }
    }

    fn record(&self, update: &SessionUpdate) {
        self.activity.mark();
        let mut guard = match self.buffer.lock() {
            Ok(guard) => guard,
            Err(_) => {
                self.failed.notify_one();
                return;
            }
        };
        if let Ok(replay) = guard.as_mut()
            && let Err(error) = replay.record(update)
        {
            *guard = Err(error);
            drop(guard);
            self.failed.notify_one();
        }
    }

    fn take(&self) -> Result<ReplayBuffer, HarnessError> {
        let mut guard = self
            .buffer
            .lock()
            .map_err(|_| HarnessError::Protocol("replay buffer lock poisoned".to_owned()))?;
        std::mem::replace(&mut *guard, Ok(ReplayBuffer::default()))
    }
}

/// Dual-deadline state of one turn or session load.
///
/// Holds a resettable **idle** sleep — rearmed via [`Sleep::reset`] on every
/// sign of life (a routed session update or a replayed item, tracked through
/// the activity marker) — and an absolute **cap** sleep that is created once
/// and never reset. Both sleeps are boxed so their addresses stay stable
/// while the struct is moved.
struct TurnDeadlines {
    idle_sleep: Pin<Box<Sleep>>,
    cap_sleep: Pin<Box<Sleep>>,
    idle: Duration,
    cap: Duration,
    last_activity_raw: u64,
}

impl TurnDeadlines {
    fn new(start: tokio::time::Instant, idle: Duration, cap: Duration) -> Self {
        // Sharing `start` with `ActivityMark` keeps the two deadlines exactly
        // equal when `idle == cap` (so the cap-dominance rule applies
        // deterministically) and keeps elapsed timestamps drift-free.
        Self {
            idle_sleep: Box::pin(tokio::time::sleep_until(add_deadline(start, idle))),
            cap_sleep: Box::pin(tokio::time::sleep_until(add_deadline(start, cap))),
            idle,
            cap,
            last_activity_raw: 0,
        }
    }

    /// Rearms the idle sleep from the timestamp of the latest recorded sign of
    /// life when it advanced since the last poll. Returns `true` when the idle
    /// deadline was rearmed.
    fn poll_activity(&mut self, activity: &ActivityMark) -> bool {
        let raw = activity.last_elapsed_nanos.load(Ordering::Relaxed);
        if raw == 0 || raw == self.last_activity_raw {
            return false;
        }
        let event_at = add_deadline(activity.start, Duration::from_nanos(raw - 1));
        let next = add_deadline(event_at, self.idle);
        self.last_activity_raw = raw;
        if next <= tokio::time::Instant::now() {
            return false;
        }
        self.idle_sleep.as_mut().reset(next);
        true
    }

    /// Waits until either the idle window expires without further activity or
    /// the absolute cap expires. Cancel-safe because both sleeps live inside
    /// `self`.
    async fn wait(&mut self, activity: &ActivityMark) -> TimeoutCause {
        self.poll_activity(activity);
        loop {
            tokio::select! {
                () = self.idle_sleep.as_mut() => {
                    // Boundary-race guard: the marker may have advanced between
                    // the last poll and the idle expiry; rearm instead of erroring.
                    if self.poll_activity(activity) {
                        continue;
                    }
                    // Simultaneous expiry (idle == cap): report the cap cause
                    // deterministically, no matter which arm `select!` picked.
                    return self.idle_timeout_cause();
                }
                () = self.cap_sleep.as_mut() => {
                    return TimeoutCause::Cap;
                }
            }
        }
    }

    /// Seconds of the deadline selected by `cause` (idle or cap).
    fn secs(&self, cause: TimeoutCause) -> u64 {
        match cause {
            TimeoutCause::Idle => self.idle.as_secs(),
            TimeoutCause::Cap => self.cap.as_secs(),
        }
    }

    /// Whether the cap deadline has been reached. Compared against the clock
    /// rather than the timer-wheel state so the answer does not depend on
    /// when the sleep was last polled.
    fn cap_elapsed(&self) -> bool {
        tokio::time::Instant::now() >= self.cap_sleep.deadline()
    }

    /// Cause to report when the idle sleep fired: if the cap deadline has also
    /// been reached (simultaneous expiry, e.g. `idle == cap`), the cap wins
    /// deterministically regardless of which arm `select!` picked; otherwise
    /// the turn went silently idle.
    fn idle_timeout_cause(&self) -> TimeoutCause {
        if self.cap_elapsed() {
            TimeoutCause::Cap
        } else {
            TimeoutCause::Idle
        }
    }
}

type Sinks = Arc<Mutex<HashMap<SessionId, SessionSink>>>;
type Handshake = Result<(ConnectionTo<Agent>, AgentCapabilities), String>;

/// An HTTP MCP server handed to the harness in `session/new`.
#[derive(Debug, Clone)]
pub struct HttpMcpServer {
    pub name: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct AcpHarnessConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Absolute session working directory.
    pub workdir: PathBuf,
    /// Maximum silence between signs of life (routed session updates or
    /// replayed items); the idle deadline is rearmed on every sign of life.
    pub turn_idle_timeout: Duration,
    /// Absolute maximum total duration of a turn or a session load; never
    /// rearmed, regardless of activity.
    pub turn_cap_timeout: Duration,
    pub permission_default: PermissionDefault,
    pub mcp_servers: Vec<HttpMcpServer>,
    /// Optional ACP model ID applied via `session/set_config_option` whenever
    /// a session is created, resumed, or loaded.
    pub model: Option<String>,
}

struct Live {
    generation: u64,
    connection: ConnectionTo<Agent>,
    capabilities: AgentCapabilities,
    sessions: HashSet<SessionId>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), agent_client_protocol::Error>>,
}

pub struct AcpHarness {
    config: AcpHarnessConfig,
    sinks: Sinks,
    live: AsyncMutex<Option<Live>>,
    next_generation: AtomicU64,
    session_locks: Mutex<HashMap<SessionId, Weak<AsyncMutex<()>>>>,
    /// Mirror of `live.is_some()`, stored with the live mutex guard at every
    /// mutation site so [`Harness::status`] never has to lock.
    spawned: AtomicBool,
    /// In-flight `ask_inner`/`load_session_inner` count, kept exact by
    /// [`ActiveTurnGuard`].
    active_turns: AtomicU64,
}

impl AcpHarness {
    /// Creates the harness without starting any process.
    #[must_use]
    pub fn new(config: AcpHarnessConfig) -> Self {
        Self {
            config,
            sinks: Arc::default(),
            live: AsyncMutex::new(None),
            next_generation: AtomicU64::new(1),
            session_locks: Mutex::new(HashMap::new()),
            spawned: AtomicBool::new(false),
            active_turns: AtomicU64::new(0),
        }
    }

    fn spawn_error(&self, reason: impl Into<String>) -> HarnessError {
        HarnessError::Spawn {
            command: self.config.command.clone(),
            reason: reason.into(),
        }
    }

    fn operation_lock(&self, session_id: &SessionId) -> Result<Arc<AsyncMutex<()>>, HarnessError> {
        let mut locks = self
            .session_locks
            .lock()
            .map_err(|_| HarnessError::Protocol("session locks lock poisoned".to_owned()))?;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(session_id).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(session_id.clone(), Arc::downgrade(&lock));
        Ok(lock)
    }

    /// Starts the harness process unless a live connection exists.
    async fn start(&self) -> Result<Live, HarnessError> {
        let agent = AcpAgent::new(
            AcpAgentConfig::new(&self.config.command)
                .args(self.config.args.clone())
                .envs(self.config.env.clone()),
        );
        let sinks = Arc::clone(&self.sinks);
        let permission_default = self.config.permission_default;
        let (ready_tx, ready_rx) = oneshot::channel::<Handshake>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let connection_task = Client
            .v1()
            .name("scomp-core")
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    route_update(&sinks, notification);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, _cx| {
                    let outcome = choose_permission(&request.options, permission_default);
                    tracing::info!(
                        tool = ?request.tool_call.fields.title,
                        ?outcome,
                        "answered harness permission request"
                    );
                    responder.respond(RequestPermissionResponse::new(outcome))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |connection: ConnectionTo<Agent>| {
                let request = InitializeRequest::new(ProtocolVersion::V1)
                    .client_info(Implementation::new("scomp-core", env!("CARGO_PKG_VERSION")))
                    .client_capabilities(ClientCapabilities::default());
                match connection.send_request(request).block_task().await {
                    Ok(response) => {
                        let _ =
                            ready_tx.send(Ok((connection.clone(), response.agent_capabilities)));
                        let _ = stop_rx.await;
                        Ok(())
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        Err(error)
                    }
                }
            });
        let mut task = tokio::spawn(connection_task);

        match tokio::time::timeout(INITIALIZE_TIMEOUT, ready_rx).await {
            Ok(Ok(Ok((connection, capabilities)))) => Ok(Live {
                generation: self.next_generation.fetch_add(1, Ordering::Relaxed),
                connection,
                capabilities,
                sessions: HashSet::new(),
                stop: stop_tx,
                task,
            }),
            Ok(Ok(Err(reason))) => Err(self.spawn_error(reason)),
            Ok(Err(_)) => {
                let reason = match (&mut task).await {
                    Ok(Err(error)) => error.to_string(),
                    Ok(Ok(())) => "the connection closed before initialization".to_owned(),
                    Err(error) => error.to_string(),
                };
                Err(self.spawn_error(reason))
            }
            Err(_) => {
                task.abort();
                Err(self.spawn_error(format!(
                    "no initialize response within {}s",
                    INITIALIZE_TIMEOUT.as_secs()
                )))
            }
        }
    }

    /// Returns the connection, its capabilities, whether the session is
    /// already live, and the connection generation, starting or restarting
    /// the harness process as needed.
    async fn connection_for(
        &self,
        session_id: Option<&SessionId>,
    ) -> Result<(ConnectionTo<Agent>, AgentCapabilities, bool, u64), HarnessError> {
        let mut guard = self.live.lock().await;
        if guard
            .as_ref()
            .is_none_or(|live| live.connection.termination().is_some())
        {
            if let Some(dead) = guard.take() {
                dead.task.abort();
            }
            self.spawned.store(false, Ordering::Relaxed);
            let started = self.start().await;
            // Mirror `spawned` from the guard on every exit path: on success
            // the assignment below makes `guard` `Some`, on failure it stays
            // `None` (including the `?` early return below).
            self.spawned.store(started.is_ok(), Ordering::Relaxed);
            *guard = Some(started?);
        }
        let live = guard
            .as_ref()
            .ok_or_else(|| self.spawn_error("harness connection unavailable"))?;
        let known = session_id.is_some_and(|id| live.sessions.contains(id));
        Ok((
            live.connection.clone(),
            live.capabilities.clone(),
            known,
            live.generation,
        ))
    }

    async fn remember_session(&self, session_id: &SessionId) {
        if let Some(live) = self.live.lock().await.as_mut() {
            live.sessions.insert(session_id.clone());
        }
    }

    fn mcp_servers(&self, capabilities: &AgentCapabilities) -> Vec<McpServer> {
        if self.config.mcp_servers.is_empty() {
            return Vec::new();
        }
        if !capabilities.mcp_capabilities.http {
            tracing::warn!(
                "harness does not accept HTTP MCP servers; shared memory is unavailable"
            );
            return Vec::new();
        }
        self.config
            .mcp_servers
            .iter()
            .map(|server| {
                let headers = server
                    .headers
                    .iter()
                    .map(|(name, value)| HttpHeader::new(name, value))
                    .collect::<Vec<_>>();
                McpServer::Http(McpServerHttp::new(&server.name, &server.url).headers(headers))
            })
            .collect()
    }

    /// Applies the configured model via `session/set_config_option` when set.
    async fn apply_model_option(
        &self,
        connection: &ConnectionTo<Agent>,
        session_id: &SessionId,
        config_options: Option<&[SessionConfigOption]>,
    ) -> Result<(), HarnessError> {
        let Some(model) = self.config.model.as_ref() else {
            return Ok(());
        };
        let config_id = model_config_id(config_options);
        connection
            .send_request(SetSessionConfigOptionRequest::new(
                session_id.clone(),
                config_id,
                SessionConfigOptionValue::ValueId {
                    value: SessionConfigValueId::new(model.as_str()),
                },
            ))
            .block_task()
            .await
            .map_err(protocol_error)?;
        tracing::debug!(%session_id, %model, "applied ACP session model");
        Ok(())
    }

    /// Opens a new session, or resumes the given one when not live yet.
    async fn open_session(
        &self,
        connection: &ConnectionTo<Agent>,
        capabilities: &AgentCapabilities,
        requested: Option<SessionId>,
        already_live: bool,
    ) -> Result<SessionId, HarnessError> {
        let mcp_servers = self.mcp_servers(capabilities);
        let workdir = self.config.workdir.clone();
        let (session_id, config_options) = match requested {
            None => {
                let response = connection
                    .send_request(NewSessionRequest::new(workdir).mcp_servers(mcp_servers))
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (response.session_id, response.config_options)
            }
            Some(id) if already_live => return Ok(id),
            Some(id) if capabilities.session_capabilities.resume.is_some() => {
                let response = connection
                    .send_request(
                        ResumeSessionRequest::new(id.clone(), workdir).mcp_servers(mcp_servers),
                    )
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (id, response.config_options)
            }
            Some(id) if capabilities.load_session => {
                let response = connection
                    .send_request(
                        LoadSessionRequest::new(id.clone(), workdir).mcp_servers(mcp_servers),
                    )
                    .block_task()
                    .await
                    .map_err(protocol_error)?;
                (id, response.config_options)
            }
            Some(_) => return Err(HarnessError::ResumeUnsupported),
        };
        self.apply_model_option(connection, &session_id, config_options.as_deref())
            .await?;
        self.remember_session(&session_id).await;
        Ok(session_id)
    }

    async fn ask_inner(
        &self,
        turn: Turn,
        progress: UnboundedSender<Progress>,
    ) -> Result<TurnOutcome, HarnessError> {
        let _active_turn_guard = ActiveTurnGuard::new(&self.active_turns);
        let requested = turn.session_id.map(SessionId::new);
        let _operation_guard = match requested.as_ref() {
            Some(session_id) => Some(
                self.operation_lock(session_id)?
                    .try_lock_owned()
                    .map_err(|_| HarnessError::Busy)?,
            ),
            None => None,
        };
        let (connection, capabilities, already_live, _generation) =
            self.connection_for(requested.as_ref()).await?;
        let session_id = self
            .open_session(&connection, &capabilities, requested, already_live)
            .await?;

        let (updates_tx, mut updates) = mpsc::channel(UPDATE_CHANNEL_CAPACITY);
        let start = tokio::time::Instant::now();
        // Sign of life for the idle deadline: every routed session update
        // advances it, including updates dropped on channel saturation.
        let activity = Arc::new(ActivityMark::new(start));
        let mut turn_guard = TurnGuard::register(
            Arc::clone(&self.sinks),
            connection.clone(),
            session_id.clone(),
            updates_tx,
            Arc::clone(&activity),
        )?;

        let prompt = connection
            .send_request(PromptRequest::new(
                session_id.clone(),
                vec![ContentBlock::Text(TextContent::new(turn.question))],
            ))
            .block_task();
        tokio::pin!(prompt);
        let mut deadlines = TurnDeadlines::new(
            start,
            self.config.turn_idle_timeout,
            self.config.turn_cap_timeout,
        );

        let mut answer = String::new();
        let stop_reason = loop {
            tokio::select! {
                response = &mut prompt => {
                    turn_guard.completed();
                    break response.map_err(protocol_error)?.stop_reason;
                }
                Some(update) = updates.recv() => {
                    // The update already advanced the marker pre-send; the next
                    // iteration's `deadlines.wait` polls and rearms if needed.
                    record_update(&update, &mut answer, &progress);
                }
                cause = deadlines.wait(&activity) => {
                    return Err(turn_guard
                        .timeout_error(&mut prompt, &deadlines, cause)
                        .await);
                }
            }
        };
        drain_updates(&mut updates, &mut answer, &progress);

        match stop_reason {
            StopReason::Refusal => Err(HarnessError::Refused),
            StopReason::Cancelled => Err(HarnessError::Cancelled),
            _ => Ok(TurnOutcome {
                session_id: session_id.to_string(),
                answer,
            }),
        }
    }

    async fn load_session_inner(&self, session_id: String) -> Result<LoadedSession, HarnessError> {
        let _active_turn_guard = ActiveTurnGuard::new(&self.active_turns);
        let sid = SessionId::new(session_id);
        let _operation_guard = self
            .operation_lock(&sid)?
            .try_lock_owned()
            .map_err(|_| HarnessError::Busy)?;
        let (connection, capabilities, _, generation) = self.connection_for(Some(&sid)).await?;
        if !capabilities.load_session {
            return Err(HarnessError::LoadUnsupported);
        }

        let start = tokio::time::Instant::now();
        let replay_sink = Arc::new(ReplaySink::new(start));
        let mut turn_guard = TurnGuard::register_replay(
            Arc::clone(&self.sinks),
            connection.clone(),
            sid.clone(),
            Arc::clone(&replay_sink),
        )?;

        let load = connection
            .send_request(
                LoadSessionRequest::new(sid.clone(), self.config.workdir.clone())
                    .mcp_servers(self.mcp_servers(&capabilities)),
            )
            .block_task();
        tokio::pin!(load);
        let mut deadlines = TurnDeadlines::new(
            start,
            self.config.turn_idle_timeout,
            self.config.turn_cap_timeout,
        );
        let replay_failed = replay_sink.failed.notified();
        tokio::pin!(replay_failed);

        let config_options = tokio::select! {
            result = &mut load => {
                match result {
                    Ok(response) => response.config_options,
                    Err(error) => {
                        if connection.termination().is_some() {
                            self.recycle_connection(generation).await;
                        }
                        return Err(protocol_error(error));
                    }
                }
            }
            () = &mut replay_failed => {
                turn_guard.detach_sink();
                self.recycle_connection(generation).await;
                let Err(error) = replay_sink.take() else {
                    return Err(HarnessError::Protocol(
                        "replay failure signaled without error".to_owned(),
                    ));
                };
                return Err(error);
            }
            cause = deadlines.wait(&replay_sink.activity) => {
                return Err(self
                    .load_timeout_error(&deadlines, generation, cause)
                    .await);
            }
        };
        turn_guard.detach_sink();
        let replay = match replay_sink.take() {
            Ok(replay) => replay,
            Err(error) => {
                self.recycle_connection(generation).await;
                return Err(error);
            }
        };

        self.apply_model_option(&connection, &sid, config_options.as_deref())
            .await?;
        self.remember_session(&sid).await;

        Ok(LoadedSession {
            session_id: sid.to_string(),
            items: replay.items,
        })
    }

    async fn recycle_connection(&self, generation: u64) {
        let mut guard = self.live.lock().await;
        if guard
            .as_ref()
            .is_none_or(|live| live.generation != generation)
        {
            return;
        }
        let Some(live) = guard.take() else {
            return;
        };
        // The connection is gone; mirror `spawned` from the now-empty guard.
        self.spawned.store(guard.is_some(), Ordering::Relaxed);
        drop(guard);
        live.task.abort();
        let _ = live.task.await;
    }

    /// Shared timeout path for `load_session_inner`: resets the harness
    /// connection and returns the timeout error for the given cause. No
    /// `session/cancel` is sent on load timeouts.
    async fn load_timeout_error(
        &self,
        deadlines: &TurnDeadlines,
        generation: u64,
        cause: TimeoutCause,
    ) -> HarnessError {
        self.recycle_connection(generation).await;
        HarnessError::LoadTimedOut {
            secs: deadlines.secs(cause),
            cause,
        }
    }

    /// Live-connection state for [`Harness::status`]. Probes the `live` mutex
    /// without ever waiting, so a connection that terminated while the harness
    /// was idle (a crashed or exited agent process) is not reported as spawned
    /// until the next request recycles it. When the mutex is busy — a spawn, a
    /// session bookkeeping call, or a recycle is in progress — the wait-free
    /// `spawned` mirror is returned instead.
    fn live_connection_present(&self) -> bool {
        match self.live.try_lock() {
            Ok(guard) => guard
                .as_ref()
                .is_some_and(|live| live.connection.termination().is_none()),
            Err(_) => self.spawned.load(Ordering::Relaxed),
        }
    }

    async fn shutdown_inner(&self) {
        let mut guard = self.live.lock().await;
        let taken = guard.take();
        // After `take` the guard is empty on every path, so this mirrors
        // `live.is_some()` exactly, including the early return below.
        self.spawned.store(guard.is_some(), Ordering::Relaxed);
        drop(guard);
        let Some(live) = taken else {
            return;
        };
        let _ = live.stop.send(());
        match tokio::time::timeout(SHUTDOWN_TIMEOUT, live.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => tracing::warn!(%error, "harness connection ended with an error"),
            Ok(Err(error)) => tracing::warn!(%error, "harness connection task failed"),
            Err(_) => tracing::warn!(
                "harness did not exit within {}s",
                SHUTDOWN_TIMEOUT.as_secs()
            ),
        }
    }
}

impl Harness for AcpHarness {
    fn ask<'a>(
        &'a self,
        turn: Turn,
        progress: UnboundedSender<Progress>,
    ) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>> {
        Box::pin(self.ask_inner(turn, progress))
    }

    fn load_session<'a>(
        &'a self,
        session_id: String,
    ) -> BoxFuture<'a, Result<LoadedSession, HarnessError>> {
        Box::pin(self.load_session_inner(session_id))
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.shutdown_inner())
    }

    fn status(&self) -> HarnessStatus {
        HarnessStatus {
            spawned: self.live_connection_present(),
            active_turns: self.active_turns.load(Ordering::Relaxed),
        }
    }
}

/// RAII guard keeping [`AcpHarness::active_turns`] exact: the counter is
/// incremented on creation and decremented exactly once on drop, so every
/// exit path of a turn — success, error, timeout, cancellation, or task
/// abort — decrements it.
struct ActiveTurnGuard<'a> {
    active_turns: &'a AtomicU64,
}

impl ActiveTurnGuard<'_> {
    fn new(active_turns: &AtomicU64) -> ActiveTurnGuard<'_> {
        active_turns.fetch_add(1, Ordering::Relaxed);
        ActiveTurnGuard { active_turns }
    }
}

impl Drop for ActiveTurnGuard<'_> {
    fn drop(&mut self) {
        self.active_turns.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Owns the update sink of a running turn and cancels the turn when dropped
/// before completion (for example when the MCP request is dropped).
struct TurnGuard {
    sinks: Sinks,
    connection: ConnectionTo<Agent>,
    session_id: SessionId,
    needs_cancel: bool,
}

impl TurnGuard {
    fn register(
        sinks: Sinks,
        connection: ConnectionTo<Agent>,
        session_id: SessionId,
        sink: Sender<SessionUpdate>,
        activity: Arc<ActivityMark>,
    ) -> Result<Self, HarnessError> {
        Self::register_sink(
            sinks,
            connection,
            session_id,
            SessionSink::Turn {
                sender: sink,
                activity,
            },
            true,
        )
    }

    fn register_replay(
        sinks: Sinks,
        connection: ConnectionTo<Agent>,
        session_id: SessionId,
        replay: Arc<ReplaySink>,
    ) -> Result<Self, HarnessError> {
        Self::register_sink(
            sinks,
            connection,
            session_id,
            SessionSink::Replay(replay),
            false,
        )
    }

    fn register_sink(
        sinks: Sinks,
        connection: ConnectionTo<Agent>,
        session_id: SessionId,
        sink: SessionSink,
        cancel_on_drop: bool,
    ) -> Result<Self, HarnessError> {
        {
            let mut registered = sinks
                .lock()
                .map_err(|_| HarnessError::Protocol("update sinks lock poisoned".to_owned()))?;
            if registered.contains_key(&session_id) {
                return Err(HarnessError::Busy);
            }
            registered.insert(session_id.clone(), sink);
        }
        Ok(Self {
            sinks,
            connection,
            session_id,
            needs_cancel: cancel_on_drop,
        })
    }

    fn detach_sink(&mut self) {
        if let Ok(mut registered) = self.sinks.lock() {
            registered.remove(&self.session_id);
        }
    }

    fn completed(&mut self) {
        self.needs_cancel = false;
    }

    /// Sends `session/cancel` once.
    fn cancel(&mut self) {
        if std::mem::take(&mut self.needs_cancel) {
            let notification = CancelNotification::new(self.session_id.clone());
            if let Err(error) = self.connection.send_notification(notification) {
                tracing::warn!(%error, "failed to send session/cancel");
            }
        }
    }

    /// Shared timeout path for a running turn: detaches the update sink,
    /// sends `session/cancel` once, awaits the prompt response for up to
    /// `CANCEL_GRACE` (so the harness observes the cancel), and returns the
    /// timeout error for the given cause.
    async fn timeout_error<F, T, E>(
        &mut self,
        prompt: &mut Pin<&mut F>,
        deadlines: &TurnDeadlines,
        cause: TimeoutCause,
    ) -> HarnessError
    where
        F: Future<Output = Result<T, E>>,
    {
        self.detach_sink();
        self.cancel();
        let _ = tokio::time::timeout(CANCEL_GRACE, prompt).await;
        HarnessError::TimedOut {
            secs: deadlines.secs(cause),
            cause,
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.cancel();
        self.detach_sink();
    }
}

fn model_config_id(config_options: Option<&[SessionConfigOption]>) -> SessionConfigId {
    config_options
        .into_iter()
        .flatten()
        .find(|opt| opt.category == Some(SessionConfigOptionCategory::Model))
        .map_or_else(|| SessionConfigId::new("model"), |opt| opt.id.clone())
}

fn protocol_error(error: agent_client_protocol::Error) -> HarnessError {
    HarnessError::Protocol(error.to_string())
}

/// Forwards a notification to the turn that owns its session without blocking
/// the ACP dispatch loop.
fn route_update(sinks: &Sinks, notification: SessionNotification) {
    let sink = {
        let Ok(registered) = sinks.lock() else {
            return;
        };
        registered.get(&notification.session_id).cloned()
    };
    if let Some(sink) = sink {
        match sink {
            SessionSink::Turn { sender, activity } => {
                // Every routed update is a sign of life, including updates
                // dropped because the channel is full.
                activity.mark();
                if let Err(TrySendError::Full(_)) = sender.try_send(notification.update) {
                    tracing::warn!(
                        session_id = %notification.session_id,
                        "dropping ACP session update because update channel is full"
                    );
                }
            }
            SessionSink::Replay(replay) => replay.record(&notification.update),
        }
    }
}

fn record_update(
    update: &SessionUpdate,
    answer: &mut String,
    progress: &UnboundedSender<Progress>,
) {
    let kind = match update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            if let ContentBlock::Text(text) = &chunk.content {
                answer.push_str(&text.text);
            }
            Progress::Message
        }
        SessionUpdate::AgentThoughtChunk(_) => Progress::Thought,
        SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) => Progress::ToolCall,
        _ => Progress::Other,
    };
    let _ = progress.send(kind);
}

fn drain_updates(
    updates: &mut Receiver<SessionUpdate>,
    answer: &mut String,
    progress: &UnboundedSender<Progress>,
) {
    while let Ok(update) = updates.try_recv() {
        record_update(&update, answer, progress);
    }
}

#[derive(Default)]
struct ReplayBuffer {
    items: Vec<ReplayedItem>,
    tool_calls: HashMap<String, usize>,
    bytes: usize,
}

impl ReplayBuffer {
    fn ensure_capacity(
        &self,
        additional_items: usize,
        additional_bytes: usize,
    ) -> Result<(), HarnessError> {
        if self.items.len().saturating_add(additional_items) > MAX_REPLAYED_ITEMS
            || self.bytes.saturating_add(additional_bytes) > MAX_REPLAYED_BYTES
        {
            return Err(HarnessError::ReplayTooLarge);
        }
        Ok(())
    }

    fn push_tool_call(
        &mut self,
        id: String,
        title: String,
        status: Option<String>,
    ) -> Result<(), HarnessError> {
        let bytes = id
            .len()
            .saturating_add(title.len())
            .saturating_add(status.as_ref().map_or(0, String::len));
        self.ensure_capacity(1, bytes)?;
        let index = self.items.len();
        self.items.push(ReplayedItem::ToolCall {
            id: id.clone(),
            title,
            status,
        });
        self.tool_calls.insert(id, index);
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    fn update_tool_call(
        &mut self,
        index: usize,
        next_title: Option<String>,
        next_status: Option<String>,
    ) -> Result<(), HarnessError> {
        let (previous_bytes, next_bytes) = match self.items.get(index) {
            Some(ReplayedItem::ToolCall { title, status, .. }) => {
                let previous = title
                    .len()
                    .saturating_add(status.as_ref().map_or(0, String::len));
                let next = next_title
                    .as_ref()
                    .map_or(title.len(), String::len)
                    .saturating_add(
                        next_status
                            .as_ref()
                            .map_or_else(|| status.as_ref().map_or(0, String::len), String::len),
                    );
                (previous, next)
            }
            _ => {
                return Err(HarnessError::Protocol(
                    "replayed tool call index is invalid".to_owned(),
                ));
            }
        };
        self.ensure_capacity(0, next_bytes.saturating_sub(previous_bytes))?;
        let Some(ReplayedItem::ToolCall { title, status, .. }) = self.items.get_mut(index) else {
            return Err(HarnessError::Protocol(
                "replayed tool call index is invalid".to_owned(),
            ));
        };
        if let Some(new_title) = next_title {
            *title = new_title;
        }
        if let Some(new_status) = next_status {
            *status = Some(new_status);
        }
        self.bytes = self
            .bytes
            .saturating_sub(previous_bytes)
            .saturating_add(next_bytes);
        Ok(())
    }

    fn append_message(
        &mut self,
        role: MessageRole,
        content: &ContentBlock,
    ) -> Result<(), HarnessError> {
        let ContentBlock::Text(text) = content else {
            return Ok(());
        };
        if text.text.is_empty() {
            return Ok(());
        }
        let coalesce = matches!(
            self.items.last(),
            Some(ReplayedItem::Message { role: previous, .. }) if *previous == role
        );
        self.ensure_capacity(usize::from(!coalesce), text.text.len())?;
        if coalesce
            && let Some(ReplayedItem::Message {
                text: previous_text,
                ..
            }) = self.items.last_mut()
        {
            previous_text.push_str(&text.text);
        } else {
            self.items.push(ReplayedItem::Message {
                role,
                text: text.text.clone(),
            });
        }
        self.bytes = self.bytes.saturating_add(text.text.len());
        Ok(())
    }

    fn record(&mut self, update: &SessionUpdate) -> Result<(), HarnessError> {
        match update {
            SessionUpdate::UserMessageChunk(chunk) => {
                self.append_message(MessageRole::User, &chunk.content)?;
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.append_message(MessageRole::Assistant, &chunk.content)?;
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                self.append_message(MessageRole::Thought, &chunk.content)?;
            }
            SessionUpdate::ToolCall(tc) => {
                let id = tc.tool_call_id.to_string();
                let title = tc.title.clone();
                let status = Some(tool_call_status_label(tc.status).to_owned());
                if let Some(index) = self.tool_calls.get(&id).copied() {
                    self.update_tool_call(index, Some(title), status)?;
                } else {
                    self.push_tool_call(id, title, status)?;
                }
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.to_string();
                let next_title = update.fields.title.clone();
                let next_status = update
                    .fields
                    .status
                    .map(|status| tool_call_status_label(status).to_owned());
                if let Some(index) = self.tool_calls.get(&id).copied() {
                    self.update_tool_call(index, next_title, next_status)?;
                } else if next_title.is_some() || next_status.is_some() {
                    self.push_tool_call(id, next_title.unwrap_or_default(), next_status)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

const fn tool_call_status_label(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        _ => "unknown",
    }
}

fn choose_permission(
    options: &[PermissionOption],
    default: PermissionDefault,
) -> RequestPermissionOutcome {
    let preferred = match default {
        PermissionDefault::Reject => [
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ],
        PermissionDefault::Allow => [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ],
    };
    preferred
        .iter()
        .find_map(|kind| options.iter().find(|option| option.kind == *kind))
        .map_or(RequestPermissionOutcome::Cancelled, |option| {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                option.option_id.clone(),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption::new(id.to_owned(), id, kind)
    }

    fn selected_id(outcome: &RequestPermissionOutcome) -> Option<String> {
        match outcome {
            RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.to_string()),
            _ => None,
        }
    }

    #[test]
    fn reject_prefers_reject_once() {
        let options = [
            option("allow_once", PermissionOptionKind::AllowOnce),
            option("reject_always", PermissionOptionKind::RejectAlways),
            option("reject_once", PermissionOptionKind::RejectOnce),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert_eq!(selected_id(&outcome).as_deref(), Some("reject_once"));
    }

    #[test]
    fn reject_falls_back_to_reject_always() {
        let options = [
            option("allow_once", PermissionOptionKind::AllowOnce),
            option("reject_always", PermissionOptionKind::RejectAlways),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert_eq!(selected_id(&outcome).as_deref(), Some("reject_always"));
    }

    #[test]
    fn reject_without_reject_option_cancels() {
        let options = [option("allow_once", PermissionOptionKind::AllowOnce)];
        let outcome = choose_permission(&options, PermissionDefault::Reject);
        assert!(matches!(outcome, RequestPermissionOutcome::Cancelled));
    }

    #[test]
    fn allow_prefers_allow_once() {
        let options = [
            option("reject_once", PermissionOptionKind::RejectOnce),
            option("allow_always", PermissionOptionKind::AllowAlways),
            option("allow_once", PermissionOptionKind::AllowOnce),
        ];
        let outcome = choose_permission(&options, PermissionDefault::Allow);
        assert_eq!(selected_id(&outcome).as_deref(), Some("allow_once"));
    }

    fn select_option(
        id: &str,
        category: Option<SessionConfigOptionCategory>,
    ) -> SessionConfigOption {
        use agent_client_protocol::v1::schema::SessionConfigSelectOption;

        let mut option = SessionConfigOption::select(
            id.to_owned(),
            id,
            "default",
            vec![SessionConfigSelectOption::new("default", "Default")],
        );
        option.category = category;
        option
    }

    #[test]
    fn model_config_id_prefers_model_category() {
        let options = [
            select_option("mode", Some(SessionConfigOptionCategory::Mode)),
            select_option(
                "thought_level",
                Some(SessionConfigOptionCategory::ThoughtLevel),
            ),
            select_option("llm_model", Some(SessionConfigOptionCategory::Model)),
        ];
        assert_eq!(model_config_id(Some(&options)).0.as_ref(), "llm_model");
    }

    #[test]
    fn model_config_id_falls_back_to_model() {
        assert_eq!(model_config_id(None).0.as_ref(), "model");

        let options = [
            select_option("mode", Some(SessionConfigOptionCategory::Mode)),
            select_option(
                "thought_level",
                Some(SessionConfigOptionCategory::ThoughtLevel),
            ),
        ];
        assert_eq!(model_config_id(Some(&options)).0.as_ref(), "model");
    }

    #[test]
    fn replayed_updates_coalesce_consecutive_role_chunks() {
        use agent_client_protocol::v1::schema::ContentChunk;

        let mut replay = ReplayBuffer::default();
        for update in [
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("Hel"))),
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("lo!"))),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("Hi "))),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("there"))),
        ] {
            replay.record(&update).unwrap();
        }

        assert_eq!(
            replay.items,
            vec![
                ReplayedItem::Message {
                    role: MessageRole::User,
                    text: "Hello!".to_owned(),
                },
                ReplayedItem::Message {
                    role: MessageRole::Assistant,
                    text: "Hi there".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn replayed_updates_preserve_order_and_merge_tool_call_updates() {
        use agent_client_protocol::v1::schema::{
            ContentChunk, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
        };

        let mut replay = ReplayBuffer::default();
        let tc = ToolCall::new("tc-1", "Initial title").status(ToolCallStatus::InProgress);
        let tc_update = ToolCallUpdate::new(
            "tc-1",
            ToolCallUpdateFields::new()
                .title("Renamed title")
                .status(ToolCallStatus::Completed),
        );
        let orphan_update = ToolCallUpdate::new(
            "tc-2",
            ToolCallUpdateFields::new()
                .title("Second tool")
                .status(ToolCallStatus::Failed),
        );

        for update in [
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("Question"))),
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from("Thinking..."))),
            SessionUpdate::ToolCall(tc),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("Answer"))),
            SessionUpdate::ToolCallUpdate(tc_update),
            SessionUpdate::ToolCallUpdate(orphan_update),
        ] {
            replay.record(&update).unwrap();
        }

        assert_eq!(
            replay.items,
            vec![
                ReplayedItem::Message {
                    role: MessageRole::User,
                    text: "Question".to_owned(),
                },
                ReplayedItem::Message {
                    role: MessageRole::Thought,
                    text: "Thinking...".to_owned(),
                },
                ReplayedItem::ToolCall {
                    id: "tc-1".to_owned(),
                    title: "Renamed title".to_owned(),
                    status: Some("completed".to_owned()),
                },
                ReplayedItem::Message {
                    role: MessageRole::Assistant,
                    text: "Answer".to_owned(),
                },
                ReplayedItem::ToolCall {
                    id: "tc-2".to_owned(),
                    title: "Second tool".to_owned(),
                    status: Some("failed".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn replayed_updates_ignore_empty_and_unrelated_variants() {
        use agent_client_protocol::v1::schema::{
            AvailableCommandsUpdate, ContentChunk, SessionInfoUpdate, ToolCallUpdate,
            ToolCallUpdateFields,
        };

        let mut replay = ReplayBuffer::default();
        for update in [
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(""))),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(""))),
            SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::from(""))),
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(Vec::new())),
            SessionUpdate::SessionInfoUpdate(SessionInfoUpdate::new()),
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "empty-tc",
                ToolCallUpdateFields::new(),
            )),
        ] {
            replay.record(&update).unwrap();
        }

        assert!(replay.items.is_empty());
    }

    #[test]
    fn replay_buffer_enforces_item_and_byte_limits() {
        use agent_client_protocol::v1::schema::{ContentChunk, ToolCall};

        let mut replay = ReplayBuffer::default();
        for index in 0..MAX_REPLAYED_ITEMS {
            let update =
                SessionUpdate::ToolCall(ToolCall::new(format!("tc-{index}"), "tool".to_owned()));
            replay.record(&update).unwrap();
        }
        let overflow = SessionUpdate::ToolCall(ToolCall::new("overflow", "tool".to_owned()));
        assert!(matches!(
            replay.record(&overflow),
            Err(HarnessError::ReplayTooLarge)
        ));

        let mut replay = ReplayBuffer::default();
        let overflow = SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(
            "x".repeat(MAX_REPLAYED_BYTES + 1),
        )));
        assert!(matches!(
            replay.record(&overflow),
            Err(HarnessError::ReplayTooLarge)
        ));
    }

    #[test]
    fn route_update_replay_sink_handles_burst_above_channel_capacity() {
        use agent_client_protocol::v1::schema::ToolCall;

        let sid = SessionId::new("replay-burst");
        let replay_sink = Arc::new(ReplaySink::new(tokio::time::Instant::now()));
        let sinks: Sinks = Arc::default();
        sinks
            .lock()
            .unwrap()
            .insert(sid.clone(), SessionSink::Replay(Arc::clone(&replay_sink)));

        let count = UPDATE_CHANNEL_CAPACITY + 50;
        for index in 0..count {
            let notification = SessionNotification::new(
                sid.clone(),
                SessionUpdate::ToolCall(ToolCall::new(format!("tc-{index}"), "tool".to_owned())),
            );
            route_update(&sinks, notification);
        }

        let replay = replay_sink.take().unwrap();
        assert_eq!(replay.items.len(), count);
    }

    #[tokio::test]
    async fn replay_sink_latches_first_error_and_notifies() {
        use agent_client_protocol::v1::schema::ContentChunk;

        let replay_sink = Arc::new(ReplaySink::new(tokio::time::Instant::now()));
        let notified = replay_sink.failed.notified();
        tokio::pin!(notified);

        let oversized = SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from(
            "x".repeat(MAX_REPLAYED_BYTES + 1),
        )));
        replay_sink.record(&oversized);
        // Subsequent updates must not overwrite the latched error.
        let small = SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("ok")));
        replay_sink.record(&small);

        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("replay failure should notify waiter");
        assert!(matches!(
            replay_sink.take(),
            Err(HarnessError::ReplayTooLarge)
        ));
    }

    /// Polls the idle sleep once without blocking: `true` once it has elapsed.
    async fn idle_sleep_elapsed(deadlines: &mut TurnDeadlines) -> bool {
        tokio::select! {
            biased;
            () = deadlines.idle_sleep.as_mut() => true,
            _ = std::future::ready(()) => false,
        }
    }

    /// Polls the cap sleep once without blocking: `true` once it has elapsed.
    async fn cap_sleep_elapsed(deadlines: &mut TurnDeadlines) -> bool {
        tokio::select! {
            biased;
            () = deadlines.cap_sleep.as_mut() => true,
            _ = std::future::ready(()) => false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_deadline_fires_after_exactly_the_idle_duration() {
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines =
            TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(30));
        assert!(!deadlines.poll_activity(&activity), "no sign of life yet");

        tokio::time::advance(Duration::from_secs(4)).await;
        assert!(
            !idle_sleep_elapsed(&mut deadlines).await,
            "idle must not fire before 5s"
        );
        assert!(
            !cap_sleep_elapsed(&mut deadlines).await,
            "cap must not fire before 30s"
        );

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            idle_sleep_elapsed(&mut deadlines).await,
            "idle must fire at exactly 5s"
        );
        assert!(
            !cap_sleep_elapsed(&mut deadlines).await,
            "cap must not fire at 5s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn activity_rearms_the_idle_deadline() {
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines =
            TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(60));

        // A sign of life every 3s (less than the 5s idle window) keeps the
        // turn alive far past the old fixed 5s deadline.
        for step in 0..3 {
            tokio::time::advance(Duration::from_secs(3)).await;
            activity.mark();
            assert!(
                deadlines.poll_activity(&activity),
                "step {step} must rearm idle"
            );
            assert!(
                !idle_sleep_elapsed(&mut deadlines).await,
                "idle must not fire at step {step}"
            );
        }
        // 9s elapsed in total, well past the 5s idle window, yet idle never fired.
        assert!(!cap_sleep_elapsed(&mut deadlines).await);

        tokio::time::advance(Duration::from_secs(2)).await; // t = 11s, last activity at 9s
        assert!(
            !idle_sleep_elapsed(&mut deadlines).await,
            "only 2s of silence so far"
        );
        tokio::time::advance(Duration::from_secs(3)).await; // t = 14s, 5s of silence
        assert!(
            idle_sleep_elapsed(&mut deadlines).await,
            "idle fires after 5s of silence"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cap_fires_while_activity_keeps_rearming_idle() {
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines =
            TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(12));

        // A sign of life every 2s keeps the idle deadline rearmed past the cap.
        for _ in 0..5 {
            tokio::time::advance(Duration::from_secs(2)).await;
            activity.mark();
            assert!(deadlines.poll_activity(&activity));
        }
        // t = 10s: idle rearmed to 15s, cap at 12s still pending.
        assert!(!cap_sleep_elapsed(&mut deadlines).await);
        assert!(!idle_sleep_elapsed(&mut deadlines).await);

        tokio::time::advance(Duration::from_secs(2)).await; // t = 12s
        assert!(
            cap_sleep_elapsed(&mut deadlines).await,
            "cap must fire at 12s despite activity"
        );
        assert!(
            !idle_sleep_elapsed(&mut deadlines).await,
            "idle was rearmed to 15s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn idle_expiry_with_advanced_marker_rearms_instead_of_erroring() {
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines =
            TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(60));
        assert!(!deadlines.poll_activity(&activity));

        tokio::time::advance(Duration::from_secs(4)).await;
        assert!(!idle_sleep_elapsed(&mut deadlines).await);
        tokio::time::advance(Duration::from_secs(1)).await; // t = 5s, idle elapsed
        assert!(idle_sleep_elapsed(&mut deadlines).await);

        // A sign of life arrives at the boundary, after the last poll: the
        // idle branch re-checks the marker and rearms instead of erroring.
        activity.mark();
        assert!(
            deadlines.poll_activity(&activity),
            "marker advanced, must rearm"
        );
        assert!(
            !idle_sleep_elapsed(&mut deadlines).await,
            "idle rearmed to t = 10s"
        );
        assert!(
            !deadlines.poll_activity(&activity),
            "marker unchanged, no rearm"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn simultaneous_idle_and_cap_expiry_always_reports_cap() {
        // idle == cap: both deadline sleeps expire at the same instant (they
        // share one construction `start`) and `select!` (unbiased) picks a ready
        // arm at random. Whatever arm wins, the reported cause must
        // deterministically be Cap via `TurnDeadlines::wait`.
        for _ in 0..100 {
            let start = tokio::time::Instant::now();
            let activity = ActivityMark::new(start);
            let mut deadlines =
                TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(5));
            assert!(!deadlines.poll_activity(&activity));

            // Poll both sleeps once so they are registered before time advances.
            assert!(!idle_sleep_elapsed(&mut deadlines).await);
            assert!(!cap_sleep_elapsed(&mut deadlines).await);

            tokio::time::advance(Duration::from_secs(5)).await;
            assert!(idle_sleep_elapsed(&mut deadlines).await);
            assert!(cap_sleep_elapsed(&mut deadlines).await);

            assert_eq!(
                deadlines.wait(&activity).await,
                TimeoutCause::Cap,
                "simultaneous expiry must deterministically report Cap"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_only_expiry_still_reports_idle() {
        // idle < cap: when only the idle deadline has been reached, the cause
        // stays Idle.
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines =
            TurnDeadlines::new(start, Duration::from_secs(5), Duration::from_secs(30));
        assert!(!deadlines.poll_activity(&activity));
        assert!(!idle_sleep_elapsed(&mut deadlines).await);
        assert!(!cap_sleep_elapsed(&mut deadlines).await);

        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(idle_sleep_elapsed(&mut deadlines).await);
        assert!(!cap_sleep_elapsed(&mut deadlines).await);

        assert_eq!(deadlines.wait(&activity).await, TimeoutCause::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn extreme_durations_do_not_panic() {
        for duration in [Duration::from_secs(i64::MAX as u64), Duration::MAX] {
            let start = tokio::time::Instant::now();
            let activity = ActivityMark::new(start);
            let mut deadlines = TurnDeadlines::new(start, duration, duration);
            assert!(!idle_sleep_elapsed(&mut deadlines).await);
            assert!(!cap_sleep_elapsed(&mut deadlines).await);

            tokio::time::advance(Duration::from_secs(1)).await;
            activity.mark();
            assert!(deadlines.poll_activity(&activity));
            assert!(!idle_sleep_elapsed(&mut deadlines).await);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn activity_rearms_from_event_timestamp_not_poll_time() {
        // A single event at t = 1ms followed by silence must expire at
        // t = 1ms + idle (not t = 2 * idle when polled at t = idle).
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let idle = Duration::from_secs(5);
        let mut deadlines = TurnDeadlines::new(start, idle, Duration::from_secs(60));

        tokio::time::advance(Duration::from_millis(1)).await;
        activity.mark();

        // Advance to the original idle deadline without polling in between.
        tokio::time::advance(idle - Duration::from_millis(1)).await; // t = 5s
        assert!(deadlines.poll_activity(&activity));
        assert!(!idle_sleep_elapsed(&mut deadlines).await);

        // Only 1ms remains before t = 5.001s.
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(
            idle_sleep_elapsed(&mut deadlines).await,
            "idle must expire at 1ms + idle, not 2 * idle"
        );

        // Activity recorded at t = 0 is still observed and expires at t = idle.
        let start = tokio::time::Instant::now();
        let activity = ActivityMark::new(start);
        let mut deadlines = TurnDeadlines::new(start, idle, Duration::from_secs(60));
        activity.mark();
        assert!(deadlines.poll_activity(&activity));
        tokio::time::advance(idle - Duration::from_millis(1)).await;
        assert!(!idle_sleep_elapsed(&mut deadlines).await);
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(idle_sleep_elapsed(&mut deadlines).await);
    }

    #[tokio::test(start_paused = true)]
    async fn route_update_counts_dropped_updates_as_activity() {
        use agent_client_protocol::v1::schema::ToolCall;

        let sid = SessionId::new("saturation");
        let (tx, rx) = mpsc::channel(UPDATE_CHANNEL_CAPACITY);
        let start = tokio::time::Instant::now();
        let activity = Arc::new(ActivityMark::new(start));
        let sinks: Sinks = Arc::default();
        sinks.lock().unwrap().insert(
            sid.clone(),
            SessionSink::Turn {
                sender: tx,
                activity: Arc::clone(&activity),
            },
        );

        let notify = |index: usize| {
            SessionNotification::new(
                sid.clone(),
                SessionUpdate::ToolCall(ToolCall::new(format!("tc-{index}"), "tool".to_owned())),
            )
        };

        // Fill the channel to capacity: every update is delivered and counts.
        tokio::time::advance(Duration::from_millis(10)).await;
        for index in 0..UPDATE_CHANNEL_CAPACITY {
            route_update(&sinks, notify(index));
        }
        let after_fill = activity.last_elapsed_nanos.load(Ordering::Relaxed);
        assert!(after_fill > 0, "delivered updates must mark activity");
        assert_eq!(rx.len(), UPDATE_CHANNEL_CAPACITY);

        // Advance time and route more than the channel can hold: the updates
        // are dropped, but they still advance the activity timestamp.
        tokio::time::advance(Duration::from_millis(10)).await;
        for index in 0..50 {
            route_update(&sinks, notify(UPDATE_CHANNEL_CAPACITY + index));
        }
        let after_drop = activity.last_elapsed_nanos.load(Ordering::Relaxed);
        assert!(
            after_drop > after_fill,
            "dropped updates must advance activity timestamp"
        );
        assert_eq!(
            rx.len(),
            UPDATE_CHANNEL_CAPACITY,
            "dropped updates must not enter the channel"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn replay_sink_record_advances_activity_marker() {
        use agent_client_protocol::v1::schema::ContentChunk;

        let start = tokio::time::Instant::now();
        let sink = ReplaySink::new(start);
        assert_eq!(sink.activity.last_elapsed_nanos.load(Ordering::Relaxed), 0);
        let update =
            SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::from("hello")));
        sink.record(&update);
        let first = sink.activity.last_elapsed_nanos.load(Ordering::Relaxed);
        assert!(first > 0, "event at t = 0 must be recorded");
        tokio::time::advance(Duration::from_millis(5)).await;
        sink.record(&update);
        let second = sink.activity.last_elapsed_nanos.load(Ordering::Relaxed);
        assert!(second > first, "subsequent event must advance timestamp");
    }

    fn status_test_config(command: &str) -> AcpHarnessConfig {
        AcpHarnessConfig {
            command: command.to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            workdir: std::env::temp_dir(),
            turn_idle_timeout: Duration::from_secs(5),
            turn_cap_timeout: Duration::from_secs(5),
            permission_default: PermissionDefault::Reject,
            mcp_servers: Vec::new(),
            model: None,
        }
    }

    #[test]
    fn fresh_harness_reports_not_spawned_and_no_active_turns() {
        let harness = AcpHarness::new(status_test_config("/nonexistent/scomp-harness"));
        assert_eq!(
            harness.status(),
            HarnessStatus {
                spawned: false,
                active_turns: 0
            }
        );
    }

    #[tokio::test]
    async fn failed_ask_with_unspawnable_command_keeps_status_not_spawned() {
        let harness = AcpHarness::new(status_test_config("/nonexistent/scomp-harness"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            harness.ask(
                Turn {
                    session_id: None,
                    question: "hello".to_owned(),
                },
                tx,
            ),
        )
        .await
        .expect("ask with an unspawnable command should fail fast");
        assert!(
            matches!(result, Err(HarnessError::Spawn { .. })),
            "expected HarnessError::Spawn, got {result:?}"
        );
        // The RAII guard decremented the counter on the error path and the
        // failed start left the harness unspawned.
        assert_eq!(
            harness.status(),
            HarnessStatus {
                spawned: false,
                active_turns: 0
            }
        );
    }

    #[tokio::test]
    async fn live_connection_present_falls_back_to_spawned_while_locked() {
        let harness = AcpHarness::new(status_test_config("/nonexistent/scomp-harness"));
        let _guard = harness.live.lock().await;

        harness.spawned.store(false, Ordering::Relaxed);
        assert!(!harness.live_connection_present());

        harness.spawned.store(true, Ordering::Relaxed);
        assert!(harness.live_connection_present());
    }

    #[tokio::test]
    async fn live_connection_present_is_false_after_connection_termination() {
        let harness = AcpHarness::new(status_test_config("/bin/true"));
        let agent = AcpAgent::new(AcpAgentConfig::new("/bin/true"));
        let (conn_tx, conn_rx) = oneshot::channel();
        let (stop, stop_rx) = oneshot::channel();

        let task = tokio::spawn(Client.v1().connect_with(
            agent,
            async move |connection: ConnectionTo<Agent>| {
                let _ = conn_tx.send(connection.clone());
                let res = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await;
                res?;
                let _ = stop_rx.await;
                Ok(())
            },
        ));
        let conn = tokio::time::timeout(Duration::from_secs(5), conn_rx)
            .await
            .expect("connect_with should yield a connection")
            .expect("connection channel closed");

        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while conn.termination().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            conn.termination().is_some(),
            "connection must report termination after process exit"
        );

        *harness.live.lock().await = Some(Live {
            generation: 1,
            connection: conn,
            capabilities: AgentCapabilities::default(),
            sessions: HashSet::new(),
            stop,
            task,
        });
        harness.spawned.store(true, Ordering::Relaxed);
        assert!(!harness.live_connection_present());
    }
}
